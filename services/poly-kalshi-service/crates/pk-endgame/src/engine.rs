//! The endgame rule, its paper venue and its book-keeping. No I/O: the runtime
//! feeds it ticks, book frames and clock ticks, and carries out its actions.
//!
//! Each window and asset, from `entry_from_s` to `entry_until_s` before the
//! close, buy the side whose model probability beats its ask by `min_edge`
//! after the taker fee. One side per window (by default one entry), fixed
//! shares, a FAK limit at the ask plus `limit_offset`, never past the price
//! that leaves `min_net_edge`.
//!
//! **Paper** fills land `paper_latency_ms` after the decision, against the
//! book as it is then (the instant fill is journaled beside it, so the cost of
//! the delay is measured). **Live** hands the order to the runtime.
//!
//! Every position settles on Polymarket's own resolution (Gamma); our TWAP's
//! outcome is journaled beside it, so their agreement is a measured number.
//!
//! | Journal record | |
//! |---|---|
//! | `eg_window` | a window identified on Gamma |
//! | `eg_sec` | one second of the closing stretch: model and both books |
//! | `eg_decision` | an entry fired, with everything it saw |
//! | `eg_fill`, `eg_no_fill` | what the (paper or live) order got |
//! | `eg_close` | a window's averages, our outcome and the last gate |
//! | `eg_resolution` | Polymarket's outcome against ours |
//! | `eg_settle` | a position's P&L |
//! | `eg_halt`, `eg_ack`, `eg_kill`, `eg_redeem`, `eg_status` | risk and housekeeping (`eg_halt.record_only` in paper) |
//! | `eg_feed` | a feed dropped, went silent or reconnected |
//! | `kg_*` | the Kalshi-lead rule (the Polymarket US pattern), see `kgap` |
//! | `eg_shadow_decision`, `eg_shadow_fill`, `eg_shadow_no_fill`, `eg_shadow_settle` | a shadow rule ([`SHADOWS`]): its own entry, paper fill and P&L, never traded |
//! | `st_fill`, `st_settle` | the sizing and Kalshi-hedge study of every strategy's decisions, see `study` |

use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::{DateTime, Utc};
use pk_core::book::{Book, BookSide};
use pk_core::fees::taker_fee;
use pk_core::num::px_key;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::{Config, Mode};
use crate::model::{Series, fair};

mod kgap;
mod study;
pub use kgap::KgPos;
pub use study::StudyPos;

pub const NS: i64 = 1_000_000_000;
pub const WINDOW_S: i64 = 900;
/// Windows are asked about for this long after their close.
const RESOLVE_FOR_S: i64 = 2 * 3_600;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WindowInfo {
    pub asset: String,
    pub open: i64,
    pub up_token: String,
    pub down_token: String,
    pub condition_id: String,
    pub slug: String,
    pub fee_rate: f64,
    pub fee_exponent: f64,
    /// The Kalshi market on the same window (`KX<ASSET>15M`), once found.
    #[serde(default)]
    pub kalshi_ticker: Option<String>,
}

