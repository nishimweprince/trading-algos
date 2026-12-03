//! The book table and every frame decoder. Live feeds and `replay` decode with
//! the same functions, so a replay sees exactly the events the run saw.
//!
//! Tape chars: `x` Backpack public, `y` Backpack private, `n` Binance spot
//! bookTicker (the pk-feeds format), `N` Binance depth and trades, `c` control
//! (snapshots, ticks, feed states, control messages).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};

use crate::bpx::sign::BpxSigner;
use crate::bpx::types::parse_order_update;
use crate::config::{Config, RawDepth};
use crate::net::ws::{Decoded, Protocol};
use crate::types::{
    AssetBalance, BookId, ControlMsg, Event, FeedId, FeedStateKind, Level, Side, Stamp, SymbolId, ji64, jnum,
    jstr, ju64, levels,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Role {
    /// The Backpack market we trade.
    Bpx(SymbolId),
    /// Binance `<A>USDT`: fair value.
    RefPrimary(SymbolId),
    /// Binance `<A>USDC`: cross-check.
    RefCheck(SymbolId),
    /// Binance `USDCUSDT`.
    Conversion,
}

#[derive(Clone, Debug, Serialize)]
pub struct BookMeta {
    pub venue: crate::types::Venue,
    pub symbol: String,
    pub role: Role,
}

#[derive(Clone, Debug, Default)]
pub struct BookTable {
    pub metas: Vec<BookMeta>,
    by_key: HashMap<(bool, String), BookId>,
}

impl BookTable {
    pub fn from_config(cfg: &Config) -> Self {
        let mut t = Self::default();
        for (i, s) in cfg.map.symbols.iter().enumerate() {
            t.add(crate::types::Venue::Bpx, &s.bpx, Role::Bpx(i));
        }
        for (i, s) in cfg.map.symbols.iter().enumerate() {
            t.add(crate::types::Venue::Binance, &s.binance, Role::RefPrimary(i));
            if let Some(c) = &s.binance_check {
                t.add(crate::types::Venue::Binance, c, Role::RefCheck(i));
            }
        }
        t.add(crate::types::Venue::Binance, &cfg.map.conversion, Role::Conversion);
        t
    }

    fn add(&mut self, venue: crate::types::Venue, symbol: &str, role: Role) {
        let id = self.metas.len() as BookId;
        self.metas.push(BookMeta { venue, symbol: symbol.to_owned(), role });
        self.by_key.insert((venue == crate::types::Venue::Bpx, symbol.to_ascii_uppercase()), id);
    }

    pub fn bpx(&self, symbol: &str) -> Option<BookId> {
        self.by_key.get(&(true, symbol.to_ascii_uppercase())).copied()
    }

    pub fn binance(&self, symbol: &str) -> Option<BookId> {
        self.by_key.get(&(false, symbol.to_ascii_uppercase())).copied()
    }

    pub fn meta(&self, id: BookId) -> &BookMeta {
        &self.metas[id as usize]
    }

    /// The Backpack book of a symbol.
    pub fn bpx_book(&self, sym: SymbolId) -> BookId {
        sym as BookId
    }

    /// Binance books that keep a full depth (the primary reference only).
    pub fn binance_depth_books(&self) -> impl Iterator<Item = (BookId, &BookMeta)> {
        self.metas
            .iter()
            .enumerate()
            .filter(|(_, m)| matches!(m.role, Role::RefPrimary(_)))
            .map(|(i, m)| (i as BookId, m))
    }

    pub fn binance_books(&self) -> impl Iterator<Item = (BookId, &BookMeta)> {
        self.metas
            .iter()
            .enumerate()
            .filter(|(_, m)| m.venue == crate::types::Venue::Binance)
            .map(|(i, m)| (i as BookId, m))
    }
}

// ---------------------------------------------------------------- Binance

/// Decode one Binance combined-stream frame (`{"stream": .., "data": ..}`).
pub fn decode_binance(table: &BookTable, text: &str, recv: Stamp) -> (Vec<Event>, Option<char>) {
    let Ok(v) = serde_json::from_str::<Value>(text) else { return (vec![], None) };
    let stream = v.get("stream").and_then(Value::as_str).unwrap_or_default();
    let d = v.get("data").unwrap_or(&v);
    let Some(sym) = d.get("s").and_then(Value::as_str) else { return (vec![], None) };
    let Some(book) = table.binance(sym) else { return (vec![], None) };
    if stream.ends_with("@bookTicker") || (d.get("e").is_none() && d.get("b").is_some_and(Value::is_string)) {
        let bid = d.get("b").and_then(jnum).zip(d.get("B").and_then(jnum)).map(|(px, qty)| Level { px, qty });
        let ask = d.get("a").and_then(jnum).zip(d.get("A").and_then(jnum)).map(|(px, qty)| Level { px, qty });
        let update_id = d.get("u").and_then(ju64).unwrap_or(0);
        return (vec![Event::Bbo { book, bid, ask, update_id, exch_ts_us: 0, recv }], Some('n'));
    }
    match d.get("e").and_then(Value::as_str) {
        Some("depthUpdate") => {
            let (Some(first_id), Some(last_id)) = (d.get("U").and_then(ju64), d.get("u").and_then(ju64))
            else {
                return (vec![], None);
            };
            let exch_ts_us = d.get("E").and_then(ji64).unwrap_or(0) * 1000;
            (
                vec![Event::BookDiff {
                    book,
                    first_id,
                    last_id,
                    bids: levels(d.get("b")),
                    asks: levels(d.get("a")),
                    exch_ts_us,
                    recv,
                }],
                Some('N'),
            )
        }
        Some("trade") => {
            let (Some(px), Some(qty)) = (d.get("p").and_then(jnum), d.get("q").and_then(jnum)) else {
                return (vec![], None);
            };
            // m: the buyer is the maker, so the taker sold.
            let taker_side =
                if d.get("m").and_then(Value::as_bool).unwrap_or(false) { Side::Ask } else { Side::Bid };
            let trade_id = d.get("t").and_then(ju64).unwrap_or(0);
            let exch_ts_us = d.get("T").and_then(ji64).unwrap_or(0) * 1000;
            (vec![Event::Trade { book, px, qty, taker_side, trade_id, exch_ts_us, recv }], Some('N'))
        }
        _ => (vec![], None),
    }
}

pub struct BinanceProto {
    pub table: Arc<BookTable>,
    pub base_url: String,
    pub raw_depth: RawDepth,
}

impl BinanceProto {
    pub fn streams(&self) -> Vec<String> {
        let mut s = Vec::new();
        for (_, m) in self.table.binance_books() {
            let sym = m.symbol.to_ascii_lowercase();
            s.push(format!("{sym}@bookTicker"));
            if matches!(m.role, Role::RefPrimary(_)) {
                s.push(format!("{sym}@depth@100ms"));
                s.push(format!("{sym}@trade"));
            }
        }
        s
    }
}

impl Protocol for BinanceProto {
    fn name(&self) -> &'static str {
        "binance_spot"
    }
    fn feed(&self) -> FeedId {
        FeedId::Binance
    }
    fn url(&self) -> String {
        format!("{}?streams={}", self.base_url, self.streams().join("/"))
    }
    fn subscribe(&mut self) -> Vec<String> {
        vec![]
    }
    fn decode(&mut self, text: &str, recv: Stamp) -> Decoded {
        let (events, tape) = decode_binance(&self.table, text, recv);
        let tape = match (tape, self.raw_depth) {
            (Some('N'), RawDepth::L1 | RawDepth::Off) => None,
            (t, _) => t,
        };
        Decoded { events, tape, fatal: None }
    }
    fn silence(&self) -> Duration {
        Duration::from_secs(60)
    }
    fn max_lifetime(&self) -> Option<Duration> {
        Some(Duration::from_secs(23 * 3600))
    }
}

