//! The engine: single-threaded and deterministic given the ordered event
//! stream. It never performs I/O: it consumes [`Event`]s and leaves
//! [`Command`]s, journal records, snapshot requests and alerts in [`Out`] for
//! the runner. In shadow mode commands go to the in-engine [`ShadowVenue`],
//! whose events are processed in time order before each incoming event.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;

use chrono::{TimeZone, Utc};
use parking_lot::RwLock;
use pk_stats::Sample;
use pk_venue_core::{Series, VenueMode};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde_json::{Value, json};

use super::ledger::Ledger;
use super::maker::{self, QuoteInputs, Target};
use super::markout::Markouts;
use super::orders::{OrderState, Orders, Transition};
use super::risk::BpxRisk;
use super::shadow::ShadowVenue;
use super::taker;
use crate::bpx::book::{Applied, L2Book, SyncState};
use crate::bpx::budget::{Budget, Class};
use crate::bpx::instruments::Instrument;
use crate::bpx::types::MarketInfo;
use crate::config::{Config, Params};
use crate::feeds::{BookTable, Role};
use crate::model::leadlag::LeadLag;
use crate::model::{AssetModel, Conversion, L1};
use crate::net::latency::LatencyEstimator;
use crate::types::{
    AssetBalance, BookId, BpxOrderUpdate, Command, ControlMsg, Event, FeedId, FeedStateKind, GatewayResult,
    Lane, Level, NewOrder, PlaceOutcome, ReconcileSnapshot, Side, SymbolId, Tif,
};

/// What the engine leaves for the runner after each event.
#[derive(Default, Debug)]
pub struct Out {
    pub commands: Vec<Command>,
    pub journal: Vec<(String, Value)>,
    pub snapshot_requests: Vec<BookId>,
    /// `(key, subject, lines, always)` for `pk_svc::alerts::Alerts::send`.
    pub alerts: Vec<(String, String, Vec<String>, bool)>,
}

pub struct EngineInit {
    pub cfg: Arc<Config>,
    pub client_counter: u32,
    pub ledger: Option<Ledger>,
    pub risk_path: std::path::PathBuf,
    pub series: Option<Arc<RwLock<Series>>>,
}

#[derive(Clone, Debug)]
struct PendingTaker {
    symbol: SymbolId,
    side: Side,
    limit: f64,
    qty: f64,
    decided: i64,
    arrive: i64,
    edge_bps: f64,
    cost_bps: f64,
    fill: Option<(f64, f64)>,
}

#[derive(Clone, Copy, Debug, Default)]
struct SideCtl {
    last_action_ms: i64,
}

#[derive(Default)]
struct SymState {
    sides: [SideCtl; 2],
    last_trade_ms: i64,
    l1_mismatch_since: Option<i64>,
    /// Book L1 after each applied update id (newest last), for the bookTicker check.
    l1_hist: VecDeque<(u64, Option<f64>, Option<f64>)>,
    /// The last bookTicker not yet compared: (u, bid px, ask px).
    l1_tick: Option<(u64, Option<f64>, Option<f64>)>,
    last_unwind_ms: i64,
    unwinding: bool,
    taker_last: [i64; 2],
    taker_rejects: VecDeque<i64>,
    taker_off_until: i64,
    lead: VecDeque<(i64, f64)>,
    last_target: Option<Target>,
    why_not: Option<String>,
}

/// Viability inputs per maker fill.
#[derive(Default)]
struct Viability {
    edge: Sample,
    m5: Sample,
    m30: Sample,
    notional: f64,
}

pub struct Engine {
    pub cfg: Arc<Config>,
    p: Params,
    pub mode: VenueMode,
    pub table: BookTable,
    nsym: usize,
    inst: Vec<Option<Instrument>>,
    pub books: Vec<L2Book>,
    bbo: Vec<L1>,
    conv: Conversion,
    pub models: Vec<AssetModel>,
    leadlag: Vec<LeadLag>,
    pub orders: Orders,
    pub shadow: ShadowVenue,
    pub ledger: Ledger,
    pub risk: BpxRisk,
    budget: Budget,
    markouts: Markouts,
    latency: LatencyEstimator,
    fee_maker: f64,
    fee_taker: f64,
    fee_source: String,
    pub now: i64,
    cmd_seq: u64,
    priv_up: bool,
    priv_down_since: Option<i64>,
    priv_cancelled: bool,
    live_ready: bool,
    reconciled: bool,
    consecutive_timeouts: u32,
    flatten: bool,
    syms: Vec<SymState>,
    taker_pending: Vec<PendingTaker>,
    taker_net: Sample,
    taker_signals: u64,
    taker_fired: u64,
    taker_no_fill: u64,
    viability: Viability,
    fill_refs: HashMap<String, (f64, f64, f64)>,
    last_1hz: i64,
    last_leadlag_journal: i64,
    prev_balances: Option<BTreeMap<String, AssetBalance>>,
    orphan_seen: HashMap<String, i64>,
    pending_init: bool,
    recent: VecDeque<Value>,
    series: Option<Arc<RwLock<Series>>>,
    pub shutdown: bool,
    pub ledger_dirty: bool,
    pub out: Out,
    counters: BTreeMap<&'static str, u64>,
}

/// Book L1 states kept per symbol for the bookTicker comparison.
const L1_HIST: usize = 256;
const SQUEEZE_SLOW: f64 = 0.30;
const SQUEEZE_STOP: f64 = 0.10;

impl Engine {
    pub fn new(init: EngineInit) -> anyhow::Result<Self> {
        let cfg = init.cfg;
        let p = cfg.params.clone();
        let table = BookTable::from_config(&cfg);
        let nsym = cfg.map.symbols.len();
        let books = table.metas.iter().map(|_| L2Book::new(1e-8)).collect();
        let fee_maker = p.fee_maker_bps.unwrap_or(8.0);
        let fee_taker = p.fee_taker_bps.unwrap_or(10.0);
        let risk = BpxRisk::open(cfg.risk, init.risk_path, &p)?;
        let (ledger, pending_init) = match init.ledger {
            Some(l) if l.initialised => (l, false),
            _ => (Ledger::default(), true),
        };
        Ok(Self {
            mode: cfg.mode,
            nsym,
            inst: vec![None; nsym],
            bbo: vec![L1::default(); table.metas.len()],
            books,
            table,
            conv: Conversion::default(),
            models: vec![AssetModel::default(); nsym],
            leadlag: vec![LeadLag::default(); nsym],
            orders: Orders::new(init.client_counter),
            shadow: ShadowVenue::new(p.paper_rtt_ms, p.sim_cancel_ahead, fee_maker, fee_taker),
            ledger,
            risk,
            budget: Budget::new(p.reserved_weight, 0),
            markouts: Markouts::default(),
            latency: LatencyEstimator::new(p.paper_rtt_ms, 200, 20),
            fee_maker,
            fee_taker,
            fee_source: if p.fee_maker_bps.is_some() { "config".into() } else { "default_tier1".into() },
            now: 0,
            cmd_seq: 0,
            priv_up: false,
            priv_down_since: None,
            priv_cancelled: false,
            live_ready: false,
            reconciled: false,
            consecutive_timeouts: 0,
            flatten: false,
            syms: (0..nsym).map(|_| SymState::default()).collect(),
            taker_pending: Vec::new(),
            taker_net: Sample::default(),
            taker_signals: 0,
            taker_fired: 0,
            taker_no_fill: 0,
            viability: Viability::default(),
            fill_refs: HashMap::new(),
            last_1hz: 0,
            last_leadlag_journal: 0,
            prev_balances: None,
            orphan_seen: HashMap::new(),
            pending_init,
            recent: VecDeque::new(),
            series: init.series,
            shutdown: false,
            ledger_dirty: false,
            out: Out::default(),
            counters: BTreeMap::new(),
            cfg,
            p,
        })
    }

    fn live(&self) -> bool {
        self.mode == VenueMode::Live
    }

    fn count(&mut self, k: &'static str) {
        *self.counters.entry(k).or_default() += 1;
    }

    pub fn take_out(&mut self) -> Out {
        std::mem::take(&mut self.out)
    }

    /// A journal record stamped with engine time (`ts`), mirrored to `recent`.
    fn j(&mut self, kind: &str, mut v: Value) {
        if let Some(o) = v.as_object_mut() {
            o.insert("ts".into(), self.now.into());
        }
        if matches!(
            kind,
            "order"
                | "cancel"
                | "fill"
                | "shadow_fill"
                | "guard"
                | "risk"
                | "expired"
                | "taker_signal"
                | "lost"
                | "orphans_removed"
                | "reconcile_adjust"
                | "rate_limited"
        ) {
            let mut r = v.clone();
            r["type"] = kind.into();
            if self.recent.len() >= 200 {
                self.recent.pop_front();
            }
            self.recent.push_back(r);
        }
        self.out.journal.push((kind.to_owned(), v));
    }

    fn alert(&mut self, key: &str, subject: &str, lines: Vec<String>, always: bool) {
        self.out.alerts.push((key.into(), subject.into(), lines, always));
    }

    fn symbol_name(&self, s: SymbolId) -> &str {
        &self.cfg.map.symbols[s].bpx
    }

    fn asset(&self, s: SymbolId) -> &str {
        &self.cfg.map.symbols[s].asset
    }

    fn symbol_of(&self, name: &str) -> Option<SymbolId> {
        self.cfg.map.symbols.iter().position(|s| s.bpx.eq_ignore_ascii_case(name))
    }

    // ------------------------------------------------------------------ entry

    /// Process one event (and every shadow event due before it).
    pub fn handle(&mut self, ev: Event) {
        let t = ev.stamp().wall_ms;
        if t > self.now {
            self.now = t;
        }
        self.pump_shadow();
        self.handle_inner(ev);
        self.pump_shadow();
    }