impl WindowInfo {
    pub fn close(&self) -> i64 {
        self.open + WINDOW_S
    }
    fn token(&self, up: bool) -> &str {
        if up { &self.up_token } else { &self.down_token }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Position {
    pub id: u64,
    pub asset: String,
    pub open: i64,
    pub up: bool,
    pub token: String,
    pub condition_id: String,
    pub shares: f64,
    /// pUSD paid, before the fee.
    pub usd: f64,
    pub fee: f64,
    pub entry_ns: i64,
    pub live: bool,
    pub outcome: Option<String>,
    pub pnl: Option<f64>,
    #[serde(default)]
    pub redeemed: bool,
    #[serde(default)]
    pub redeem_tries: u32,
    /// The rule set it was entered under ("1" before epochs were recorded).
    #[serde(default = "epoch_one")]
    pub epoch: String,
    /// The paper Kalshi hedge bought at the fill (epoch 4), part of the P&L.
    #[serde(default)]
    pub hedge: Option<pk_core::hedge::Hedge>,
    /// The Polymarket leg's P&L alone, once settled.
    #[serde(default)]
    pub pnl_pm: Option<f64>,
}

fn epoch_one() -> String {
    "1".into()
}

impl Position {
    fn won(&self) -> Option<bool> {
        self.outcome.as_deref().map(|o| (o == "yes") == self.up)
    }
}

/// A shadow rule: the traded rule with one setting changed (PREREG, epoch 3).
/// Each fires at most once per coin-window, on the same evaluations, gates
/// and Kalshi filter as the traded rule, and fills on paper against the book
/// `paper_latency_ms` later. Shadows never count toward open cost, P&L or halts.
#[derive(Clone, Copy, Debug)]
pub struct ShadowRule {
    pub name: &'static str,
    /// `None` keeps the traded rule's value.
    pub min_edge: Option<f64>,
    pub min_px: Option<f64>,
    pub sd_mult_early: Option<f64>,
    /// Bid–ask spread of the side bought; no bid counts as wider than any cap.
    pub max_spread: Option<f64>,
}

pub const SHADOWS: [ShadowRule; 4] = [
    ShadowRule { name: "edge9", min_edge: Some(0.09), min_px: None, sd_mult_early: None, max_spread: None },
    ShadowRule { name: "fav40", min_edge: None, min_px: Some(0.40), sd_mult_early: None, max_spread: None },
    ShadowRule { name: "sd11", min_edge: None, min_px: None, sd_mult_early: Some(1.1), max_spread: None },
    ShadowRule { name: "spread10", min_edge: None, min_px: None, sd_mult_early: None, max_spread: Some(0.10) },
];

/// A shadow rule's filled paper position, until Polymarket resolves it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ShadowPos {
    pub rule: String,
    pub sid: u64,
    pub asset: String,
    pub open: i64,
    pub up: bool,
    pub shares: f64,
    pub usd: f64,
    pub fee: f64,
    pub edge: f64,
    pub ask: f64,
    /// The paper Kalshi hedge bought at the fill (epoch 4), part of the P&L.
    #[serde(default)]
    pub hedge: Option<pk_core::hedge::Hedge>,
}

/// An order between the decision and its fill.
#[derive(Clone, Debug)]
struct Order {
    id: u64,
    asset: usize,
    open: i64,
    up: bool,
    token: String,
    limit: f64,
    shares: f64,
    decision_ns: i64,
    fill_at_ns: i64,
    instant: (f64, f64, f64),
    /// A shadow rule's order (paper only, never sent): (rule, edge, ask).
    shadow: Option<(&'static str, f64, f64)>,
}

/// What the runtime is asked to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// A live FAK buy.
    Enter { id: u64, asset: String, token: String, limit: f64, shares: f64 },
    /// Redeem a settled condition the wallet holds a winner of.
    Redeem { condition_id: String },
    /// Live Kalshi lead: a real FAK buy on Polymarket.
    /// `ask` is the engine's best ask at the decision: the order is priced
    /// from it without another look at the book.
    KgEnter { id: u64, asset: String, token: String, limit: f64, shares: f64, ask: f64 },
    /// Live Kalshi lead: the fill's hedge, an IOC on Kalshi (`bid` buys YES,
    /// else sells YES = buys NO), limit quoted as the YES price.
    KgHedge { id: u64, ticker: String, bid: bool, yes_price: f64, count: f64 },
    /// Live Kalshi lead with the live exit: a FAK sell of the fill into the
    /// bids, `ticks` under the best bid, never under `floor`.
    KgExit { id: u64, asset: String, token: String, shares: f64, ticks: u32, floor: f64, retry_ms: i64 },
}

/// The simulated order path (`PK_EG_EXEC=sim`): a paper fill lands at
/// decision + sign + round trip + taker hold. Sign and round trip are the
/// running medians of signatures made on each decision and of post-only
/// probes on the real order path; until measured they are the seeds below.
/// The book this host sees trails the venue by about half the round trip,
/// and the order reaches it after the other half, so the book to fill
/// against is the local one at the full round trip.
#[derive(Clone, Debug, Serialize)]
pub struct SimLat {
    pub on: bool,
    pub sign_ms: f64,
    pub sign_n: usize,
    pub rtt_ms: f64,
    pub rtt_n: usize,
    pub hold_ms: f64,
}

impl SimLat {
    pub fn arrival_ms(&self) -> f64 {
        self.sign_ms + self.rtt_ms + self.hold_ms
    }
}

/// A decision's order, to be signed (never sent) by the runtime.
#[derive(Clone, Debug, PartialEq)]
pub struct SignReq {
    pub strat: &'static str,
    pub id: u64,
    pub token: String,
    pub limit: f64,
    pub shares: f64,
}

/// What a live order got back.
#[derive(Clone, Debug, Default)]
pub struct LiveResult {
    pub shares: f64,
    pub usd: f64,
    pub order_id: Option<String>,
    pub error: Option<String>,
    pub ack_us: Option<u64>,
    /// An exit that sold nothing for no fault of the venue (shares not yet
    /// credited, bid under the floor): not counted as an order error.
    pub note: Option<String>,
    /// An exit: the token balance the wallet held after it, when read.
    pub held_after: Option<f64>,
    /// An exit: the sell orders it took (credit waits and partial fills retry).
    pub tries: u32,
    /// Wall clock (ns) when the order path picked the action up.
    pub start_ns: Option<i64>,
    /// From that pickup to the order's bytes on the wire, and its signing, µs.
    pub write_us: Option<u64>,
    pub sign_us: Option<u64>,
    /// The order was priced from the engine's book (no REST look first).
    pub fast: bool,
    /// Signed by the direct signer (else the SDK's builder).
    pub direct: Option<bool>,
    /// The connection the entry went out on: "fast" (FastSender) or "h2".
    pub wire: Option<&'static str>,
}

/// One Kalshi market's book: YES bids and NO bids (a NO bid at p is a YES ask at 1 − p).
#[derive(Default)]
struct KBook {
    yes: BTreeMap<i32, f64>,
    no: BTreeMap<i32, f64>,
    snapshot: bool,
    last_ns: i64,
    /// Spot when this book last changed: each venue's mid (0 = not fresh) and
    /// the model's price (the spot-lead shadow's anchor).
    spot_at: [f64; NV],
    spot_model_at: f64,
}

/// Kalshi's quote on one window, YES side.
#[derive(Clone, Copy, Debug)]
pub struct KQuote {
    pub bid: f64,
    pub ask: f64,
    pub mid: f64,
    /// Since this market's book last changed.
    pub age_ms: i64,
}

impl KBook {
    fn quote(&self, t_ns: i64) -> Option<KQuote> {
        if !self.snapshot {
            return None;
        }
        let bid = self.yes.keys().next_back().map(|&k| pk_core::num::key_px(k))?;
        // In integer ticks, so 1 − 0.55 is exactly 0.45.
        let ask = pk_core::num::key_px(pk_core::num::px_key(1.0) - *self.no.keys().next_back()?);
        (ask > bid).then(|| KQuote { bid, ask, mid: (bid + ask) / 2.0, age_ms: (t_ns - self.last_ns) / 1_000_000 })
    }
}

/// One venue's newest spot mid for one asset.
#[derive(Default)]
struct Spot {
    mid: f64,
    last_ns: i64,
}

impl Spot {
    fn push(&mut self, mid: f64, t_ns: i64) {
        if !(mid.is_finite() && mid > 0.0) {
            return;
        }
        self.mid = mid;
        self.last_ns = t_ns;
    }

}

/// Spot venues, in order of preference for the adjusted model.
pub const SPOT_VENUES: [&str; NV] = ["cb", "bn", "kr"];
/// The number of spot venues: Coinbase, Binance, Kraken.
pub const NV: usize = 3;

/// A coin's quote counts as fresh for this long after its last frame.
const SPOT_FRESH_NS: i64 = 3 * NS;
/// A quiet coin's last quote is carried into each new second for at most this
/// long, and only while its venue is still sending frames for other coins:
/// Coinbase's `ticker` speaks only on trades, so a quiet book is not a stale one.
const SPOT_CARRY_NS: i64 = 60 * NS;

#[derive(Default)]
struct WinState {
    /// The opening average and its seconds.
    k: Option<(f64, usize)>,
    entries: usize,
    sides: [bool; 2],
    /// Why the newest evaluation did not fire.
    gate: Option<&'static str>,
    best_edge: Option<f64>,
    closed: bool,
    ours: Option<&'static str>,
    resolved: bool,
    /// Shadow rules that already fired in this window (bit per [`SHADOWS`] index).
    shadow_fired: u8,
    /// The Kalshi-lead rule: entered, its newest gate, its best edge seen.
    kg_entered: bool,
    kg_gate: Option<&'static str>,
    kg_best_edge: Option<f64>,
    /// The spot-lead shadow, the same (its own: the two never block each other).
    sl_entered: bool,
    sl_gate: Option<&'static str>,
    sl_best_edge: Option<f64>,
}

#[derive(Default, Serialize)]
struct Counters {
    ticks: u64,
    poly_frames: u64,
    decisions: u64,
    fills: u64,
    no_fills: u64,
    settled: u64,
    agree: u64,
    disagree: u64,
    book_resets: u64,
    feed_events: u64,
    kalshi_frames: u64,
    kalshi_resets: u64,
    spot_frames: u64,
    /// Seconds filled by carrying a quiet coin's last quote.
    carried: u64,
}

/// The persisted part (`state.json`).
#[derive(Default, Serialize, Deserialize)]
pub struct Persisted {
    pub positions: Vec<Position>,
    pub realized: BTreeMap<String, f64>,
    pub halted_day: Option<String>,
    pub acked_day: Option<String>,
    pub next_id: u64,
    /// Shadow rules' open paper positions.
    #[serde(default)]
    pub shadows: Vec<ShadowPos>,
    #[serde(default)]
    pub next_shadow_id: u64,
    /// The Kalshi-lead rule's open paper positions.
    #[serde(default)]
    pub kg: Vec<KgPos>,
    #[serde(default)]
    pub next_kg_id: u64,
    /// The sizing and hedge study's open positions (every strategy).
    #[serde(default)]
    pub study: Vec<StudyPos>,
    /// Per strategy: the fit behind `kelly_cal`.
    #[serde(default)]
    pub study_cal: BTreeMap<String, pk_core::hedge::Cal>,
    /// Live Kalshi lead: settled P&L per UTC day (both legs).
    #[serde(default)]
    pub kg_realized: BTreeMap<String, f64>,
    /// Live Kalshi lead: why entries stopped (a day loss clears the next UTC
    /// day; an order error stays until cleared by hand).
    #[serde(default)]
    pub kg_halt: Option<kgap::KgHalt>,
    /// Live spot lead: its own settled P&L per UTC day and day-loss halt
    /// (Polymarket order errors halt both rules, through `kg_halt`).
    #[serde(default)]
    pub sl_realized: BTreeMap<String, f64>,
    #[serde(default)]
    pub sl_halt: Option<kgap::KgHalt>,
}

pub struct Engine {
    pub cfg: Config,
    series: Vec<Series>,
    windows: BTreeMap<(usize, i64), WindowInfo>,
    wstate: HashMap<(usize, i64), WinState>,
    books: HashMap<String, Book>,
    owner: HashMap<String, (usize, i64, bool)>,
    kbooks: HashMap<String, KBook>,
    kowner: HashMap<String, (usize, i64)>,
    /// Arrival of the newest Polymarket market-channel frame of any kind.
    poly_last_frame_ns: i64,
    /// The day a record-only (paper) loss breach was last journaled.
    breach_noted: Option<String>,
    /// The newest frame on the Kalshi socket (any market): the feed is alive.
    k_last_frame_ns: i64,
    /// `spot[asset][venue]`, venues as [`SPOT_VENUES`].
    spot: Vec<[Spot; NV]>,
    /// Per asset: Coinbase mid ÷ Binance mid (EWMA), so a Binance fallback stays on Coinbase's level.
    basis: Vec<[Option<f64>; NV]>,
    /// Per asset: the venue behind the newest model price.
    price_src: Vec<&'static str>,
    /// Newest frame from each spot venue, any coin (is the socket alive?).
    venue_last_ns: [i64; NV],
    pending: Vec<Order>,
    kg_pending: Vec<kgap::KgOrder>,
    /// Live Kalshi lead: orders sent, awaiting their result.
    kg_inflight: HashMap<u64, kgap::KgOrder>,
    /// Live Kalshi lead: orders and hedges to send.
    kg_actions: Vec<Action>,
    /// Kalshi lead: decisions whose bookkeeping waits for their dispatch.
    kg_post: Vec<kgap::KgPost>,
    /// Live Kalshi lead: the arrival of the Kalshi frame behind each order in flight.
    kg_frame_ns: HashMap<u64, i64>,
    /// Live Kalshi lead: Polymarket order errors in a row.
    kg_pm_errors: u32,
    study_pending: Vec<study::StudyOrder>,
    /// Dollars each (strategy, window open, rule) has used toward its window cap.
    study_used: HashMap<(&'static str, i64, &'static str), f64>,
    inflight: HashMap<u64, Order>,
    /// Sim: the order path's timing (see [`SimLat`]).
    pub sim: SimLat,
    sign_queue: Vec<SignReq>,
    /// Sim: each Kalshi-lead decision also filled at the fixed paper latency, for comparison.
    kg_ref: Vec<kgap::KgRef>,
    pub p: Persisted,
    killed: bool,
    last_grid: Vec<i64>,
    counters: Counters,
    records: Vec<Value>,
    pub dirty: bool,
}

fn iso(t_ns: i64) -> String {
    DateTime::<Utc>::from_timestamp_nanos(t_ns).format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

fn day_of(t_s: i64) -> String {
    DateTime::<Utc>::from_timestamp(t_s, 0).map(|d| d.format("%Y-%m-%d").to_string()).unwrap_or_default()
}

fn r4(x: f64) -> Value {
    if x.is_finite() { ((x * 1e4).round() / 1e4).into() } else { Value::Null }
}

fn r6(x: f64) -> Value {
    if x.is_finite() { ((x * 1e6).round() / 1e6).into() } else { Value::Null }
}

/// Polymarket's tick: 0.001 beyond 0.96 / under 0.04, else 0.01.
pub fn tick_for(px: f64) -> f64 {
    if !(0.04..=0.96).contains(&px) { 0.001 } else { 0.01 }
}

fn floor_to(x: f64, step: f64) -> f64 {
    let v = ((x / step) + 1e-9).floor() * step;
    (v * 1e4).round() / 1e4
}

/// A buy of `shares` at up to `limit` against `book`: (shares, pUSD, fee).
fn walk(book: &Book, limit: f64, shares: f64, rate: f64, exponent: f64) -> (f64, f64, f64) {
    if book.snapshot_ns.is_none() {
        return (0.0, 0.0, 0.0);
    }
    let (mut got, mut usd, mut fee) = (0.0, 0.0, 0.0);
    for (px, size) in book.asks_upto(limit) {
        let q = size.min(shares - got);
        if q <= 1e-9 {
            break;
        }
        got += q;
        usd += q * px;
        fee += taker_fee(px, q, rate, exponent);
    }
    (got, usd, fee)
}

/// How long after the close a hedged window waits for Kalshi's own result
/// before its Kalshi leg settles on Polymarket's (`kalshi_fallback`).
const KALSHI_WAIT_S: i64 = 1_800;

/// The Kalshi leg's P&L: the opposite side pays $1 a share when Kalshi
/// resolves against the Polymarket side (Polymarket's result when Kalshi has none).
fn kalshi_leg(h: Option<&pk_core::hedge::Hedge>, up: bool, outcome: &str, kalshi: Option<&str>) -> f64 {
    let Some(h) = h else { return 0.0 };
    let k_wins = (kalshi.unwrap_or(outcome) == "yes") != up;
    (if k_wins { h.got } else { 0.0 }) - h.usd - h.fee
}

impl Engine {
    pub fn new(cfg: Config, persisted: Persisted) -> Self {
        let n = cfg.assets.len();
        let sim_on = cfg.exec == crate::config::Exec::Sim;
        let hold_ms = cfg.taker_hold_ms as f64;
        Self {
            cfg,
            series: vec![Series::default(); n],
            windows: BTreeMap::new(),
            wstate: HashMap::new(),
            books: HashMap::new(),
            owner: HashMap::new(),
            kbooks: HashMap::new(),
            kowner: HashMap::new(),
            poly_last_frame_ns: 0,
            breach_noted: None,
            k_last_frame_ns: 0,
            spot: (0..n).map(|_| std::array::from_fn(|_| Spot::default())).collect(),
            basis: vec![[None; NV]; n],
            price_src: vec![""; n],
            venue_last_ns: [0; NV],
            pending: Vec::new(),
            kg_pending: Vec::new(),
            kg_inflight: HashMap::new(),
            kg_actions: Vec::new(),
            kg_post: Vec::new(),
            kg_frame_ns: HashMap::new(),
            kg_pm_errors: 0,
            study_pending: Vec::new(),
            study_used: HashMap::new(),
            inflight: HashMap::new(),
            sim: SimLat {
                on: sim_on,
                sign_ms: 2.0,
                sign_n: 0,
                rtt_ms: 25.0,
                rtt_n: 0,
                hold_ms,
            },
            sign_queue: Vec::new(),
            kg_ref: Vec::new(),
            p: persisted,
            killed: false,
            last_grid: vec![0; n],
            counters: Counters::default(),
            records: Vec::new(),
            dirty: false,
        }
    }

    fn record(&mut self, t_ns: i64, kind: &str, mut body: Value) {
        if let Some(m) = body.as_object_mut() {
            m.insert("type".into(), kind.into());
            m.insert("t".into(), iso(t_ns).into());
            m.insert("t_ns".into(), t_ns.into());
        }
        self.records.push(body);
    }

    /// A record from the runtime (probes, signatures), in the same journal.
    pub fn note(&mut self, t_ns: i64, kind: &str, body: Value) {
        self.record(t_ns, kind, body);
    }

    /// Decision → the book a paper order fills against, in ns.
    pub fn fill_delay_ns(&self) -> i64 {
        if self.sim.on {
            (self.sim.arrival_ms() * 1e6).round() as i64
        } else {
            self.cfg.paper_latency_ms * 1_000_000
        }
    }

    /// The latency components behind a decision's fill time, for its record.
    pub fn lat_json(&self) -> Value {
        if self.sim.on {
            json!({"mode": "sim", "sign_ms": r4(self.sim.sign_ms), "rtt_ms": r4(self.sim.rtt_ms),
                   "hold_ms": r4(self.sim.hold_ms), "arrival_ms": r4(self.sim.arrival_ms()),
                   "sign_n": self.sim.sign_n, "rtt_n": self.sim.rtt_n})
        } else {
            json!({"mode": "paper", "arrival_ms": self.cfg.paper_latency_ms})
        }
    }

    /// Updates the measured parts of the simulated order path.
    pub fn set_sim_latency(&mut self, sign: Option<(f64, usize)>, rtt: Option<(f64, usize)>) {
        if let Some((ms, n)) = sign {
            self.sim.sign_ms = ms;
            self.sim.sign_n = n;
        }
        if let Some((ms, n)) = rtt {
            self.sim.rtt_ms = ms;
            self.sim.rtt_n = n;
        }
    }

    /// Live Kalshi lead: orders and hedges decided since the last call.
    pub fn take_kg_actions(&mut self) -> Vec<Action> {
        std::mem::take(&mut self.kg_actions)
    }

    /// Orders decided since the last call, to sign (sim only).
    pub fn take_sign_requests(&mut self) -> Vec<SignReq> {
        std::mem::take(&mut self.sign_queue)
    }

    pub(super) fn want_sign(&mut self, strat: &'static str, id: u64, token: &str, limit: f64, shares: f64) {
        if self.sim.on {
            self.sign_queue.push(SignReq { strat, id, token: token.to_owned(), limit, shares });
        }
    }

    /// The earliest paper fill or Kalshi-lead exit still to do, in ns.
    pub fn next_due_ns(&self) -> Option<i64> {
        let a = self.pending.iter().map(|o| o.fill_at_ns);
        let b = self.kg_pending.iter().map(|o| o.fill_at_ns());
        let c = self.study_pending.iter().map(|o| o.fill_at_ns);
        let d = self.kg_ref.iter().map(|o| o.at_ns());
        let e = self.p.kg.iter().filter_map(|p| p.due.first().map(|&d| p.entry_ns + d * 1_000_000));
        a.chain(b).chain(c).chain(d).chain(e).min()
    }

    /// Paper fills and Kalshi-lead exits that are due (also run on each clock step).
    pub fn fills_due(&mut self, t_ns: i64) {
        self.kg_tick(t_ns);
        let due: Vec<Order> = {
            let (due, keep): (Vec<Order>, Vec<Order>) = self.pending.drain(..).partition(|o| o.fill_at_ns <= t_ns);
            self.pending = keep;
            due
        };
        for o in due {
            if o.shadow.is_some() {
                self.shadow_fill(o, t_ns);
            } else {
                self.paper_fill(o, t_ns);
            }
        }
        self.study_tick(t_ns);
    }

    /// The journal records written since the last call.
    pub fn take_records(&mut self) -> Vec<Value> {
        self.finish_kg();
        std::mem::take(&mut self.records)
    }

    pub fn asset_index(&self, asset: &str) -> Option<usize> {
        self.cfg.assets.iter().position(|a| a.eq_ignore_ascii_case(asset))
    }

    pub fn has_window(&self, asset: usize, open: i64) -> bool {
        self.windows.contains_key(&(asset, open))
    }

    pub fn set_window(&mut self, w: WindowInfo, t_ns: i64) {
        let Some(i) = self.asset_index(&w.asset) else { return };
        if self.windows.contains_key(&(i, w.open)) {
            return;
        }
        self.owner.insert(w.up_token.clone(), (i, w.open, true));
        self.owner.insert(w.down_token.clone(), (i, w.open, false));
        if let Some(t) = &w.kalshi_ticker {
            self.kowner.insert(t.clone(), (i, w.open));
        }
        self.record(
            t_ns,
            "eg_window",
            json!({"asset": w.asset, "open": w.open, "slug": w.slug, "up": w.up_token, "down": w.down_token,
                   "condition_id": w.condition_id, "fee_rate": w.fee_rate, "fee_exponent": w.fee_exponent,
                   "kalshi": w.kalshi_ticker, "epoch": self.cfg.epoch}),
        );
        // Sim: sign one throwaway order per token now, so the SDK has the market's tick size,
        // neg-risk and fee data cached before any decision (a live bot warms at discovery;
        // the first signature on a token otherwise waits 50-100 ms for those fetches).
        let (up, down) = (w.up_token.clone(), w.down_token.clone());
        self.want_sign("warm", 0, &up, 0.5, 5.0);
        self.want_sign("warm", 0, &down, 0.5, 5.0);
        self.windows.insert((i, w.open), w);
    }

    /// Tokens whose books are needed: windows not yet closed, opening within 15 min.
    pub fn wanted_tokens(&self, now_s: i64) -> BTreeSet<String> {
        self.windows
            .values()
            .filter(|w| w.close() > now_s - 5 && w.open <= now_s + WINDOW_S)
            .flat_map(|w| [w.up_token.clone(), w.down_token.clone()])
            .collect()
    }

    /// A token for an order-path probe: on a live window, the side whose
    /// probe (minimum size, `back_ticks` under its best bid) costs least,
    /// within `max_usd` and at least one tick. None when no book qualifies.
    pub fn probe_token(&self, t_ns: i64, back_ticks: u32, max_usd: f64) -> Option<String> {
        let now_s = t_ns / NS;
        let mut best: Option<(f64, String)> = None;
        for w in self.windows.values().filter(|w| w.open <= now_s && w.close() > now_s + 30) {
            for tok in [&w.up_token, &w.down_token] {
                let Some(b) = self.books.get(tok) else { continue };
                if b.snapshot_ns.is_none() || b.last_update_ns.is_none_or(|u| t_ns - u > 30 * NS) {
                    continue;
                }
                let Some(bid) = b.best_bid() else { continue };
                if !(0.05..=0.95).contains(&bid) {
                    continue;
                }
                let px = bid - 0.01 * back_ticks as f64;
                let usd = px * 5.0;
                if px >= 0.01 - 1e-9 && usd <= max_usd + 1e-9 && best.as_ref().is_none_or(|(u, _)| usd < *u) {
                    best = Some((usd, tok.clone()));
                }
            }
        }
        best.map(|b| b.1)
    }

    /// Kalshi markets whose books are needed (the same windows as [`Self::wanted_tokens`]).
    pub fn wanted_kalshi(&self, now_s: i64) -> BTreeSet<String> {
        self.windows
            .values()
            .filter(|w| w.close() > now_s - 5 && w.open <= now_s + WINDOW_S)
            .filter_map(|w| w.kalshi_ticker.clone())
            .collect()
    }

    /// Windows still waiting for their Kalshi market: (asset, open).
    pub fn missing_kalshi(&self, now_s: i64) -> Vec<(String, i64)> {
        self.windows
            .values()
            .filter(|w| w.kalshi_ticker.is_none() && w.close() > now_s && w.open <= now_s + WINDOW_S)
            .map(|w| (w.asset.clone(), w.open))
            .collect()
    }

    pub fn set_kalshi_ticker(&mut self, asset: &str, open: i64, ticker: &str, t_ns: i64) {
        let Some(i) = self.asset_index(asset) else { return };
        let Some(w) = self.windows.get_mut(&(i, open)) else { return };
        if w.kalshi_ticker.is_some() {
            return;
        }
        w.kalshi_ticker = Some(ticker.to_owned());
        self.kowner.insert(ticker.to_owned(), (i, open));
        self.record(t_ns, "eg_kalshi_window", json!({"asset": asset, "open": open, "ticker": ticker}));
    }

    /// A Kalshi `orderbook_snapshot` / `orderbook_delta` frame.
    /// A Kalshi frame; returns the asset whose window's book it changed.
    pub fn on_kalshi(&mut self, text: &str, t_ns: i64) -> Option<usize> {
        let f = serde_json::from_str::<pk_engine::parse::KalshiFrame<'_>>(text).ok()?;
        self.k_last_frame_ns = t_ns;
        self.counters.kalshi_frames += 1;
        let m = f.msg.as_ref()?;
        let ticker = m.market_ticker.as_ref().map(|t| t.as_str())?;
        let (asset, _) = *self.kowner.get(ticker)?;
        let spot_at: [f64; NV] = std::array::from_fn(|j| {
            let s = &self.spot[asset][j];
            if s.last_ns > 0 && t_ns - s.last_ns <= SPOT_FRESH_NS { s.mid } else { 0.0 }
        });
        let spot_model_at = self.spot_price(asset, t_ns).map_or(0.0, |x| x.0);
        // No key allocation for a book already held (every delta).
        if !self.kbooks.contains_key(ticker) {
            self.kbooks.insert(ticker.to_owned(), KBook::default());
        }
        let Some(b) = self.kbooks.get_mut(ticker) else { return None };
        match f.kind.as_deref() {
            Some("orderbook_snapshot") => {
                b.yes = m.levels(true).into_iter().filter(|l| l.1 > 0.0).map(|(p, q)| (px_key(p), q)).collect();
                b.no = m.levels(false).into_iter().filter(|l| l.1 > 0.0).map(|(p, q)| (px_key(p), q)).collect();
                b.snapshot = true;
                b.last_ns = t_ns;
                (b.spot_at, b.spot_model_at) = (spot_at, spot_model_at);
            }
            Some("orderbook_delta") if b.snapshot => {
                let (price, delta) = m.delta()?;
                let side = if m.side.as_deref() == Some("no") { &mut b.no } else { &mut b.yes };
                let k = px_key(price);
                let q = side.get(&k).copied().unwrap_or(0.0) + delta;
                if q > 1e-9 {
                    side.insert(k, q);
                } else {
                    side.remove(&k);
                }
                b.last_ns = t_ns;
                (b.spot_at, b.spot_model_at) = (spot_at, spot_model_at);
            }
            _ => return None,
        }
        Some(asset)
    }

    /// The Kalshi socket reconnected or lost a sequence: books wait for new snapshots.
    pub fn invalidate_kalshi(&mut self) {
        self.kbooks.clear();
        self.counters.kalshi_resets += 1;
    }

    /// Kalshi's quote on a window, if its feed is alive.
    fn kalshi_quote(&self, i: usize, open: i64, t_ns: i64) -> Option<KQuote> {
        let w = self.windows.get(&(i, open))?;
        if t_ns - self.k_last_frame_ns > self.cfg.kalshi_max_age_ms * 1_000_000 {
            return None;
        }
        self.kbooks.get(w.kalshi_ticker.as_ref()?)?.quote(t_ns)
    }

    /// A Coinbase `ticker` (`venue` "cb") or Binance `bookTicker` (`venue` "bn")
    /// frame: the model's price (epoch 4). Each second's price is Coinbase's mid
    /// while it is fresh (≤ 3 s), else Binance's scaled by the running
    /// Coinbase/Binance ratio. Returns the asset whose price it set.
    pub fn on_spot_frame(&mut self, venue: &str, text: &str, t_ns: i64) -> Option<usize> {
        let Ok(v) = serde_json::from_str::<Value>(text) else { return None };
        let num = |k: &str| v.get(k).and_then(|x| x.as_str().and_then(|s| s.parse::<f64>().ok()).or_else(|| x.as_f64()));
        let (asset, bid, ask): (String, Option<f64>, Option<f64>) = match venue {
            "cb" if v.get("type").and_then(Value::as_str) == Some("ticker") => {
                let p = v.get("product_id").and_then(Value::as_str)?;
                (p.split('-').next().unwrap_or_default().to_owned(), num("best_bid"), num("best_ask"))
            }
            "bn" => {
                let sym = v.get("s").and_then(Value::as_str)?;
                (sym.trim_end_matches("USDT").to_owned(), num("b"), num("a"))
            }
            _ => return None,
        };
        let (Some(b), Some(a)) = (bid, ask) else { return None };
        let j = SPOT_VENUES.iter().position(|x| *x == venue)?;
        self.apply_spot(&asset, j, b, a, t_ns)
    }

    /// A spot frame of any venue: Coinbase and Binance carry one coin a
    /// frame; a Kraken v2 `ticker` frame (`venue` "kr") carries a `data`
    /// list, one entry a symbol ("BTC/USD"). Returns the assets it moved.
    pub fn on_spot_frames(&mut self, venue: &str, text: &str, t_ns: i64) -> Vec<usize> {
        if venue != "kr" {
            return self.on_spot_frame(venue, text, t_ns).into_iter().collect();
        }
        let Ok(v) = serde_json::from_str::<Value>(text) else { return Vec::new() };
        if v.get("channel").and_then(Value::as_str) != Some("ticker") {
            return Vec::new();
        }
        let j = SPOT_VENUES.iter().position(|x| *x == "kr").unwrap_or(2);
        let mut out = Vec::new();
        for d in v.get("data").and_then(Value::as_array).into_iter().flatten() {
            let asset = d.get("symbol").and_then(Value::as_str).and_then(|s| s.split('/').next()).unwrap_or_default();
            let (Some(b), Some(a)) = (d.get("bid").and_then(Value::as_f64), d.get("ask").and_then(Value::as_f64)) else { continue };
            if let Some(i) = self.apply_spot(asset, j, b, a, t_ns) {
                out.push(i);
            }
        }
        out
    }

    /// One venue's best bid/ask for `asset`: its mid, the basis to Coinbase,
    /// and the model's price for this second. Returns the asset's index.
    fn apply_spot(&mut self, asset: &str, j: usize, b: f64, a: f64, t_ns: i64) -> Option<usize> {
        let i = self.asset_index(asset)?;
        if !(a >= b && b > 0.0) {
            return None;
        }
        self.spot[i][j].push((a + b) / 2.0, t_ns);
        self.venue_last_ns[j] = self.venue_last_ns[j].max(t_ns);
        self.counters.spot_frames += 1;
        let fresh = |s: &Spot| s.last_ns > 0 && t_ns - s.last_ns <= SPOT_FRESH_NS;
        // Each venue's ratio to Coinbase, when both are fresh.
        let cb = self.spot[i][0].mid;
        if fresh(&self.spot[i][0]) {
            for k in 1..NV {
                if fresh(&self.spot[i][k]) {
                    let r = cb / self.spot[i][k].mid;
                    self.basis[i][k] = Some(self.basis[i][k].map_or(r, |x| x + 0.01 * (r - x)));
                }
            }
        }
        let (px, src) = self.spot_price(i, t_ns)?;
        self.price_src[i] = src;
        self.series[i].push(t_ns.div_euclid(NS), px, t_ns);
        self.counters.ticks += 1;
        Some(i)
    }

    /// The model's price for coin `i` now: Coinbase's mid when its quote is
    /// fresh, else Binance's × the basis when fresh, else the newer of the two
    /// quotes carried (≤ 60 s, its venue still sending frames).
    fn spot_price(&self, i: usize, t_ns: i64) -> Option<(f64, &'static str)> {
        let scaled = |s: &Spot, j: usize| if j == 0 { s.mid } else { s.mid * self.basis[i][j].unwrap_or(1.0) };
        let fresh = |s: &Spot| s.last_ns > 0 && t_ns - s.last_ns <= SPOT_FRESH_NS;
        // Coinbase, else Binance, else Kraken (each scaled to Coinbase).
        for j in 0..NV {
            if fresh(&self.spot[i][j]) {
                return Some((scaled(&self.spot[i][j], j), SPOT_VENUES[j]));
            }
        }
        let j = (0..NV).max_by_key(|&j| self.spot[i][j].last_ns).unwrap_or(0);
        let s = &self.spot[i][j];
        let alive = t_ns - self.venue_last_ns[j] <= SPOT_FRESH_NS;
        (s.last_ns > 0 && alive && t_ns - s.last_ns <= SPOT_CARRY_NS).then(|| (scaled(s, j), SPOT_VENUES[j]))
    }

    /// Carries each coin's price into the current second when no frame has
    /// written it yet (a quiet book holds its price; the settlement average is
    /// over seconds, not over trades). A later frame in the second overwrites it.
    fn carry_spot(&mut self, t_ns: i64) {
        let sec = t_ns.div_euclid(NS);
        for i in 0..self.series.len() {
            if self.series[i].last().is_some_and(|(s, _)| s < sec) {
                if let Some((px, src)) = self.spot_price(i, t_ns) {
                    self.price_src[i] = src;
                    self.series[i].push(sec, px, t_ns);
                    self.counters.carried += 1;
                }
            }
        }
    }

    fn spot_json(&self, i: usize, t_ns: i64) -> Value {
        let mut m = serde_json::Map::new();
        for (j, venue) in SPOT_VENUES.iter().enumerate() {
            let sp = &self.spot[i][j];
            if sp.last_ns > 0 {
                m.insert((*venue).into(), json!({"mid": sp.mid, "age_ms": (t_ns - sp.last_ns) / 1_000_000}));
            }
        }
        m.insert("src".into(), self.price_src[i].into());
        m.insert("basis".into(), self.basis[i][1].map(r6).unwrap_or(Value::Null));
        m.insert("basis_kr".into(), self.basis[i][2].map(r6).unwrap_or(Value::Null));
        Value::Object(m)
    }

    /// A price point straight into the model's series (tests; spot frames do this live).
    #[cfg(test)]
    pub fn on_tick(&mut self, asset: usize, sec: i64, px: f64, t_ns: i64) {
        if let Some(s) = self.series.get_mut(asset) {
            s.push(sec, px, t_ns);
            self.counters.ticks += 1;
        }
    }

    /// A Polymarket market-channel frame. Returns the windows whose books it changed.
    pub fn on_poly(&mut self, text: &str, t_ns: i64) -> BTreeSet<(usize, i64)> {
        let mut touched = BTreeSet::new();
        let Ok(msgs) = pk_engine::parse::poly_msgs(text) else { return touched };
        self.counters.poly_frames += 1;
        self.poly_last_frame_ns = t_ns;
        for msg in msgs.iter().flatten() {
            match msg.kind() {
                Some("book") => {
                    let Some(id) = msg.asset_id.as_ref().map(|i| i.as_str()) else { continue };
                    let Some(&(i, open, _)) = self.owner.get(id) else { continue };
                    touched.insert((i, open));
                    let lv = |v: &Option<Vec<pk_engine::parse::Level>>| {
                        v.as_deref().unwrap_or_default().iter().map(|l| (px_key(l.price.0), l.size.0)).collect::<Vec<_>>()
                    };
                    let b = self.books.entry(id.to_owned()).or_default();
                    b.snapshot_keys(lv(&msg.bids).into_iter(), lv(&msg.asks).into_iter(), t_ns);
                }
                Some("price_change") => {
                    for ch in msg.price_changes.as_deref().unwrap_or_default() {
                        let Some(id) = ch.asset_id.as_ref().map(|i| i.as_str()) else { continue };
                        let Some(b) = self.books.get_mut(id) else { continue };
                        if b.snapshot_ns.is_none() {
                            continue;
                        }
                        if let Some(&(i, open, _)) = self.owner.get(id) {
                            touched.insert((i, open));
                        }
                        let side = if ch.side.as_deref() == Some("BUY") { BookSide::Bid } else { BookSide::Ask };
                        b.set_level(side, px_key(ch.price.0), ch.size.0, t_ns);
                    }
                }
                _ => {}
            }
        }
        touched
    }

    /// A feed dropped, went silent or reconnected: journaled so the windows it
    /// touched can be left out of scoring.
    pub fn on_feed_event(&mut self, venue: &str, event: &str, detail: &str, t_ns: i64) {
        self.counters.feed_events += 1;
        let detail: String = detail.chars().take(200).collect();
        self.record(t_ns, "eg_feed", json!({"venue": venue, "event": event, "detail": detail}));
    }

    /// The Polymarket socket reconnected: every book waits for a new snapshot.
    pub fn invalidate_books(&mut self) {
        for b in self.books.values_mut() {
            b.invalidate();
        }
        self.counters.book_resets += 1;
    }

    pub fn set_kill(&mut self, on: bool, t_ns: i64) {
        if on != self.killed {
            self.killed = on;
            self.record(t_ns, "eg_kill", json!({"on": on}));
        }
    }

    /// Entries stopped by today's loss halt. Never in record-only (paper)
    /// mode, even with a halt persisted from an enforcing run.
    pub fn halted(&self, t_ns: i64) -> bool {
        self.cfg.enforce_halt && self.p.halted_day.as_deref() == Some(day_of(t_ns / NS).as_str())
    }

    /// The ACK file: clear today's halt; it will not latch again today.
    pub fn ack(&mut self, t_ns: i64) {
        if self.halted(t_ns) {
            let day = day_of(t_ns / NS);
            self.p.halted_day = None;
            self.p.acked_day = Some(day.clone());
            self.dirty = true;
            self.record(t_ns, "eg_ack", json!({"day": day}));
        }
        // It also clears a Kalshi-lead halt, sticky ones included (the by-hand clear).
        if let Some(h) = self.p.kg_halt.take() {
            self.kg_pm_errors = 0;
            self.dirty = true;
            self.record(t_ns, "kg_ack", json!({"day": h.day, "reason": h.reason, "sticky": h.sticky, "epoch": self.cfg.epoch}));
        }
        if let Some(h) = self.p.sl_halt.take() {
            self.dirty = true;
            self.record(t_ns, "sl_ack", json!({"day": h.day, "reason": h.reason, "epoch": self.cfg.epoch}));
        }
    }

    fn open_cost(&self) -> f64 {
        let held: f64 = self
            .p
            .positions
            .iter()
            .filter(|p| p.outcome.is_none())
            .map(|p| p.usd + p.fee + p.hedge.map_or(0.0, |h| h.usd + h.fee))
            .sum();
        let waiting: f64 =
            self.pending.iter().chain(self.inflight.values()).filter(|o| o.shadow.is_none()).map(|o| o.limit * o.shares).sum();
        held + waiting
    }

    /// One clock step: closes, the closing-stretch grid, entries, paper fills.
    pub fn tick(&mut self, t_ns: i64) -> Vec<Action> {
        self.finish_kg();
        self.carry_spot(t_ns);
        let mut actions = Vec::new();
        let now_s = t_ns / NS;
        let now_f = t_ns as f64 / NS as f64;
        let open_now = now_s - now_s.rem_euclid(WINDOW_S);
        for i in 0..self.cfg.assets.len() {
            // The window that just closed: its averages and our outcome.
            let prev = open_now - WINDOW_S;
            if now_s >= open_now + 3 && self.windows.contains_key(&(i, prev)) {
                self.close_window(i, prev, t_ns);
            }
            if !self.windows.contains_key(&(i, open_now)) {
                continue;
            }
            if now_s >= open_now + 3 {
                let ws = self.wstate.entry((i, open_now)).or_default();
                if ws.k.is_none() {
                    ws.k = self.series[i].boundary_avg(open_now);
                }
            }
            let left = (open_now + WINDOW_S) as f64 - now_f;
            if left <= self.cfg.grid_from_s as f64 && self.last_grid[i] != now_s {
                self.last_grid[i] = now_s;
                self.grid(i, open_now, left, t_ns);
            }
            if let Some(a) = self.evaluate_now(i, t_ns, "tick") {
                actions.push(a);
            }
            self.evaluate_kg(i, t_ns, "tick");
        }
        self.fills_due(t_ns);
        actions
    }

    /// Evaluates asset `i`'s live window now, if it is inside the entry period.
    /// Called on the clock and whenever its book or its Chainlink price changes,
    /// so an entry does not wait for the next clock step. Paper orders fill on
    /// the clock (`tick`).
    pub fn evaluate_now(&mut self, i: usize, t_ns: i64, trigger: &'static str) -> Option<Action> {
        let now_s = t_ns / NS;
        let open = now_s - now_s.rem_euclid(WINDOW_S);
        if !self.windows.contains_key(&(i, open)) {
            return None;
        }
        let left = (open + WINDOW_S) as f64 - t_ns as f64 / NS as f64;
        if left > self.cfg.entry_from_s as f64 || left < self.cfg.entry_until_s as f64 {
            return None;
        }
        self.evaluate(i, open, left, t_ns, trigger)
    }

    /// The fair value now: (fair, K, σ, the sd multiplier in force).
    fn model(&self, i: usize, open: i64, t_ns: i64) -> Result<(crate::model::Fair, f64, f64, f64), &'static str> {
        self.model_with(i, open, t_ns, self.cfg.sd_mult_early)
    }

    /// [`Self::model`] with another early sd multiplier (a shadow rule's).
    fn model_with(
        &self,
        i: usize,
        open: i64,
        t_ns: i64,
        sd_mult_early: f64,
    ) -> Result<(crate::model::Fair, f64, f64, f64), &'static str> {
        let close = open + WINDOW_S;
        let ws = self.wstate.get(&(i, open)).ok_or("no_open_avg")?;
        let (k, kn) = ws.k.ok_or("no_open_avg")?;
        if kn < self.cfg.min_open_ticks {
            return Err("open_coverage");
        }
        let s = &self.series[i];
        if t_ns - s.last_arrival_ns > self.cfg.max_tick_age_ms * 1_000_000 {
            return Err("stale_price");
        }
        let (last_sec, _) = s.last().ok_or("no_price")?;
        let sigma = s.sigma(last_sec, self.cfg.sigma_window_s, self.cfg.sigma_min_n).ok_or("no_sigma")?;
        let left_s = close as f64 - t_ns as f64 / NS as f64;
        let mult = if left_s > self.cfg.sd_mult_from_s as f64 { sd_mult_early } else { 1.0 };
        let f = fair(s, k, close, sigma * mult, self.cfg.sd_floor).ok_or("no_fair")?;
        Ok((f, k, sigma, mult))
    }