// ---------------------------------------------------------------- Backpack public

pub fn decode_bpx_public(table: &BookTable, text: &str, recv: Stamp) -> Decoded {
    let Ok(v) = serde_json::from_str::<Value>(text) else { return Decoded::default() };
    if let Some(e) = v.get("error") {
        return Decoded {
            fatal: Some(format!(
                "backpack ws error: {}",
                e.to_string().chars().take(200).collect::<String>()
            )),
            ..Default::default()
        };
    }
    let stream = v.get("stream").and_then(Value::as_str).unwrap_or_default();
    let Some(d) = v.get("data") else { return Decoded::default() };
    let sym = d.get("s").and_then(Value::as_str).unwrap_or_default();
    let Some(book) = table.bpx(sym) else { return Decoded::default() };
    let exch_ts_us = d.get("T").and_then(ji64).or_else(|| d.get("E").and_then(ji64)).unwrap_or(0);
    let event = if stream.starts_with("depth.") {
        let (Some(first_id), Some(last_id)) = (d.get("U").and_then(ju64), d.get("u").and_then(ju64)) else {
            return Decoded::default();
        };
        Event::BookDiff {
            book,
            first_id,
            last_id,
            bids: levels(d.get("b")),
            asks: levels(d.get("a")),
            exch_ts_us,
            recv,
        }
    } else if stream.starts_with("bookTicker.") {
        let bid = d.get("b").and_then(jnum).zip(d.get("B").and_then(jnum)).map(|(px, qty)| Level { px, qty });
        let ask = d.get("a").and_then(jnum).zip(d.get("A").and_then(jnum)).map(|(px, qty)| Level { px, qty });
        Event::Bbo { book, bid, ask, update_id: d.get("u").and_then(ju64).unwrap_or(0), exch_ts_us, recv }
    } else if stream.starts_with("trade.") {
        let (Some(px), Some(qty)) = (d.get("p").and_then(jnum), d.get("q").and_then(jnum)) else {
            return Decoded::default();
        };
        let taker_side =
            if d.get("m").and_then(Value::as_bool).unwrap_or(false) { Side::Ask } else { Side::Bid };
        Event::Trade {
            book,
            px,
            qty,
            taker_side,
            trade_id: d.get("t").and_then(ju64).unwrap_or(0),
            exch_ts_us,
            recv,
        }
    } else {
        return Decoded::default();
    };
    Decoded { events: vec![event], tape: Some('x'), fatal: None }
}