    fn pump_shadow(&mut self) {
        for _ in 0..64 {
            let evs = self.shadow.advance(self.now, &self.books[..self.nsym]);
            if evs.is_empty() {
                return;
            }
            for e in evs {
                self.handle_inner(e);
            }
        }
    }

    fn handle_inner(&mut self, ev: Event) {
        match ev {
            Event::BookSnapshot { book, last_update_id, bids, asks, .. } => {
                self.on_snapshot(book, last_update_id, &bids, &asks)
            }
            Event::BookDiff { book, first_id, last_id, bids, asks, .. } => {
                self.on_diff(book, first_id, last_id, &bids, &asks)
            }
            Event::Bbo { book, bid, ask, update_id, .. } => self.on_bbo(book, bid, ask, update_id),
            Event::Trade { book, px, qty, taker_side, .. } => self.on_trade(book, px, qty, taker_side),
            Event::OrderUpdate { update, .. } => self.on_order_update(update),
            Event::BalanceUpdate { asset, balance, .. } => {
                self.j(
                    "balance_update",
                    json!({"asset": asset, "available": balance.available, "locked": balance.locked}),
                );
            }
            Event::Gateway { result, .. } => self.on_gateway(result),
            Event::Reconcile { snap, .. } => self.on_reconcile(snap),
            Event::FeedState { feed, state, .. } => self.on_feed_state(feed, state),
            Event::Tick { .. } => self.on_tick(),
            Event::Control { msg, .. } => self.on_control(msg),
        }
    }

    // ------------------------------------------------------------------ books

    fn on_snapshot(&mut self, book: BookId, last_update_id: u64, bids: &[Level], asks: &[Level]) {
        let now = self.now;
        // A snapshot is only for a book that is not synced. One that lands after
        // the book re-synced (two requests in flight) would rewind `last_id` and
        // turn the next diff into a false gap: ignore it.
        if self.books[book as usize].synced() {
            let m = self.table.meta(book).clone();
            self.j("book_state", json!({"venue": m.venue, "symbol": m.symbol, "state": "Synced", "last_update_id": last_update_id, "reason": "snapshot ignored: book already synced", "book_id": self.books[book as usize].last_id}));
            self.count("snapshot_ignored");
            return;
        }
        let st = self.books[book as usize].on_snapshot(last_update_id, bids, asks, now);
        let m = self.table.meta(book).clone();
        self.j("book_state", json!({"venue": m.venue, "symbol": m.symbol, "state": st, "last_update_id": last_update_id, "reason": "snapshot"}));
        if let Role::Bpx(s) = m.role {
            self.syms[s].l1_hist.clear();
            self.syms[s].l1_mismatch_since = None;
            self.push_l1_hist(s, book);
            for side in [Side::Bid, Side::Ask] {
                for l in if side == Side::Bid { bids } else { asks } {
                    let tick = self.tick(s);
                    // A snapshot only bounds the queue by what is displayed now.
                    self.shadow.on_level(s, side, l.px, l.qty, l.qty, tick);
                }
            }
            self.eval_symbol(s);
        }
    }

    fn tick(&self, s: SymbolId) -> f64 {
        self.inst[s].as_ref().map_or(1e-8, Instrument::tick_f)
    }

    fn on_diff(&mut self, book: BookId, first: u64, last: u64, bids: &[Level], asks: &[Level]) {
        let now = self.now;
        let role = self.table.meta(book).role;
        let before: Vec<(Side, f64, f64)> = if let Role::Bpx(_) = role {
            let b = &self.books[book as usize];
            bids.iter()
                .map(|l| (Side::Bid, l.px, b.qty_at(Side::Bid, l.px)))
                .chain(asks.iter().map(|l| (Side::Ask, l.px, b.qty_at(Side::Ask, l.px))))
                .collect()
        } else {
            vec![]
        };
        let r = self.books[book as usize].on_diff(first, last, bids, asks, now);
        match r {
            Applied::Gap => {
                let m = self.table.meta(book).clone();
                let reason = self.books[book as usize].gap_reason.unwrap_or("gap");
                self.j("book_state", json!({"venue": m.venue, "symbol": m.symbol, "state": SyncState::Gap, "last_update_id": last, "reason": reason}));
                self.count("book_gaps");
                if let Role::Bpx(s) = role {
                    self.eval_symbol(s);
                }
            }
            Applied::Applied => {
                if let Role::Bpx(s) = role {
                    let tick = self.tick(s);
                    for (side, px, b) in before {
                        let a = self.books[book as usize].qty_at(side, px);
                        self.shadow.on_level(s, side, px, b, a, tick);
                    }
                    self.shadow.check_jumps(s, &self.books[book as usize]);
                    self.push_l1_hist(s, book);
                    self.check_l1(s, book);
                    self.eval_symbol(s);
                }
            }
            Applied::Buffered | Applied::Stale => {}
        }
    }

    fn push_l1_hist(&mut self, s: SymbolId, book: BookId) {
        let b = &self.books[book as usize];
        let e = (b.last_id, b.best_bid().map(|l| l.px), b.best_ask().map(|l| l.px));
        let h = &mut self.syms[s].l1_hist;
        h.push_back(e);
        while h.len() > L1_HIST {
            h.pop_front();
        }
    }

    /// L1 cross-check of the depth book against bookTicker "on the same `u`
    /// range" (spec 6.5): a bookTicker with update id `u` is compared with the
    /// book's L1 right after update `u` (kept in a short history), never with
    /// a book that has moved on. Verified on live data 2026-12-03: the two `u`
    /// counters are one sequence, but bookTicker can stall seconds behind the
    /// depth stream, so comparing against the current book resynced every few
    /// seconds for nothing. Resync only when comparable states keep
    /// disagreeing for `l1_mismatch_ms`; a comparable agreement clears it.
    fn check_l1(&mut self, s: SymbolId, book: BookId) {
        let now = self.now;
        if !self.books[book as usize].synced() {
            self.syms[s].l1_mismatch_since = None;
            return;
        }
        let ss = &mut self.syms[s];
        let Some((u, tb, ta)) = ss.l1_tick else { return };
        let Some(&(_, bb, ba)) = ss.l1_hist.iter().rev().find(|(id, _, _)| *id == u) else {
            // Not comparable yet (depth behind) or any more (ticker stale).
            if ss.l1_hist.front().is_some_and(|(id, _, _)| u < *id) {
                ss.l1_tick = None;
                self.count("l1_tick_stale");
            }
            return;
        };
        ss.l1_tick = None;
        if (bb, ba) == (tb, ta) {
            ss.l1_mismatch_since = None;
            self.count("l1_agree");
            return;
        }
        let since = *ss.l1_mismatch_since.get_or_insert(now);
        self.count("l1_mismatch");
        if now - since > self.p.l1_mismatch_ms {
            self.syms[s].l1_mismatch_since = None;
            self.books[book as usize].reset("bookTicker mismatch");
            let sym = self.symbol_name(s).to_owned();
            self.j("book_state", json!({"venue": "Bpx", "symbol": sym, "state": SyncState::Gap, "reason": "bookTicker mismatch", "u": u}));
        }
    }

    fn on_bbo(&mut self, book: BookId, bid: Option<Level>, ask: Option<Level>, update_id: u64) {
        let now = self.now;
        let l1 = L1 { bid, ask, ms: now };
        self.bbo[book as usize] = l1;
        match self.table.meta(book).role {
            Role::Conversion => self.conv.l1 = l1,
            Role::RefCheck(s) => self.models[s].on_check(l1, now, &self.p),
            Role::RefPrimary(s) => {
                if let Some(f) = self.models[s].on_primary(l1, &self.conv, now, &self.p) {
                    self.leadlag[s].on_ref(f, now);
                    let ss = &mut self.syms[s];
                    ss.lead.push_back((now, f.ln()));
                    let w = self.p.taker_lead_ms;
                    while ss.lead.front().is_some_and(|(t, _)| now - t > w) {
                        ss.lead.pop_front();
                    }
                    self.maybe_init_asset(s);
                }
                self.eval_symbol(s);
                self.eval_taker(s);
            }
            Role::Bpx(s) => {
                if let Some(mid) = l1.mid() {
                    self.leadlag[s].on_bpx_mid(mid, now);
                }
                self.syms[s].l1_tick = Some((update_id, bid.map(|x| x.px), ask.map(|x| x.px)));
                self.check_l1(s, book);
                self.eval_symbol(s);
            }
        }
    }

    fn on_trade(&mut self, book: BookId, px: f64, qty: f64, taker_side: Side) {
        if let Role::Bpx(s) = self.table.meta(book).role {
            self.syms[s].last_trade_ms = self.now;
            if !self.live() {
                let tick = self.tick(s);
                let evs = self.shadow.on_trade(s, px, qty, taker_side, self.now, tick);
                for e in evs {
                    self.handle_inner(e);
                }
            }
        }
    }

    // ------------------------------------------------------------------ inventory init

    /// Shadow: start each asset's balance at `sim_base_usd` worth at the first fair.
    fn maybe_init_asset(&mut self, s: SymbolId) {
        if !self.pending_init || self.live() {
            return;
        }
        if !self.ledger.initialised {
            self.ledger.init(self.p.sim_usdc, &BTreeMap::new());
        }
        let asset = self.asset(s).to_owned();
        if self.ledger.assets.contains_key(&asset) {
            return;
        }
        let Some(f) = self.models[s].f_raw else { return };
        let ac = self.cfg.asset_cfg(&asset);
        let base = ac.sim_base_usd / f;
        let q0 = ac.target_base.unwrap_or(base);
        let a = self.ledger.assets.entry(asset.clone()).or_default();
        a.base = base;
        a.base0 = base;
        a.q0 = q0;
        a.pos = base - q0;
        self.j("sim_init", json!({"asset": asset, "base": base, "q0": q0, "f": f, "usdc": self.ledger.usdc}));
        if self.ledger.assets.len() == self.nsym {
            self.pending_init = false;
        }
        self.ledger_dirty = true;
    }

