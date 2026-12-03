//! Core types shared by feeds, the engine, the gateway and the shadow venue.
//!
//! Prices inside the engine are `f64`. Anything sent to Backpack is a
//! `Decimal` on the instrument grid (see `bpx::instruments`).

use std::sync::Arc;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Side {
    Bid,
    Ask,
}

impl Side {
    /// +1 for a bid (a buy), −1 for an ask (a sell).
    pub fn sign(self) -> f64 {
        match self {
            Side::Bid => 1.0,
            Side::Ask => -1.0,
        }
    }

    pub fn opposite(self) -> Side {
        match self {
            Side::Bid => Side::Ask,
            Side::Ask => Side::Bid,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Side::Bid => "Bid",
            Side::Ask => "Ask",
        }
    }

    pub fn parse(s: &str) -> Option<Side> {
        match s.to_ascii_lowercase().as_str() {
            "bid" | "buy" => Some(Side::Bid),
            "ask" | "sell" => Some(Side::Ask),
            _ => None,
        }
    }

    pub fn idx(self) -> usize {
        match self {
            Side::Bid => 0,
            Side::Ask => 1,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Level {
    pub px: f64,
    pub qty: f64,
}

/// When a frame arrived: wall clock (ms) and a monotonic counter (ns).
/// In replay both come from the tape's `recv_ns`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    pub wall_ms: i64,
    pub mono_ns: u64,
}

impl Stamp {
    pub fn now() -> Self {
        let wall_ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as i64)
            .unwrap_or(0);
        Self { wall_ms: wall_ns / 1_000_000, mono_ns: mono_ns() }
    }

    pub fn from_ns(recv_ns: i64) -> Self {
        Self { wall_ms: recv_ns / 1_000_000, mono_ns: recv_ns.max(0) as u64 }
    }

    /// The tape's receive time in ns.
    pub fn recv_ns(self) -> i64 {
        self.wall_ms * 1_000_000 + (self.mono_ns % 1_000_000) as i64
    }
}

pub fn mono_ns() -> u64 {
    use std::sync::OnceLock;
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_nanos() as u64
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Venue {
    Bpx,
    Binance,
}

/// A book's index in the engine's book table (see `engine::Books`).
pub type BookId = u16;
/// A Backpack symbol's index in `cfg.map.symbols`.
pub type SymbolId = usize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FeedId {
    Binance,
    BpxPublic,
    BpxPrivate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FeedStateKind {
    Connected,
    /// Subscribe sent (and, for the private stream, not refused).
    Subscribed,
    Disconnected,
    /// A REST snapshot request for a book (sequence gap or start).
    Resync,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Lane {
    Maker = 1,
    Taker = 2,
    Unwind = 3,
    Probe = 4,
}

impl Lane {
    pub fn from_client_id(id: u32) -> Option<Lane> {
        match id >> 28 {
            1 => Some(Lane::Maker),
            2 => Some(Lane::Taker),
            3 => Some(Lane::Unwind),
            4 => Some(Lane::Probe),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Lane::Maker => "maker",
            Lane::Taker => "taker",
            Lane::Unwind => "unwind",
            Lane::Probe => "probe",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Tif {
    Gtc,
    Ioc,
    Fok,
}

impl Tif {
    pub fn as_str(self) -> &'static str {
        match self {
            Tif::Gtc => "GTC",
            Tif::Ioc => "IOC",
            Tif::Fok => "FOK",
        }
    }
}

/// One order to send. Always `Limit`; `post_only` for the maker lane.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NewOrder {
    pub client_id: u32,
    pub symbol: SymbolId,
    pub side: Side,
    pub px: Decimal,
    pub qty: Decimal,
    pub post_only: bool,
    pub tif: Tif,
    pub lane: Lane,
}

/// What the engine asks the gateway (live) or the shadow venue to do.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Command {
    Place { cmd_id: u64, orders: Vec<NewOrder> },
    Cancel { cmd_id: u64, symbol: SymbolId, client_id: u32, order_id: Option<String> },
    CancelAll { cmd_id: u64, symbol: SymbolId, reason: String },
}

impl Command {
    pub fn cmd_id(&self) -> u64 {
        match self {
            Command::Place { cmd_id, .. }
            | Command::Cancel { cmd_id, .. }
            | Command::CancelAll { cmd_id, .. } => *cmd_id,
        }
    }
}

/// The result of one placed order inside a Place command.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum PlaceOutcome {
    /// Accepted by REST: the venue's order id and its status text.
    Ack {
        client_id: u32,
        order_id: String,
        status: String,
    },
    Rejected {
        client_id: u32,
        code: String,
        message: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum GatewayResult {
    Placed {
        cmd_id: u64,
        outcomes: Vec<PlaceOutcome>,
        latency_us: u64,
    },
    /// The whole request failed (validation, auth, clock): every order rejected.
    PlaceFailed {
        cmd_id: u64,
        client_ids: Vec<u32>,
        http: u16,
        code: String,
        message: String,
    },
    /// No answer in time: the orders are Unknown, not failed.
    PlaceTimeout {
        cmd_id: u64,
        client_ids: Vec<u32>,
    },
    /// 200 = cancelled, 202 = accepted not yet executed.
    Cancelled {
        cmd_id: u64,
        client_id: u32,
        http: u16,
        latency_us: u64,
    },
    CancelFailed {
        cmd_id: u64,
        client_id: u32,
        http: u16,
        code: String,
        message: String,
    },
    CancelAllDone {
        cmd_id: u64,
        symbol: SymbolId,
        http: u16,
    },
    CancelAllFailed {
        cmd_id: u64,
        symbol: SymbolId,
        http: u16,
        message: String,
    },
    RateLimited {
        cmd_id: u64,
        endpoint: String,
        backoff_ms: u64,
    },
}

/// A parsed `account.orderUpdate` event.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BpxOrderUpdate {
    pub event: String,
    pub event_us: i64,
    pub symbol: String,
    pub client_id: Option<u32>,
    pub order_id: String,
    pub side: Option<Side>,
    pub status: Option<String>,
    pub expiry_reason: Option<String>,
    pub price: Option<f64>,
    pub qty: Option<f64>,
    pub trade_id: Option<u64>,
    pub fill_qty: Option<f64>,
    pub fill_px: Option<f64>,
    pub executed_qty: Option<f64>,
    pub is_maker: Option<bool>,
    pub fee: Option<f64>,
    pub fee_symbol: Option<String>,
    pub post_only: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AssetBalance {
    pub available: f64,
    pub locked: f64,
}

impl AssetBalance {
    pub fn total(&self) -> f64 {
        self.available + self.locked
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OpenOrder {
    pub symbol: String,
    pub order_id: String,
    pub client_id: Option<u32>,
    pub side: Option<Side>,
    pub price: f64,
    pub qty: f64,
    pub executed_qty: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FillRec {
    pub symbol: String,
    pub order_id: String,
    pub client_id: Option<u32>,
    pub trade_id: u64,
    pub side: Side,
    pub px: f64,
    pub qty: f64,
    pub fee: f64,
    pub fee_symbol: String,
    pub is_maker: bool,
    pub ts_ms: i64,
}

/// One REST reconcile sweep.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReconcileSnapshot {
    pub balances: Option<std::collections::BTreeMap<String, AssetBalance>>,
    pub open_orders: Option<Vec<OpenOrder>>,
    pub fills: Option<Vec<FillRec>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ControlMsg {
    Kill {
        reason: String,
    },
    Ack,
    Flatten,
    /// Set by the clock checker: chrony offset (ms).
    Clock {
        offset_ms: Option<i64>,
        error: Option<String>,
    },
    /// A journal write failed: halt.
    JournalFailed {
        error: String,
    },
    /// The event queue overflowed (set by the producer that hit it).
    QueueOverflow,
    /// A fee rate learnt at start (account) for the maker and taker lanes, bps.
    Fees {
        maker_bps: f64,
        taker_bps: f64,
        source: String,
    },
    /// Venue balances adopted as the starting point (live start).
    StartBalances {
        balances: std::collections::BTreeMap<String, AssetBalance>,
    },
    /// The live start sequence finished (cancel-all on start, private WS up).
    LiveReady,
    /// The shutdown sequence: stop strategy, cancel all.
    Shutdown,
    /// Instruments from `GET /api/v1/markets` (start and every 10 minutes).
    Instruments {
        markets: Vec<crate::bpx::types::MarketInfo>,
    },
}

/// Engine input. `raw` carries the frame text for the tape: the engine writes
/// it when it consumes the event, so tape order is engine order and a replay
/// reproduces the run exactly.
#[derive(Clone, Debug)]
pub enum Event {
    BookSnapshot {
        book: BookId,
        last_update_id: u64,
        bids: Vec<Level>,
        asks: Vec<Level>,
        recv: Stamp,
    },
    BookDiff {
        book: BookId,
        first_id: u64,
        last_id: u64,
        bids: Vec<Level>,
        asks: Vec<Level>,
        exch_ts_us: i64,
        recv: Stamp,
    },
    Bbo {
        book: BookId,
        bid: Option<Level>,
        ask: Option<Level>,
        update_id: u64,
        exch_ts_us: i64,
        recv: Stamp,
    },
    Trade {
        book: BookId,
        px: f64,
        qty: f64,
        taker_side: Side,
        trade_id: u64,
        exch_ts_us: i64,
        recv: Stamp,
    },
    OrderUpdate {
        update: BpxOrderUpdate,
        recv: Stamp,
    },
    BalanceUpdate {
        asset: String,
        balance: AssetBalance,
        recv: Stamp,
    },
    Gateway {
        result: GatewayResult,
        recv: Stamp,
    },
    Reconcile {
        snap: ReconcileSnapshot,
        recv: Stamp,
    },
    FeedState {
        feed: FeedId,
        state: FeedStateKind,
        book: Option<BookId>,
        recv: Stamp,
    },
    Tick {
        now: Stamp,
    },
    Control {
        msg: ControlMsg,
        recv: Stamp,
    },
}

impl Event {
    pub fn stamp(&self) -> Stamp {
        match self {
            Event::BookSnapshot { recv, .. }
            | Event::BookDiff { recv, .. }
            | Event::Bbo { recv, .. }
            | Event::Trade { recv, .. }
            | Event::OrderUpdate { recv, .. }
            | Event::BalanceUpdate { recv, .. }
            | Event::Gateway { recv, .. }
            | Event::Reconcile { recv, .. }
            | Event::FeedState { recv, .. }
            | Event::Control { recv, .. } => *recv,
            Event::Tick { now } => *now,
        }
    }
}

/// An event plus its raw tape line (`venue char`, text) if it came off a wire.
#[derive(Clone, Debug)]
pub struct Envelope {
    pub event: Event,
    pub raw: Option<(char, Arc<str>)>,
}

impl From<Event> for Envelope {
    fn from(event: Event) -> Self {
        Self { event, raw: None }
    }
}

pub fn jnum(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

pub fn ju64(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64().or_else(|| n.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64)),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

pub fn ji64(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

pub fn jstr(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// `[["px","qty"], ...]` → levels; malformed entries are skipped.
pub fn levels(v: Option<&Value>) -> Vec<Level> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|l| {
                    let l = l.as_array()?;
                    Some(Level { px: jnum(l.first()?)?, qty: jnum(l.get(1)?)? })
                })
                .collect()
        })
        .unwrap_or_default()
}