pub struct BpxPublicProto {
    pub table: Arc<BookTable>,
    pub url: String,
    pub symbols: Vec<String>,
    pub raw_depth: RawDepth,
}

impl Protocol for BpxPublicProto {
    fn name(&self) -> &'static str {
        "bpx_public"
    }
    fn feed(&self) -> FeedId {
        FeedId::BpxPublic
    }
    fn url(&self) -> String {
        self.url.clone()
    }
    fn subscribe(&mut self) -> Vec<String> {
        let params: Vec<String> = self
            .symbols
            .iter()
            .flat_map(|s| [format!("depth.{s}"), format!("bookTicker.{s}"), format!("trade.{s}")])
            .collect();
        vec![json!({"method": "SUBSCRIBE", "params": params, "id": 1}).to_string()]
    }
    fn decode(&mut self, text: &str, recv: Stamp) -> Decoded {
        let mut d = decode_bpx_public(&self.table, text, recv);
        if self.raw_depth == RawDepth::Off
            || (self.raw_depth == RawDepth::L1 && matches!(d.events.first(), Some(Event::BookDiff { .. })))
        {
            d.tape = None;
        }
        d
    }
    fn silence(&self) -> Duration {
        Duration::from_secs(60)
    }
}

// ---------------------------------------------------------------- Backpack private

pub fn decode_bpx_private(text: &str, recv: Stamp) -> Decoded {
    let Ok(v) = serde_json::from_str::<Value>(text) else { return Decoded::default() };
    if let Some(e) = v.get("error") {
        return Decoded {
            fatal: Some(format!(
                "backpack private ws error: {}",
                e.to_string().chars().take(200).collect::<String>()
            )),
            ..Default::default()
        };
    }
    let stream = v.get("stream").and_then(Value::as_str).unwrap_or_default();
    let Some(d) = v.get("data") else { return Decoded::default() };
    if stream.starts_with("account.orderUpdate") {
        return match parse_order_update(d) {
            Some(update) => {
                Decoded { events: vec![Event::OrderUpdate { update, recv }], tape: Some('y'), fatal: None }
            }
            None => Decoded { events: vec![], tape: Some('y'), fatal: None },
        };
    }
    if stream.contains("balance") {
        // [VERIFY] shape; accept {"a"/"asset", "available"/"f", "locked"/"l"}.
        let asset = d.get("asset").or_else(|| d.get("a")).and_then(jstr);
        let available = d.get("available").or_else(|| d.get("f")).and_then(jnum);
        let locked = d.get("locked").or_else(|| d.get("l")).and_then(jnum).unwrap_or(0.0);
        if let (Some(asset), Some(available)) = (asset, available) {
            return Decoded {
                events: vec![Event::BalanceUpdate {
                    asset,
                    balance: AssetBalance { available, locked },
                    recv,
                }],
                tape: Some('y'),
                fatal: None,
            };
        }
    }
    Decoded { events: vec![], tape: Some('y'), fatal: None }
}