    fn q(&self, s: SymbolId) -> Option<f64> {
        self.ledger.assets.get(self.asset(s)).map(|a| a.q())
    }

    fn x(&self, s: SymbolId, fair: f64) -> Option<f64> {
        let q = self.q(s)?;
        let qmax = self.cfg.asset_cfg(self.asset(s)).max_inv_usd / fair;
        (qmax > 0.0).then(|| q / qmax)
    }

    fn gross_inv_usd(&self) -> f64 {
        (0..self.nsym).filter_map(|s| Some(self.q(s)?.abs() * self.models[s].mark(&self.p)?)).sum()
    }

    /// Free balances for new quotes on one side (own resting orders on that side
    /// are about to be replaced, so their locks count as free).
    fn free_balances(&self, s: SymbolId) -> (f64, f64) {
        let asset = self.asset(s);
        let base = self.ledger.assets.get(asset).map_or(0.0, |a| a.base);
        let locked_base: f64 = self
            .orders
            .live()
            .filter(|o| {
                o.side == Side::Ask
                    && self.asset(o.symbol) == asset
                    && !(o.symbol == s && o.lane == Lane::Maker)
            })
            .map(|o| o.remaining())
            .sum();
        let locked_usdc: f64 = self
            .orders
            .live()
            .filter(|o| o.side == Side::Bid && !(o.symbol == s && o.lane == Lane::Maker))
            .map(|o| o.notional())
            .sum();
        let reserve = self.cfg.asset_cfg(asset).base_reserve;
        (
            (base - locked_base - reserve).max(0.0),
            (self.ledger.usdc - locked_usdc - self.p.usdc_reserve).max(0.0),
        )
    }

    // ------------------------------------------------------------------ readiness

    /// Why the maker cannot quote this symbol now (None = it can).
    fn maker_block(&self, s: SymbolId) -> Option<String> {
        let now = self.now;
        if !self.cfg.maker {
            return Some("maker disabled".into());
        }
        if self.shutdown {
            return Some("shutdown".into());
        }
        if self.risk.halted() {
            return Some(format!("halted: {}", self.risk.halt_reason().unwrap_or_default()));
        }
        if self.flatten || self.syms[s].unwinding {
            return Some("unwinding".into());
        }
        if self.risk.paused(s, now) {
            return Some("paused".into());
        }
        if self.live() && !(self.live_ready && self.priv_up && self.reconciled) {
            return Some("live not ready (start, private stream or reconcile)".into());
        }
        let Some(inst) = self.inst[s].as_ref() else { return Some("no instrument".into()) };
        if !inst.quotable() {
            return Some("instrument not open".into());
        }
        if !self.ledger.assets.contains_key(self.asset(s)) {
            return Some("no balance yet".into());
        }
        let b = &self.books[s];
        if !b.synced() {
            return Some("backpack book not synced".into());
        }
        if b.age_ms(now) > self.p.book_max_age_ms && now - self.syms[s].last_trade_ms > self.p.book_max_age_ms
        {
            return Some("backpack book stale".into());
        }
        let m = &self.models[s];
        if let Some(e) = m.stable_err {
            return Some(format!("stable guard: {e}"));
        }
        if m.ref_age_ms(now) > self.p.ref_max_age_ms {
            return Some("binance reference stale".into());
        }
        let Some(f) = m.fair(&self.p) else { return Some("basis warming up".into()) };
        if let Some(mid) = b.mid()
            && ((mid.ln() - f.ln()).abs() * 1e4) > self.p.max_divergence_bps
        {
            return Some("divergence".into());
        }
        None
    }

    // ------------------------------------------------------------------ maker

    fn next_cmd(&mut self) -> u64 {
        self.cmd_seq += 1;
        self.cmd_seq
    }

    fn eval_symbol(&mut self, s: SymbolId) {
        if s >= self.nsym {
            return;
        }
        let block = self.maker_block(s);
        let target = match &block {
            None => self.build_target(s),
            Some(_) => None,
        };
        let changed_why = block.clone() != self.syms[s].why_not;
        if changed_why {
            let sym = self.symbol_name(s).to_owned();
            if let Some(w) = &block {
                self.j("guard", json!({"symbol": sym, "kind": "maker_block", "value": w}));
            } else {
                self.j("guard", json!({"symbol": sym, "kind": "maker_ready"}));
            }
            self.syms[s].why_not = block.clone();
        }
        let target = target.unwrap_or_default();
        let headroom = self.budget.headroom(self.now);
        let squeeze = if headroom < SQUEEZE_STOP {
            2
        } else if headroom < SQUEEZE_SLOW {
            1
        } else {
            0
        };
        let mut decisions: [Option<Vec<u32>>; 2] = [None, None];
        let mut places: [Option<Vec<(Decimal, Decimal)>>; 2] = [None, None];
        for side in [Side::Bid, Side::Ask] {
            let live = self.orders.live_side(s, side, Some(Lane::Maker));
            let blocked = live.iter().any(|o| {
                o.state.in_flight()
                    && !(self.p.place_on_202 && o.state == OrderState::CancelPending && o.cancel_202)
            });
            if blocked {
                continue;
            }
            let live: Vec<_> = live.into_iter().filter(|o| o.state != OrderState::CancelPending).collect();
            let tgt = target.side(side).to_vec();
            let last = self.syms[s].sides[side.idx()].last_action_ms;
            let min_gap = self.p.min_requote_ms * if squeeze >= 1 { 2 } else { 1 };
            if live.is_empty() {
                if !tgt.is_empty() && squeeze < 2 && self.now - last >= min_gap {
                    places[side.idx()] = Some(tgt);
                }
                continue;
            }
            if tgt.is_empty() {
                // Suppression and staleness cancels are never throttled.
                decisions[side.idx()] = Some(live.iter().map(|o| o.client_id).collect());
                continue;
            }
            if squeeze >= 2 || self.now - last < min_gap {
                continue;
            }
            let inst = self.inst[s].as_ref().expect("quotable");
            let ticks = self.p.requote_ticks * if squeeze >= 1 { 2 } else { 1 };
            let need = live.len() != tgt.len()
                || live.iter().zip(&tgt).any(|(o, (px, qty))| {
                    let lp = o.px_f();
                    let tp = px.to_f64().unwrap_or(0.0);
                    let dt = ((lp - tp).abs() / inst.tick_f()).round() as i64;
                    let dbps = (lp - tp).abs() / tp * 1e4;
                    // Both thresholds: a fine tick (BTC 0.1 ≈ 0.01 bp) must not churn.
                    let moved = dt >= ticks && dbps >= self.p.requote_bps;
                    let stale = self.now - o.sent_ms > self.p.refresh_ms && dt > 0;
                    let q = qty.to_f64().unwrap_or(0.0);
                    let resized = (o.qty_f() - q).abs() > 0.25 * q.max(1e-12);
                    moved || stale || resized
                });
            if need {
                decisions[side.idx()] = Some(live.iter().map(|o| o.client_id).collect());
            }
        }
        // Cancels: both sides at once is one cancel-all (one weight).
        let other_lanes_live = self.orders.live().any(|o| o.symbol == s && o.lane != Lane::Maker);
        if let (Some(_), Some(_)) = (&decisions[0], &decisions[1])
            && !other_lanes_live
        {
            let reason = if target.bids.is_empty() && target.asks.is_empty() { "pull" } else { "requote" };
            self.cancel_all_symbol(s, reason, Class::Strategy);
            for side in [Side::Bid, Side::Ask] {
                self.syms[s].sides[side.idx()].last_action_ms = self.now;
            }
        } else {
            for side in [Side::Bid, Side::Ask] {
                if let Some(ids) = decisions[side.idx()].take() {
                    let reason = if target.side(side).is_empty() { "pull" } else { "requote" };
                    for id in ids {
                        self.cancel_one(id, reason);
                    }
                    self.syms[s].sides[side.idx()].last_action_ms = self.now;
                }
            }
        }
        for side in [Side::Bid, Side::Ask] {
            if let Some(levels) = places[side.idx()].take() {
                self.place_maker(s, side, &levels, &target);
                self.syms[s].sides[side.idx()].last_action_ms = self.now;
            }
        }
        self.syms[s].last_target = Some(target);
    }

    fn build_target(&mut self, s: SymbolId) -> Option<Target> {
        let now = self.now;
        let inst = self.inst[s].clone()?;
        if self.models[s].xcheck_active {
            self.count("xcheck_widen");
        }
        let m = &self.models[s];
        let fair = m.fair(&self.p)?;
        let x = self.x(s, fair)?;
        let (mut pull_bids, mut pull_asks) = m.guard(now);
        let widen = if m.xcheck_active { self.p.xcheck_widen_bps } else { 0.0 }
            + (2.0 * self.orders.post_only_expiries.len() as f64).min(10.0);
        if self.gross_inv_usd() >= self.p.max_gross_inv_usd {
            let q = self.q(s).unwrap_or(0.0);
            if q > 0.0 {
                pull_bids = true;
            } else if q < 0.0 {
                pull_asks = true;
            } else {
                pull_bids = true;
                pull_asks = true;
            }
        }
        let b = &self.books[s];
        let own_bid = self.orders.live_side(s, Side::Bid, Some(Lane::Maker)).first().map(|o| o.px_f());
        let own_ask = self.orders.live_side(s, Side::Ask, Some(Lane::Maker)).first().map(|o| o.px_f());
        let (base_free, usdc_free) = self.free_balances(s);
        let t = maker::quote(&QuoteInputs {
            fair,
            sigma_bps: m.sigma_bps(),
            fee_maker_bps: self.fee_maker,
            x,
            widen_bps: widen,
            best_bid: b.best_bid().map(|l| l.px),
            best_ask: b.best_ask().map(|l| l.px),
            own_bid,
            own_ask,
            inst: &inst,
            p: &self.p,
            pull_bids,
            pull_asks,
            base_free,
            usdc_free,
        });
        Some(t)
    }

