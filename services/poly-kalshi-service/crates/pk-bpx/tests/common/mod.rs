//! A deterministic synthetic market, emitted as tape lines `(venue, text, recv_ns)`
//! in exactly the wire formats the live decoders read: Binance bookTicker (`n`),
//! Backpack depth diffs and trades (`x`), and control lines (`c`: instruments,
//! the Backpack snapshot, 50 ms ticks). Engine tests and the replay test share it.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pk_bpx::bpx::types::MarketInfo;
use pk_bpx::config::Config;
use pk_bpx::engine::{Engine, EngineInit};
use pk_bpx::feeds::{BookTable, control_line, decode_tape_line, snapshot_line, tick_line};
use pk_bpx::types::{ControlMsg, Event, Level, Stamp};

pub const SOL_ONLY: &str = r#"{"conversion":"USDCUSDT","symbols":[{"bpx":"SOL_USDC","asset":"SOL","binance":"SOLUSDT","binance_check":"SOLUSDC"}]}"#;
pub const T0_MS: i64 = 1_791_297_900_000;

pub fn tmp(tag: &str) -> PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let d = std::env::temp_dir().join(format!(
        "pk-bpx-it-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Shadow config for the fixture: SOL only, short warm-ups.
pub fn config(dir: &Path, extra: &[(&str, &str)]) -> Config {
    let mut vars = vec![("PK_BPX_BASIS_WARMUP_S", "5"), ("PK_BPX_SYMBOLS", "SOL_USDC")];
    vars.extend_from_slice(extra);
    Config::for_tests_with(dir, Some(SOL_ONLY), &vars)
}

pub fn engine(cfg: Config, dir: &Path) -> Engine {
    Engine::new(EngineInit {
        cfg: Arc::new(cfg),
        client_counter: 0,
        ledger: None,
        risk_path: dir.join("risk.json"),
        series: None,
    })
    .unwrap()
}

pub fn sol_market() -> MarketInfo {
    MarketInfo {
        symbol: "SOL_USDC".into(),
        base: "SOL".into(),
        quote: "USDC".into(),
        market_type: "SPOT".into(),
        state: "Open".into(),
        tick: "0.01".into(),
        step: "0.01".into(),
        min_qty: Some("0.01".into()),
        max_qty: None,
        min_price: Some("0.01".into()),
        max_price: None,
        max_multiplier: None,
        min_multiplier: None,
    }
}

pub type Line = (char, String, i64);

/// xorshift64*: deterministic, no dependency.
pub struct Rng(u64);
impl Rng {
    pub fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
    /// Approximately N(0, 1) (sum of 12 uniforms).
    pub fn normal(&mut self) -> f64 {
        (0..12).map(|_| self.unit()).sum::<f64>() - 6.0
    }
}

pub struct Market {
    pub t: i64,
    rng: Rng,
    /// Binance SOLUSDT mid.
    pub p: f64,
    /// Lagged history of `p` for the Backpack book (200 ms lag).
    hist: Vec<f64>,
    seq: u64,
    bids: BTreeMap<i64, f64>,
    asks: BTreeMap<i64, f64>,
    trade_id: u64,
    pub conv_bid: f64,
    pub conv_ask: f64,
    /// When false, no Binance frames are emitted (reference outage).
    pub binance_on: bool,
    pub lines: Vec<Line>,
    table: BookTable,
}

fn ns(t: i64) -> i64 {
    t * 1_000_000
}

fn px(ticks: i64) -> String {
    format!("{:.2}", ticks as f64 / 100.0)
}

impl Market {
    pub fn new(seed: u64) -> Self {
        let table_dir = tmp("mkt");
        let cfg = config(&table_dir, &[]);
        let table = BookTable::from_config(&cfg);
        let mut m = Self {
            t: T0_MS,
            rng: Rng(seed | 1),
            p: 140.0,
            hist: vec![140.0; 4],
            seq: 1000,
            bids: BTreeMap::new(),
            asks: BTreeMap::new(),
            trade_id: 0,
            conv_bid: 0.9999,
            conv_ask: 1.0000,
            binance_on: true,
            lines: Vec::new(),
            table: table.clone(),
        };
        m.push('c', control_line(&ControlMsg::Instruments { markets: vec![sol_market()] }));
        let (b, a) = m.target_levels(140.0 * 1.0002);
        m.bids = b;
        m.asks = a;
        m.resnapshot();
        let _ = std::fs::remove_dir_all(table_dir);
        m
    }

    /// The Backpack REST snapshot at the current sequence (start, or after a gap).
    pub fn resnapshot(&mut self) {
        let lv = |x: &BTreeMap<i64, f64>| {
            x.iter().map(|(k, q)| Level { px: *k as f64 / 100.0, qty: *q }).collect::<Vec<_>>()
        };
        let bids: Vec<Level> = lv(&self.bids).into_iter().rev().collect();
        let asks = lv(&self.asks);
        let book = self.table.bpx("SOL_USDC").unwrap();
        let line = snapshot_line(&self.table, book, self.seq, &bids, &asks);
        self.push('c', line);
    }

    pub fn push(&mut self, venue: char, text: String) {
        self.lines.push((venue, text, ns(self.t)));
    }

    /// Five levels a side around `mid`, a 2-tick spread, deterministic sizes.
    fn target_levels(&mut self, mid: f64) -> (BTreeMap<i64, f64>, BTreeMap<i64, f64>) {
        let c = (mid * 100.0).round() as i64;
        let mut b = BTreeMap::new();
        let mut a = BTreeMap::new();
        for i in 0..5 {
            b.insert(c - 1 - i, 5.0 + 3.0 * i as f64 + (self.rng.unit() * 4.0).round());
            a.insert(c + 1 + i, 5.0 + 3.0 * i as f64 + (self.rng.unit() * 4.0).round());
        }
        (b, a)
    }

    fn book_diff(&mut self) {
        let mid = self.hist[0] * 1.0002;
        let (nb, na) = self.target_levels(mid);
        let diff = |old: &BTreeMap<i64, f64>, new: &BTreeMap<i64, f64>| {
            let mut out: Vec<String> = old
                .keys()
                .filter(|k| !new.contains_key(k))
                .map(|k| format!(r#"["{}","0"]"#, px(*k)))
                .collect();
            out.extend(
                new.iter()
                    .filter(|(k, q)| old.get(k) != Some(q))
                    .map(|(k, q)| format!(r#"["{}","{}"]"#, px(*k), q)),
            );
            out.join(",")
        };
        let (db, da) = (diff(&self.bids, &nb), diff(&self.asks, &na));
        self.bids = nb;
        self.asks = na;
        self.seq += 1;
        let us = self.t * 1000;
        let text = format!(
            r#"{{"stream":"depth.SOL_USDC","data":{{"e":"depth","E":{us},"T":{us},"s":"SOL_USDC","U":{s},"u":{s},"b":[{db}],"a":[{da}]}}}}"#,
            s = self.seq
        );
        self.push('x', text);
    }

    /// One Backpack depth diff adding a bid level (price in ticks) at the current time.
    pub fn add_bid(&mut self, k: i64, q: f64) {
        self.bids.insert(k, q);
        self.seq += 1;
        let us = self.t * 1000;
        let text = format!(
            r#"{{"stream":"depth.SOL_USDC","data":{{"e":"depth","E":{us},"T":{us},"s":"SOL_USDC","U":{s},"u":{s},"b":[["{}","{q}"]],"a":[]}}}}"#,
            px(k),
            s = self.seq
        );
        self.push('x', text);
    }

    /// Skip a sequence number (a gap the engine must detect).
    pub fn gap(&mut self) {
        self.seq += 1;
    }

    fn trade(&mut self) {
        let sell = self.rng.unit() < 0.5;
        let (k, _) = if sell {
            self.bids.iter().next_back().map(|(k, q)| (*k, *q)).unwrap()
        } else {
            self.asks.iter().next().map(|(k, q)| (*k, *q)).unwrap()
        };
        let q = 2.0 + (self.rng.unit() * 18.0).round();
        self.trade_id += 1;
        let us = self.t * 1000;
        let text = format!(
            r#"{{"stream":"trade.SOL_USDC","data":{{"e":"trade","E":{us},"s":"SOL_USDC","p":"{}","q":"{q}","m":{sell},"t":{},"T":{us}}}}}"#,
            px(k),
            self.trade_id
        );
        self.push('x', text);
    }

    /// A large taker order walking 20 ticks through the book (one trade per price).
    fn sweep(&mut self) {
        let sell = self.rng.unit() < 0.5;
        let start =
            if sell { *self.bids.keys().next_back().unwrap() } else { *self.asks.keys().next().unwrap() };
        let us = self.t * 1000;
        for i in 0..20 {
            let k = if sell { start - i } else { start + i };
            self.trade_id += 1;
            let text = format!(
                r#"{{"stream":"trade.SOL_USDC","data":{{"e":"trade","E":{us},"s":"SOL_USDC","p":"{}","q":"4","m":{sell},"t":{},"T":{us}}}}}"#,
                px(k),
                self.trade_id
            );
            self.push('x', text);
        }
    }

    fn binance(&mut self) {
        let mid = self.p;
        let b = (mid * 100.0).floor() / 100.0;
        let a = b + 0.01;
        let u = self.seq * 10;
        let t = format!(
            r#"{{"stream":"solusdt@bookTicker","data":{{"u":{u},"s":"SOLUSDT","b":"{b:.2}","B":"30.5","a":"{a:.2}","A":"28.1"}}}}"#
        );
        self.push('n', t);
        let c = (self.conv_bid + self.conv_ask) / 2.0;
        let (cb, ca) = (((b / c) * 100.0).floor() / 100.0, ((a / c) * 100.0).ceil() / 100.0);
        let t = format!(
            r#"{{"stream":"solusdc@bookTicker","data":{{"u":{u},"s":"SOLUSDC","b":"{cb:.2}","B":"12.0","a":"{ca:.2}","A":"11.0"}}}}"#
        );
        self.push('n', t);
        let t = format!(
            r#"{{"stream":"usdcusdt@bookTicker","data":{{"u":{u},"s":"USDCUSDT","b":"{:.4}","B":"900000","a":"{:.4}","A":"800000"}}}}"#,
            self.conv_bid, self.conv_ask
        );
        self.push('n', t);
    }

    /// Advance `ms` milliseconds in 50 ms steps.
    pub fn run(&mut self, ms: i64) {
        for _ in 0..(ms / 50) {
            self.t += 50;
            self.p *= (self.rng.normal() * 0.6e-4).exp();
            if (self.t / 50) % 2 == 0 {
                self.hist.remove(0);
                self.hist.push(self.p);
                if self.binance_on {
                    self.binance();
                }
                self.book_diff();
            }
            if self.rng.unit() < 0.35 {
                self.trade();
            }
            if self.rng.unit() < 0.02 {
                self.sweep();
            }
            let t = Stamp::from_ns(ns(self.t));
            self.push('c', tick_line(t));
        }
    }

    pub fn control(&mut self, msg: ControlMsg) {
        self.push('c', control_line(&msg));
    }

    pub fn take(&mut self) -> Vec<Line> {
        std::mem::take(&mut self.lines)
    }
}

/// Feed lines to the engine through the tape decoders (as replay does);
/// returns the journal records produced.
pub fn feed(e: &mut Engine, lines: &[Line]) -> Vec<(String, serde_json::Value)> {
    let table = e.table.clone();
    let mut j = Vec::new();
    for (v, text, ns) in lines {
        for ev in decode_tape_line(&table, *v, text, Stamp::from_ns(*ns)) {
            e.handle(ev);
            j.extend(e.take_out().journal);
        }
    }
    j
}

/// As [`feed`], also collecting the commands (live mode) and snapshot requests.
pub fn feed_out(
    e: &mut Engine,
    lines: &[Line],
) -> (Vec<(String, serde_json::Value)>, Vec<pk_bpx::types::Command>, usize) {
    let table = e.table.clone();
    let (mut j, mut c, mut snaps) = (Vec::new(), Vec::new(), 0);
    for (v, text, ns) in lines {
        for ev in decode_tape_line(&table, *v, text, Stamp::from_ns(*ns)) {
            e.handle(ev);
            let o = e.take_out();
            j.extend(o.journal);
            c.extend(o.commands);
            snaps += o.snapshot_requests.len();
        }
    }
    (j, c, snaps)
}

pub fn feed_event(e: &mut Engine, ev: Event) -> pk_bpx::engine::Out {
    e.handle(ev);
    e.take_out()
}

pub fn count(j: &[(String, serde_json::Value)], kind: &str) -> usize {
    j.iter().filter(|(k, _)| k == kind).count()
}