pub struct BpxPrivateProto {
    pub url: String,
    pub signer: Arc<BpxSigner>,
    pub streams: Vec<String>,
}

impl Protocol for BpxPrivateProto {
    fn name(&self) -> &'static str {
        "bpx_private"
    }
    fn feed(&self) -> FeedId {
        FeedId::BpxPrivate
    }
    fn url(&self) -> String {
        self.url.clone()
    }
    fn subscribe(&mut self) -> Vec<String> {
        let ts = pk_venue_core::service::now_ms();
        let sig = self.signer.ws_signature(ts, 5000);
        // Never taped or logged: it carries a signature.
        vec![json!({"method": "SUBSCRIBE", "params": self.streams, "signature": sig, "id": 2}).to_string()]
    }
    fn decode(&mut self, text: &str, recv: Stamp) -> Decoded {
        decode_bpx_private(text, recv)
    }
    fn silence(&self) -> Duration {
        // A quiet account sends nothing; the server pings keep the socket alive.
        Duration::from_secs(3600)
    }
}

// ---------------------------------------------------------------- control lines

pub fn snapshot_line(
    table: &BookTable,
    book: BookId,
    last_update_id: u64,
    bids: &[Level],
    asks: &[Level],
) -> String {
    let m = table.meta(book);
    let lv = |l: &[Level]| l.iter().map(|x| [x.px, x.qty]).collect::<Vec<_>>();
    json!({"type": "snapshot", "venue": m.venue, "symbol": m.symbol, "last_update_id": last_update_id,
           "bids": lv(bids), "asks": lv(asks)})
    .to_string()
}

pub fn tick_line(now: Stamp) -> String {
    json!({"type": "tick", "wall_ms": now.wall_ms, "mono_ns": now.mono_ns}).to_string()
}

pub fn control_line(msg: &ControlMsg) -> String {
    json!({"type": "control", "msg": msg}).to_string()
}

/// Decode one `c` line back into its event.
pub fn decode_control(table: &BookTable, text: &str, recv: Stamp) -> Option<Event> {
    let v: Value = serde_json::from_str(text).ok()?;
    match v.get("type")?.as_str()? {
        "snapshot" => {
            let sym = v.get("symbol")?.as_str()?;
            let book = match v.get("venue")?.as_str()? {
                "Bpx" => table.bpx(sym)?,
                _ => table.binance(sym)?,
            };
            let lv = |k: &str| {
                v.get(k)
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|l| Some(Level { px: l.get(0)?.as_f64()?, qty: l.get(1)?.as_f64()? }))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            Some(Event::BookSnapshot {
                book,
                last_update_id: v.get("last_update_id")?.as_u64()?,
                bids: lv("bids"),
                asks: lv("asks"),
                recv,
            })
        }
        "tick" => Some(Event::Tick {
            now: Stamp { wall_ms: v.get("wall_ms")?.as_i64()?, mono_ns: v.get("mono_ns")?.as_u64()? },
        }),
        "feed" => Some(Event::FeedState {
            feed: serde_json::from_value::<FeedId>(v.get("feed")?.clone()).ok()?,
            state: serde_json::from_value::<FeedStateKind>(v.get("state")?.clone()).ok()?,
            book: None,
            recv,
        }),
        "control" => Some(Event::Control { msg: serde_json::from_value(v.get("msg")?.clone()).ok()?, recv }),
        _ => None,
    }
}