    fn place_maker(&mut self, s: SymbolId, side: Side, levels: &[(Decimal, Decimal)], target: &Target) {
        let mut orders = Vec::new();
        let new_market = !self.orders.live().any(|o| o.symbol == s);
        for (px, qty) in levels {
            let cost = px.to_f64().unwrap_or(0.0) * qty.to_f64().unwrap_or(0.0);
            self.risk.set_book(
                self.orders.open_notional()
                    + orders
                        .iter()
                        .map(|o: &NewOrder| o.px.to_f64().unwrap_or(0.0) * o.qty.to_f64().unwrap_or(0.0))
                        .sum::<f64>(),
                self.orders.open_count() + orders.len(),
                self.active_markets(),
            );
            if let Err(why) = self.risk.check_order(cost, new_market && orders.is_empty()) {
                let sym = self.symbol_name(s).to_owned();
                self.j("decision", json!({"lane": "maker", "symbol": sym, "side": side, "target_px": px.to_string(), "target_qty": qty.to_string(), "reason": "risk_refused", "why": why}));
                if self.risk.halted() {
                    self.on_latched();
                }
                break;
            }
            let client_id = self.orders.next_client_id(Lane::Maker);
            orders.push(NewOrder {
                client_id,
                symbol: s,
                side,
                px: *px,
                qty: *qty,
                post_only: true,
                tif: Tif::Gtc,
                lane: Lane::Maker,
            });
        }
        if orders.is_empty() {
            return;
        }
        if !self.budget.try_spend(Class::Strategy, 1.0, self.now) {
            self.count("budget_denied");
            return;
        }
        let fair = self.models[s].fair(&self.p);
        let x = fair.and_then(|f| self.x(s, f));
        let sym = self.symbol_name(s).to_owned();
        for o in &orders {
            self.orders.track(o, self.now);
            self.j("decision", json!({"lane": "maker", "symbol": sym, "side": side, "target_px": o.px.to_string(), "target_qty": o.qty.to_string(),
                "F": fair, "h_bps": target.h_bps, "x": x, "reason": "requote", "client_id": o.client_id}));
        }
        let cmd_id = self.next_cmd();
        self.send(Command::Place { cmd_id, orders });
    }

    fn active_markets(&self) -> usize {
        let mut s: Vec<SymbolId> = self.orders.live().map(|o| o.symbol).collect();
        s.sort_unstable();
        s.dedup();
        s.len()
    }

    fn cancel_one(&mut self, client_id: u32, reason: &str) {
        let Some(o) = self.orders.get(client_id).cloned() else { return };
        if !self.budget.try_spend(Class::Safety, 1.0, self.now) {
            self.count("budget_denied_cancel");
            return;
        }
        self.orders.on_cancel_sent(client_id, self.now);
        let sym = self.symbol_name(o.symbol).to_owned();
        self.j("cancel", json!({"client_id": client_id, "order_id": o.order_id, "symbol": sym, "reason": reason, "sent_ms": self.now}));
        let cmd_id = self.next_cmd();
        self.send(Command::Cancel { cmd_id, symbol: o.symbol, client_id, order_id: o.order_id });
    }

    fn cancel_all_symbol(&mut self, s: SymbolId, reason: &str, class: Class) {
        if !self.budget.try_spend(class, 1.0, self.now) && class == Class::Strategy {
            self.count("budget_denied_cancel");
            return;
        }
        let ids: Vec<u32> = self.orders.live().filter(|o| o.symbol == s).map(|o| o.client_id).collect();
        for id in ids {
            self.orders.on_cancel_sent(id, self.now);
        }
        let sym = self.symbol_name(s).to_owned();
        self.j("cancel", json!({"symbol": sym, "all": true, "reason": reason, "sent_ms": self.now}));
        let cmd_id = self.next_cmd();
        self.send(Command::CancelAll { cmd_id, symbol: s, reason: reason.into() });
    }

    /// Cancel everything on every symbol (Safety class).
    pub fn cancel_everything(&mut self, reason: &str) {
        for s in 0..self.nsym {
            self.cancel_all_symbol(s, reason, Class::Safety);
        }
    }

    fn send(&mut self, cmd: Command) {
        if let Command::Place { orders, .. } = &cmd {
            for o in orders {
                let sym = self.symbol_name(o.symbol).to_owned();
                self.j("order", json!({"client_id": o.client_id, "lane": o.lane.as_str(), "symbol": sym, "side": o.side,
                    "px": o.px.to_string(), "qty": o.qty.to_string(), "post_only": o.post_only, "tif": o.tif, "sent_ms": self.now}));
            }
        }
        let virtual_only = !self.live();
        if virtual_only {
            self.shadow.submit(&cmd, self.now);
        } else {
            self.out.commands.push(cmd);
        }
    }

    // ------------------------------------------------------------------ taker

    fn eval_taker(&mut self, s: SymbolId) {
        if !self.cfg.taker || self.risk.halted() || self.shutdown {
            return;
        }
        let now = self.now;
        let Some(inst) = self.inst[s].clone() else { return };
        if !self.books[s].synced() || self.models[s].stable_err.is_some() {
            return;
        }
        let Some(fair) = self.models[s].fair(&self.p) else { return };
        let ss = &self.syms[s];
        let lead = match (ss.lead.front(), ss.lead.back()) {
            (Some((_, a)), Some((_, b))) => (b - a) * 1e4,
            _ => 0.0,
        };
        let rtt = self.latency.current().ms;
        let Some(sig) = taker::evaluate(
            fair,
            self.models[s].sigma_bps(),
            rtt,
            self.fee_taker,
            &self.books[s],
            &inst,
            &self.p,
            lead,
        ) else {
            return;
        };
        if now - self.syms[s].taker_last[sig.side.idx()] < taker::COOLDOWN_MS {
            return;
        }
        self.syms[s].taker_last[sig.side.idx()] = now;
        self.taker_signals += 1;
        let sym = self.symbol_name(s).to_owned();
        let live_taker = self.cfg.taker_live && self.live();
        self.j("taker_signal", json!({"symbol": sym, "side": sig.side, "edge_bps": sig.edge_bps, "cost_bps": sig.cost_bps,
            "depth_usd": sig.depth_usd, "fired": sig.fire, "why_not": sig.why_not, "limit": sig.limit.to_string(),
            "qty": sig.qty.to_string(), "live": live_taker}));
        if !sig.fire {
            return;
        }
        self.taker_fired += 1;
        if live_taker {
            if now < self.syms[s].taker_off_until || self.risk.paused(s, now) {
                return;
            }
            let cost = sig.limit.to_f64().unwrap_or(0.0) * sig.qty.to_f64().unwrap_or(0.0);
            self.risk.set_book(self.orders.open_notional(), self.orders.open_count(), self.active_markets());
            if self.risk.check_order(cost, false).is_err()
                || !self.budget.try_spend(Class::Strategy, 1.0, now)
            {
                return;
            }
            let client_id = self.orders.next_client_id(Lane::Taker);
            let o = NewOrder {
                client_id,
                symbol: s,
                side: sig.side,
                px: sig.limit,
                qty: sig.qty,
                post_only: false,
                tif: Tif::Ioc,
                lane: Lane::Taker,
            };
            self.orders.track(&o, now);
            let cmd_id = self.next_cmd();
            self.send(Command::Place { cmd_id, orders: vec![o] });
        } else {
            let half = (rtt / 2.0).round() as i64;
            self.taker_pending.push(PendingTaker {
                symbol: s,
                side: sig.side,
                limit: sig.limit.to_f64().unwrap_or(0.0),
                qty: sig.qty.to_f64().unwrap_or(0.0),
                decided: now,
                arrive: now + half + taker::SPEED_BUMP_MS as i64,
                edge_bps: sig.edge_bps,
                cost_bps: sig.cost_bps,
                fill: None,
            });
        }
    }

    fn advance_taker(&mut self) {
        let now = self.now;
        let mut done = Vec::new();
        for (i, t) in self.taker_pending.iter_mut().enumerate() {
            if t.fill.is_none() && now >= t.arrive {
                let levels = self.books[t.symbol].levels_to(t.side, t.limit);
                let (filled, vwap) = taker::sweep(&levels, t.qty);
                match vwap {
                    Some(v) if filled > 0.0 => t.fill = Some((filled, v)),
                    _ => done.push((i, None)),
                }
            }
            if let Some((filled, vwap)) = t.fill
                && now >= t.arrive + taker::SCORE_AFTER_MS
            {
                let f = self.models[t.symbol].mark(&self.p);
                done.push((
                    i,
                    f.map(|f| (filled, vwap, t.side.sign() * (f - vwap) / vwap * 1e4 - self.fee_taker)),
                ));
            }
        }
        done.sort_by_key(|(i, _)| std::cmp::Reverse(*i));
        done.dedup_by_key(|(i, _)| *i);
        for (i, r) in done {
            let t = self.taker_pending.remove(i);
            let sym = self.symbol_name(t.symbol).to_owned();
            match r {
                Some((filled, vwap, net)) => {
                    self.taker_net.push(net);
                    self.j("taker_signal", json!({"symbol": sym, "side": t.side, "decided_ms": t.decided, "edge_bps": t.edge_bps,
                        "cost_bps": t.cost_bps, "shadow_result": {"filled": filled, "vwap": vwap, "net_bps_5s": net, "notional": filled * vwap}}));
                }
                None => {
                    self.taker_no_fill += 1;
                    self.j("taker_signal", json!({"symbol": sym, "side": t.side, "decided_ms": t.decided, "shadow_result": {"filled": 0.0, "why": "gone at arrival"}}));
                }
            }
        }
    }