    fn grid(&mut self, i: usize, open: i64, left: f64, t_ns: i64) {
        let Some(w) = self.windows.get(&(i, open)) else { return };
        let book = |b: Option<&Book>| match b {
            Some(b) if b.snapshot_ns.is_some() => json!({
                "bid": b.best_bid(), "ask": b.best_ask(),
                "ask_size": b.best_ask().and_then(|a| b.asks.get(&px_key(a)).copied()),
            }),
            _ => Value::Null,
        };
        let up = book(self.books.get(&w.up_token));
        let down = book(self.books.get(&w.down_token));
        let asset = w.asset.clone();
        let s_last = self.series[i].last();
        let m = self.model(i, open, t_ns);
        let model = match &m {
            Ok((f, k, sigma, mult)) => json!({"p_up": r6(f.p_up), "mean": f.mean, "k": k, "sd": r6(f.sd),
                                        "sigma": r6(*sigma), "mult": mult, "seen": f.seen, "to_come": f.to_come}),
            Err(why) => json!({"gate": why}),
        };
        let spot = self.spot_json(i, t_ns);
        let kalshi = match self.kalshi_quote(i, open, t_ns) {
            Some(q) => json!({"bid": r4(q.bid), "ask": r4(q.ask), "mid": r4(q.mid), "age_ms": q.age_ms}),
            None => Value::Null,
        };
        self.record(
            t_ns,
            "eg_sec",
            json!({"asset": asset, "open": open, "left": r4(left), "s": s_last.map(|x| x.1),
                   "s_sec": s_last.map(|x| x.0), "model": model, "up": up, "down": down, "kalshi": kalshi,
                   "spot": spot, "epoch": self.cfg.epoch}),
        );
    }