/// Every event a tape line decodes to (replay).
pub fn decode_tape_line(table: &BookTable, venue: char, text: &str, recv: Stamp) -> Vec<Event> {
    match venue {
        'n' | 'N' => decode_binance(table, text, recv).0,
        'x' => decode_bpx_public(table, text, recv).events,
        'y' => decode_bpx_private(text, recv).events,
        'c' => decode_control(table, text, recv).into_iter().collect(),
        _ => vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> BookTable {
        let dir = std::env::temp_dir().join(format!("pk-bpx-feeds-{}", std::process::id()));
        BookTable::from_config(&Config::for_tests(&dir))
    }

    #[test]
    fn table_assigns_backpack_books_first() {
        let t = table();
        assert_eq!(t.bpx("SOL_USDC"), Some(0));
        assert_eq!(t.bpx_book(2), 2);
        assert_eq!(t.meta(t.binance("solusdt").unwrap()).role, Role::RefPrimary(0));
        assert_eq!(t.meta(t.binance("USDCUSDT").unwrap()).role, Role::Conversion);
    }

    #[test]
    fn binance_frames_decode() {
        let t = table();
        let r = Stamp { wall_ms: 1, mono_ns: 1 };
        let (e, c) = decode_binance(
            &t,
            r#"{"stream":"solusdt@bookTicker","data":{"u":400900217,"s":"SOLUSDT","b":"142.30","B":"31.21","a":"142.31","A":"40.66"}}"#,
            r,
        );
        assert_eq!(c, Some('n'));
        assert!(matches!(e[0], Event::Bbo { bid: Some(Level { px, .. }), .. } if px == 142.30));
        let (e, c) = decode_binance(
            &t,
            r#"{"stream":"solusdt@depth@100ms","data":{"e":"depthUpdate","E":1,"s":"SOLUSDT","U":157,"u":160,"b":[["142.3","10"]],"a":[]}}"#,
            r,
        );
        assert_eq!(c, Some('N'));
        assert!(matches!(e[0], Event::BookDiff { first_id: 157, last_id: 160, .. }));
        let (e, _) = decode_binance(
            &t,
            r#"{"stream":"solusdt@trade","data":{"e":"trade","E":1,"s":"SOLUSDT","t":12345,"p":"142.3","q":"1.5","T":1,"m":true}}"#,
            r,
        );
        assert!(matches!(e[0], Event::Trade { taker_side: Side::Ask, .. }));
    }

    #[test]
    fn backpack_frames_decode() {
        let t = table();
        let r = Stamp::default();
        let d = decode_bpx_public(
            &t,
            r#"{"stream":"depth.SOL_USDC","data":{"e":"depth","E":1764763200123456,"T":1764763200123000,"s":"SOL_USDC","U":1001,"u":1003,"b":[["142.30","12.5"]],"a":[["142.46","0"]]}}"#,
            r,
        );
        assert!(matches!(d.events[0], Event::BookDiff { first_id: 1001, last_id: 1003, .. }));
        let d = decode_bpx_public(
            &t,
            r#"{"stream":"trade.SOL_USDC","data":{"e":"trade","s":"SOL_USDC","p":"142.3","q":"2","m":false,"t":9,"T":1}}"#,
            r,
        );
        assert!(matches!(d.events[0], Event::Trade { taker_side: Side::Bid, .. }));
        let d = decode_bpx_public(&t, r#"{"id":1,"error":{"code":4005,"message":"Invalid stream"}}"#, r);
        assert!(d.fatal.is_some());
    }

    #[test]
    fn control_lines_round_trip() {
        let t = table();
        let r = Stamp { wall_ms: 5, mono_ns: 5_000_000 };
        let line = snapshot_line(&t, 0, 77, &[Level { px: 1.0, qty: 2.0 }], &[]);
        assert!(matches!(
            decode_control(&t, &line, r),
            Some(Event::BookSnapshot { book: 0, last_update_id: 77, .. })
        ));
        assert!(matches!(decode_control(&t, &tick_line(r), r), Some(Event::Tick { now }) if now == r));
        let k = control_line(&ControlMsg::Kill { reason: "x".into() });
        assert!(matches!(
            decode_control(&t, &k, r),
            Some(Event::Control { msg: ControlMsg::Kill { .. }, .. })
        ));
    }
}