    // ------------------------------------------------------------------ unwind (S3)

    fn advance_unwind(&mut self) {
        let now = self.now;
        for s in 0..self.nsym {
            let (Some(f), Some(inst)) = (self.models[s].mark(&self.p), self.inst[s].clone()) else {
                continue;
            };
            let Some(x) = self.x(s, f) else { continue };
            let ss = &mut self.syms[s];
            if !ss.unwinding && x.abs() > self.p.hard_inv_ratio {
                ss.unwinding = true;
                let sym = self.symbol_name(s).to_owned();
                self.j(
                    "risk",
                    json!({"latch": false, "reason": "hard inventory: unwind", "symbol": sym, "x": x}),
                );
                self.alert(
                    "unwind",
                    "pk-bpx unwind",
                    vec![format!("{sym} x={x:.2} > {}", self.p.hard_inv_ratio)],
                    false,
                );
            }
            let ss = &mut self.syms[s];
            let q = self.ledger.assets.get(&self.cfg.map.symbols[s].asset).map_or(0.0, |a| a.q());
            let target_reached = if self.flatten { inst.qty(q.abs()).is_none() } else { x.abs() <= 1.0 };
            if ss.unwinding && !self.flatten && target_reached {
                ss.unwinding = false;
                let sym = self.symbol_name(s).to_owned();
                self.j("risk", json!({"latch": false, "reason": "unwind done", "symbol": sym, "x": x}));
                continue;
            }
            if !(ss.unwinding || self.flatten)
                || target_reached
                || now - ss.last_unwind_ms < self.p.unwind_every_ms
            {
                continue;
            }
            if self.orders.live().any(|o| o.symbol == s && o.lane == Lane::Unwind) {
                continue;
            }
            // Maker orders first: cancel, then unwind once they are gone.
            if self.orders.live().any(|o| o.symbol == s && o.lane == Lane::Maker) {
                if !self.orders.live().any(|o| o.symbol == s && o.state == OrderState::CancelPending) {
                    self.cancel_all_symbol(s, "unwind", Class::Safety);
                }
                continue;
            }
            if self.risk.halted() && !self.flatten {
                continue;
            }
            ss.last_unwind_ms = now;
            let side = if q > 0.0 { Side::Ask } else { Side::Bid };
            let slip = self.p.unwind_slip_bps / 1e4;
            let px = match side {
                Side::Ask => inst.ask_px(f * (1.0 - slip)),
                Side::Bid => inst.bid_px(f * (1.0 + slip)),
            };
            let qty = inst.qty(q.abs().min(self.p.unwind_chunk_usd / f));
            let (Some(px), Some(qty)) = (px, qty) else { continue };
            if !self.budget.try_spend(Class::Safety, 1.0, now) {
                continue;
            }
            let client_id = self.orders.next_client_id(Lane::Unwind);
            let o = NewOrder {
                client_id,
                symbol: s,
                side,
                px,
                qty,
                post_only: false,
                tif: Tif::Ioc,
                lane: Lane::Unwind,
            };
            self.orders.track(&o, now);
            let sym = self.symbol_name(s).to_owned();
            self.j("decision", json!({"lane": "unwind", "symbol": sym, "side": side, "target_px": px.to_string(), "target_qty": qty.to_string(), "F": f, "x": x, "reason": if self.flatten { "flatten" } else { "hard_inventory" }}));
            let cmd_id = self.next_cmd();
            self.send(Command::Place { cmd_id, orders: vec![o] });
        }
        if self.flatten {
            let left: Vec<(String, f64)> = (0..self.nsym)
                .filter_map(|s| {
                    let q = self.q(s)?;
                    let inst = self.inst[s].as_ref()?;
                    inst.qty(q.abs()).map(|_| (self.symbol_name(s).to_owned(), q))
                })
                .collect();
            let busy = self.orders.live().any(|o| o.lane == Lane::Unwind);
            if left.is_empty() && !busy {
                self.flatten = false;
                self.j("risk", json!({"latch": false, "reason": "flatten done"}));
            }
        }
    }

    // ------------------------------------------------------------------ orders and fills

    fn on_order_update(&mut self, u: BpxOrderUpdate) {
        let sym = self.symbol_of(&u.symbol);
        if !u.symbol.is_empty() && sym.is_none() {
            self.j("foreign_update", json!({"symbol": u.symbol, "event": u.event, "order_id": u.order_id}));
            return;
        }
        let transitions = self.orders.on_update(&u, sym, self.now);
        for t in transitions {
            match t {
                Transition::Filled(f) => self.on_fill(f),
                Transition::Expired { client_id, reason } => {
                    self.j("expired", json!({"client_id": client_id, "reason": reason}));
                }
                Transition::Accepted { .. } => self.risk.on_accept(),
                Transition::Cancelled { .. } => {}
                Transition::Untracked { order_id, client_id, event } => {
                    self.j(
                        "untracked_update",
                        json!({"order_id": order_id, "client_id": client_id, "event": event}),
                    );
                }
                Transition::Unrecognised { client_id, event } => {
                    self.j("unknown_event", json!({"client_id": client_id, "event": event}));
                    self.alert("unknown_event", "pk-bpx unknown order event", vec![event], false);
                }
            }
        }
    }

    fn on_fill(&mut self, f: super::orders::Fill) {
        let now = self.now;
        let s = f.symbol;
        let asset = self.asset(s).to_owned();
        let fair = self.models[s].mark(&self.p).unwrap_or(f.px);
        let mid = self.books[s].mid();
        let x_before = self.x(s, fair);
        let ours = f.lane.is_some();
        if ours || self.live() {
            self.ledger.apply_fill(&asset, f.side, f.px, f.qty, f.fee, &f.fee_symbol, fair, f.maker);
            self.ledger_dirty = true;
        }
        let x_after = self.x(s, fair);
        let edge_bps = f.side.sign() * (fair - f.px) / fair * 1e4;
        let fee_bps = if f.px * f.qty > 0.0 {
            let fee_usdc = if f.fee_symbol.eq_ignore_ascii_case(&asset) { f.fee * fair } else { f.fee };
            fee_usdc / (f.px * f.qty) * 1e4
        } else {
            0.0
        };
        let lane = f.lane.map_or("foreign", Lane::as_str);
        let kind = if self.live() { "fill" } else { "shadow_fill" };
        let fill_ref = format!("{}:{}", f.order_id, f.trade_id);
        let sym = self.symbol_name(s).to_owned();
        let mut rec = json!({"client_id": f.client_id, "order_id": f.order_id, "trade_id": f.trade_id, "symbol": sym,
            "side": f.side, "px": f.px, "qty": f.qty, "maker": f.maker, "fee": f.fee, "fee_symbol": f.fee_symbol, "fee_bps": fee_bps,
            "lane": lane, "F_at_fill": fair, "bpx_mid_at_fill": mid, "edge_bps": edge_bps, "net_bps": edge_bps - fee_bps,
            "x_before": x_before, "x_after": x_after});
        if !self.live() {
            rec["sim"] = json!({"rtt_ms": self.shadow.rtt_ms, "cancel_ahead": self.shadow.cancel_ahead});
        }
        self.j(kind, rec);
        if let Some(l) = f.lane {
            let ls = l.as_str();
            self.markouts.watch(fill_ref.clone(), s, f.side, ls, f.px, now);
            if l == Lane::Maker {
                self.viability.edge.push(edge_bps);
                self.viability.notional += f.px * f.qty;
                self.fill_refs.insert(fill_ref, (f.px * f.qty, edge_bps, 0.0));
            }
        }
        if let Some(why) = self.risk.on_fill(s, now) {
            self.j("guard", json!({"symbol": sym, "kind": "fill_burst", "value": why}));
            self.alert("fill_burst", "pk-bpx fill burst", vec![format!("{sym}: {why}; paused 5 min")], false);
            self.cancel_all_symbol(s, "fill burst", Class::Safety);
        }
    }