    fn evaluate(&mut self, i: usize, open: i64, left: f64, t_ns: i64, trigger: &'static str) -> Option<Action> {
        let gate = |e: &mut Self, why: &'static str| {
            e.wstate.entry((i, open)).or_default().gate = Some(why);
            None
        };
        if self.killed {
            return gate(self, "kill");
        }
        if self.halted(t_ns) {
            return gate(self, "halted");
        }
        let (f, k, sigma, mult) = match self.model(i, open, t_ns) {
            Ok(x) => x,
            Err(why) => return gate(self, why),
        };
        // A silent socket leaves the books frozen at their last state (its own
        // silence check takes 30 s to reconnect): no decisions on them.
        let poly_silence_ms = (t_ns - self.poly_last_frame_ns) / 1_000_000;
        if poly_silence_ms > self.cfg.max_poly_silence_ms {
            return gate(self, "poly_silent");
        }
        self.evaluate_shadows(i, open, left, t_ns);
        let w = self.windows.get(&(i, open))?.clone();
        let ws = self.wstate.entry((i, open)).or_default();
        if ws.entries >= self.cfg.max_entries_per_window {
            ws.gate = Some("entries_done");
            return None;
        }
        let sides_done = ws.sides;
        // Each side with an ask in the price range; a side needs only an ask to buy.
        let mut sides: Vec<(bool, f64, f64, f64, f64)> = Vec::new(); // (up, p, ask, fee, edge)
        let mut any_book = false;
        let mut stale = false;
        for up in [true, false] {
            let Some(b) = self.books.get(w.token(up)) else { continue };
            if b.snapshot_ns.is_none() {
                continue;
            }
            any_book = true;
            if b.last_update_ns.is_none_or(|u| t_ns - u > self.cfg.max_book_age_ms * 1_000_000) {
                stale = true;
                continue;
            }
            let Some(ask) = b.best_ask() else { continue };
            if sides_done[usize::from(!up)] || !(self.cfg.min_px..=self.cfg.max_px).contains(&ask) {
                continue;
            }
            let p = if up { f.p_up } else { 1.0 - f.p_up };
            let fee = taker_fee(ask, 1.0, w.fee_rate, w.fee_exponent);
            sides.push((up, p, ask, fee, p - ask - fee));
        }
        if !any_book {
            return gate(self, "no_book");
        }
        if sides.is_empty() {
            return gate(self, if stale { "stale_book" } else { "price_range" });
        }
        {
            let top = sides.iter().map(|x| x.4).fold(f64::NEG_INFINITY, f64::max);
            let ws = self.wstate.entry((i, open)).or_default();
            ws.best_edge = Some(ws.best_edge.map_or(top, |e: f64| e.max(top)));
        }
        // The edge band: under min_edge is no trade; over max_edge is taken for model error.
        let in_band = sides
            .iter()
            .filter(|x| x.4 >= self.cfg.min_edge - 1e-12 && x.4 <= self.cfg.max_edge + 1e-12)
            .copied()
            .max_by(|a, b| a.4.total_cmp(&b.4));
        let Some((up, p, ask, fee, edge)) = in_band else {
            let over = sides.iter().any(|x| x.4 > self.cfg.max_edge);
            return gate(self, if over { "edge_too_big" } else { "edge" });
        };
        // Kalshi must agree: its mid for the same side clears the ask and the fee.
        let kq = self.kalshi_quote(i, open, t_ns);
        let k_side = kq.map(|q| if up { q.mid } else { 1.0 - q.mid });
        let k_margin = k_side.map(|m| m - ask - fee);
        if self.cfg.kalshi_filter {
            match kq {
                Some(q) if q.ask - q.bid <= self.cfg.kalshi_max_spread + 1e-9 => {}
                _ => return gate(self, "no_kalshi"),
            }
            if k_margin.is_none_or(|m| m < self.cfg.kalshi_min_margin) {
                return gate(self, "kalshi_disagrees");
            }
        }
        let tick = tick_for(ask);
        let cap = p - self.cfg.min_net_edge - fee;
        let limit = floor_to((ask + self.cfg.limit_offset).min(cap), tick).max(ask);
        let shares = self.cfg.shares;
        if self.open_cost() + limit * shares > self.cfg.max_open_cost_usd + 1e-9 {
            return gate(self, "max_open_cost");
        }
        let book = self.books.get(w.token(up))?;
        let instant = walk(book, limit, shares, w.fee_rate, w.fee_exponent);
        let ask_size = book.asks.get(&px_key(ask)).copied();
        let bid = book.best_bid();
        let other_ask = self.books.get(w.token(!up)).and_then(Book::best_ask);
        let (last_sec, s) = self.series[i].last()?;
        let tick_age_ms = (t_ns - self.series[i].last_arrival_ns) / 1_000_000;
        let book_age_ms = book.last_update_ns.map(|u| (t_ns - u) / 1_000_000);
        self.p.next_id += 1;
        let id = self.p.next_id;
        {
            let ws = self.wstate.entry((i, open)).or_default();
            ws.entries += 1;
            ws.sides[usize::from(!up)] = true;
            ws.gate = Some("fired");
        }
        self.counters.decisions += 1;
        self.dirty = true;
        let live = self.cfg.mode == Mode::Live;
        self.record(
            t_ns,
            "eg_decision",
            json!({
                "id": id, "asset": w.asset, "open": open, "side": if up { "up" } else { "down" },
                "left": r4(left), "p_up": r6(f.p_up), "p_side": r6(p), "mean": f.mean, "k": k,
                "sd": r6(f.sd), "sigma": r6(sigma), "mult": mult, "seen": f.seen, "to_come": f.to_come,
                "kalshi_mid": kq.map(|q| r4(q.mid)), "kalshi_side": k_side.map(r4), "kalshi_margin": k_margin.map(r6),
                "kalshi_spread": kq.map(|q| r4(q.ask - q.bid)), "kalshi_age_ms": kq.map(|q| q.age_ms),
                "epoch": self.cfg.epoch,
                "price_src": self.price_src[i],
                "s": s, "s_sec": last_sec, "tick_age_ms": tick_age_ms,
                "book_age_ms": book_age_ms, "poly_silence_ms": poly_silence_ms, "trigger": trigger,
                "ask": ask, "ask_size": ask_size, "bid": bid, "other_ask": other_ask,
                "fee": r6(fee), "edge": r6(edge), "limit": r4(limit), "shares": shares,
                "instant_shares": r4(instant.0), "instant_usd": r4(instant.1), "instant_fee": r6(instant.2),
                "mode": if live { "live" } else { "paper" }, "lat": self.lat_json(),
            }),
        );
        if !live {
            let token = w.token(up).to_owned();
            self.want_sign("endgame", id, &token, limit, shares);
        }
        self.study_open("endgame", id, i, open, up, limit, p, ask + fee, shares, t_ns);
        let order = Order {
            id,
            asset: i,
            open,
            up,
            token: w.token(up).to_owned(),
            limit,
            shares,
            decision_ns: t_ns,
            fill_at_ns: t_ns + self.fill_delay_ns(),
            instant,
            shadow: None,
        };
        if live {
            self.inflight.insert(id, order);
            let token = w.token(up).to_owned();
            Some(Action::Enter { id, asset: w.asset, token, limit, shares })
        } else {
            self.pending.push(order);
            None
        }
    }

    /// Every shadow rule not yet fired in this window: the traded rule's
    /// selection with the rule's one change, then a paper order.
    fn evaluate_shadows(&mut self, i: usize, open: i64, left: f64, t_ns: i64) {
        let Some(w) = self.windows.get(&(i, open)).cloned() else { return };
        let fired = self.wstate.get(&(i, open)).map_or(0, |s| s.shadow_fired);
        for (n, r) in SHADOWS.iter().enumerate() {
            if fired & (1 << n) != 0 {
                continue;
            }
            let mult = r.sd_mult_early.unwrap_or(self.cfg.sd_mult_early);
            let Ok((f, _, _, used_mult)) = self.model_with(i, open, t_ns, mult) else { continue };
            let min_px = r.min_px.unwrap_or(self.cfg.min_px);
            let min_edge = r.min_edge.unwrap_or(self.cfg.min_edge);
            let mut sides: Vec<(bool, f64, f64, f64, f64, Option<f64>)> = Vec::new(); // (up, p, ask, fee, edge, bid)
            for up in [true, false] {
                let Some(b) = self.books.get(w.token(up)) else { continue };
                if b.snapshot_ns.is_none() || b.last_update_ns.is_none_or(|u| t_ns - u > self.cfg.max_book_age_ms * 1_000_000) {
                    continue;
                }
                let Some(ask) = b.best_ask() else { continue };
                if !(min_px..=self.cfg.max_px).contains(&ask) {
                    continue;
                }
                let bid = b.best_bid();
                if let Some(cap) = r.max_spread
                    && bid.is_none_or(|bid| ask - bid > cap + 1e-9)
                {
                    continue;
                }
                let p = if up { f.p_up } else { 1.0 - f.p_up };
                let fee = taker_fee(ask, 1.0, w.fee_rate, w.fee_exponent);
                sides.push((up, p, ask, fee, p - ask - fee, bid));
            }
            let Some((up, p, ask, fee, edge, bid)) = sides
                .into_iter()
                .filter(|x| x.4 >= min_edge - 1e-12 && x.4 <= self.cfg.max_edge + 1e-12)
                .max_by(|a, b| a.4.total_cmp(&b.4))
            else {
                continue;
            };
            let kq = self.kalshi_quote(i, open, t_ns);
            let k_side = kq.map(|q| if up { q.mid } else { 1.0 - q.mid });
            if self.cfg.kalshi_filter {
                let fresh = kq.is_some_and(|q| q.ask - q.bid <= self.cfg.kalshi_max_spread + 1e-9);
                if !fresh || k_side.is_none_or(|m| m - ask - fee < self.cfg.kalshi_min_margin) {
                    continue;
                }
            }
            let tick = tick_for(ask);
            let cap = p - self.cfg.min_net_edge - fee;
            let limit = floor_to((ask + self.cfg.limit_offset).min(cap), tick).max(ask);
            let shares = self.cfg.shares;
            let instant = self.books.get(w.token(up)).map_or((0.0, 0.0, 0.0), |b| walk(b, limit, shares, w.fee_rate, w.fee_exponent));
            self.wstate.entry((i, open)).or_default().shadow_fired |= 1 << n;
            self.p.next_shadow_id += 1;
            let sid = self.p.next_shadow_id;
            self.dirty = true;
            self.record(
                t_ns,
                "eg_shadow_decision",
                json!({"rule": r.name, "sid": sid, "asset": w.asset, "open": open, "side": if up { "up" } else { "down" },
                       "left": r4(left), "p_side": r6(p), "mult": used_mult, "kalshi_side": k_side.map(r4),
                       "ask": ask, "bid": bid, "fee": r6(fee), "edge": r6(edge), "limit": r4(limit), "shares": shares,
                       "instant_shares": r4(instant.0), "epoch": self.cfg.epoch}),
            );
            self.study_open(r.name, sid, i, open, up, limit, p, ask + fee, shares, t_ns);
            self.pending.push(Order {
                id: sid,
                asset: i,
                open,
                up,
                token: w.token(up).to_owned(),
                limit,
                shares,
                decision_ns: t_ns,
                fill_at_ns: t_ns + self.fill_delay_ns(),
                instant,
                shadow: Some((r.name, edge, ask)),
            });
        }
    }

    fn shadow_fill(&mut self, o: Order, t_ns: i64) {
        let Some((rule, edge, ask)) = o.shadow else { return };
        let Some(w) = self.windows.get(&(o.asset, o.open)).cloned() else { return };
        let book = self.books.get(&o.token);
        let ask_now = book.and_then(Book::best_ask);
        let (shares, usd, fee) =
            book.map(|b| walk(b, o.limit, o.shares, w.fee_rate, w.fee_exponent)).unwrap_or((0.0, 0.0, 0.0));
        let (hedge, hedge_v) = self.paper_hedge(o.asset, o.open, o.up, shares, usd + fee, t_ns);
        let body = json!({"rule": rule, "sid": o.id, "hedge": hedge_v, "asset": w.asset, "open": o.open, "side": if o.up { "up" } else { "down" },
                          "limit": r4(o.limit), "ask_now": ask_now, "shares": r4(shares), "usd": r4(usd), "fee": r6(fee),
                          "avg": if shares > 0.0 { r4(usd / shares) } else { Value::Null }, "epoch": self.cfg.epoch});
        if shares > 1e-9 {
            self.record(t_ns, "eg_shadow_fill", body);
            self.p.shadows.push(ShadowPos {
                rule: rule.to_owned(),
                sid: o.id,
                asset: w.asset.clone(),
                open: o.open,
                up: o.up,
                shares,
                usd,
                fee,
                edge,
                ask,
                hedge,
            });
            self.dirty = true;
        } else {
            self.record(t_ns, "eg_shadow_no_fill", body);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn book_position(&mut self, o: &Order, shares: f64, usd: f64, fee: f64, live: bool, hedge: Option<pk_core::hedge::Hedge>, t_ns: i64) {
        let Some(w) = self.windows.get(&(o.asset, o.open)) else { return };
        let pos = Position {
            id: o.id,
            asset: w.asset.clone(),
            open: o.open,
            up: o.up,
            token: o.token.clone(),
            condition_id: w.condition_id.clone(),
            shares,
            usd,
            fee,
            entry_ns: t_ns,
            live,
            outcome: None,
            pnl: None,
            redeemed: false,
            redeem_tries: 0,
            epoch: self.cfg.epoch.clone(),
            hedge,
            pnl_pm: None,
        };
        self.p.positions.push(pos);
        self.dirty = true;
    }

    fn paper_fill(&mut self, o: Order, t_ns: i64) {
        let Some(w) = self.windows.get(&(o.asset, o.open)).cloned() else { return };
        let book = self.books.get(&o.token);
        let ask_now = book.and_then(Book::best_ask);
        let (shares, usd, fee) =
            book.map(|b| walk(b, o.limit, o.shares, w.fee_rate, w.fee_exponent)).unwrap_or((0.0, 0.0, 0.0));
        let held_ms = (t_ns - o.decision_ns) / 1_000_000;
        let (hedge, hedge_v) = self.paper_hedge(o.asset, o.open, o.up, shares, usd + fee, t_ns);
        let body = json!({
            "id": o.id, "asset": w.asset, "open": o.open, "side": if o.up { "up" } else { "down" },
            "mode": "paper", "limit": r4(o.limit), "ask_now": ask_now, "held_ms": held_ms,
            "shares": r4(shares), "usd": r4(usd), "fee": r6(fee),
            "avg": if shares > 0.0 { r4(usd / shares) } else { Value::Null },
            "instant_shares": r4(o.instant.0), "instant_usd": r4(o.instant.1), "hedge": hedge_v,
        });
        if shares > 1e-9 {
            self.counters.fills += 1;
            self.record(t_ns, "eg_fill", body);
            self.book_position(&o, shares, usd, fee, false, hedge, t_ns);
        } else {
            self.counters.no_fills += 1;
            self.record(t_ns, "eg_no_fill", body);
        }
    }

    /// A live order's result.
    pub fn on_live(&mut self, id: u64, r: LiveResult, t_ns: i64) {
        let Some(o) = self.inflight.remove(&id) else { return };
        let Some(w) = self.windows.get(&(o.asset, o.open)).cloned() else { return };
        let fee = if r.shares > 0.0 { taker_fee(r.usd / r.shares, r.shares, w.fee_rate, w.fee_exponent) } else { 0.0 };
        let body = json!({
            "id": id, "asset": w.asset, "open": o.open, "side": if o.up { "up" } else { "down" },
            "mode": "live", "limit": r4(o.limit), "shares": r4(r.shares), "usd": r4(r.usd), "fee": r6(fee),
            "avg": if r.shares > 0.0 { r4(r.usd / r.shares) } else { Value::Null },
            "order_id": r.order_id, "error": r.error, "ack_us": r.ack_us,
            "held_ms": (t_ns - o.decision_ns) / 1_000_000,
            "instant_shares": r4(o.instant.0), "instant_usd": r4(o.instant.1),
        });
        if r.shares > 1e-9 {
            self.counters.fills += 1;
            self.record(t_ns, "eg_fill", body);
            self.book_position(&o, r.shares, r.usd, fee, true, None, t_ns);
        } else {
            self.counters.no_fills += 1;
            self.record(t_ns, "eg_no_fill", body);
        }
    }

    fn close_window(&mut self, i: usize, open: i64, t_ns: i64) {
        let close = open + WINDOW_S;
        let Some(asset) = self.windows.get(&(i, open)).map(|w| w.asset.clone()) else { return };
        let ws = self.wstate.entry((i, open)).or_default();
        if ws.closed {
            return;
        }
        ws.closed = true;
        let k = ws.k.or_else(|| self.series[i].boundary_avg(open));
        let c = self.series[i].boundary_avg(close);
        let ours = match (k, c) {
            (Some((k, kn)), Some((c, cn))) if kn >= self.cfg.min_open_ticks && cn >= self.cfg.min_open_ticks => {
                Some(if c >= k { "yes" } else { "no" })
            }
            _ => None,
        };
        let ws = self.wstate.entry((i, open)).or_default();
        ws.ours = ours;
        let (gate, best_edge, entries) = (ws.gate, ws.best_edge, ws.entries);
        let (kg_gate, kg_best_edge) = (ws.kg_gate, ws.kg_best_edge);
        let (sl_gate, sl_best_edge) = (ws.sl_gate, ws.sl_best_edge);
        self.record(
            t_ns,
            "eg_close",
            json!({"asset": asset, "open": open, "k": k.map(|x| x.0), "k_n": k.map(|x| x.1),
                   "twap": c.map(|x| x.0), "twap_n": c.map(|x| x.1), "ours": ours,
                   "last_gate": gate, "best_edge": best_edge.map(r6), "entries": entries,
                   "kg_gate": kg_gate, "kg_best_edge": kg_best_edge.map(r6),
                   "sl_gate": sl_gate, "sl_best_edge": sl_best_edge.map(r6), "epoch": self.cfg.epoch}),
        );
    }

    /// Windows to ask Gamma about: closed at least 20 s ago, not resolved, recent.
    pub fn to_resolve(&self, now_s: i64) -> Vec<WindowInfo> {
        self.windows
            .iter()
            .filter(|(key, w)| {
                let done = self.wstate.get(key).is_some_and(|s| s.resolved);
                !done && now_s >= w.close() + 20 && now_s < w.close() + RESOLVE_FOR_S
            })
            .map(|(_, w)| w.clone())
            .collect()
    }

    /// Polymarket resolved a window (`"yes"` = Up); `kalshi` is Kalshi's result
    /// on the same window when it has one (the hedge study's Kalshi leg).
    pub fn on_resolved(&mut self, asset: &str, open: i64, outcome: &str, kalshi: Option<&str>, t_ns: i64) -> Vec<Action> {
        let Some(i) = self.asset_index(asset) else { return Vec::new() };
        if self.wstate.get(&(i, open)).is_some_and(|w| w.resolved) {
            return Vec::new();
        }
        // A hedged window waits for Kalshi's own result, for at most KALSHI_WAIT_S after the close.
        let hedged = self.p.positions.iter().any(|p| p.asset == asset && p.open == open && p.hedge.is_some_and(|h| h.got > 1e-9))
            || self.p.shadows.iter().any(|p| p.asset == asset && p.open == open && p.hedge.is_some_and(|h| h.got > 1e-9));
        if kalshi.is_none() && hedged && t_ns / NS < open + WINDOW_S + KALSHI_WAIT_S {
            return Vec::new();
        }
        let ws = self.wstate.entry((i, open)).or_default();
        ws.resolved = true;
        let ours = ws.ours;
        match ours {
            Some(o) if o == outcome => self.counters.agree += 1,
            Some(_) => self.counters.disagree += 1,
            None => {}
        }
        self.record(t_ns, "eg_resolution", json!({"asset": asset, "open": open, "poly": outcome, "ours": ours, "kalshi": kalshi,
                                                   "agree": ours.map(|o| o == outcome)}));
        let day = day_of(open + WINDOW_S);
        let mut settled = Vec::new();
        for p in self.p.positions.iter_mut().filter(|p| p.asset == asset && p.open == open && p.outcome.is_none()) {
            p.outcome = Some(outcome.to_owned());
            let payout = if p.won() == Some(true) { p.shares } else { 0.0 };
            let pnl_pm = payout - p.usd - p.fee;
            p.pnl_pm = Some(pnl_pm);
            p.pnl = Some(pnl_pm + kalshi_leg(p.hedge.as_ref(), p.up, outcome, kalshi));
            settled.push(p.clone());
        }
        self.kg_resolved(asset, open, outcome, kalshi, t_ns);
        self.study_resolved(asset, open, outcome, kalshi, t_ns);
        let (done, keep): (Vec<ShadowPos>, Vec<ShadowPos>) =
            std::mem::take(&mut self.p.shadows).into_iter().partition(|p| p.asset == asset && p.open == open);
        self.p.shadows = keep;
        for p in done {
            let won = (outcome == "yes") == p.up;
            let pnl_pm = if won { p.shares } else { 0.0 } - p.usd - p.fee;
            let k_pnl = kalshi_leg(p.hedge.as_ref(), p.up, outcome, kalshi);
            let pnl = pnl_pm + k_pnl;
            self.dirty = true;
            self.record(
                t_ns,
                "eg_shadow_settle",
                json!({"rule": p.rule, "sid": p.sid, "asset": p.asset, "open": p.open, "side": if p.up { "up" } else { "down" },
                       "outcome": outcome, "kalshi_outcome": kalshi, "won": won, "shares": r4(p.shares), "usd": r4(p.usd), "fee": r6(p.fee),
                       "pnl": r4(pnl), "pnl_pm": r4(pnl_pm), "k_pnl": r4(k_pnl), "hedged_shares": r4(p.hedge.map_or(0.0, |h| h.got)),
                       "per_share": r4(pnl / p.shares.max(1e-9)), "edge": r6(p.edge), "ask": p.ask,
                       "epoch": self.cfg.epoch}),
            );
        }
        let mut actions = Vec::new();
        for p in settled {
            *self.p.realized.entry(day.clone()).or_default() += p.pnl.unwrap_or(0.0);
            self.counters.settled += 1;
            self.dirty = true;
            let pnl = p.pnl.unwrap_or(0.0);
            self.record(
                t_ns,
                "eg_settle",
                json!({"id": p.id, "asset": p.asset, "open": p.open, "side": if p.up { "up" } else { "down" },
                       "outcome": outcome, "kalshi_outcome": kalshi, "won": p.won(), "shares": r4(p.shares), "usd": r4(p.usd),
                       "fee": r6(p.fee), "pnl": r4(pnl), "pnl_pm": p.pnl_pm.map(r4), "k_pnl": r4(pnl - p.pnl_pm.unwrap_or(pnl)),
                       "hedged_shares": r4(p.hedge.map_or(0.0, |h| h.got)),
                       "k_cost": r4(p.hedge.map_or(0.0, |h| h.usd + h.fee)),
                       "kalshi_fallback": kalshi.is_none() && p.hedge.is_some_and(|h| h.got > 1e-9),
                       "per_share": r4(pnl / p.shares.max(1e-9)),
                       "live": p.live, "epoch": p.epoch, "day_pnl": r4(self.p.realized.get(&day).copied().unwrap_or(0.0))}),
            );
            if p.live && p.won() == Some(true) {
                actions.push(Action::Redeem { condition_id: p.condition_id.clone() });
            }
        }
        let today = day_of(t_ns / NS);
        let pnl_today = self.p.realized.get(&today).copied().unwrap_or(0.0);
        if pnl_today <= -self.cfg.daily_loss_usd
            && self.p.halted_day.as_deref() != Some(&today)
            && self.p.acked_day.as_deref() != Some(&today)
        {
            if self.cfg.enforce_halt {
                self.p.halted_day = Some(today.clone());
                self.dirty = true;
                self.record(t_ns, "eg_halt", json!({"day": today, "pnl": r4(pnl_today), "limit": self.cfg.daily_loss_usd}));
            } else if self.breach_noted.as_deref() != Some(&today) {
                // Paper: a halt costs the sample, not money. Journal the breach, keep going.
                self.breach_noted = Some(today.clone());
                self.record(
                    t_ns,
                    "eg_halt",
                    json!({"day": today, "pnl": r4(pnl_today), "limit": self.cfg.daily_loss_usd, "record_only": true}),
                );
            }
        }
        actions.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
        actions.dedup();
        actions
    }

    /// Live winners still to redeem (retried until done, at most 20 times).
    pub fn redeem_due(&self) -> Vec<String> {
        let mut c: Vec<String> = self
            .p
            .positions
            .iter()
            .filter(|p| p.live && p.won() == Some(true) && !p.redeemed && p.redeem_tries < 20)
            .map(|p| p.condition_id.clone())
            .collect();
        c.sort();
        c.dedup();
        c
    }

    pub fn on_redeemed(&mut self, condition_id: &str, result: Result<String, String>, t_ns: i64) {
        let ok = result.is_ok();
        for p in self.p.positions.iter_mut().filter(|p| p.condition_id == condition_id && p.live) {
            p.redeem_tries += 1;
            if ok {
                p.redeemed = true;
            }
        }
        self.dirty = true;
        let body = match result {
            Ok(tx) => json!({"condition_id": condition_id, "tx": tx}),
            Err(e) => json!({"condition_id": condition_id, "error": e}),
        };
        self.record(t_ns, "eg_redeem", body);
    }

    /// Forget old windows, their books and settled positions.
    pub fn prune(&mut self, now_s: i64) {
        let old: Vec<(usize, i64)> = self
            .windows
            .iter()
            .filter(|(_, w)| w.close() + RESOLVE_FOR_S + 600 < now_s)
            .map(|(k, _)| *k)
            .collect();
        for key in old {
            if let Some(w) = self.windows.remove(&key) {
                for t in [&w.up_token, &w.down_token] {
                    self.owner.remove(t);
                    self.books.remove(t);
                }
                if let Some(t) = &w.kalshi_ticker {
                    self.kowner.remove(t);
                    self.kbooks.remove(t);
                }
            }
            self.wstate.remove(&key);
        }
        let before = self.p.positions.len();
        self.p.positions.retain(|p| p.outcome.is_none() || (p.live && p.won() == Some(true) && !p.redeemed && p.redeem_tries < 20));
        if self.p.positions.len() != before {
            self.dirty = true;
        }
        self.kg_prune(now_s);
        self.study_prune(now_s);
        let n = self.p.shadows.len();
        self.p.shadows.retain(|p| p.open + WINDOW_S + RESOLVE_FOR_S + 600 >= now_s);
        if self.p.shadows.len() != n {
            self.dirty = true;
        }
        let keep_from = day_of(now_s - 40 * 86_400);
        self.p.realized.retain(|d, _| d.as_str() >= keep_from.as_str());
    }

    pub fn status(&mut self, t_ns: i64) {
        let body = self.status_value(t_ns);
        self.record(t_ns, "eg_status", body);
    }

    /// The engine's state now (the page's `live` block and the `eg_status` record).
    pub fn status_value(&self, t_ns: i64) -> Value {
        let today = day_of(t_ns / NS);
        let ages: BTreeMap<&str, Value> = self
            .cfg
            .assets
            .iter()
            .zip(&self.series)
            .map(|(a, s)| (a.as_str(), if s.last_arrival_ns > 0 { ((t_ns - s.last_arrival_ns) / 1_000_000).into() } else { Value::Null }))
            .collect();
        json!({
            "mode": if self.cfg.mode == Mode::Live { "live" } else { "paper" },
            "counters": serde_json::to_value(&self.counters).unwrap_or(Value::Null),
            "day_pnl": r4(self.p.realized.get(&today).copied().unwrap_or(0.0)),
            "open_positions": self.p.positions.iter().filter(|p| p.outcome.is_none()).count(),
            "kg_open": self.p.kg.iter().filter(|p| p.variant.is_empty()).count(),
            "kg_live": self.cfg.kg.live,
            "kg_halt": self.p.kg_halt.as_ref().map(|h| json!({"day": h.day, "reason": h.reason, "sticky": h.sticky})),
            "kg_halted": self.cfg.kg.live && self.kg_halted(t_ns),
            "kg_day_pnl": r4(self.p.kg_realized.get(&today).copied().unwrap_or(0.0)),
            "kg_open_cost": r4(self.kg_open_cost()),
            "kg_cfg": {"hedge": self.cfg.kg.hedge, "live_exit": self.cfg.kg.live_exit, "exit_ms": self.cfg.kg.exit_ms,
                       "assets": self.cfg.kg.assets, "trade_usd": self.cfg.kg.trade_usd,
                       "max_open_usd": self.cfg.kg.max_open_cost_usd, "day_loss_usd": self.cfg.kg.day_loss_usd,
                       "exit_ticks": self.cfg.kg.exit_ticks, "exit_max_loss": self.cfg.kg.exit_max_loss},
            "sl_live": self.cfg.kg.live && self.cfg.kg.sl_live,
            "sl_halt": self.p.sl_halt.as_ref().map(|h| json!({"day": h.day, "reason": h.reason})),
            "sl_halted": self.cfg.kg.live && self.cfg.kg.sl_live && self.sl_halted(t_ns),
            "sl_day_pnl": r4(self.p.sl_realized.get(&today).copied().unwrap_or(0.0)),
            "sl_open_cost": r4(self.sl_open_cost()),
            "sl_cfg": {"trade_usd": self.cfg.kg.sl_trade_usd, "max_open_usd": self.cfg.kg.sl_max_open_cost_usd,
                       "day_loss_usd": self.cfg.kg.sl_day_loss_usd, "assets": self.cfg.kg.sl_assets,
                       "venues": self.cfg.kg.sl_venues.iter().map(|&j| SPOT_VENUES[j]).collect::<Vec<_>>(),
                       "min_shift": self.cfg.kg.sl_min_shift, "exit_ms": self.cfg.kg.exit_ms},
            "open_cost": r4(self.open_cost()),
            "halted": self.halted(t_ns), "killed": self.killed,
            "windows": self.windows.len(),
            "books": self.books.values().filter(|b| b.snapshot_ns.is_some()).count(),
            "poly_silence_ms": if self.poly_last_frame_ns > 0 { Value::from((t_ns - self.poly_last_frame_ns) / 1_000_000) } else { Value::Null },
            "enforce_halt": self.cfg.enforce_halt,
            "price_age_ms": ages,
            "price_src": self.cfg.assets.iter().zip(&self.price_src).map(|(a, s)| (a.clone(), Value::from(*s))).collect::<serde_json::Map<String, Value>>(),
            "epoch": self.cfg.epoch,
            "exec": if self.sim.on { "sim" } else { "paper" },
            "lat": self.lat_json(),
            "kg_size": self.cfg.kg.size,
            "kalshi_filter": self.cfg.kalshi_filter,
            "kalshi_age_ms": if self.k_last_frame_ns > 0 { Value::from((t_ns - self.k_last_frame_ns) / 1_000_000) } else { Value::Null },
            "kalshi_books": self.kbooks.values().filter(|b| b.snapshot).count(),
            "spot_age_ms": SPOT_VENUES.iter().enumerate().map(|(j, v)| {
                let newest = self.spot.iter().map(|x| x[j].last_ns).max().unwrap_or(0);
                ((*v).to_owned(), if newest > 0 { Value::from((t_ns - newest) / 1_000_000) } else { Value::Null })
            }).collect::<serde_json::Map<String, Value>>(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const OPEN: i64 = 1_800_000_000 - 1_800_000_000 % WINDOW_S;

    /// Epoch-1 limits (wide edge band, asks to 0.97, no Kalshi), so these
    /// tests check the mechanics; `cfg_with` sets anything else.
    fn cfg_with(extra: &[(&str, &str)]) -> Config {
        let mut v = HashMap::new();
        for (k, val) in [("PK_EG_ASSETS", "BTC"), ("PK_EG_SIGMA_MIN_N", "30"), ("PK_EG_KALSHI_FILTER", "no"),
                         ("PK_EG_MAX_PX", "0.97"), ("PK_EG_MAX_EDGE", "0.9"), ("PK_EG_SD_MULT_EARLY", "1.0"),
                         ("PK_EG_KG", "no"), ("PK_EG_HEDGE", "no")] {
            v.insert(k.to_string(), val.to_string());
        }
        for (k, val) in extra {
            v.insert(k.to_string(), val.to_string());
        }
        Config::from_vars(v).unwrap()
    }

    fn cfg() -> Config {
        cfg_with(&[])
    }

    fn window() -> WindowInfo {
        WindowInfo {
            asset: "BTC".into(),
            open: OPEN,
            up_token: "UP".into(),
            down_token: "DN".into(),
            condition_id: "0xC".into(),
            slug: "btc-updown-15m".into(),
            fee_rate: 0.05,
            fee_exponent: 1.0,
            kalshi_ticker: Some("KX".into()),
        }
    }

    fn kalshi_frame(yes_bid: f64, yes_ask: f64) -> String {
        json!({"type": "orderbook_snapshot", "sid": 1, "seq": 1,
               "msg": {"market_ticker": "KX", "yes_dollars_fp": [[format!("{yes_bid:.4}"), "100.00"]],
                       "no_dollars_fp": [[format!("{:.4}", 1.0 - yes_ask), "100.00"]]}})
        .to_string()
    }

    /// A window 20 s before the close with 40 s of a 0.3% lead printed, and these books.
    fn setup(e: &mut Engine, up: (f64, f64), down: (f64, f64)) -> i64 {
        let close = OPEN + WINDOW_S;
        let now = close - 20;
        feed(e, now, close - 60);
        e.on_poly(&book_frame("UP", up.0, up.1, 100.0), now * NS);
        e.on_poly(&book_frame("DN", down.0, down.1, 100.0), now * NS);
        e.tick((OPEN + 5) * NS);
        now
    }

    fn fired(e: &mut Engine) -> Option<Value> {
        e.take_records().into_iter().find(|r| r["type"] == "eg_decision")
    }

    fn last_gate(e: &mut Engine, now: i64) -> Value {
        e.tick((OPEN + WINDOW_S + 5) * NS);
        let _ = now;
        e.take_records().into_iter().find(|r| r["type"] == "eg_close").map(|r| r["last_gate"].clone()).unwrap()
    }

    fn book_frame(token: &str, bid: f64, ask: f64, size: f64) -> String {
        json!({"event_type": "book", "asset_id": token,
               "bids": [{"price": format!("{bid}"), "size": format!("{size}")}],
               "asks": [{"price": format!("{ask}"), "size": format!("{size}")}]})
        .to_string()
    }

    /// Ticks from 400 s before the open to `upto`, alternating ±1 bp around
    /// 100 before `lead_from` and at 100.3 after it.
    fn feed(e: &mut Engine, upto: i64, lead_from: i64) {
        for t in OPEN - 400..=upto {
            let px = if t >= lead_from { 100.3 } else if t % 2 == 0 { 100.01 } else { 99.99 };
            e.on_tick(0, t, px, t * NS);
        }
    }

    fn engine() -> Engine {
        let mut e = Engine::new(cfg(), Persisted::default());
        e.set_window(window(), OPEN * NS);
        e
    }

    #[test]
    fn fires_on_a_printed_lead_and_fills_on_paper() {
        let mut e = engine();
        let close = OPEN + WINDOW_S;
        let now = close - 20;
        feed(&mut e, now, close - 60);
        e.on_poly(&book_frame("UP", 0.80, 0.82, 100.0), now * NS);
        e.on_poly(&book_frame("DN", 0.17, 0.19, 100.0), now * NS);
        e.tick((OPEN + 5) * NS); // the opening average
        assert!(e.tick(now * NS).is_empty());
        let recs = e.take_records();
        let d = recs.iter().find(|r| r["type"] == "eg_decision").expect("a decision");
        assert_eq!(d["side"], "up");
        assert!(d["p_up"].as_f64().unwrap() > 0.99);
        assert_eq!(d["limit"].as_f64().unwrap(), 0.83);
        e.tick(now * NS + 300_000_000);
        let recs = e.take_records();
        let f = recs.iter().find(|r| r["type"] == "eg_fill").expect("a paper fill");
        assert_eq!(f["shares"].as_f64().unwrap(), 10.0);
        assert_eq!(e.p.positions.len(), 1);
        // One entry per window.
        e.tick(now * NS + 400_000_000);
        assert!(!e.take_records().iter().any(|r| r["type"] == "eg_decision"));
    }

    #[test]
    fn the_study_sizes_every_rule_and_hedges_at_the_decision_and_at_the_fill() {
        let mut e = engine();
        let close = OPEN + WINDOW_S;
        let now = close - 20;
        feed(&mut e, now, close - 60);
        e.on_poly(&book_frame("UP", 0.80, 0.82, 100.0), now * NS);
        e.on_poly(&book_frame("DN", 0.17, 0.19, 100.0), now * NS);
        // At the decision Kalshi's No costs 0.10 (Yes bid 0.90): an Up share locks ~6.7¢.
        e.on_kalshi(&kalshi_frame(0.90, 0.92), now * NS);
        e.tick((OPEN + 5) * NS);
        e.tick(now * NS);
        assert!(e.take_records().iter().any(|r| r["type"] == "eg_decision"));
        // By the fill Kalshi has moved: No costs 0.16, which locks under 1¢.
        e.on_kalshi(&kalshi_frame(0.84, 0.86), now * NS + 200_000_000);
        e.tick(now * NS + 300_000_000);
        let recs = e.take_records();
        // The shadow rules fire on the same window: each has its own study fill.
        assert!(recs.iter().filter(|r| r["type"] == "st_fill").count() > 1);
        let st = recs.iter().find(|r| r["type"] == "st_fill" && r["strat"] == "endgame").expect("a study fill");
        let flat = &st["rules"]["flat"];
        assert_eq!(flat["shares"].as_f64().unwrap(), 10.0);
        assert_eq!(flat["dec"]["got"].as_f64().unwrap(), 10.0);
        assert!(flat["dec_lock"].as_f64().unwrap() > 0.05);
        assert_eq!(flat["fill"]["got"].as_f64().unwrap(), 0.0);
        assert!(flat["fill_lock"].is_null());
        // Kelly rules: the $50 trade cap at ~0.827 all-in → ~60 shares, within the 100 offered.
        let c = st["c"].as_f64().unwrap();
        let kq = &st["rules"]["kelly_q"];
        assert!((kq["shares"].as_f64().unwrap() - 50.0 / c).abs() < 1e-3, "{kq}");
        assert!(kq["target"].as_f64().unwrap() > 200.0);
        // $5 flat stake → ~6 shares.
        assert!((st["rules"]["usd_flat"]["shares"].as_f64().unwrap() - 5.0 / c).abs() < 1e-3);
        assert!(e.p.study.iter().any(|p| p.strat == "endgame"));
        // The traded fill is untouched by the study.
        assert_eq!(recs.iter().find(|r| r["type"] == "eg_fill").unwrap()["shares"].as_f64().unwrap(), 10.0);
        // Both venues say Up: the Polymarket leg wins, the Kalshi leg loses its cost.
        e.on_resolved("BTC", OPEN, "yes", Some("yes"), (close + 30) * NS);
        let recs = e.take_records();
        let s = recs.iter().find(|r| r["type"] == "st_settle" && r["strat"] == "endgame").expect("a study settle");
        assert_eq!(s["kalshi_outcome"], "yes");
        let flat = &s["rules"]["flat"];
        let pnl = flat["pnl"].as_f64().unwrap();
        let k_cost = flat["dec"]["k_cost"].as_f64().unwrap();
        assert!((flat["dec"]["pnl"].as_f64().unwrap() - (pnl - k_cost)).abs() < 1e-3);
        assert!(k_cost > 1.0 && k_cost < 1.1); // 10 × 0.10 + a cent of fee
        assert!((flat["fill"]["pnl"].as_f64().unwrap() - pnl).abs() < 1e-9); // nothing hedged at the fill
        assert!(e.p.study.is_empty());
        assert_eq!(e.p.study_cal["endgame"].n, 1);
    }

    #[test]
    fn the_study_can_be_turned_off() {
        let mut e = Engine::new(cfg_with(&[("PK_EG_STUDY", "no")]), Persisted::default());
        e.set_window(window(), OPEN * NS);
        let now = setup(&mut e, (0.80, 0.82), (0.17, 0.19));
        e.tick(now * NS);
        e.tick(now * NS + 300_000_000);
        let recs = e.take_records();
        assert!(recs.iter().any(|r| r["type"] == "eg_fill"));
        assert!(!recs.iter().any(|r| r["type"] == "st_fill"));
    }

    #[test]
    fn settles_on_polymarket_and_measures_agreement() {
        let mut e = engine();
        let close = OPEN + WINDOW_S;
        let now = close - 20;
        feed(&mut e, now, close - 60);
        e.on_poly(&book_frame("UP", 0.80, 0.82, 100.0), now * NS);
        e.on_poly(&book_frame("DN", 0.17, 0.19, 100.0), now * NS);
        e.tick((OPEN + 5) * NS);
        e.tick(now * NS);
        e.tick(now * NS + 300_000_000);
        for t in now + 1..close + 5 {
            e.on_tick(0, t, 100.3, t * NS);
        }
        e.tick((close + 5) * NS);
        let recs = e.take_records();
        let c = recs.iter().find(|r| r["type"] == "eg_close").expect("close");
        assert_eq!(c["ours"], "yes");
        assert_eq!(e.to_resolve(close + 30).len(), 1);
        let acts = e.on_resolved("BTC", OPEN, "yes", None, (close + 30) * NS);
        assert!(acts.is_empty()); // paper never redeems
        let recs = e.take_records();
        let s = recs.iter().find(|r| r["type"] == "eg_settle").unwrap();
        let pnl = s["pnl"].as_f64().unwrap();
        // 10 × (1 − 0.82) − fee(0.82) × 10
        let want = 10.0 * 0.18 - 10.0 * 0.05 * 0.82 * 0.18;
        assert!((pnl - want).abs() < 1e-3, "{pnl} vs {want}");
        assert_eq!(recs.iter().find(|r| r["type"] == "eg_resolution").unwrap()["agree"], true);
        assert!(e.to_resolve(close + 60).is_empty());
    }

    #[test]
    fn no_edge_no_entry() {
        let mut e = engine();
        let close = OPEN + WINDOW_S;
        let now = close - 20;
        feed(&mut e, now, close - 60);
        // The book already prices the lead.
        e.on_poly(&book_frame("UP", 0.98, 0.99, 100.0), now * NS);
        e.on_poly(&book_frame("DN", 0.01, 0.02, 100.0), now * NS);
        e.tick((OPEN + 5) * NS);
        e.tick(now * NS);
        let recs = e.take_records();
        assert!(!recs.iter().any(|r| r["type"] == "eg_decision"));
    }

    #[test]
    fn a_stale_price_blocks() {
        let mut e = engine();
        let close = OPEN + WINDOW_S;
        let now = close - 20;
        feed(&mut e, now - 10, close - 60); // newest tick 10 s old
        e.on_poly(&book_frame("UP", 0.80, 0.82, 100.0), now * NS);
        e.on_poly(&book_frame("DN", 0.17, 0.19, 100.0), now * NS);
        e.tick((OPEN + 5) * NS);
        e.tick(now * NS);
        assert!(!e.take_records().iter().any(|r| r["type"] == "eg_decision"));
    }

    #[test]
    fn paper_fill_uses_the_book_after_the_delay() {
        let mut e = engine();
        let close = OPEN + WINDOW_S;
        let now = close - 20;
        feed(&mut e, now, close - 60);
        e.on_poly(&book_frame("UP", 0.80, 0.82, 100.0), now * NS);
        e.on_poly(&book_frame("DN", 0.17, 0.19, 100.0), now * NS);
        e.tick((OPEN + 5) * NS);
        e.tick(now * NS);
        // A maker reprices during the delay: the ask moves past the limit.
        e.on_poly(&book_frame("UP", 0.90, 0.95, 100.0), now * NS + 100_000_000);
        e.tick(now * NS + 300_000_000);
        let recs = e.take_records();
        assert!(recs.iter().any(|r| r["type"] == "eg_no_fill"));
        assert!(e.p.positions.is_empty());
    }

    #[test]
    fn halt_latches_and_ack_clears() {
        let mut e = Engine::new(cfg_with(&[("PK_EG_ENFORCE_HALT", "yes")]), Persisted::default());
        e.set_window(window(), OPEN * NS);
        let close = OPEN + WINDOW_S;
        e.p.positions.push(Position {
            id: 1, asset: "BTC".into(), open: OPEN, up: true, token: "UP".into(), condition_id: "0xC".into(),
            shares: 30.0, usd: 24.0, fee: 0.2, entry_ns: 0, live: false, outcome: None, pnl: None,
            redeemed: false, redeem_tries: 0, epoch: "2".into(), hedge: None, pnl_pm: None,
        });
        let t = (close + 30) * NS;
        e.on_resolved("BTC", OPEN, "no", None, t);
        assert!(e.halted(t));
        e.ack(t);
        assert!(!e.halted(t));
        assert!(e.take_records().iter().any(|r| r["type"] == "eg_halt"));
    }

    #[test]
    fn live_mode_asks_the_runtime() {
        let mut v = HashMap::new();
        for (k, val) in [("PK_EG_ASSETS", "BTC"), ("PK_EG_SIGMA_MIN_N", "30"), ("PK_EG_MODE", "live"),
                         ("PK_EG_LIVE_CONFIRM", "yes"), ("POLY_PRIVATE_KEY", "0x1"), ("POLY_FUNDER", "0x2"),
                         ("POLY_RELAYER_API_KEY", "k"), ("PK_EG_KALSHI_FILTER", "no"), ("PK_EG_MAX_PX", "0.97"),
                         ("PK_EG_MAX_EDGE", "0.9"), ("PK_EG_KG", "no"), ("PK_EG_HEDGE", "no")] {
            v.insert(k.to_string(), val.to_string());
        }
        let mut e = Engine::new(Config::from_vars(v).unwrap(), Persisted::default());
        e.set_window(window(), OPEN * NS);
        let close = OPEN + WINDOW_S;
        let now = close - 20;
        feed(&mut e, now, close - 60);
        e.on_poly(&book_frame("UP", 0.80, 0.82, 100.0), now * NS);
        e.on_poly(&book_frame("DN", 0.17, 0.19, 100.0), now * NS);
        e.tick((OPEN + 5) * NS);
        let acts = e.tick(now * NS);
        let Some(Action::Enter { id, limit, .. }) = acts.first().cloned() else { panic!("{acts:?}") };
        assert_eq!(limit, 0.83);
        e.on_live(id, LiveResult { shares: 10.0, usd: 8.2, ..Default::default() }, now * NS + 200_000_000);
        assert_eq!(e.p.positions.len(), 1);
        assert!(e.p.positions[0].live);
        for t in now + 1..close + 5 {
            e.on_tick(0, t, 100.3, t * NS);
        }
        let acts = e.on_resolved("BTC", OPEN, "yes", None, (close + 30) * NS);
        assert_eq!(acts, vec![Action::Redeem { condition_id: "0xC".into() }]);
        assert_eq!(e.redeem_due(), vec!["0xC".to_string()]);
        e.on_redeemed("0xC", Ok("0xtx".into()), (close + 40) * NS);
        assert!(e.redeem_due().is_empty());
    }

    // --- epoch 2 ------------------------------------------------------------

    fn epoch2(extra: &[(&str, &str)]) -> Engine {
        let mut v: Vec<(&str, &str)> = vec![("PK_EG_MAX_PX", "0.97"), ("PK_EG_MAX_EDGE", "0.12"), ("PK_EG_SD_MULT_EARLY", "1.5")];
        v.extend_from_slice(extra);
        let mut e = Engine::new(cfg_with(&v), Persisted::default());
        e.set_window(window(), OPEN * NS);
        e
    }

    #[test]
    fn an_edge_over_the_band_is_model_error() {
        let mut e = epoch2(&[]);
        let now = setup(&mut e, (0.80, 0.82), (0.17, 0.19)); // P(up) ≈ 1: edge ≈ 0.17
        e.tick(now * NS);
        assert!(fired(&mut e).is_none());
        assert_eq!(last_gate(&mut e, now), "edge_too_big");
    }

    #[test]
    fn an_edge_in_the_band_fires() {
        let mut e = epoch2(&[]);
        let now = setup(&mut e, (0.89, 0.90), (0.09, 0.10)); // edge ≈ 0.095
        e.tick(now * NS);
        let d = fired(&mut e).expect("fires in the band");
        assert_eq!(d["side"], "up");
        assert_eq!(d["epoch"], "4");
        assert_eq!(d["trigger"], "tick");
    }

    #[test]
    fn asks_over_the_cap_are_skipped() {
        let mut e = epoch2(&[("PK_EG_MAX_PX", "0.70")]);
        let now = setup(&mut e, (0.89, 0.90), (0.09, 0.10));
        e.tick(now * NS);
        // Up (0.90) is over the cap; Down (0.10) is in range but has no edge.
        assert!(fired(&mut e).is_none());
        assert_eq!(last_gate(&mut e, now), "edge");
    }

    #[test]
    fn kalshi_must_agree() {
        let opts = [("PK_EG_KALSHI_FILTER", "yes"), ("KALSHI_API_KEY_ID", "kid"), ("KALSHI_PRIVATE_KEY_PATH", "/k")];
        // No Kalshi book: no entry.
        let mut e = epoch2(&opts);
        let now = setup(&mut e, (0.89, 0.90), (0.09, 0.10));
        e.tick(now * NS);
        assert!(fired(&mut e).is_none());
        assert_eq!(last_gate(&mut e, now), "no_kalshi");
        // Kalshi says Up at 0.85: under the 0.90 ask, it disagrees.
        let mut e = epoch2(&opts);
        let now = setup(&mut e, (0.89, 0.90), (0.09, 0.10));
        e.on_kalshi(&kalshi_frame(0.84, 0.86), now * NS);
        e.tick(now * NS);
        assert!(fired(&mut e).is_none());
        assert_eq!(last_gate(&mut e, now), "kalshi_disagrees");
        // Kalshi says Up at 0.95: it agrees.
        let mut e = epoch2(&opts);
        let now = setup(&mut e, (0.89, 0.90), (0.09, 0.10));
        e.on_kalshi(&kalshi_frame(0.94, 0.96), now * NS);
        e.tick(now * NS);
        let d = fired(&mut e).expect("fires with Kalshi agreeing");
        assert_eq!(d["kalshi_mid"].as_f64().unwrap(), 0.95);
        assert!(d["kalshi_margin"].as_f64().unwrap() > 0.0);
    }

    #[test]
    fn kalshi_deltas_move_the_book() {
        let mut e = epoch2(&[]);
        e.on_kalshi(&kalshi_frame(0.40, 0.45), OPEN * NS);
        e.on_kalshi(r#"{"type":"orderbook_delta","sid":1,"seq":2,"msg":{"market_ticker":"KX","price_dollars":"0.4200","delta_fp":"50.00","side":"yes"}}"#, OPEN * NS + 1);
        let q = e.kalshi_quote(0, OPEN, OPEN * NS + 2).unwrap();
        assert_eq!((q.bid, q.ask), (0.42, 0.45));
        e.on_kalshi(r#"{"type":"orderbook_delta","sid":1,"seq":3,"msg":{"market_ticker":"KX","price_dollars":"0.4200","delta_fp":"-50.00","side":"yes"}}"#, OPEN * NS + 3);
        assert_eq!(e.kalshi_quote(0, OPEN, OPEN * NS + 4).unwrap().bid, 0.40);
        e.invalidate_kalshi();
        assert!(e.kalshi_quote(0, OPEN, OPEN * NS + 5).is_none());
    }

    #[test]
    fn the_sd_widens_outside_the_last_30_s() {
        let mut e = epoch2(&[]);
        let close = OPEN + WINDOW_S;
        feed(&mut e, close - 45, close - 60);
        e.tick((OPEN + 5) * NS);
        let (_, _, _, m45) = e.model(0, OPEN, (close - 45) * NS).unwrap();
        assert_eq!(m45, 1.5);
        for t in close - 44..=close - 20 {
            e.on_tick(0, t, 100.3, t * NS);
        }
        let (_, _, _, m20) = e.model(0, OPEN, (close - 20) * NS).unwrap();
        assert_eq!(m20, 1.0);
    }

    fn cb(px: f64) -> String {
        format!(r#"{{"type":"ticker","product_id":"BTC-USD","best_bid":"{:.4}","best_ask":"{:.4}"}}"#, px - 0.01, px + 0.01)
    }

    fn bn(px: f64) -> String {
        format!(r#"{{"s":"BTCUSDT","b":"{:.4}","a":"{:.4}"}}"#, px - 0.01, px + 0.01)
    }

    #[test]
    fn spot_is_the_price_coinbase_first_binance_scaled() {
        let mut e = epoch2(&[]);
        let t0 = (OPEN + 100) * NS;
        // Both fresh: Coinbase sets the price; the basis learns 100 / 100.1.
        assert_eq!(e.on_spot_frame("bn", &bn(100.1), t0), Some(0));
        assert_eq!(e.series[0].last().unwrap(), (OPEN + 100, 100.1 * 1.0)); // Binance alone at first, unscaled
        assert_eq!(e.on_spot_frame("cb", &cb(100.0), t0 + 1), Some(0));
        assert_eq!(e.series[0].last().unwrap().1, 100.0);
        assert_eq!(e.price_src[0], "cb");
        e.on_spot_frame("bn", &bn(100.1), t0 + 2);
        let basis = e.basis[0][1].unwrap();
        assert!((basis - 100.0 / 100.1).abs() < 1e-9);
        // Coinbase goes quiet for 4 s: Binance at 100.2 reads as 100.2 × basis.
        let t1 = t0 + 4 * NS + 3;
        e.on_spot_frame("bn", &bn(100.2), t1);
        let (sec, px) = e.series[0].last().unwrap();
        assert_eq!(sec, OPEN + 104);
        assert!((px - 100.2 * basis).abs() < 1e-9);
        assert_eq!(e.price_src[0], "bn");
        // Unknown coins and bad frames set nothing.
        assert_eq!(e.on_spot_frame("cb", r#"{"type":"ticker","product_id":"FOO-USD","best_bid":"1","best_ask":"1.1"}"#, t1), None);
        assert_eq!(e.on_spot_frame("bn", r#"{"s":"BTCUSDT","b":"0","a":"1"}"#, t1), None);
        // The grid line carries both venues and the source.
        e.grid(0, OPEN, 45.0, t1);
        let g = e.take_records().into_iter().find(|r| r["type"] == "eg_sec").unwrap();
        assert_eq!(g["spot"]["src"], "bn");
        assert!(g["spot"]["cb"]["mid"].as_f64().is_some());
    }

    #[test]
    fn a_quiet_coin_carries_its_quote_while_its_venue_is_alive() {
        let mut e = epoch2(&[]);
        let t0 = (OPEN + 100) * NS;
        e.on_spot_frame("cb", &cb(100.0), t0);
        // 10 quiet seconds for this coin; Coinbase keeps talking about another coin.
        for k in 1..=10 {
            let t = t0 + k * NS + 50_000_000;
            e.on_spot_frame("cb", r#"{"type":"ticker","product_id":"FOO-USD","best_bid":"1","best_ask":"1.1"}"#, t);
            e.venue_last_ns[0] = t; // FOO is no asset of ours, so mark the venue by hand
            e.tick(t);
        }
        assert_eq!(e.series[0].sum_between(OPEN + 100, OPEN + 110), (11, 1100.0));
        assert_eq!(e.series[0].last_arrival_ns, t0 + 10 * NS + 50_000_000);
        // A frame later in a carried second overwrites it.
        e.on_spot_frame("cb", &cb(101.0), t0 + 10 * NS + 500_000_000);
        assert_eq!(e.series[0].last().unwrap(), (OPEN + 110, 101.0));
        // The venue goes silent: nothing is carried, the price goes stale.
        e.tick(t0 + 20 * NS);
        assert_eq!(e.series[0].last().unwrap().0, OPEN + 110);
        // Alive but the coin quiet for over 60 s: not carried either.
        let late = t0 + 80 * NS;
        e.venue_last_ns[0] = late;
        e.tick(late);
        assert_eq!(e.series[0].last().unwrap().0, OPEN + 110);
    }

    /// A paper kg engine (the spot-lead shadow on) at OPEN + 300 s: 400 s of
    /// Coinbase and Binance quotes around 100 (σ warmed), the opening average
    /// set, Kalshi's book 0.52/0.54 anchored on that spot, books UP 0.52/0.53
    /// and DN 0.46/0.48. Returns the engine and `now` (ns).
    fn sl_engine(extra: &[(&str, &str)]) -> (Engine, i64) {
        let mut v = vec![("PK_EG_KG", "yes"), ("KALSHI_API_KEY_ID", "kid"), ("KALSHI_PRIVATE_KEY_PATH", "/k"), ("PK_EG_STUDY", "no")];
        v.extend_from_slice(extra);
        let mut e = Engine::new(cfg_with(&v), Persisted::default());
        e.set_window(window(), OPEN * NS);
        let now_s = OPEN + 300;
        for t in OPEN - 400..now_s {
            let px = if t % 2 == 0 { 100.01 } else { 99.99 };
            e.on_spot_frame("cb", &cb(px), t * NS + 100_000_000);
            e.on_spot_frame("bn", &bn(px), t * NS + 100_000_000);
            if t == OPEN + 5 {
                e.tick(t * NS + 200_000_000);
            }
        }
        let now = now_s * NS;
        e.on_spot_frame("cb", &cb(100.0), now);
        e.on_spot_frame("bn", &bn(100.0), now);
        e.on_kalshi(&kalshi_frame(0.52, 0.54), now);
        e.on_poly(&book_frame("UP", 0.52, 0.53, 100.0), now);
        e.on_poly(&book_frame("DN", 0.46, 0.48, 100.0), now);
        let _ = e.take_records();
        (e, now)
    }

    const SL_LIVE_KV: [(&str, &str); 9] = [
        ("PK_EG_KG_LIVE", "yes"), ("PK_EG_KG_LIVE_CONFIRM", "yes"), ("POLY_PRIVATE_KEY", "0xabc"), ("POLY_FUNDER", "0xdef"),
        ("POLY_SIGNATURE_TYPE", "3"), ("PK_EG_KG_HEDGE", "no"), ("PK_EG_KG_LIVE_EXIT", "yes"), ("PK_EG_KG_EXIT_MS", "5000"),
        ("PK_EG_SL_LIVE", "yes"),
    ];

    /// The live spot-lead engine, its decision fired (Binance +15 bp): (engine, decision ns, the live entry).
    fn sl_live_fired(extra: &[(&str, &str)]) -> (Engine, i64, Action) {
        let mut kv = SL_LIVE_KV.to_vec();
        kv.extend_from_slice(extra);
        let (mut e, now) = sl_engine(&kv);
        let t = now + 200_000_000;
        e.on_spot_frame("bn", &bn(100.15), t);
        e.evaluate_sl(0, t);
        let acts = e.take_kg_actions();
        assert_eq!(acts.len(), 1, "{acts:?}");
        (e, t, acts[0].clone())
    }

    #[test]
    fn live_spot_lead_sends_beside_its_paper_twin_and_books_apart_from_kg() {
        let (mut e, t, act) = sl_live_fired(&[]);
        let Action::KgEnter { id, limit, shares, .. } = act else { panic!("{act:?}") };
        assert_eq!(shares, floor_to_2(5.0 / limit), "$5 a trade");
        assert!(e.kg_pending.iter().any(|o| format!("{o:?}").contains("variant: \"sl\"")), "the paper twin");
        assert!((e.sl_open_cost() - limit * shares).abs() < 1e-9);
        assert_eq!(e.kg_open_cost(), 0.0, "kg's cap is its own");
        let d = &kinds(&e.take_records(), "sl_decision")[0];
        assert_eq!(d["live"]["sent"], true);
        // The fill: an sl record with mode live, never a kg one.
        e.on_kg_live(id, LiveResult { shares, usd: shares * 0.53, ..Default::default() }, t + 300_000_000);
        let recs = e.take_records();
        let f = &kinds(&recs, "sl_fill")[0];
        assert_eq!((f["mode"].as_str(), f["variant"].as_str()), (Some("live"), Some("slL")));
        assert!(kinds(&recs, "kg_fill").is_empty());
        // Sold at 5 s, at a loss: booked to the spot lead's day, not kg's.
        e.fills_due(t + 300_000_000 + 5 * NS);
        let acts = e.take_kg_actions();
        let Action::KgExit { id: xid, .. } = acts.iter().find(|a| matches!(a, Action::KgExit { .. })).cloned().expect("an exit") else {
            unreachable!()
        };
        assert_eq!(xid, id);
        assert_eq!(kinds(&e.take_records(), "sl_live_exit_sent").len(), 1);
        e.on_kg_exit(id, LiveResult { shares, usd: shares * 0.45, tries: 1, ..Default::default() }, t + 6 * NS);
        assert_eq!(kinds(&e.take_records(), "sl_live_exit").len(), 1);
        assert!(e.p.sl_realized.values().sum::<f64>() < 0.0);
        assert!(e.p.kg_realized.is_empty());
        assert!(e.sl_open_cost().abs() < 1e-9);
        e.on_resolved("BTC", OPEN, "no", Some("no"), (OPEN + WINDOW_S + 60) * NS);
        let recs = e.take_records();
        assert!(kinds(&recs, "sl_settle").iter().any(|s| s["live"] == true && s["variant"] == "slL"));
    }

    fn floor_to_2(x: f64) -> f64 {
        ((x * 100.0) + 1e-9).floor() / 100.0
    }

    #[test]
    fn the_spot_lead_day_loss_stops_it_alone_and_an_order_error_halt_stops_both() {
        let (mut e, t, act) = sl_live_fired(&[("PK_EG_SL_DAY_LOSS_USD", "0.1")]);
        let Action::KgEnter { id, shares, .. } = act else { panic!() };
        e.on_kg_live(id, LiveResult { shares, usd: shares * 0.53, ..Default::default() }, t + 300_000_000);
        e.fills_due(t + 300_000_000 + 5 * NS);
        let _ = e.take_kg_actions();
        e.on_kg_exit(id, LiveResult { shares, usd: shares * 0.40, tries: 1, ..Default::default() }, t + 6 * NS);
        assert!(e.sl_halted(t + 7 * NS) && !e.kg_halted(t + 7 * NS), "its own day loss");
        assert!(kinds(&e.take_records(), "sl_halt").len() == 1);
        // The next UTC day it trades again; ACK clears it now.
        assert!(!e.sl_halted(t + 2 * 86_400 * NS));
        e.ack(t + 7 * NS);
        assert!(!e.sl_halted(t + 7 * NS));
        // A kg day loss leaves it trading; an order-error (sticky) halt stops both.
        e.kg_halt("day loss".into(), false, t + 8 * NS);
        assert!(e.kg_halted(t + 8 * NS) && !e.sl_halted(t + 8 * NS));
        e.p.kg_halt = None;
        e.kg_halt("polymarket: 3 errors in a row".into(), true, t + 9 * NS);
        assert!(e.kg_halted(t + 9 * NS) && e.sl_halted(t + 9 * NS));
    }

    #[test]
    fn the_spot_lead_live_caps_its_open_cost() {
        let (e, _, _) = sl_live_fired(&[("PK_EG_SL_MAX_OPEN_COST_USD", "5")]);
        assert!(e.sl_open_cost() <= 5.0 + 1e-9);
        // A second coin-window would not fit under $5 with one order in flight.
        let (mut e2, now) = sl_engine(&[&SL_LIVE_KV[..], &[("PK_EG_SL_MAX_OPEN_COST_USD", "5"), ("PK_EG_SL_TRADE_USD", "5")]].concat());
        e2.kg_inflight = e.kg_inflight.clone();
        e2.on_spot_frame("bn", &bn(100.15), now + 200_000_000);
        e2.evaluate_sl(0, now + 200_000_000);
        assert!(e2.take_kg_actions().is_empty());
        assert_eq!(kinds(&e2.take_records(), "sl_decision")[0]["live"]["why"], "max_open_cost");
    }

    #[test]
    fn kraken_ticker_frames_move_every_coin_they_carry_and_back_up_the_price() {
        let mut e = Engine::new(cfg_with(&[("PK_EG_ASSETS", "BTC,ETH")]), Persisted::default());
        let t0 = (OPEN + 100) * NS;
        let kr = r#"{"channel":"ticker","type":"update","data":[{"symbol":"BTC/USD","bid":100.09,"ask":100.11},{"symbol":"ETH/USD","bid":9.99,"ask":10.01}]}"#;
        assert_eq!(e.on_spot_frames("kr", kr, t0), vec![0, 1]);
        assert!((e.spot[0][2].mid - 100.1).abs() < 1e-9 && (e.spot[1][2].mid - 10.0).abs() < 1e-9);
        assert!(e.on_spot_frames("kr", r#"{"channel":"heartbeat"}"#, t0).is_empty());
        // With Coinbase fresh, the basis learns Coinbase / Kraken; Coinbase sets the price.
        e.on_spot_frame("cb", &cb(100.0), t0 + 1);
        e.on_spot_frames("kr", kr, t0 + 2);
        assert!((e.basis[0][2].unwrap() - 100.0 / 100.1).abs() < 1e-9);
        assert_eq!(e.spot_price(0, t0 + 3).unwrap().1, "cb");
        // Coinbase quiet (> 3 s), Kraken still printing: Kraken × the basis.
        let t1 = t0 + 5 * NS;
        e.on_spot_frames("kr", kr, t1);
        let (px, src) = e.spot_price(0, t1).unwrap();
        assert_eq!(src, "kr");
        assert!((px - 100.1 * 100.0 / 100.1).abs() < 1e-6);
    }

    #[test]
    fn the_spot_lead_measures_on_the_configured_venue_and_journals_every_move() {
        let (mut e, now) = sl_engine(&[("PK_EG_SL_VENUES", "cb,bn")]);
        let t = now + 200_000_000;
        e.on_spot_frame("cb", &cb(100.15), t);
        e.on_spot_frame("bn", &bn(100.15), t);
        e.evaluate_sl(0, t);
        let d = &kinds(&e.take_records(), "sl_decision")[0];
        assert_eq!(d["venue"], "cb");
        assert!(d["moves"]["cb"]["bp"].as_f64().unwrap() > 14.0 && d["moves"]["bn"]["bp"].as_f64().unwrap() > 14.0);
    }

    fn sl_gate(e: &Engine) -> Option<&'static str> {
        e.wstate.get(&(0, OPEN)).and_then(|w| w.sl_gate)
    }

    #[test]
    fn the_spot_lead_shadow_buys_the_side_spot_moved_before_kalshi_did() {
        let (mut e, now) = sl_engine(&[]);
        // Binance jumps 15 bp; Kalshi (0.53 mid) and Polymarket (UP ask 0.53) have not moved.
        let t = now + 200_000_000;
        e.on_spot_frame("bn", &bn(100.15), t);
        e.evaluate_kg(0, t, "kalshi");
        e.evaluate_sl(0, t);
        let recs = e.take_records();
        assert!(kinds(&recs, "kg_decision").is_empty(), "Kalshi alone shows no edge");
        let d = &kinds(&recs, "sl_decision")[0];
        assert_eq!((d["side"].as_str(), d["venue"].as_str(), d["trigger"].as_str()), (Some("up"), Some("bn"), Some("spot")));
        let shift = d["shift"].as_f64().unwrap();
        assert!(shift > 0.07, "{d}");
        assert!((d["fair"].as_f64().unwrap() - (0.53 + shift)).abs() < 1e-5);
        assert!(d["kg_edge_now"].as_f64().unwrap() < 0.0 && d["edge"].as_f64().unwrap() >= 0.05);
        assert_eq!(d["ref_age_ms"], 200);
        assert!(e.kg_pending.iter().any(|o| format!("{o:?}").contains("variant: \"sl\"")));
        assert_eq!(e.kg_open_cost(), 0.0, "paper: outside the cap");
        // Once per window, and kg's flag untouched.
        e.on_spot_frame("bn", &bn(100.30), t + 100_000_000);
        e.evaluate_sl(0, t + 100_000_000);
        assert_eq!(sl_gate(&e), Some("entries_done"));
        assert!(!e.wstate[&(0, OPEN)].kg_entered);
    }

    #[test]
    fn the_spot_lead_shadow_waits_for_a_real_move_a_fresh_anchor_and_fresh_spot() {
        // No move, and a move under the minimum shift.
        for px in [100.0, 100.01] {
            let (mut e, now) = sl_engine(&[]);
            e.on_spot_frame("bn", &bn(px), now + 200_000_000);
            e.evaluate_sl(0, now + 200_000_000);
            assert_eq!(sl_gate(&e), Some("small_move"), "{px}");
        }
        // The Kalshi anchor older than allowed.
        let (mut e, now) = sl_engine(&[("PK_EG_SL_MAX_REF_AGE_MS", "100")]);
        e.on_spot_frame("bn", &bn(100.15), now + 200_000_000);
        e.evaluate_sl(0, now + 200_000_000);
        assert_eq!(sl_gate(&e), Some("kalshi_ref_old"));
        // No spot quote within the last second.
        let (mut e, now) = sl_engine(&[]);
        e.evaluate_sl(0, now + 1_500_000_000);
        assert_eq!(sl_gate(&e), Some("no_spot_ref"));
        // Off.
        let (mut e, now) = sl_engine(&[("PK_EG_SL", "no")]);
        e.on_spot_frame("bn", &bn(100.15), now + 200_000_000);
        e.evaluate_sl(0, now + 200_000_000);
        assert_eq!(sl_gate(&e), None);
    }

    #[test]
    fn spot_lead_fills_exits_and_settles_under_its_own_records() {
        let (mut e, now) = sl_engine(&[]);
        let t = now + 200_000_000;
        e.on_spot_frame("bn", &bn(100.15), t);
        e.evaluate_sl(0, t);
        // The paper fill 250 ms later, then the exits at 1, 2, 5 and 10 s.
        e.fills_due(t + 300_000_000);
        e.on_poly(&book_frame("UP", 0.60, 0.61, 100.0), t + 900_000_000);
        e.on_kalshi(&kalshi_frame(0.60, 0.62), t + 900_000_000);
        for s in 1..=11 {
            e.on_poly(&book_frame("UP", 0.60, 0.61, 100.0), t + s * NS);
            e.fills_due(t + s * NS + 300_000_000);
        }
        let recs = e.take_records();
        assert_eq!(kinds(&recs, "sl_fill").len(), 1);
        let x = kinds(&recs, "sl_exit");
        assert_eq!(x.len(), 4, "1/2/5/10 s");
        assert_eq!(x[0]["follow"]["k_mid"], 0.61);
        assert_eq!(x[0]["follow"]["ask_side"], 0.61);
        assert!(kinds(&recs, "kg_shadow_fill").is_empty() && kinds(&recs, "kg_fill").is_empty());
        e.on_resolved("BTC", OPEN, "yes", Some("yes"), (OPEN + WINDOW_S + 60) * NS);
        let recs = e.take_records();
        let s = &kinds(&recs, "sl_settle")[0];
        assert_eq!(s["variant"], "sl");
        assert!(kinds(&recs, "kg_shadow_settle").is_empty());
    }

    #[test]
    fn spot_frames_drive_a_decision() {
        let mut e = engine();
        let close = OPEN + WINDOW_S;
        let now = close - 20;
        // 400 s of quiet Coinbase prints around 100, then a 0.3% lead for the last 40 s.
        for t in OPEN - 400..=now {
            let px = if t >= close - 60 { 100.3 } else if t % 2 == 0 { 100.01 } else { 99.99 };
            e.on_spot_frame("cb", &cb(px), t * NS + 200_000_000);
        }
        e.on_poly(&book_frame("UP", 0.80, 0.82, 100.0), now * NS);
        e.on_poly(&book_frame("DN", 0.17, 0.19, 100.0), now * NS);
        e.tick((OPEN + 5) * NS);
        e.evaluate_now(0, now * NS + 300_000_000, "spot");
        let d = fired(&mut e).expect("a decision on spot prices");
        assert_eq!((d["side"].as_str(), d["trigger"].as_str(), d["price_src"].as_str()), (Some("up"), Some("spot"), Some("cb")));
    }

    fn hedged_engine() -> Engine {
        let mut e = Engine::new(
            cfg_with(&[("PK_EG_HEDGE", "yes"), ("KALSHI_API_KEY_ID", "kid"), ("KALSHI_PRIVATE_KEY_PATH", "/k"), ("PK_EG_STUDY", "no")]),
            Persisted::default(),
        );
        e.set_window(window(), OPEN * NS);
        e
    }

    #[test]
    fn the_paper_fill_is_hedged_on_kalshi_and_settles_on_both_venues() {
        for (kalshi, k_wins) in [("yes", false), ("no", true)] {
            let mut e = hedged_engine();
            let now = setup(&mut e, (0.80, 0.82), (0.17, 0.19));
            e.on_kalshi(&kalshi_frame(0.90, 0.92), now * NS); // No at 0.10: each Up share locks ~6.7¢
            e.tick(now * NS);
            e.tick(now * NS + 300_000_000);
            let recs = e.take_records();
            let f = recs.iter().find(|r| r["type"] == "eg_fill").expect("a fill");
            assert_eq!(f["hedge"]["got"].as_f64().unwrap(), 10.0, "{f}");
            assert!(f["hedge"]["lock"].as_f64().unwrap() > 0.05);
            let p = e.p.positions[0].clone();
            let h = p.hedge.unwrap();
            assert!((h.usd - 1.0).abs() < 1e-9 && (h.fee - 0.07).abs() < 1e-9); // 0.07 × 10 × 0.1 × 0.9 = 0.063 → 7¢
            // Open cost counts both legs.
            assert!((e.open_cost() - (p.usd + p.fee + h.usd + h.fee)).abs() < 1e-9);
            // Polymarket says Up. Without Kalshi's result the window waits…
            let close = OPEN + WINDOW_S;
            assert!(e.on_resolved("BTC", OPEN, "yes", None, (close + 60) * NS).is_empty());
            assert!(e.p.positions[0].outcome.is_none());
            // …then settles both legs on each venue's own result.
            e.on_resolved("BTC", OPEN, "yes", Some(kalshi), (close + 90) * NS);
            let s = e.take_records().into_iter().find(|r| r["type"] == "eg_settle").expect("a settle");
            let pm = 10.0 - p.usd - p.fee;
            let k = if k_wins { 10.0 } else { 0.0 } - h.usd - h.fee;
            assert!((s["pnl_pm"].as_f64().unwrap() - pm).abs() < 1e-3);
            assert!((s["k_pnl"].as_f64().unwrap() - k).abs() < 1e-3);
            assert!((s["pnl"].as_f64().unwrap() - (pm + k)).abs() < 1e-3);
            assert_eq!(s["kalshi_fallback"], false);
        }
    }

    #[test]
    fn a_hedged_window_falls_back_to_polymarket_after_the_wait() {
        let mut e = hedged_engine();
        let now = setup(&mut e, (0.80, 0.82), (0.17, 0.19));
        e.on_kalshi(&kalshi_frame(0.90, 0.92), now * NS);
        e.tick(now * NS);
        e.tick(now * NS + 300_000_000);
        e.take_records();
        let close = OPEN + WINDOW_S;
        e.on_resolved("BTC", OPEN, "yes", None, (close + KALSHI_WAIT_S + 1) * NS);
        let s = e.take_records().into_iter().find(|r| r["type"] == "eg_settle").expect("settles after the wait");
        assert_eq!(s["kalshi_fallback"], true);
        assert!(s["k_pnl"].as_f64().unwrap() < 0.0); // Up won on Polymarket: the No leg lost
    }

    #[test]
    fn no_kalshi_book_or_no_lock_means_no_hedge() {
        // No Kalshi book at the fill: filled, not hedged, settles at once.
        let mut e = hedged_engine();
        let now = setup(&mut e, (0.80, 0.82), (0.17, 0.19));
        e.tick(now * NS);
        e.tick(now * NS + 300_000_000);
        let f = e.take_records().into_iter().find(|r| r["type"] == "eg_fill").unwrap();
        assert_eq!(f["hedge"]["why"], "no_kalshi_book");
        e.on_resolved("BTC", OPEN, "yes", None, (OPEN + WINDOW_S + 30) * NS);
        assert!(e.p.positions[0].outcome.is_some());
        // Kalshi's No at 0.20 locks nothing at ~0.827 all-in: nothing bought.
        let mut e = hedged_engine();
        let now = setup(&mut e, (0.80, 0.82), (0.17, 0.19));
        e.on_kalshi(&kalshi_frame(0.80, 0.82), now * NS);
        e.tick(now * NS);
        e.tick(now * NS + 300_000_000);
        assert_eq!(e.p.positions[0].hedge.unwrap().got, 0.0);
    }

    #[test]
    fn tick_size_near_the_edges() {
        assert_eq!(tick_for(0.5), 0.01);
        assert_eq!(tick_for(0.97), 0.001);
        assert_eq!(tick_for(0.03), 0.001);
    }

    #[test]
    fn paper_loss_breach_is_record_only() {
        let mut e = engine();
        assert!(!e.cfg.enforce_halt);
        let close = OPEN + WINDOW_S;
        e.p.positions.push(Position {
            id: 1, asset: "BTC".into(), open: OPEN, up: true, token: "UP".into(), condition_id: "0xC".into(),
            shares: 30.0, usd: 24.0, fee: 0.2, entry_ns: 0, live: false, outcome: None, pnl: None,
            redeemed: false, redeem_tries: 0, epoch: "3".into(), hedge: None, pnl_pm: None,
        });
        let t = (close + 30) * NS;
        e.on_resolved("BTC", OPEN, "no", None, t);
        assert!(!e.halted(t));
        let h = e.take_records().into_iter().find(|r| r["type"] == "eg_halt").unwrap();
        assert_eq!(h["record_only"], true);
        // A halt persisted by an enforcing run does not stop a record-only one.
        e.p.halted_day = Some(day_of(t / NS));
        assert!(!e.halted(t));
    }

    #[test]
    fn a_silent_socket_or_a_frozen_book_blocks() {
        // The socket: nothing for 3 s.
        let mut e = epoch2(&[]);
        let now = setup(&mut e, (0.89, 0.90), (0.09, 0.10));
        e.tick(now * NS + 3_000_000_000);
        assert!(fired(&mut e).is_none());
        assert_eq!(last_gate(&mut e, now), "poly_silent");
        // The socket alive (another token), but these books unchanged for 11 s.
        let mut e = epoch2(&[]);
        let now = setup(&mut e, (0.89, 0.90), (0.09, 0.10));
        for k in 1..=11 {
            e.on_tick(0, now + k, 100.3, (now + k) * NS);
        }
        e.on_poly(&book_frame("OTHER", 0.5, 0.6, 1.0), now * NS + 11_000_000_000);
        e.tick(now * NS + 11_000_000_000);
        assert!(fired(&mut e).is_none());
        assert_eq!(last_gate(&mut e, now), "stale_book");
    }

    #[test]
    fn a_book_change_evaluates_at_once() {
        let mut e = epoch2(&[]);
        let now = setup(&mut e, (0.89, 0.90), (0.09, 0.10));
        let touched = e.on_poly(&book_frame("UP", 0.89, 0.90, 100.0), now * NS);
        assert_eq!(touched.into_iter().collect::<Vec<_>>(), vec![(0, OPEN)]);
        assert!(e.evaluate_now(0, now * NS, "book").is_none()); // paper: filled on the clock
        let d = fired(&mut e).expect("fires on the book change");
        assert_eq!(d["trigger"], "book");
        assert!(d["book_age_ms"].as_i64().unwrap() < 10);
        // Outside the entry period, nothing.
        assert!(e.evaluate_now(0, (OPEN + 100) * NS, "book").is_none());
    }

    #[test]
    fn shadow_rules_fire_fill_and_settle_apart_from_the_traded_rule() {
        let mut e = engine();
        let close = OPEN + WINDOW_S;
        let now = close - 20;
        feed(&mut e, now, close - 60);
        // Up: ask 0.93 (edge ≈ 6.6¢ at p ≈ 1), bid 0.70 (spread 23¢).
        e.on_poly(&book_frame("UP", 0.70, 0.93, 100.0), now * NS);
        e.on_poly(&book_frame("DN", 0.05, 0.30, 100.0), now * NS);
        e.tick((OPEN + 5) * NS);
        e.tick(now * NS);
        let recs = e.take_records();
        assert!(recs.iter().any(|r| r["type"] == "eg_decision"), "the traded rule fires");
        let mut rules: Vec<&str> =
            recs.iter().filter(|r| r["type"] == "eg_shadow_decision").map(|r| r["rule"].as_str().unwrap()).collect();
        rules.sort_unstable();
        // edge9: 6.6¢ < 9¢. spread10: 23¢ spread.
        assert_eq!(rules, ["fav40", "sd11"]);
        // Shadow orders do not count toward the open cost.
        assert!((e.open_cost() - 10.0 * 0.94).abs() < 1e-9, "{}", e.open_cost());
        e.tick(now * NS + 300_000_000);
        let recs = e.take_records();
        assert_eq!(recs.iter().filter(|r| r["type"] == "eg_shadow_fill").count(), 2);
        assert_eq!(e.p.positions.len(), 1);
        assert_eq!(e.p.shadows.len(), 2);
        // Once per window.
        e.tick(now * NS + 400_000_000);
        assert!(!e.take_records().iter().any(|r| r["type"] == "eg_shadow_decision"));
        e.on_resolved("BTC", OPEN, "yes", None, (close + 30) * NS);
        let recs = e.take_records();
        let settles: Vec<&Value> = recs.iter().filter(|r| r["type"] == "eg_shadow_settle").collect();
        assert_eq!(settles.len(), 2);
        assert!(settles.iter().all(|r| r["won"] == true && r["pnl"].as_f64().unwrap() > 0.0));
        assert!(e.p.shadows.is_empty());
        // Shadow P&L never reaches the realized book.
        let real: f64 = e.p.realized.values().sum();
        let s = recs.iter().find(|r| r["type"] == "eg_settle").unwrap();
        assert!((real - s["pnl"].as_f64().unwrap()).abs() < 1e-3); // the record is rounded to 4 dp
    }

    #[test]
    fn edge9_and_spread10_fire_on_a_wide_edge_and_a_tight_book() {
        let mut e = engine();
        let now = setup(&mut e, (0.80, 0.82), (0.17, 0.19));
        e.tick(now * NS);
        let mut rules: Vec<String> = e
            .take_records()
            .into_iter()
            .filter(|r| r["type"] == "eg_shadow_decision")
            .map(|r| r["rule"].as_str().unwrap().to_owned())
            .collect();
        rules.sort_unstable();
        assert_eq!(rules, ["edge9", "fav40", "sd11", "spread10"]);
    }

    fn kg_engine() -> Engine {
        let cfg = cfg_with(&[("PK_EG_KG", "yes"), ("KALSHI_API_KEY_ID", "kid"), ("KALSHI_PRIVATE_KEY_PATH", "/k.pem")]);
        let mut e = Engine::new(cfg, Persisted::default());
        e.set_window(window(), OPEN * NS);
        e
    }

    fn kinds(recs: &[Value], kind: &str) -> Vec<Value> {
        recs.iter().filter(|r| r["type"] == kind).cloned().collect()
    }

    #[test]
    fn kalshi_lead_buys_the_lagging_side_and_exits_into_the_bids() {
        let mut e = kg_engine();
        let t = (OPEN + 300) * NS;
        e.on_kalshi(&kalshi_frame(0.59, 0.61), t); // Up worth 0.60 on Kalshi
        e.on_poly(&book_frame("UP", 0.52, 0.53, 100.0), t);
        e.on_poly(&book_frame("DN", 0.46, 0.48, 100.0), t);
        e.evaluate_kg(0, t, "kalshi");
        let d = kinds(&e.take_records(), "kg_decision");
        assert_eq!(d.len(), 1);
        assert_eq!(d[0]["side"], "up");
        // 0.60 − 0.53 − 0.05 · 0.53 · 0.47 ≈ 0.0575
        assert!((d[0]["edge"].as_f64().unwrap() - 0.0575).abs() < 1e-3, "{}", d[0]);
        assert_eq!(d[0]["limit"].as_f64().unwrap(), 0.54);
        // Not the endgame rule's position or open cost.
        assert!(e.p.positions.is_empty());
        assert_eq!(e.open_cost(), 0.0);
        let fill_t = t + 250 * 1_000_000;
        e.tick(fill_t);
        let f = kinds(&e.take_records(), "kg_fill");
        assert_eq!(f[0]["shares"].as_f64().unwrap(), 10.0);
        // Polymarket catches up: the Up bid rises to 0.58.
        for k in 1..=10 {
            let tk = fill_t + k * NS;
            e.on_poly(&book_frame("UP", 0.58, 0.59, 100.0), tk - 1);
            e.tick(tk);
        }
        let ex = kinds(&e.take_records(), "kg_exit");
        assert_eq!(ex.iter().map(|x| x["delay_ms"].as_i64().unwrap()).collect::<Vec<_>>(), [1000, 2000, 5000, 10000]);
        let traded: Vec<&Value> = ex.iter().filter(|x| x["traded"] == true).collect();
        assert_eq!(traded.len(), 1);
        assert_eq!(traded[0]["delay_ms"], 2000);
        assert_eq!(traded[0]["sold"].as_f64().unwrap(), 10.0);
        // Once per coin-window.
        e.on_kalshi(&kalshi_frame(0.69, 0.71), fill_t + 11 * NS);
        e.evaluate_kg(0, fill_t + 11 * NS, "kalshi");
        assert!(kinds(&e.take_records(), "kg_decision").is_empty());
        // Down wins: the 2 s sale keeps its profit, holding loses the stake.
        e.on_resolved("BTC", OPEN, "no", None, (OPEN + WINDOW_S + 30) * NS);
        let st = kinds(&e.take_records(), "kg_settle");
        let cost = 10.0 * 0.53 + 10.0 * 0.05 * 0.53 * 0.47;
        let want = 10.0 * 0.58 - 10.0 * 0.05 * 0.58 * 0.42 - cost;
        assert!((st[0]["pnl"].as_f64().unwrap() - want).abs() < 1e-3, "{}", st[0]);
        assert!((st[0]["hold_pnl"].as_f64().unwrap() + cost).abs() < 1e-3);
        assert!(st[0]["exits"]["10000"]["pnl"].as_f64().is_some());
        assert!(e.p.kg.is_empty());
        assert!(e.p.realized.is_empty()); // the endgame rule's P&L is untouched
    }

    fn kg_sim_engine(extra: &[(&str, &str)]) -> Engine {
        let mut kv = vec![("PK_EG_KG", "yes"), ("KALSHI_API_KEY_ID", "kid"), ("KALSHI_PRIVATE_KEY_PATH", "/k.pem"),
                          ("PK_EG_EXEC", "sim"), ("POLY_PRIVATE_KEY", "0xabc"), ("POLY_FUNDER", "0xdef")];
        kv.extend_from_slice(extra);
        let mut e = Engine::new(cfg_with(&kv), Persisted::default());
        e.set_window(window(), OPEN * NS);
        // Both tokens are warmed at discovery (sim only).
        let warm = e.take_sign_requests();
        assert_eq!(warm.iter().map(|r| (r.strat, r.token.as_str())).collect::<Vec<_>>(), [("warm", "UP"), ("warm", "DN")]);
        e
    }

    #[test]
    fn sim_fill_lands_at_sign_plus_round_trip_plus_hold() {
        let mut e = kg_sim_engine(&[]);
        e.set_sim_latency(Some((3.0, 10)), Some((20.0, 10)));
        assert_eq!(e.fill_delay_ns(), 223 * 1_000_000);
        let t = (OPEN + 300) * NS;
        e.on_kalshi(&kalshi_frame(0.59, 0.61), t);
        e.on_poly(&book_frame("UP", 0.52, 0.53, 100.0), t);
        e.on_poly(&book_frame("DN", 0.46, 0.48, 100.0), t);
        e.evaluate_kg(0, t, "kalshi");
        let d = kinds(&e.take_records(), "kg_decision");
        assert_eq!(d[0]["lat"]["arrival_ms"].as_f64().unwrap(), 223.0);
        assert_eq!(d[0]["lat"]["mode"], "sim");
        // The decision's order is queued for signing, at the traded size.
        let signs = e.take_sign_requests();
        assert_eq!(signs.len(), 1);
        assert_eq!((signs[0].strat, signs[0].token.as_str(), signs[0].shares), ("kg", "UP", 10.0));
        assert_eq!(e.next_due_ns(), Some(t + 223 * 1_000_000));
        // Another buyer lifts the ask 240 ms after the decision: the sim
        // order (223 ms) is filled, the fixed-latency one (250 ms) is not.
        e.fills_due(t + 223 * 1_000_000);
        e.on_poly(&book_frame("UP", 0.58, 0.60, 100.0), t + 240 * 1_000_000);
        e.fills_due(t + 250 * 1_000_000);
        let recs = e.take_records();
        assert_eq!(kinds(&recs, "kg_fill")[0]["shares"].as_f64().unwrap(), 10.0);
        let r = kinds(&recs, "kg_ref_fill");
        assert_eq!(r[0]["shares"].as_f64().unwrap(), 0.0);
        assert_eq!(r[0]["held_ms"], 250);
    }

    #[test]
    fn ask3_shadow_fills_when_the_ask_moves_two_cents_and_stays_out_of_the_cap() {
        let mut e = kg_sim_engine(&[]);
        e.set_sim_latency(Some((3.0, 10)), Some((20.0, 10)));
        let t = (OPEN + 300) * NS;
        e.on_kalshi(&kalshi_frame(0.59, 0.61), t);
        e.on_poly(&book_frame("UP", 0.52, 0.53, 100.0), t);
        e.on_poly(&book_frame("DN", 0.46, 0.48, 100.0), t);
        e.evaluate_kg(0, t, "kalshi");
        let d = kinds(&e.take_records(), "kg_decision");
        let (limit, shadow) = (d[0]["limit"].as_f64().unwrap(), d[0]["shadow"]["limit"].as_f64().unwrap());
        assert!((limit - 0.54).abs() < 1e-9, "{limit}");
        assert!((shadow - 0.56).abs() < 1e-9, "{shadow}");
        // Only the traded order reserves open cost.
        assert!((e.kg_open_cost() - 0.54 * 10.0).abs() < 1e-9);
        // The ask moves 2c before arrival: the traded order misses, the shadow fills.
        e.on_poly(&book_frame("UP", 0.54, 0.55, 100.0), t + 100 * 1_000_000);
        e.fills_due(t + 223 * 1_000_000);
        let recs = e.take_records();
        assert_eq!(kinds(&recs, "kg_no_fill").len(), 1);
        assert!(kinds(&recs, "kg_fill").is_empty());
        let f = kinds(&recs, "kg_shadow_fill");
        assert_eq!(f[0]["shares"].as_f64().unwrap(), 10.0);
        assert_eq!(f[0]["variant"], "ask3");
        assert_eq!(e.p.kg.len(), 1);
        assert_eq!(e.kg_open_cost(), 0.0);
        // Its exits and settlement are journaled as the shadow's.
        e.fills_due(t + 223 * 1_000_000 + 11 * NS);
        let recs = e.take_records();
        assert!(!kinds(&recs, "kg_shadow_exit").is_empty());
        assert!(kinds(&recs, "kg_exit").is_empty());
        e.kg_resolved("BTC", OPEN, "yes", None, t + 20 * 60 * NS);
        let st = kinds(&e.take_records(), "kg_shadow_settle");
        assert_eq!(st.len(), 1);
        assert!(e.p.kg.is_empty());
    }

    fn kg_live_engine(extra: &[(&str, &str)]) -> Engine {
        let mut kv = vec![("PK_EG_KG", "yes"), ("KALSHI_API_KEY_ID", "kid"), ("KALSHI_PRIVATE_KEY_PATH", "/k.pem"),
                          ("PK_EG_KG_LIVE", "yes"), ("PK_EG_KG_LIVE_CONFIRM", "yes"), ("POLY_PRIVATE_KEY", "0xabc"),
                          ("POLY_FUNDER", "0xdef"), ("POLY_SIGNATURE_TYPE", "3"), ("KALSHI_TRADE_KEY_ID", "tk"),
                          ("KALSHI_TRADE_KEY_PATH", "/t.pem"), ("PK_EG_KG_MAX_OPEN_COST_USD", "25")];
        kv.extend_from_slice(extra);
        let mut e = Engine::new(cfg_with(&kv), Persisted::default());
        e.set_window(window(), OPEN * NS);
        e
    }

    #[test]
    fn kg_live_sends_a_capped_entry_hedges_its_fill_on_kalshi_and_settles_both_legs() {
        let mut e = kg_live_engine(&[]);
        let t = (OPEN + 300) * NS;
        e.on_kalshi(&kalshi_frame(0.59, 0.61), t);
        e.on_poly(&book_frame("UP", 0.52, 0.53, 100.0), t);
        e.on_poly(&book_frame("DN", 0.46, 0.48, 100.0), t);
        e.evaluate_kg(0, t, "kalshi");
        assert_eq!(kinds(&e.take_records(), "kg_decision")[0]["mode"], "live");
        // $5 for both legs: limit 0.54 + No at 0.41 = 0.95 a share → 5.26 shares; nothing paper.
        let acts = e.take_kg_actions();
        let Action::KgEnter { id, limit, shares, ask, .. } = acts[0].clone() else { panic!("{acts:?}") };
        assert_eq!((limit, shares), (0.54, 5.26));
        assert_eq!(ask, 0.53, "priced from the engine's book");
        assert!(e.take_sign_requests().is_empty());
        assert!((e.kg_open_cost() - 0.54 * 5.26).abs() < 1e-9);
        // The fill is booked and hedged: an Up position buys No = sells YES at ≥ 0.59.
        e.on_kg_live(id, LiveResult { shares: 5.26, usd: 5.26 * 0.53, ..Default::default() }, t + 60_000_000);
        let recs = e.take_records();
        assert_eq!(kinds(&recs, "kg_fill")[0]["mode"], "live");
        let acts = e.take_kg_actions();
        let Action::KgHedge { bid, yes_price, count, ref ticker, .. } = acts[0] else { panic!("{acts:?}") };
        assert_eq!((bid, ticker.as_str(), count), (false, "KX", 5.26));
        assert!((yes_price - 0.59).abs() < 1e-9);
        let f = crate::kalshi_trade::KFill { got: 5.26, yes_avg: Some(0.59), fee: 0.09, ..Default::default() };
        e.on_kg_hedge(id, false, 5.26, f, t + 120_000_000);
        let h = e.p.kg[0].hedge.unwrap();
        assert!((h.usd - 5.26 * 0.41).abs() < 1e-9 && !e.kg_halted(t));
        // Held to settlement: the 2 s exit is paper only.
        e.fills_due(t + 3 * NS);
        assert!(kinds(&e.take_records(), "kg_exit").iter().all(|x| x["traded"] == false));
        e.kg_resolved("BTC", OPEN, "yes", Some("yes"), t + 20 * 60 * NS);
        let st = kinds(&e.take_records(), "kg_settle");
        let p = st[0]["pnl"].as_f64().unwrap();
        let pm_fee = taker_fee(0.53, 5.26, 0.05, 1.0);
        let want = 5.26 - 5.26 * 0.53 - pm_fee - 5.26 * 0.41 - 0.09;
        assert!((p - want).abs() < 1e-3, "{p} vs {want}");
        assert_eq!(st[0]["live"], true);
        assert!(e.p.kg_realized.values().sum::<f64>() > 0.0);
    }

    #[test]
    fn the_ack_file_clears_a_sticky_kg_halt() {
        let mut e = kg_live_engine(&[]);
        e.kg_halt("polymarket: 3 errors in a row".into(), true, NS);
        assert!(e.kg_halted(2 * 86_400 * NS));
        e.ack(2 * 86_400 * NS);
        assert!(!e.kg_halted(2 * 86_400 * NS));
        assert_eq!(kinds(&e.take_records(), "kg_ack").len(), 1);
    }

    #[test]
    fn kg_live_halts_on_a_kalshi_error_and_on_the_day_loss() {
        let mut e = kg_live_engine(&[("PK_EG_KG_DAY_LOSS_USD", "1")]);
        let t = (OPEN + 300) * NS;
        e.on_kalshi(&kalshi_frame(0.59, 0.61), t);
        e.on_poly(&book_frame("UP", 0.52, 0.53, 100.0), t);
        e.on_poly(&book_frame("DN", 0.46, 0.48, 100.0), t);
        e.evaluate_kg(0, t, "kalshi");
        let Action::KgEnter { id, .. } = e.take_kg_actions()[0].clone() else { panic!() };
        e.on_kg_live(id, LiveResult { shares: 5.26, usd: 5.26 * 0.53, ..Default::default() }, t);
        let _ = e.take_kg_actions();
        // An unhedged loss beyond the day's limit stops entries for the day.
        e.on_kg_hedge(id, false, 5.26, crate::kalshi_trade::KFill::default(), t);
        assert!(!e.kg_halted(t));
        e.kg_resolved("BTC", OPEN, "no", Some("no"), t + 20 * 60 * NS);
        assert!(e.kg_halted(t + 20 * 60 * NS));
        assert!(!e.p.kg_halt.as_ref().unwrap().sticky);
        // A Kalshi order error stops them until cleared by hand.
        let mut e = kg_live_engine(&[]);
        let err = crate::kalshi_trade::KFill { error: Some("insufficient_balance: {}".into()), ..Default::default() };
        e.on_kg_hedge(1, true, 5.0, err, t);
        assert!(e.kg_halted(t + 2 * 86_400 * NS));
        e.on_kalshi(&kalshi_frame(0.59, 0.61), t);
        e.on_poly(&book_frame("UP", 0.52, 0.53, 100.0), t);
        e.evaluate_kg(0, t, "kalshi");
        assert!(e.take_kg_actions().is_empty());
    }

    fn kg_exit_engine(extra: &[(&str, &str)]) -> Engine {
        let mut kv = vec![("PK_EG_KG", "yes"), ("KALSHI_API_KEY_ID", "kid"), ("KALSHI_PRIVATE_KEY_PATH", "/k.pem"),
                          ("PK_EG_KG_LIVE", "yes"), ("PK_EG_KG_LIVE_CONFIRM", "yes"), ("POLY_PRIVATE_KEY", "0xabc"),
                          ("POLY_FUNDER", "0xdef"), ("POLY_SIGNATURE_TYPE", "3"), ("PK_EG_KG_HEDGE", "no"),
                          ("PK_EG_KG_LIVE_EXIT", "yes"), ("PK_EG_KG_EXIT_MS", "5000"), ("PK_EG_KG_MAX_OPEN_COST_USD", "25")];
        kv.extend_from_slice(extra);
        let mut e = Engine::new(cfg_with(&kv), Persisted::default());
        e.set_window(window(), OPEN * NS);
        e
    }

    /// An entry on the standard books; returns (id, shares, fill time).
    fn kg_exit_entry(e: &mut Engine) -> (u64, f64, i64) {
        let t = (OPEN + 300) * NS;
        e.on_kalshi(&kalshi_frame(0.59, 0.61), t);
        e.on_poly(&book_frame("UP", 0.52, 0.53, 100.0), t);
        e.on_poly(&book_frame("DN", 0.46, 0.48, 100.0), t);
        e.evaluate_kg(0, t, "kalshi");
        let acts = e.take_kg_actions();
        let Action::KgEnter { id, limit, shares, .. } = acts[0].clone() else { panic!("{acts:?}") };
        // Unhedged: the $5 cap is the Polymarket leg alone (5 / 0.54 = 9.25 shares).
        assert_eq!((limit, shares), (0.54, 9.25));
        let fill_t = t + 60_000_000;
        e.on_kg_live(id, LiveResult { shares, usd: shares * 0.53, ..Default::default() }, fill_t);
        assert!(e.take_kg_actions().is_empty(), "no Kalshi hedge with PK_EG_KG_HEDGE=no");
        (id, shares, fill_t)
    }

    /// Not a pass/fail on speed beyond a loose bound: prints the decision
    /// path's cost (`cargo test --release -p pk-endgame kg_decision_path -- --nocapture`).
    #[test]
    fn kg_decision_path_timing() {
        let t = (OPEN + 300) * NS;
        // A firing decision: Kalshi frame → evaluate → the order handed over (fresh engines).
        let n = 200;
        let mut es: Vec<Engine> = (0..n)
            .map(|_| {
                let mut e = kg_exit_engine(&[]);
                e.on_poly(&book_frame("UP", 0.52, 0.53, 100.0), t);
                e.on_poly(&book_frame("DN", 0.46, 0.48, 100.0), t);
                e
            })
            .collect();
        let frame = kalshi_frame(0.59, 0.61);
        let t0 = std::time::Instant::now();
        for e in &mut es {
            e.on_kalshi(&frame, t);
            e.evaluate_kg(0, t, "kalshi");
            std::hint::black_box(e.take_kg_actions());
        }
        let fire = t0.elapsed() / n;
        // The usual frame: Kalshi agrees with the book (no edge), nothing sent.
        let e = &mut es[0];
        let quiet = kalshi_frame(0.52, 0.54);
        let m = 2_000;
        let t0 = std::time::Instant::now();
        for k in 0..m {
            e.on_kalshi(&quiet, t + i64::from(k));
            e.evaluate_kg(0, t + i64::from(k), "kalshi");
        }
        let quiet_t = t0.elapsed() / m as u32;
        eprintln!("kg decision path: firing {fire:?}, quiet frame {quiet_t:?}");
        assert!(fire.as_micros() < 500 && quiet_t.as_micros() < 200, "{fire:?} {quiet_t:?}");
    }

    #[test]
    fn the_live_order_is_out_before_the_decision_bookkeeping() {
        let mut e = kg_exit_engine(&[]);
        let t = (OPEN + 300) * NS;
        e.on_kalshi(&kalshi_frame(0.59, 0.61), t - 2_000);
        e.on_poly(&book_frame("UP", 0.52, 0.53, 100.0), t);
        e.on_poly(&book_frame("DN", 0.46, 0.48, 100.0), t);
        let _ = std::mem::take(&mut e.records);
        e.evaluate_kg(0, t, "kalshi");
        assert!(matches!(e.take_kg_actions()[..], [Action::KgEnter { .. }]));
        // Nothing journaled, studied or shadowed yet: that waits for finish_kg.
        assert!(e.records.is_empty() && e.kg_pending.is_empty() && e.study_pending.is_empty());
        e.finish_kg();
        let d = kinds(&e.records, "kg_decision");
        assert_eq!(d.len(), 1);
        assert_eq!(d[0]["frame_to_decision_us"], 2);
        assert_eq!(e.kg_pending.len(), 1, "the ask3 shadow");
        assert!(!e.study_pending.is_empty(), "the sizing study");
    }

    #[test]
    fn kg_live_exit_sells_the_fill_once_at_5s_and_books_the_sale() {
        let mut e = kg_exit_engine(&[]);
        let (id, shares, fill_t) = kg_exit_entry(&mut e);
        let cost = shares * 0.53 + taker_fee(0.53, shares, 0.05, 1.0);
        assert!((e.kg_open_cost() - cost).abs() < 1e-9);
        e.fills_due(fill_t + 4 * NS);
        assert!(e.take_kg_actions().is_empty(), "the 1 s probe exit is paper");
        e.on_poly(&book_frame("UP", 0.57, 0.58, 100.0), fill_t + 4_500_000_000);
        e.fills_due(fill_t + 5 * NS);
        let acts = e.take_kg_actions();
        let Action::KgExit { id: xid, shares: xs, ticks, floor, retry_ms, .. } = acts[0].clone() else { panic!("{acts:?}") };
        assert_eq!((xid, xs, ticks, retry_ms), (id, shares, 3, 10_000));
        assert!((floor - 0.43).abs() < 1e-9, "entry 0.53 less the 10¢ max loss: {floor}");
        let recs = e.take_records();
        assert_eq!(kinds(&recs, "kg_live_exit_sent").len(), 1);
        assert!(kinds(&recs, "kg_exit").iter().all(|x| x["traded"] == false));
        // Sent once, even as later probes come due.
        e.fills_due(fill_t + 11 * NS);
        assert!(e.take_kg_actions().is_empty());
        let r = LiveResult { shares, usd: shares * 0.57, held_after: Some(0.0), tries: 1, ..Default::default() };
        e.on_kg_exit(id, r, fill_t + 5_300_000_000);
        let x = kinds(&e.take_records(), "kg_live_exit");
        let booked = shares * 0.57 - taker_fee(0.57, shares, 0.05, 1.0) - cost;
        assert!((x[0]["pnl_sold"].as_f64().unwrap() - booked).abs() < 1e-3, "{}", x[0]);
        assert!(x[0]["slip"].as_f64().unwrap().abs() < 1e-9, "paper sold at the same 0.57 bid");
        assert!((e.p.kg_realized.values().sum::<f64>() - booked).abs() < 1e-9);
        assert!(e.kg_open_cost().abs() < 1e-9, "sold: no open cost");
        // Settlement adds nothing for a position already sold, whatever the outcome.
        e.kg_resolved("BTC", OPEN, "no", None, fill_t + 20 * 60 * NS);
        let st = kinds(&e.take_records(), "kg_settle");
        assert!((st[0]["pnl"].as_f64().unwrap() - booked).abs() < 1e-3);
        assert!((e.p.kg_realized.values().sum::<f64>() - booked).abs() < 1e-9);
    }

    #[test]
    fn kg_live_exit_holds_what_it_could_not_sell_and_halts_on_exit_errors() {
        let mut e = kg_exit_engine(&[]);
        let (id, shares, fill_t) = kg_exit_entry(&mut e);
        let cost = shares * 0.53 + taker_fee(0.53, shares, 0.05, 1.0);
        e.fills_due(fill_t + 5 * NS);
        let _ = e.take_kg_actions();
        // 4 sold; the wallet still holds 5.2 (a little under the ledger's 5.25).
        let r = LiveResult { shares: 4.0, usd: 4.0 * 0.57, held_after: Some(5.2), note: Some("x".into()), ..Default::default() };
        e.on_kg_exit(id, r, fill_t + 6 * NS);
        assert!((e.kg_open_cost() - cost * 5.25 / shares).abs() < 1e-9);
        e.kg_resolved("BTC", OPEN, "yes", None, fill_t + 20 * 60 * NS);
        let st = kinds(&e.take_records(), "kg_settle");
        let want = 4.0 * 0.57 - taker_fee(0.57, 4.0, 0.05, 1.0) + 5.2 - cost;
        assert!((st[0]["pnl"].as_f64().unwrap() - want).abs() < 1e-3, "{}", st[0]);
        assert!((e.p.kg_realized.values().sum::<f64>() - want).abs() < 1e-6);
        assert!(!e.kg_halted(fill_t));
        // Exit errors (not notes) count toward the Polymarket halt; a sale resets it.
        let mut e = kg_exit_engine(&[]);
        let (_, _, fill_t) = kg_exit_entry(&mut e);
        let mut p = e.p.kg[0].clone();
        for n in 0..4 {
            p.id = 100 + n;
            e.p.kg.push(p.clone());
        }
        let err = || LiveResult { error: Some("500".into()), ..Default::default() };
        e.on_kg_exit(100, err(), fill_t);
        e.on_kg_exit(101, LiveResult { note: Some("balance: not enough".into()), ..Default::default() }, fill_t);
        e.on_kg_exit(101, err(), fill_t);
        assert!(!e.kg_halted(fill_t));
        e.on_kg_exit(102, err(), fill_t);
        assert!(e.kg_halted(fill_t + 3 * 86_400 * NS), "three errors in a row: sticky");
    }

    #[test]
    fn kg_assets_limit_the_coins_the_rule_trades() {
        let mut e = kg_exit_engine(&[("PK_EG_KG_ASSETS", "ETH,SOL")]);
        let t = (OPEN + 300) * NS;
        e.on_kalshi(&kalshi_frame(0.59, 0.61), t);
        e.on_poly(&book_frame("UP", 0.52, 0.53, 100.0), t);
        e.on_poly(&book_frame("DN", 0.46, 0.48, 100.0), t);
        e.evaluate_kg(0, t, "kalshi");
        assert!(e.take_kg_actions().is_empty());
        assert!(kinds(&e.take_records(), "kg_decision").is_empty());
        let mut e = kg_exit_engine(&[("PK_EG_KG_ASSETS", "eth, btc")]);
        let _ = kg_exit_entry(&mut e);
    }

    #[test]
    fn plain_paper_keeps_the_fixed_latency_and_signs_nothing() {
        let mut e = kg_engine();
        assert_eq!(e.fill_delay_ns(), 250 * 1_000_000);
        let t = (OPEN + 300) * NS;
        e.on_kalshi(&kalshi_frame(0.59, 0.61), t);
        e.on_poly(&book_frame("UP", 0.52, 0.53, 100.0), t);
        e.on_poly(&book_frame("DN", 0.46, 0.48, 100.0), t);
        e.evaluate_kg(0, t, "kalshi");
        assert!(e.take_sign_requests().is_empty());
        e.fills_due(t + 250 * 1_000_000);
        let recs = e.take_records();
        assert_eq!(kinds(&recs, "kg_fill").len(), 1);
        assert!(kinds(&recs, "kg_ref_fill").is_empty());
    }

    #[test]
    fn kelly_c_trades_its_size_and_exits_walk_all_of_it() {
        let mut e = kg_sim_engine(&[("PK_EG_KG_SIZE", "kelly_c"), ("PK_EG_KG_MAX_OPEN_COST_USD", "300")]);
        let t = (OPEN + 300) * NS;
        e.on_kalshi(&kalshi_frame(0.59, 0.61), t);
        e.on_poly(&book_frame("UP", 0.52, 0.53, 500.0), t);
        e.on_poly(&book_frame("DN", 0.46, 0.48, 500.0), t);
        e.evaluate_kg(0, t, "kalshi");
        let d = kinds(&e.take_records(), "kg_decision");
        let shares = d[0]["shares"].as_f64().unwrap();
        assert_eq!(d[0]["size_rule"], "kelly_c");
        assert!(shares > 10.0, "kelly_c sizes up on a 6¢ edge: {}", d[0]);
        assert!(shares * 0.54 <= 50.0 + 1e-6, "the $50 Kelly trade cap");
        let fill_t = t + e.fill_delay_ns();
        e.fills_due(fill_t);
        assert_eq!(kinds(&e.take_records(), "kg_fill")[0]["shares"].as_f64().unwrap(), shares);
        // A thin bid: the 1 s exit sells only what the bids hold.
        e.on_poly(&book_frame("UP", 0.58, 0.59, 12.0), fill_t + 500 * 1_000_000);
        e.fills_due(fill_t + NS);
        let ex = kinds(&e.take_records(), "kg_exit");
        assert_eq!(ex[0]["shares"].as_f64().unwrap(), shares);
        assert_eq!(ex[0]["sold"].as_f64().unwrap(), 12.0);
    }

    #[test]
    fn kalshi_lead_gates() {
        let t = (OPEN + 300) * NS;
        // A wide Kalshi book.
        let mut e = kg_engine();
        e.on_kalshi(&kalshi_frame(0.55, 0.65), t);
        e.on_poly(&book_frame("UP", 0.49, 0.50, 100.0), t);
        e.evaluate_kg(0, t, "kalshi");
        assert!(kinds(&e.take_records(), "kg_decision").is_empty());
        // Too early in the window (the first 60 s).
        let mut e = kg_engine();
        let early = (OPEN + 30) * NS;
        e.on_kalshi(&kalshi_frame(0.59, 0.61), early);
        e.on_poly(&book_frame("UP", 0.52, 0.53, 100.0), early);
        e.evaluate_kg(0, early, "kalshi");
        assert!(kinds(&e.take_records(), "kg_decision").is_empty());
        // Too small a gap.
        let mut e = kg_engine();
        e.on_kalshi(&kalshi_frame(0.59, 0.61), t);
        e.on_poly(&book_frame("UP", 0.55, 0.56, 100.0), t);
        e.evaluate_kg(0, t, "kalshi");
        assert!(kinds(&e.take_records(), "kg_decision").is_empty());
        // Off by config.
        let mut e = engine();
        e.on_kalshi(&kalshi_frame(0.59, 0.61), t);
        e.on_poly(&book_frame("UP", 0.52, 0.53, 100.0), t);
        e.evaluate_kg(0, t, "kalshi");
        assert!(kinds(&e.take_records(), "kg_decision").is_empty());
    }

    #[test]
    fn kalshi_lead_exit_on_a_frozen_book_is_missed_not_sold() {
        let mut e = kg_engine();
        let t = (OPEN + 300) * NS;
        e.on_kalshi(&kalshi_frame(0.59, 0.61), t);
        e.on_poly(&book_frame("UP", 0.52, 0.53, 100.0), t);
        e.evaluate_kg(0, t, "kalshi");
        e.tick(t + 250 * 1_000_000);
        // No Polymarket frames for 3 s: the socket counts as silent.
        e.tick(t + 250 * 1_000_000 + 2_100 * 1_000_000);
        let ex = kinds(&e.take_records(), "kg_exit");
        let two = ex.iter().find(|x| x["delay_ms"] == 2000).unwrap();
        assert_eq!(two["missed"], "stale_book");
        assert_eq!(two["sold"].as_f64().unwrap(), 0.0);
    }
}