    fn on_gateway(&mut self, r: GatewayResult) {
        let now = self.now;
        match r {
            GatewayResult::Placed { outcomes, latency_us, .. } => {
                self.consecutive_timeouts = 0;
                if let Some(l) = self.latency.record(latency_us) {
                    self.j("latency", json!({"rtt_ms": l.ms, "n": l.n, "source": l.source}));
                }
                for o in outcomes {
                    match o {
                        PlaceOutcome::Ack { client_id, order_id, status } => {
                            self.orders.on_ack(client_id, &order_id, &status, now);
                            self.j("order", json!({"client_id": client_id, "order_id": order_id, "status": status, "ack_ms": now, "http_status": 200}));
                        }
                        PlaceOutcome::Rejected { client_id, code, message } => {
                            self.on_reject(client_id, 400, &code, &message)
                        }
                    }
                }
            }
            GatewayResult::PlaceFailed { client_ids, http, code, message, .. } => {
                for id in client_ids {
                    self.on_reject(id, http, &code, &message);
                }
                let m = message.to_ascii_lowercase();
                if m.contains("timestamp") || m.contains("window") || m.contains("clock") {
                    self.latch(&format!("clock rejected by venue: {code}"));
                }
            }
            GatewayResult::PlaceTimeout { client_ids, .. } => {
                self.consecutive_timeouts += 1;
                for id in &client_ids {
                    self.orders.on_timeout(*id, now);
                    self.j("order", json!({"client_id": id, "status": "timeout", "http_status": null}));
                }
                if self.consecutive_timeouts >= 3 {
                    self.j(
                        "risk",
                        json!({"latch": false, "reason": "3 consecutive order timeouts: cancel all"}),
                    );
                    self.cancel_everything("order timeouts");
                    self.consecutive_timeouts = 0;
                }
            }
            GatewayResult::Cancelled { client_id, http, latency_us, .. } => {
                self.orders.on_cancel_result(client_id, http, now);
                self.j("cancel", json!({"client_id": client_id, "http_status": http, "ack_ms": now, "latency_us": latency_us}));
            }
            GatewayResult::CancelFailed { client_id, http, code, message, .. } => {
                self.orders.on_cancel_failed(client_id, now);
                self.j("cancel", json!({"client_id": client_id, "http_status": http, "error": format!("{code}: {message}")}));
            }
            GatewayResult::CancelAllDone { symbol, http, .. } => {
                if http == 200 {
                    let ids: Vec<u32> = self
                        .orders
                        .live()
                        .filter(|o| o.symbol == symbol && o.state == OrderState::CancelPending)
                        .map(|o| o.client_id)
                        .collect();
                    for id in ids {
                        self.orders.on_cancel_result(id, 200, now);
                    }
                }
                let sym = self.symbol_name(symbol).to_owned();
                self.j("cancel", json!({"symbol": sym, "all": true, "http_status": http, "ack_ms": now}));
            }
            GatewayResult::CancelAllFailed { symbol, http, message, .. } => {
                let sym = self.symbol_name(symbol).to_owned();
                self.j("cancel", json!({"symbol": sym, "all": true, "http_status": http, "error": message}));
                self.alert(
                    "cancel_all_failed",
                    "pk-bpx cancel-all failed",
                    vec![format!("{sym}: HTTP {http} {message}")],
                    true,
                );
            }
            GatewayResult::RateLimited { endpoint, backoff_ms, .. } => {
                let (_, recent) = self.budget.on_429(now);
                self.j(
                    "rate_limited",
                    json!({"endpoint": endpoint, "backoff_ms": backoff_ms, "recent_429": recent}),
                );
                if recent as u32 > self.p.max_429_per_min {
                    self.latch("rate limited");
                }
            }
        }
    }

    fn on_reject(&mut self, client_id: u32, http: u16, code: &str, message: &str) {
        let now = self.now;
        let lane = self.orders.get(client_id).map(|o| (o.lane, o.symbol));
        self.orders.on_reject(client_id, now);
        self.risk.on_reject();
        self.j("order", json!({"client_id": client_id, "status": "rejected", "http_status": http, "error": format!("{code}: {}", message.chars().take(160).collect::<String>())}));
        if let Some((Lane::Taker, s)) = lane {
            let ss = &mut self.syms[s];
            ss.taker_rejects.push_back(now);
            while ss.taker_rejects.front().is_some_and(|t| now - t > 10_000) {
                ss.taker_rejects.pop_front();
            }
            if ss.taker_rejects.len() >= 2 {
                ss.taker_off_until = now + 60_000;
            }
        }
        if self.risk.guard.check_latches().is_err() {
            self.on_latched();
        }
    }

    // ------------------------------------------------------------------ reconcile

    fn on_reconcile(&mut self, snap: ReconcileSnapshot) {
        let now = self.now;
        if let Some(fills) = snap.fills {
            for f in fills {
                let u = BpxOrderUpdate {
                    event: "orderFill".into(),
                    event_us: f.ts_ms * 1000,
                    symbol: f.symbol.clone(),
                    client_id: f.client_id,
                    order_id: f.order_id.clone(),
                    side: Some(f.side),
                    status: None,
                    expiry_reason: None,
                    price: None,
                    qty: None,
                    trade_id: Some(f.trade_id),
                    fill_qty: Some(f.qty),
                    fill_px: Some(f.px),
                    executed_qty: None,
                    is_maker: Some(f.is_maker),
                    fee: Some(f.fee),
                    fee_symbol: Some(f.fee_symbol.clone()),
                    post_only: None,
                };
                if self.symbol_of(&f.symbol).is_some() {
                    let before = self.counters.get("fills_backfilled").copied().unwrap_or(0);
                    let n = self.orders.on_update(&u, self.symbol_of(&f.symbol), now);
                    for t in n {
                        if let Transition::Filled(fill) = t {
                            *self.counters.entry("fills_backfilled").or_default() = before + 1;
                            self.on_fill(fill);
                        }
                    }
                }
            }
        }
        if let Some(open) = snap.open_orders {
            let in_venue: HashMap<String, &crate::types::OpenOrder> =
                open.iter().map(|o| (o.order_id.clone(), o)).collect();
            let by_cid: HashMap<u32, &crate::types::OpenOrder> =
                open.iter().filter_map(|o| Some((o.client_id?, o))).collect();
            // Tracked orders: resolve Unknown, count absences.
            let ids: Vec<u32> = self.orders.live().map(|o| o.client_id).collect();
            for id in ids {
                let Some(o) = self.orders.get(id).cloned() else { continue };
                let present = o.order_id.as_ref().is_some_and(|oid| in_venue.contains_key(oid))
                    || by_cid.contains_key(&id);
                if present {
                    if let Some(v) = by_cid.get(&id) {
                        let oid = v.order_id.clone();
                        self.orders.on_ack(id, &oid, "New", now);
                    }
                    if let Some(m) = self.orders.get_mut(id) {
                        m.absent_sweeps = 0;
                        if m.state == OrderState::Unknown {
                            m.state = OrderState::Open;
                        }
                    }
                } else if o.state != OrderState::Pending || now - o.sent_ms > 5_000 {
                    let m = self.orders.get_mut(id).expect("tracked");
                    m.absent_sweeps += 1;
                    if m.absent_sweeps >= 2 {
                        m.state = OrderState::Lost;
                        m.changed_ms = now;
                        self.orders.lost += 1;
                        let sym = self.symbol_name(o.symbol).to_owned();
                        self.j("lost", json!({"client_id": id, "order_id": o.order_id, "symbol": sym, "last_state": o.state}));
                        self.alert(
                            "lost",
                            "pk-bpx lost order",
                            vec![format!("{sym} client {id} ({:?}) absent twice", o.state)],
                            true,
                        );
                    }
                }
            }
            // Untracked open orders.
            for v in &open {
                let tracked = v.client_id.is_some_and(|c| self.orders.get(c).is_some())
                    || self.orders.by_order_id(&v.order_id).is_some();
                if tracked {
                    continue;
                }
                let ours = v.client_id.and_then(Lane::from_client_id).is_some();
                if !ours {
                    self.j(
                        "foreign_order",
                        json!({"symbol": v.symbol, "order_id": v.order_id, "client_id": v.client_id}),
                    );
                    if !self.cfg.allow_foreign_orders {
                        self.alert(
                            "foreign",
                            "pk-bpx foreign order",
                            vec![format!("{} order {} is not ours", v.symbol, v.order_id)],
                            false,
                        );
                    }
                    continue;
                }
                match self.orphan_seen.get(&v.order_id) {
                    Some(first) if now - first >= 15_000 => {
                        if let Some(s) = self.symbol_of(&v.symbol) {
                            let cmd_id = self.next_cmd();
                            self.budget.try_spend(Class::Safety, 1.0, now);
                            self.j(
                                "orphans_removed",
                                json!({"symbol": v.symbol, "order_id": v.order_id, "client_id": v.client_id}),
                            );
                            self.out.commands.push(Command::Cancel {
                                cmd_id,
                                symbol: s,
                                client_id: v.client_id.unwrap_or(0),
                                order_id: Some(v.order_id.clone()),
                            });
                        }
                        self.orphan_seen.remove(&v.order_id);
                    }
                    Some(_) => {}
                    None => {
                        self.orphan_seen.insert(v.order_id.clone(), now);
                    }
                }
            }
            self.orphan_seen.retain(|k, t| in_venue.contains_key(k) && now - *t < 120_000);
        }
        if let Some(bal) = snap.balances {
            self.reconcile_balances(bal);
        }
    }

    /// Adopt venue balances when two consecutive reads agree, nothing is in
    /// flight, and they differ from the ledger (the pk-trader rule).
    fn reconcile_balances(&mut self, bal: BTreeMap<String, AssetBalance>) {
        let agree = self.prev_balances.as_ref().is_some_and(|p| {
            bal.iter().all(|(k, v)| p.get(k).is_some_and(|q| (q.total() - v.total()).abs() < 1e-9))
        });
        self.prev_balances = Some(bal.clone());
        self.reconciled = true;
        let in_flight = self.orders.live().any(|o| o.state.in_flight());
        if !agree || in_flight {
            return;
        }
        let mut drift_usd = 0.0;
        let mut adjusted = Vec::new();
        for s in 0..self.nsym {
            let asset = self.asset(s).to_owned();
            let venue = bal.get(&asset).map_or(0.0, AssetBalance::total);
            let ledger = self.ledger.assets.get(&asset).map_or(0.0, |a| a.base);
            let step = self.inst[s].as_ref().map_or(1e-6, |i| i.step.to_f64().unwrap_or(1e-6));
            if (venue - ledger).abs() > step.max(1e-6) {
                let d = self.ledger.adopt_base(&asset, venue);
                let f = self.models[s].mark(&self.p).unwrap_or(0.0);
                drift_usd += (d * f).abs();
                adjusted.push(json!({"asset": asset, "drift": d, "venue": venue, "ledger": ledger}));
            }
        }
        let usdc = bal.get("USDC").map_or(0.0, AssetBalance::total);
        if (usdc - self.ledger.usdc).abs() > 0.01 {
            let d = self.ledger.adopt_usdc(usdc);
            drift_usd += d.abs();
            adjusted.push(json!({"asset": "USDC", "drift": d, "venue": usdc}));
        }
        if !adjusted.is_empty() {
            self.ledger_dirty = true;
            self.j("reconcile_adjust", json!({"adjusted": adjusted, "drift_usd": drift_usd}));
            self.alert("reconcile", "pk-bpx reconcile drift", vec![format!("drift ${drift_usd:.2}")], false);
            if drift_usd > self.p.reconcile_halt_usd {
                self.latch(&format!("reconcile drift ${drift_usd:.2}"));
            }
        }
    }

    // ------------------------------------------------------------------ feeds and control

    fn on_feed_state(&mut self, feed: FeedId, state: FeedStateKind) {
        self.j("feed", json!({"feed": feed, "state": state}));
        match (feed, state) {
            (FeedId::BpxPrivate, FeedStateKind::Subscribed) => {
                self.priv_up = true;
                self.priv_down_since = None;
                self.priv_cancelled = false;
                // Quote again only after a reconcile following the reconnect.
                self.reconciled = false;
                self.prev_balances = None;
            }
            (FeedId::BpxPrivate, FeedStateKind::Disconnected) => {
                if self.priv_up || self.priv_down_since.is_none() {
                    self.priv_down_since = Some(self.now);
                }
                self.priv_up = false;
            }
            (FeedId::BpxPublic, FeedStateKind::Disconnected | FeedStateKind::Connected) => {
                for s in 0..self.nsym {
                    self.books[s].reset("public feed reconnect");
                    self.eval_symbol(s);
                }
            }
            (FeedId::Binance, FeedStateKind::Disconnected | FeedStateKind::Connected) => {
                let ids: Vec<BookId> = self.table.binance_depth_books().map(|(i, _)| i).collect();
                for i in ids {
                    self.books[i as usize].reset("binance reconnect");
                }
            }
            _ => {}
        }
    }

    pub fn set_instruments(&mut self, markets: &[MarketInfo]) {
        for s in 0..self.nsym {
            let name = self.symbol_name(s).to_owned();
            let Some(m) = markets.iter().find(|m| m.symbol == name) else {
                if self.inst[s].is_some() {
                    self.inst[s] = None;
                    self.j("instrument_changed", json!({"symbol": name, "state": "missing"}));
                    self.cancel_all_symbol(s, "instrument missing", Class::Safety);
                }
                continue;
            };
            if !m.market_type.eq_ignore_ascii_case("SPOT") || !m.quote.eq_ignore_ascii_case("USDC") {
                self.j("instrument", json!({"symbol": name, "refused": "not a USDC spot market", "market_type": m.market_type}));
                continue;
            }
            let Ok(inst) = Instrument::from_market(m) else {
                self.j("instrument", json!({"symbol": name, "refused": "bad filters"}));
                continue;
            };
            let changed = self.inst[s].as_ref().map(|i| (i.grid(), i.state.clone()))
                != Some((inst.grid(), inst.state.clone()));
            let first = self.inst[s].is_none();
            if changed {
                let kind = if first { "instrument" } else { "instrument_changed" };
                self.j(kind, json!({"symbol": name, "tick": inst.tick.to_string(), "step": inst.step.to_string(), "min_qty": inst.min_qty.to_string(), "state": inst.state}));
                if !first {
                    self.cancel_all_symbol(s, "instrument changed", Class::Safety);
                }
                if self.inst[s].as_ref().is_none_or(|i| i.tick != inst.tick) {
                    self.books[s].set_tick(inst.tick_f());
                }
            }
            self.inst[s] = Some(inst);
        }
    }

    fn on_control(&mut self, msg: ControlMsg) {
        match msg {
            ControlMsg::Kill { reason } => self.latch(&format!("kill: {reason}")),
            ControlMsg::Ack => {
                if self.risk.halted() {
                    self.risk.acknowledge();
                    self.j("risk", json!({"latch": false, "reason": "acknowledged"}));
                }
            }
            ControlMsg::Flatten => {
                self.flatten = true;
                self.j("risk", json!({"latch": false, "reason": "flatten requested"}));
                for s in 0..self.nsym {
                    self.cancel_all_symbol(s, "flatten", Class::Safety);
                }
            }
            ControlMsg::Clock { offset_ms, error } => {
                if let Some(o) = offset_ms
                    && o > 100
                {
                    self.latch(&format!("clock offset {o} ms > 100 ms"));
                }
                if let Some(e) = error {
                    self.latch(&format!("clock check failed: {e}"));
                }
            }
            ControlMsg::JournalFailed { error } => self.latch(&format!("journal write failed: {error}")),
            ControlMsg::QueueOverflow => self.latch("event queue overflow"),
            ControlMsg::Fees { maker_bps, taker_bps, source } => {
                self.fee_maker = maker_bps;
                self.fee_taker = taker_bps;
                self.shadow.fee_maker_bps = maker_bps;
                self.shadow.fee_taker_bps = taker_bps;
                self.fee_source = source.clone();
                self.j("fees", json!({"maker_bps": maker_bps, "taker_bps": taker_bps, "source": source}));
            }
            ControlMsg::StartBalances { balances } => {
                let usdc = balances.get("USDC").map_or(0.0, AssetBalance::total);
                let mut bases = BTreeMap::new();
                for s in 0..self.nsym {
                    let asset = self.asset(s).to_owned();
                    let base = balances.get(&asset).map_or(0.0, AssetBalance::total);
                    let q0 = self.cfg.asset_cfg(&asset).target_base.unwrap_or(base);
                    bases.insert(asset, (base, q0));
                }
                if self.ledger.initialised {
                    // Restored ledger: reconcile adopts venue values.
                    for (asset, (base, _)) in &bases {
                        self.ledger.adopt_base(asset, *base);
                    }
                    self.ledger.adopt_usdc(usdc);
                } else {
                    self.ledger.init(usdc, &bases);
                }
                self.pending_init = false;
                self.ledger_dirty = true;
                self.j("start_balances", json!({"usdc": usdc, "bases": bases}));
            }
            ControlMsg::LiveReady => {
                self.live_ready = true;
                self.j("live_ready", json!({}));
            }
            ControlMsg::Shutdown => {
                self.shutdown = true;
                self.cancel_everything("shutdown");
            }
            ControlMsg::Instruments { markets } => self.set_instruments(&markets),
        }
    }

    pub fn latch(&mut self, why: &str) {
        if self.risk.latch(why) {
            self.on_latched();
        }
    }

    fn on_latched(&mut self) {
        let why = self.risk.halt_reason().unwrap_or_default();
        self.j("risk", json!({"latch": true, "reason": why, "state": self.risk.guard.status()}));
        self.alert("halt", "pk-bpx HALTED", vec![why], true);
        self.cancel_everything("halt");
    }

    // ------------------------------------------------------------------ tick

    fn on_tick(&mut self) {
        let now = self.now;
        for id in self.orders.expire_timeouts(now) {
            self.j("order", json!({"client_id": id, "status": "unknown", "reason": "no answer in 2 s"}));
        }
        // Private stream down past the grace: cancel everything once.
        if self.live()
            && !self.priv_up
            && !self.priv_cancelled
            && self.priv_down_since.is_some_and(|t| now - t > self.p.priv_ws_grace_ms)
        {
            self.priv_cancelled = true;
            self.j(
                "guard",
                json!({"kind": "private_ws_down", "value": now - self.priv_down_since.unwrap_or(now)}),
            );
            self.cancel_everything("private stream down");
        }
        for s in 0..self.nsym {
            if !self.books[s].synced() && self.books[s].want_snapshot(now) {
                self.out.snapshot_requests.push(s as BookId);
            }
        }
        let ids: Vec<BookId> = self.table.binance_depth_books().map(|(i, _)| i).collect();
        for i in ids {
            if !self.books[i as usize].synced() && self.books[i as usize].want_snapshot(now) {
                self.out.snapshot_requests.push(i);
            }
        }
        if now - self.last_1hz >= 1_000 {
            self.last_1hz = now;
            self.once_a_second();
        }
        self.advance_taker();
        self.advance_unwind();
        for s in 0..self.nsym {
            self.eval_symbol(s);
        }
    }

    fn once_a_second(&mut self) {
        let now = self.now;
        // Basis samples and the per-second series.
        for s in 0..self.nsym {
            let b = &self.books[s];
            if b.synced()
                && let (Some(mid), Some(spread)) = (b.mid(), b.spread_bps())
            {
                self.models[s].sample_basis(mid, spread, now, &self.p);
            }
            self.leadlag[s].on_tick(now);
            let m = &self.models[s];
            let fair = m.fair(&self.p);
            let mid = self.books[s].mid();
            let bid_q = self.orders.live_side(s, Side::Bid, Some(Lane::Maker)).first().map(|o| o.px_f());
            let ask_q = self.orders.live_side(s, Side::Ask, Some(Lane::Maker)).first().map(|o| o.px_f());
            let inv_usd = self.q(s).zip(m.mark(&self.p)).map(|(q, f)| q * f);
            if let Some(series) = &self.series {
                series.write().push(self.symbol_name(s), json!([now, fair, mid, bid_q, ask_q, inv_usd]));
            }
            if m.f_raw.is_some() {
                let (bb, ba) = (b.best_bid().map(|l| l.px), b.best_ask().map(|l| l.px));
                let asset = self.asset(s).to_owned();
                let rec = json!({"asset": asset, "F_raw": m.f_raw, "F": fair, "c": m.c, "basis_bps": m.basis_last.map(|x| x * 1e4),
                    "basis_ewma_bps": m.basis.map(|x| x * 1e4), "sigma_1s_bps": m.sigma_bps(), "bpx_bid": bb, "bpx_ask": ba,
                    "bin_bid": m.primary.bid.map(|l| l.px), "bin_ask": m.primary.ask.map(|l| l.px), "inv_usd": inv_usd});
                self.j("fair", rec);
            }
        }
        // Markouts.
        let refs: Vec<(Option<f64>, Option<f64>)> =
            (0..self.nsym).map(|s| (self.models[s].mark(&self.p), self.books[s].mid())).collect();
        let records = self.markouts.poll(now, &|s| refs[s]);
        for r in records {
            if r.lane == "maker"
                && let Some(v) = r.vs_fair_bps
            {
                if r.horizon_s == 5 {
                    self.viability.m5.push(v);
                }
                if r.horizon_s == 30 {
                    self.viability.m30.push(v);
                    if let Some(x) = self.fill_refs.get_mut(&r.fill_ref) {
                        x.2 = v;
                    }
                }
            }
            let sym = self.symbol_name(r.symbol).to_owned();
            self.j("markout", json!({"fill_ref": r.fill_ref, "symbol": sym, "lane": r.lane, "horizon_s": r.horizon_s, "vs_fair_bps": r.vs_fair_bps, "vs_bpx_mid_bps": r.vs_mid_bps}));
        }
        if self.fill_refs.len() > 20_000 {
            self.fill_refs.clear();
        }
        // Adverse fills: −30 bp average 5 s markout over the last 20 maker fills pauses the symbol.
        for s in 0..self.nsym {
            if let Some(avg) = self.markouts.adverse_avg(s)
                && avg <= self.p.adverse_halt_bps
            {
                self.markouts.reset_adverse(s);
                self.risk.pause(s, now, "adverse fills");
                let sym = self.symbol_name(s).to_owned();
                self.j("guard", json!({"symbol": sym, "kind": "adverse", "value": avg}));
                self.alert(
                    "adverse",
                    "pk-bpx adverse fills",
                    vec![format!("{sym} avg 5 s markout {avg:.1} bp: paused 5 min")],
                    false,
                );
                self.cancel_all_symbol(s, "adverse fills", Class::Safety);
            }
        }
        // P&L, day roll, drawdown, daily loss.
        let fairs = self.fairs();
        let pnl = self.ledger.pnl(&fairs);
        if pnl > self.ledger.pnl_high {
            self.ledger.pnl_high = pnl;
        }
        let day = Utc
            .timestamp_millis_opt(now)
            .single()
            .map(|t| t.format("%Y-%m-%d").to_string())
            .unwrap_or_default();
        if let Some((d, day_pnl)) = self.ledger.roll_day(&day, pnl) {
            self.j("daily", json!({"day": d, "pnl": day_pnl}));
            self.alert(
                "daily",
                "pk-bpx daily",
                vec![format!("{d}: {day_pnl:+.2} USDC ({})", self.mode.as_str())],
                true,
            );
        }
        let day_pnl = pnl - self.ledger.day_start_pnl;
        let dd = (self.ledger.pnl_high - pnl).max(0.0);
        if self.ledger.initialised
            && !self.pending_init
            && let Some(why) = self.risk.set_pnl(day_pnl, dd)
        {
            let _ = why;
            self.on_latched();
        }
        if self.live() {
            // Reconcile spends account weight too (balances + open orders every 15 s).
            if now % 15_000 < 1_000 {
                self.budget.try_spend(Class::Safety, 2.0, now);
            }
        }
        if now - self.last_leadlag_journal >= 3_600_000 {
            self.last_leadlag_journal = now;
            let panel: Vec<Value> = (0..self.nsym)
                .map(|s| json!({"symbol": self.symbol_name(s), "panel": self.leadlag[s].status()}))
                .collect();
            self.j("leadlag", json!({"panel": panel}));
        }
        self.orders.prune(now);
    }

    pub fn fairs(&self) -> BTreeMap<String, f64> {
        (0..self.nsym)
            .filter_map(|s| Some((self.asset(s).to_owned(), self.models[s].mark(&self.p)?)))
            .collect()
    }

    fn mids(&self) -> BTreeMap<String, f64> {
        (0..self.nsym).filter_map(|s| Some((self.asset(s).to_owned(), self.books[s].mid()?))).collect()
    }

    // ------------------------------------------------------------------ status

    pub fn viability_table(&self) -> Value {
        const TIERS: [(&str, f64); 7] = [
            ("tier1", 8.0),
            ("tier3", 6.0),
            ("tier6", 3.0),
            ("vip2", 0.0),
            ("mm1", 0.0),
            ("mm3", -0.25),
            ("mm5", -0.5),
        ];
        let v = &self.viability;
        let row = |fee: f64| {
            json!({
                "fee_bps": fee,
                "net_bps_edge": v.edge.mean().map(|m| m - fee),
                "net_bps_5s": v.m5.mean().map(|m| m - fee),
                "net_bps_30s": v.m30.mean().map(|m| m - fee),
                "net_usd_30s": v.m30.mean().map(|m| v.notional * (m - fee) / 1e4),
            })
        };
        let tiers: serde_json::Map<String, Value> =
            TIERS.iter().map(|(k, f)| ((*k).to_owned(), row(*f))).collect();
        json!({"fills": v.edge.n(), "notional": v.notional, "edge_bps": v.edge.mean(), "markout_5s_bps": v.m5.mean(),
               "markout_30s_bps": v.m30.mean(), "actual_fee_bps": self.fee_maker, "actual": row(self.fee_maker), "tiers": tiers,
               "break_even_fee_bps_30s": v.m30.mean()})
    }

    pub fn status(&self) -> Value {
        let now = self.now;
        let fairs = self.fairs();
        let assets: Vec<Value> = (0..self.nsym)
            .map(|s| {
                let b = &self.books[s];
                let t = self.syms[s].last_target.as_ref();
                json!({
                    "symbol": self.symbol_name(s),
                    "asset": self.asset(s),
                    "model": self.models[s].status(now, &self.p),
                    "book": {"state": b.state, "bid": b.best_bid(), "ask": b.best_ask(), "spread_bps": b.spread_bps(),
                             "age_ms": b.age_ms(now), "gaps": b.gaps, "resyncs": b.resyncs, "crossed_ms": b.crossed_ms_total,
                             "depth_10bps": b.depth_within_bps(10.0)},
                    "instrument": self.inst[s],
                    "target": t.map(|t| json!({"h_bps": t.h_bps, "r": t.r, "bids": t.bids.iter().map(|(p, q)| [p.to_string(), q.to_string()]).collect::<Vec<_>>(),
                        "asks": t.asks.iter().map(|(p, q)| [p.to_string(), q.to_string()]).collect::<Vec<_>>(), "bid_why": t.bid_why, "ask_why": t.ask_why})),
                    "blocked": self.syms[s].why_not,
                    "q": self.q(s),
                    "x": self.models[s].mark(&self.p).and_then(|f| self.x(s, f)),
                    "unwinding": self.syms[s].unwinding,
                    "leadlag": self.leadlag[s].status(),
                })
            })
            .collect();
        let mut budget = self.budget.clone();
        json!({
            "now_ms": now,
            "mode": self.mode.as_str(),
            "lanes": {"maker": self.cfg.maker, "taker": self.cfg.taker, "taker_live": self.cfg.taker_live},
            "live": {"ready": self.live_ready, "private_ws": self.priv_up, "reconciled": self.reconciled},
            "fingerprint": self.cfg.fingerprint,
            "fees": {"maker_bps": self.fee_maker, "taker_bps": self.fee_taker, "source": self.fee_source},
            "assets": assets,
            "conversion": {"mid": self.conv.l1.mid(), "age_ms": now - self.conv.l1.ms},
            "orders": self.orders.summary(),
            "ledger": self.ledger.status(&fairs, &self.mids()),
            "risk": self.risk.status(now),
            "budget": {"headroom": budget.headroom(now), "denied": budget.denied, "total_429": budget.total_429},
            "latency": self.latency.current(),
            "shadow": self.shadow.status(),
            "taker": {"signals": self.taker_signals, "fired": self.taker_fired, "no_fill": self.taker_no_fill,
                      "scored": self.taker_net.n(), "net_bps_mean": self.taker_net.mean(), "net_bps_se": self.taker_net.se(),
                      "ci95_low": self.taker_net.mean().zip(self.taker_net.se()).map(|(m, s)| m - 1.96 * s)},
            "viability": self.viability_table(),
            "markouts": self.markouts.status(),
            "flatten": self.flatten,
            "counters": self.counters,
        })
    }

    pub fn recent(&self) -> Value {
        Value::Array(self.recent.iter().cloned().collect())
    }

    pub fn leadlag_panel(&self) -> Value {
        Value::Array(
            (0..self.nsym)
                .map(|s| json!({"symbol": self.symbol_name(s), "panel": self.leadlag[s].status()}))
                .collect(),
        )
    }

    pub fn markouts_status(&self) -> Value {
        self.markouts.status()
    }

    pub fn ready(&self) -> bool {
        let books = (0..self.nsym).all(|s| self.books[s].synced());
        let warm = (0..self.nsym).all(|s| self.models[s].basis_warm(&self.p));
        let private = !self.live() || (self.priv_up && self.reconciled);
        books && warm && private && !self.risk.halted()
    }

    pub fn has_live_orders(&self) -> bool {
        self.orders.live().next().is_some()
    }
}
