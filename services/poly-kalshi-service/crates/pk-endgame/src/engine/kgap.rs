//! The Kalshi-lead rule (`kg`): the Polymarket US pattern on Polymarket.
//!
//! On Polymarket US, Kalshi's book moved first and the Polymarket US ask
//! followed within ~2 s; buying the side cheaper than Kalshi's mid and selling
//! it into the bids 2 s later paid, holding to settlement did not (pk-pmus
//! epochs 6–7). This rule tries the same on Polymarket's 15-minute markets,
//! whose Kalshi twin is the same window on BRTI (Polymarket settles on
//! Chainlink, so holding carries basis risk; the short exit does not).
//!
//! From `after_open_s` after the open to `before_close_s` before the close,
//! on every Kalshi or Polymarket book change: buy the side whose ask is
//! `min_edge`..=`max_edge` under Kalshi's mid for that side after the taker
//! fee, once per coin-window, `PK_EG_KG_SIZE` shares (10 flat, or a study
//! rule such as kelly_c), a FAK limit at the ask + 1¢ capped at `min_net_edge`
//! of edge. Paper fills land `paper_latency_ms` later against the book then
//! (`PK_EG_EXEC=sim`: at the simulated order path's arrival, with a
//! `kg_ref_fill` at the fixed latency beside it). The position is sold into the bids `exit_ms` after the fill
//! (the traded exit); exits at `probe_ms` and holding to settlement are
//! journaled beside it. Separate from the endgame rule's positions, P&L and halt.
//!
//! | Journal record | |
//! |---|---|
//! | `kg_decision`, `kg_fill`, `kg_no_fill` | an entry and what its paper order got |
//! | `kg_ref_fill` | sim: the same order filled at the fixed paper latency |
//! | `kg_exit` | a sale into the bids at one delay (`traded` = the rule's exit) |
//! | `kg_settle` | Polymarket's outcome: the traded P&L, holding's, and each exit's |
//! | `kg_shadow_fill`, `kg_shadow_no_fill`, `kg_shadow_exit`, `kg_shadow_settle` | the `ask3` shadow (below) |
//!
//! Shadow `ask3` (paper only, never in the open-cost cap or the PREREG read):
//! every decision also places the same size at a limit of the ask + 3¢, capped
//! so at least 2¢ of edge after the fee remains. It lands at the same arrival,
//! is sold at the same delays and settles in the same window, so its fills and
//! P&L compare directly with the traded order's on the same decisions.

use super::*;
use pk_core::hedge::{Hedge, hedge_walk};

mod spotlead;
pub(super) use spotlead::{SL_LIVE, SPOT_LEAD};

/// Why live Kalshi-lead entries stopped.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KgHalt {
    pub day: String,
    pub reason: String,
    /// An order error: stays until cleared by hand (a day loss clears next day).
    pub sticky: bool,
}

/// Polymarket errors in a row that stop live entries.
const PM_ERRORS_HALT: u32 = 3;

fn floor2(x: f64) -> f64 {
    ((x * 100.0) + 1e-9).floor() / 100.0
}

/// The shadow variant: limit = ask + this, ...
const SHADOW: &str = "ask3";
const SHADOW_OFFSET: f64 = 0.03;
/// ... capped so this much edge after the fee remains.
const SHADOW_MIN_NET: f64 = 0.02;

/// The journal type for `base` ("fill", "exit", ...) of the traded order or the shadow.
fn kg_type(variant: &str, base: &str) -> &'static str {
    if variant == SPOT_LEAD || variant == SL_LIVE {
        return match base {
            "fill" => "sl_fill",
            "no_fill" => "sl_no_fill",
            "exit" => "sl_exit",
            "live_exit_sent" => "sl_live_exit_sent",
            "live_exit" => "sl_live_exit",
            _ => "sl_settle",
        };
    }
    match (variant.is_empty(), base) {
        (true, "fill") => "kg_fill",
        (true, "no_fill") => "kg_no_fill",
        (true, "exit") => "kg_exit",
        (true, "live_exit_sent") => "kg_live_exit_sent",
        (true, "live_exit") => "kg_live_exit",
        (true, _) => "kg_settle",
        (false, "fill") => "kg_shadow_fill",
        (false, "no_fill") => "kg_shadow_no_fill",
        (false, "exit") => "kg_shadow_exit",
        (false, _) => "kg_shadow_settle",
    }
}

/// A filled Kalshi-lead position, until Polymarket resolves its window.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KgPos {
    pub id: u64,
    pub asset: String,
    pub open: i64,
    pub up: bool,
    pub token: String,
    pub shares: f64,
    pub usd: f64,
    pub fee: f64,
    pub entry_ns: i64,
    pub edge: f64,
    /// Exit delays still to sell at (ms after the fill).
    pub due: Vec<i64>,
    pub exits: Vec<KgExit>,
    pub epoch: String,
    /// "" for the traded order, else the shadow's name.
    #[serde(default)]
    pub variant: String,
    /// Live: a real Polymarket fill, held to settlement (its exits are paper).
    #[serde(default)]
    pub live: bool,
    /// Live: what the Kalshi hedge got (`None` until it answers, or none sent).
    #[serde(default)]
    pub hedge: Option<Hedge>,
    /// Live exit: the sell went out (it is sent once, even across a restart).
    #[serde(default)]
    pub live_exit_sent: bool,
    /// Live exit: what the sells got, and the P&L already booked for them.
    #[serde(default)]
    pub live_sold: f64,
    #[serde(default)]
    pub live_proceeds: f64,
    #[serde(default)]
    pub live_exit_fee: f64,
    #[serde(default)]
    pub live_booked: f64,
    /// Live exit: shares the wallet still held after the sell, when read
    /// (settlement pays on these, not on the ledger's remainder).
    #[serde(default)]
    pub live_held_after: Option<f64>,
}

impl KgPos {
    /// Live: the shares still held (all of them until the exit sells).
    fn live_left(&self) -> f64 {
        let ledger = (self.shares - self.live_sold).max(0.0);
        self.live_held_after.map_or(ledger, |h| h.min(ledger))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KgExit {
    pub delay_ms: i64,
    pub traded: bool,
    pub sold: f64,
    pub proceeds: f64,
    pub fee: f64,
}

/// A decision's bookkeeping, done after its order is on its way
/// ([`Engine::finish_kg`]): the journal record, the sizing study, the
/// sim's fixed-latency twin, the paper signature and the ask3 shadow.
#[derive(Clone, Debug)]
pub(super) struct KgPost {
    id: u64,
    asset: usize,
    open: i64,
    up: bool,
    token: String,
    trigger: &'static str,
    kq: KQuote,
    fair: f64,
    ask: f64,
    bid: Option<f64>,
    fee: f64,
    edge: f64,
    limit: f64,
    shadow_limit: f64,
    shares: f64,
    size_target: f64,
    left: f64,
    book_age_ms: Option<i64>,
    poly_silence_ms: i64,
    instant: (f64, f64, f64),
    live: bool,
    t_ns: i64,
    fill_at_ns: i64,
    /// The newest Kalshi frame's arrival (the feed's stamp) at the decision.
    frame_ns: i64,
}

/// A Kalshi-lead order between its decision and its paper fill.
#[derive(Clone, Debug)]
pub(super) struct KgOrder {
    id: u64,
    asset: usize,
    open: i64,
    up: bool,
    token: String,
    limit: f64,
    shares: f64,
    edge: f64,
    decision_ns: i64,
    fill_at_ns: i64,
    variant: &'static str,
}

impl KgOrder {
    pub(super) fn fill_at_ns(&self) -> i64 {
        self.fill_at_ns
    }
}

/// Sim: a Kalshi-lead decision also filled at the fixed paper latency, so the
/// two fill models are compared on the same decisions (`kg_ref_fill`).
#[derive(Clone, Debug)]
pub(super) struct KgRef {
    id: u64,
    asset: usize,
    open: i64,
    token: String,
    limit: f64,
    shares: f64,
    decision_ns: i64,
    at_ns: i64,
}

impl KgRef {
    pub(super) fn at_ns(&self) -> i64 {
        self.at_ns
    }
}

/// A sale of `shares` into `book`'s bids: (sold, proceeds, fee).
fn walk_bids(book: &Book, shares: f64, rate: f64, exponent: f64) -> (f64, f64, f64) {
    if book.snapshot_ns.is_none() {
        return (0.0, 0.0, 0.0);
    }
    let (mut sold, mut usd, mut fee) = (0.0, 0.0, 0.0);
    for (&k, &size) in book.bids.iter().rev() {
        let q = size.min(shares - sold);
        if q <= 1e-9 {
            break;
        }
        let px = pk_core::num::key_px(k);
        sold += q;
        usd += q * px;
        fee += taker_fee(px, q, rate, exponent);
    }
    (sold, usd, fee)
}

/// Exits later than this after their time are journaled as missed (a restart).
const LATE_MS: i64 = 5_000;

impl Engine {
    pub(super) fn kg_open_cost(&self) -> f64 {
        let held: f64 = self
            .p
            .kg
            .iter()
            .filter(|p| p.variant.is_empty() && (p.live || !p.due.is_empty()))
            .map(|p| {
                let left = if p.live { (p.shares - p.live_sold).max(0.0) / p.shares.max(1e-9) } else { 1.0 };
                (p.usd + p.fee) * left + p.hedge.as_ref().map_or(0.0, |h| h.usd + h.fee)
            })
            .sum();
        held + self.kg_pending.iter().filter(|o| o.variant.is_empty()).map(|o| o.limit * o.shares).sum::<f64>()
            + self.kg_inflight.values().filter(|o| o.variant.is_empty()).map(|o| o.limit * o.shares).sum::<f64>()
    }

    /// Live spot lead: what its open positions (the unsold part) and orders in flight cost.
    pub(super) fn sl_open_cost(&self) -> f64 {
        let held: f64 = self
            .p
            .kg
            .iter()
            .filter(|p| p.variant == SL_LIVE && p.live)
            .map(|p| (p.usd + p.fee) * (p.shares - p.live_sold).max(0.0) / p.shares.max(1e-9))
            .sum();
        held + self.kg_inflight.values().filter(|o| o.variant == SL_LIVE).map(|o| o.limit * o.shares).sum::<f64>()
    }

    /// Live spot lead: are its entries stopped now? (an order-error halt, or its own day loss)
    pub(super) fn sl_halted(&self, t_ns: i64) -> bool {
        self.p.kg_halt.as_ref().is_some_and(|h| h.sticky)
            || self.p.sl_halt.as_ref().is_some_and(|h| h.day == day_of(t_ns / NS))
    }

    /// Sends a live entry: the action, and the order kept until its result.
    pub(super) fn kg_send(&mut self, order: KgOrder, asset: String, ask: f64) {
        let id = order.id;
        self.kg_actions.push(Action::KgEnter {
            id,
            asset,
            token: order.token.clone(),
            limit: order.limit,
            shares: order.shares,
            ask,
        });
        self.kg_inflight.insert(id, order);
        self.kg_frame_ns.insert(id, self.k_last_frame_ns);
    }

    /// Live: are kg entries stopped now?
    pub(super) fn kg_halted(&self, t_ns: i64) -> bool {
        self.p.kg_halt.as_ref().is_some_and(|h| h.sticky || h.day == day_of(t_ns / NS))
    }

    pub(super) fn kg_halt(&mut self, reason: String, sticky: bool, t_ns: i64) {
        if self.p.kg_halt.as_ref().is_some_and(|h| h.sticky) {
            return;
        }
        let h = KgHalt { day: day_of(t_ns / NS), reason, sticky };
        self.record(t_ns, "kg_halt", json!({"day": h.day, "reason": h.reason, "sticky": sticky, "epoch": self.cfg.epoch}));
        self.p.kg_halt = Some(h);
        self.dirty = true;
    }

    /// Evaluates the Kalshi-lead rule on asset `i`'s live window.
    pub fn evaluate_kg(&mut self, i: usize, t_ns: i64, trigger: &'static str) {
        let kg = &self.cfg.kg;
        if !kg.on || self.killed {
            return;
        }
        let now_s = t_ns / NS;
        let open = now_s - now_s.rem_euclid(WINDOW_S);
        let Some(w) = self.windows.get(&(i, open)).cloned() else { return };
        let since_open = t_ns as f64 / NS as f64 - open as f64;
        let left = (open + WINDOW_S) as f64 - t_ns as f64 / NS as f64;
        if since_open < kg.after_open_s as f64 || left <= kg.before_close_s as f64 {
            return;
        }
        if kg.assets.as_ref().is_some_and(|a| !a.iter().any(|x| x.eq_ignore_ascii_case(&w.asset))) {
            return;
        }
        let gate = |e: &mut Self, why: &'static str| e.wstate.entry((i, open)).or_default().kg_gate = Some(why);
        if self.wstate.get(&(i, open)).is_some_and(|s| s.kg_entered) {
            return gate(self, "entries_done");
        }
        let live = kg.live;
        if live && self.kg_halted(t_ns) {
            return gate(self, "kg_halted");
        }
        let poly_silence_ms = (t_ns - self.poly_last_frame_ns) / 1_000_000;
        if poly_silence_ms > self.cfg.max_poly_silence_ms {
            return gate(self, "poly_silent");
        }
        let Some(kq) = self.kalshi_quote(i, open, t_ns) else { return gate(self, "no_kalshi") };
        if kq.ask - kq.bid > kg.kalshi_max_spread + 1e-9 {
            return gate(self, "kalshi_spread");
        }
        let mut sides: Vec<(bool, f64, f64, f64, f64)> = Vec::new(); // (up, Kalshi side mid, ask, fee, edge)
        let mut stale = false;
        for up in [true, false] {
            let Some(b) = self.books.get(w.token(up)) else { continue };
            if b.snapshot_ns.is_none() {
                continue;
            }
            if b.last_update_ns.is_none_or(|u| t_ns - u > self.cfg.max_book_age_ms * 1_000_000) {
                stale = true;
                continue;
            }
            let Some(ask) = b.best_ask() else { continue };
            if !(kg.min_px..=kg.max_px).contains(&ask) {
                continue;
            }
            let fair = if up { kq.mid } else { 1.0 - kq.mid };
            let fee = taker_fee(ask, 1.0, w.fee_rate, w.fee_exponent);
            sides.push((up, fair, ask, fee, fair - ask - fee));
        }
        if sides.is_empty() {
            return gate(self, if stale { "stale_book" } else { "price_range" });
        }
        {
            let top = sides.iter().map(|x| x.4).fold(f64::NEG_INFINITY, f64::max);
            let ws = self.wstate.entry((i, open)).or_default();
            ws.kg_best_edge = Some(ws.kg_best_edge.map_or(top, |e: f64| e.max(top)));
        }
        let (min_edge, max_edge) = (kg.min_edge, kg.max_edge);
        let Some((up, fair, ask, fee, edge)) = sides
            .iter()
            .filter(|x| x.4 >= min_edge - 1e-12 && x.4 <= max_edge + 1e-12)
            .copied()
            .max_by(|a, b| a.4.total_cmp(&b.4))
        else {
            let over = sides.iter().any(|x| x.4 > max_edge);
            return gate(self, if over { "edge_too_big" } else { "edge" });
        };
        let tick = tick_for(ask);
        let cap = fair - fee - kg.min_net_edge;
        let limit = floor_to((ask + self.cfg.limit_offset).min(cap), tick).max(ask);
        let shadow_limit = floor_to((ask + SHADOW_OFFSET).min(fair - fee - SHADOW_MIN_NET), tick).max(ask);
        let max_open_cost = kg.max_open_cost_usd;
        let (mut shares, size_target) = self.kg_size(i, open, up, ask + fee, fair, t_ns);
        // Live: both legs of one trade within PK_EG_KG_TRADE_USD; a fill must be hedgeable.
        let mut leg_cost = limit;
        if live {
            if kg.hedge {
                let Some(k_top) = self.hedge_book(i, open, up, t_ns).and_then(|(lv, _)| lv.first().map(|l| l.0)) else {
                    return gate(self, "no_hedge_book");
                };
                leg_cost = limit + k_top;
            }
            shares = shares.min(floor2(kg.trade_usd / leg_cost));
        }
        if shares < 5.0 - 1e-9 {
            return gate(self, "size_min");
        }
        if self.kg_open_cost() + leg_cost * shares > max_open_cost + 1e-9 {
            return gate(self, "max_open_cost");
        }
        let Some(book) = self.books.get(w.token(up)) else { return };
        let instant = walk(book, limit, shares, w.fee_rate, w.fee_exponent);
        let bid = book.best_bid();
        let book_age_ms = book.last_update_ns.map(|u| (t_ns - u) / 1_000_000);
        let fill_delay_ns = self.fill_delay_ns();
        {
            let ws = self.wstate.entry((i, open)).or_default();
            ws.kg_entered = true;
            ws.kg_gate = Some("fired");
        }
        self.p.next_kg_id += 1;
        let id = self.p.next_kg_id;
        self.dirty = true;
        let token = w.token(up).to_owned();
        let order = KgOrder {
            id,
            asset: i,
            open,
            up,
            token: token.clone(),
            limit,
            shares,
            edge,
            decision_ns: t_ns,
            fill_at_ns: t_ns + fill_delay_ns,
            variant: "",
        };
        // The order first; everything else waits for finish_kg (after dispatch).
        if live {
            self.kg_send(order, w.asset.clone(), ask);
        } else {
            self.kg_pending.push(order);
        }
        self.kg_post.push(KgPost {
            id,
            asset: i,
            open,
            up,
            token,
            trigger,
            kq,
            fair,
            ask,
            bid,
            fee,
            edge,
            limit,
            shadow_limit,
            shares,
            size_target,
            left,
            book_age_ms,
            poly_silence_ms,
            instant,
            live,
            t_ns,
            fill_at_ns: t_ns + fill_delay_ns,
            frame_ns: self.k_last_frame_ns,
        });
    }

    /// The bookkeeping of the decisions since the last call, in order: run by
    /// the app once their orders are dispatched (and by `take_records` and
    /// `tick`, so nothing is left behind).
    pub fn finish_kg(&mut self) {
        if self.kg_post.is_empty() {
            return;
        }
        let paper_latency_ns = self.cfg.paper_latency_ms * 1_000_000;
        for k in std::mem::take(&mut self.kg_post) {
            let asset = self.cfg.assets.get(k.asset).cloned().unwrap_or_default();
            let lat = self.lat_json();
            self.record(
                k.t_ns,
                "kg_decision",
                json!({"id": k.id, "asset": asset, "open": k.open, "side": if k.up { "up" } else { "down" }, "left": r4(k.left),
                       "trigger": k.trigger, "kalshi_bid": r4(k.kq.bid), "kalshi_ask": r4(k.kq.ask), "kalshi_side": r4(k.fair),
                       "kalshi_age_ms": k.kq.age_ms, "ask": k.ask, "bid": k.bid, "fee": r6(k.fee), "edge": r6(k.edge),
                       "limit": r4(k.limit), "shares": k.shares, "book_age_ms": k.book_age_ms, "poly_silence_ms": k.poly_silence_ms,
                       "instant_shares": r4(k.instant.0), "instant_usd": r4(k.instant.1), "epoch": self.cfg.epoch,
                       "mode": if k.live { "live" } else { "paper" },
                       "size_rule": self.cfg.kg.size, "size_target": r4(k.size_target), "lat": lat,
                       "frame_ns": k.frame_ns, "frame_to_decision_us": (k.t_ns - k.frame_ns) / 1_000,
                       "shadow": {"name": SHADOW, "limit": r4(k.shadow_limit)}}),
            );
            // The study sizes every rule itself; its flat rule stays the configured share count.
            self.study_open("kg", k.id, k.asset, k.open, k.up, k.limit, k.fair, k.ask + k.fee, self.cfg.kg.shares, k.t_ns);
            if !k.live {
                self.want_sign("kg", k.id, &k.token, k.limit, k.shares);
            }
            if self.sim.on {
                self.kg_ref.push(KgRef {
                    id: k.id,
                    asset: k.asset,
                    open: k.open,
                    token: k.token.clone(),
                    limit: k.limit,
                    shares: k.shares,
                    decision_ns: k.t_ns,
                    at_ns: k.t_ns + paper_latency_ns,
                });
            }
            self.kg_pending.push(KgOrder {
                id: k.id,
                asset: k.asset,
                open: k.open,
                up: k.up,
                token: k.token,
                limit: k.shadow_limit,
                shares: k.shares,
                edge: k.edge,
                decision_ns: k.t_ns,
                fill_at_ns: k.fill_at_ns,
                variant: SHADOW,
            });
        }
    }

    /// The traded size for a Kalshi-lead entry: `(shares, the rule's target)`.
    /// `flat` is `PK_EG_KG_SHARES`; any other rule is the study's, with its
    /// trade and window caps (the window's dollars already used by this rule's
    /// study twin count), rounded down to 0.01 share.
    fn kg_size(&self, i: usize, open: i64, up: bool, c: f64, q: f64, t_ns: i64) -> (f64, f64) {
        let kg = &self.cfg.kg;
        if kg.size == "flat" {
            return (kg.shares, kg.shares);
        }
        let caps = self.size_caps();
        let beta = self.p.study_cal.get("kg").copied().unwrap_or_default().beta(caps.kelly_shrink, self.cfg.study.cal_prior_n);
        let x = pk_core::hedge::SizeInput { c, q, q_cons: self.cons_q(i, open, up, c, t_ns), beta, flat: kg.shares };
        let rule = pk_core::hedge::RULES.iter().copied().find(|r| *r == kg.size).unwrap_or("flat");
        let tgt = pk_core::hedge::target(rule, &x, &caps);
        let used = self.study_used.get(&("kg", open, rule)).copied().unwrap_or(0.0);
        let want = pk_core::hedge::capped(rule, tgt, c, used, &caps);
        (((want * 100.0) + 1e-9).floor() / 100.0, tgt)
    }

    /// The clock: due paper fills, then due exits.
    pub(super) fn kg_tick(&mut self, t_ns: i64) {
        let (due, keep): (Vec<KgOrder>, Vec<KgOrder>) = self.kg_pending.drain(..).partition(|o| o.fill_at_ns <= t_ns);
        self.kg_pending = keep;
        for o in due {
            self.kg_fill(o, t_ns);
        }
        let (due, keep): (Vec<KgRef>, Vec<KgRef>) = self.kg_ref.drain(..).partition(|o| o.at_ns <= t_ns);
        self.kg_ref = keep;
        for o in due {
            let Some(w) = self.windows.get(&(o.asset, o.open)).cloned() else { continue };
            let book = self.books.get(&o.token);
            let (shares, usd, fee) =
                book.map(|b| walk(b, o.limit, o.shares, w.fee_rate, w.fee_exponent)).unwrap_or((0.0, 0.0, 0.0));
            self.record(
                t_ns,
                "kg_ref_fill",
                json!({"id": o.id, "asset": w.asset, "open": o.open, "held_ms": (t_ns - o.decision_ns) / 1_000_000,
                       "ask_now": book.and_then(Book::best_ask), "shares": r4(shares), "usd": r4(usd), "fee": r6(fee),
                       "avg": if shares > 0.0 { r4(usd / shares) } else { Value::Null }, "epoch": self.cfg.epoch}),
            );
        }
        for n in 0..self.p.kg.len() {
            loop {
                let p = &self.p.kg[n];
                let Some(&d) = p.due.first() else { break };
                let at = p.entry_ns + d * 1_000_000;
                if at > t_ns {
                    break;
                }
                if p.live && d == self.cfg.kg.exit_ms && self.cfg.kg.live_exit && !p.live_exit_sent {
                    self.kg_live_exit(n, t_ns);
                }
                self.kg_exit(n, d, t_ns - at > LATE_MS * 1_000_000, t_ns);
            }
        }
    }

    fn kg_fill(&mut self, o: KgOrder, t_ns: i64) {
        let Some(w) = self.windows.get(&(o.asset, o.open)).cloned() else { return };
        let book = self.books.get(&o.token);
        let ask_now = book.and_then(Book::best_ask);
        let (shares, usd, fee) =
            book.map(|b| walk(b, o.limit, o.shares, w.fee_rate, w.fee_exponent)).unwrap_or((0.0, 0.0, 0.0));
        let body = json!({"id": o.id, "asset": w.asset, "open": o.open, "side": if o.up { "up" } else { "down" },
                          "limit": r4(o.limit), "ask_now": ask_now, "held_ms": (t_ns - o.decision_ns) / 1_000_000,
                          "shares": r4(shares), "usd": r4(usd), "fee": r6(fee),
                          "avg": if shares > 0.0 { r4(usd / shares) } else { Value::Null }, "epoch": self.cfg.epoch,
                          "variant": o.variant});
        if shares <= 1e-9 {
            self.record(t_ns, kg_type(o.variant, "no_fill"), body);
            return;
        }
        self.record(t_ns, kg_type(o.variant, "fill"), body);
        let mut due: Vec<i64> = self.cfg.kg.probe_ms.iter().copied().chain([self.cfg.kg.exit_ms]).collect();
        due.sort_unstable();
        due.dedup();
        self.p.kg.push(KgPos {
            id: o.id,
            asset: w.asset.clone(),
            open: o.open,
            up: o.up,
            token: o.token,
            shares,
            usd,
            fee,
            entry_ns: t_ns,
            edge: o.edge,
            due,
            exits: Vec::new(),
            epoch: self.cfg.epoch.clone(),
            variant: o.variant.to_owned(),
            live: false,
            hedge: None,
            live_exit_sent: false,
            live_sold: 0.0,
            live_proceeds: 0.0,
            live_exit_fee: 0.0,
            live_booked: 0.0,
            live_held_after: None,
        });
        self.dirty = true;
    }

    /// Live: the Polymarket order's result. A fill is booked and hedged on
    /// Kalshi at once, level by level while each contract still locks the
    /// minimum (the study's hedge at the fill); the rest stays unhedged.
    pub fn on_kg_live(&mut self, id: u64, r: LiveResult, t_ns: i64) {
        let Some(o) = self.kg_inflight.remove(&id) else { return };
        let frame_ns = self.kg_frame_ns.remove(&id);
        let Some(w) = self.windows.get(&(o.asset, o.open)).cloned() else { return };
        let fee = if r.shares > 0.0 { taker_fee(r.usd / r.shares, r.shares, w.fee_rate, w.fee_exponent) } else { 0.0 };
        let body = json!({"id": id, "asset": w.asset, "open": o.open, "side": if o.up { "up" } else { "down" },
                          "mode": "live", "limit": r4(o.limit), "shares": r4(r.shares), "usd": r4(r.usd), "fee": r6(fee),
                          "avg": if r.shares > 0.0 { r4(r.usd / r.shares) } else { Value::Null },
                          "order_id": r.order_id, "error": r.error, "note": r.note, "ack_us": r.ack_us,
                          // Decision → order path pickup → bytes on the wire (µs).
                          "dispatch_us": r.start_ns.map(|s| (s - o.decision_ns) / 1_000),
                          "write_us": r.write_us, "sign_us": r.sign_us, "fast": r.fast,
                          "signer": r.direct.map(|d| if d { "direct" } else { "sdk" }), "wire": r.wire,
                          "to_send_us": r.start_ns.zip(r.write_us).map(|(s, w)| (s - o.decision_ns) / 1_000 + w as i64),
                          // Kalshi frame arrival → bytes on the wire (µs).
                          "frame_to_send_us": frame_ns.zip(r.start_ns.zip(r.write_us)).map(|(f, (s, w))| (s - f) / 1_000 + w as i64),
                          "held_ms": (t_ns - o.decision_ns) / 1_000_000, "epoch": self.cfg.epoch, "variant": o.variant});
        if r.error.is_some() && r.shares <= 1e-9 {
            self.kg_pm_errors += 1;
            if self.kg_pm_errors >= PM_ERRORS_HALT {
                self.kg_halt(format!("polymarket: {} errors in a row, last {}", self.kg_pm_errors, r.error.clone().unwrap_or_default()), true, t_ns);
            }
        } else {
            self.kg_pm_errors = 0;
        }
        if r.shares <= 1e-9 {
            self.record(t_ns, kg_type(o.variant, "no_fill"), body);
            return;
        }
        self.record(t_ns, kg_type(o.variant, "fill"), body);
        let mut due: Vec<i64> = self.cfg.kg.probe_ms.iter().copied().chain([self.cfg.kg.exit_ms]).collect();
        due.sort_unstable();
        due.dedup();
        self.p.kg.push(KgPos {
            id,
            asset: w.asset.clone(),
            open: o.open,
            up: o.up,
            token: o.token.clone(),
            shares: r.shares,
            usd: r.usd,
            fee,
            entry_ns: t_ns,
            edge: o.edge,
            due,
            exits: Vec::new(),
            epoch: self.cfg.epoch.clone(),
            variant: o.variant.to_owned(),
            live: true,
            hedge: None,
            live_exit_sent: false,
            live_sold: 0.0,
            live_proceeds: 0.0,
            live_exit_fee: 0.0,
            live_booked: 0.0,
            live_held_after: None,
        });
        self.dirty = true;
        // Only the kg rule hedges (the spot lead never does).
        if !self.cfg.kg.hedge || !o.variant.is_empty() {
            return;
        }
        // The hedge, on Kalshi's book as it stands now.
        let ticker = w.kalshi_ticker.clone();
        let book = self.hedge_book(o.asset, o.open, o.up, t_ns);
        let (Some(ticker), Some((lv, age))) = (ticker, book) else {
            self.record(t_ns, "kg_hedge", json!({"id": id, "asset": w.asset, "open": o.open, "sent": false, "why": "no_kalshi_book", "epoch": self.cfg.epoch}));
            return;
        };
        let pm_cost = (r.usd + fee) / r.shares;
        let (rate, min) = (self.cfg.study.kalshi_fee_rate, self.cfg.study.hedge_min_lock);
        let want = floor2(r.shares);
        let h = hedge_walk(&lv, want, pm_cost, rate, min);
        let count = floor2(h.got);
        if count < 0.01 {
            self.record(t_ns, "kg_hedge", json!({"id": id, "asset": w.asset, "open": o.open, "sent": false, "why": "no_lock",
                                                  "pm_cost": r4(pm_cost), "k_top": lv.first().map(|l| r4(l.0)), "epoch": self.cfg.epoch}));
            return;
        }
        // The worst level the walk took: the IOC's limit (a hedge-side price).
        let mut acc = 0.0;
        let mut worst = lv[0].0;
        for &(px, q) in &lv {
            if acc >= count - 1e-9 {
                break;
            }
            acc += q;
            worst = px;
        }
        // An Up position is hedged by buying No (selling YES at ≥ 1 − worst);
        // a Down position by buying YES at ≤ worst.
        let bid = !o.up;
        let yes_price = if bid { worst } else { 1.0 - worst };
        self.record(
            t_ns,
            "kg_hedge",
            json!({"id": id, "asset": w.asset, "open": o.open, "sent": true, "ticker": ticker,
                   "book_side": if bid { "bid" } else { "ask" }, "yes_price": r4(yes_price), "count": count,
                   "plan_usd": r4(h.usd), "plan_fee": r4(h.fee), "pm_cost": r4(pm_cost),
                   "plan_lock": r4(1.0 - pm_cost - (h.usd + h.fee) / h.got), "book_age_ms": age, "epoch": self.cfg.epoch}),
        );
        self.kg_actions.push(Action::KgHedge { id, ticker, bid, yes_price, count });
    }

    /// Live: the Kalshi hedge's result. An order error stops live entries.
    pub fn on_kg_hedge(&mut self, id: u64, bid: bool, want: f64, f: crate::kalshi_trade::KFill, t_ns: i64) {
        let usd = f.yes_avg.map_or(0.0, |y| f.got * if bid { y } else { 1.0 - y });
        let h = Hedge { want, got: f.got, usd, fee: f.fee };
        let asset = self.p.kg.iter().find(|p| p.id == id && p.live).map(|p| (p.asset.clone(), p.open));
        self.record(
            t_ns,
            "kg_hedge_fill",
            json!({"id": id, "asset": asset.as_ref().map(|a| a.0.clone()), "open": asset.as_ref().map(|a| a.1),
                   "want": want, "got": r4(f.got), "yes_avg": f.yes_avg.map(r4), "usd": r4(usd), "fee": r4(f.fee),
                   "order_id": f.order_id, "ack_us": f.ack_us, "error": f.error, "epoch": self.cfg.epoch}),
        );
        if let Some(p) = self.p.kg.iter_mut().find(|p| p.id == id && p.live) {
            p.hedge = Some(h);
            self.dirty = true;
        }
        if let Some(e) = f.error {
            self.kg_halt(format!("kalshi hedge: {e}"), true, t_ns);
        }
    }

    /// Live: books `pnl` to the UTC day's realized P&L; past the day's loss
    /// limit, entries stop for the day.
    fn kg_book(&mut self, variant: &str, pnl: f64, t_ns: i64) {
        let day = day_of(t_ns / NS);
        self.dirty = true;
        if variant == SL_LIVE {
            let d = self.p.sl_realized.entry(day.clone()).or_default();
            *d += pnl;
            let today = *d;
            let limit = self.cfg.kg.sl_day_loss_usd;
            if today <= -limit && self.p.sl_halt.as_ref().is_none_or(|h| h.day != day) {
                let h = KgHalt { day, reason: format!("day loss {today:.2} ≤ −{limit:.2}"), sticky: false };
                self.record(t_ns, "sl_halt", json!({"day": h.day, "reason": h.reason, "epoch": self.cfg.epoch}));
                self.p.sl_halt = Some(h);
            }
            return;
        }
        let d = self.p.kg_realized.entry(day).or_default();
        *d += pnl;
        let today = *d;
        if today <= -self.cfg.kg.day_loss_usd {
            self.kg_halt(format!("day loss {today:.2} ≤ −{:.2}", self.cfg.kg.day_loss_usd), false, t_ns);
        }
    }

    /// Live exit: sends position `n`'s sell (once; also while entries are
    /// halted or killed, since it takes risk off).
    fn kg_live_exit(&mut self, n: usize, t_ns: i64) {
        let kg = &self.cfg.kg;
        let (ticks, max_loss, retry_ms) = (kg.exit_ticks, kg.exit_max_loss, kg.exit_retry_ms);
        let bid = self.books.get(&self.p.kg[n].token).and_then(Book::best_bid);
        let p = &mut self.p.kg[n];
        p.live_exit_sent = true;
        let entry_avg = p.usd / p.shares.max(1e-9);
        let floor = (entry_avg - max_loss).max(0.01);
        let shares = floor2(p.shares);
        let (id, asset, token, open) = (p.id, p.asset.clone(), p.token.clone(), p.open);
        let variant = p.variant.clone();
        let held_ms = (t_ns - p.entry_ns) / 1_000_000;
        self.dirty = true;
        self.record(
            t_ns,
            kg_type(&variant, "live_exit_sent"),
            json!({"id": id, "asset": asset, "open": open, "shares": shares, "entry_avg": r4(entry_avg),
                   "floor": r4(floor), "ticks": ticks, "bid": bid, "held_ms": held_ms, "epoch": self.cfg.epoch,
                   "variant": variant}),
        );
        self.kg_actions.push(Action::KgExit { id, asset, token, shares, ticks, floor, retry_ms });
    }

    /// Live exit: what the sells got. The sold part's P&L is booked now; the
    /// rest is held to settlement. An exit error (not a credit wait or a bid
    /// under the floor) counts toward the Polymarket error halt.
    pub fn on_kg_exit(&mut self, id: u64, r: LiveResult, t_ns: i64) {
        let Some(n) = self.p.kg.iter().position(|p| p.id == id && p.live) else { return };
        let ai = self.asset_index(&self.p.kg[n].asset).unwrap_or(0);
        let (rate, exponent) =
            self.windows.get(&(ai, self.p.kg[n].open)).map_or((0.0, 1.0), |w| (w.fee_rate, w.fee_exponent));
        let fee = if r.shares > 1e-9 { taker_fee(r.usd / r.shares, r.shares, rate, exponent) } else { 0.0 };
        let exit_ms = self.cfg.kg.exit_ms;
        let p = &mut self.p.kg[n];
        let cost_ps = (p.usd + p.fee) / p.shares.max(1e-9);
        let booked = r.usd - fee - cost_ps * r.shares;
        p.live_sold += r.shares;
        p.live_proceeds += r.usd;
        p.live_exit_fee += fee;
        p.live_booked += booked;
        if r.held_after.is_some() {
            p.live_held_after = r.held_after;
        }
        let paper = p.exits.iter().find(|x| x.delay_ms == exit_ms && x.sold > 1e-9).map(|x| x.proceeds / x.sold);
        let avg = (r.shares > 1e-9).then(|| r.usd / r.shares);
        let body = json!({"id": id, "asset": p.asset, "open": p.open, "side": if p.up { "up" } else { "down" },
                          "shares": r4(p.shares), "sold": r4(r.shares), "usd": r4(r.usd), "fee": r6(fee),
                          "avg": avg.map(r4), "entry_avg": r4(p.usd / p.shares.max(1e-9)), "paper_avg": paper.map(r4),
                          "slip": avg.zip(paper).map(|(a, b)| r4(a - b)), "pnl_sold": r4(booked),
                          "left": r4(p.live_left()), "held_after": r.held_after.map(r4), "tries": r.tries,
                          "order_id": r.order_id, "error": r.error, "note": r.note, "ack_us": r.ack_us,
                          "held_ms": (t_ns - p.entry_ns) / 1_000_000, "epoch": self.cfg.epoch, "variant": p.variant});
        let variant = p.variant.clone();
        self.dirty = true;
        self.record(t_ns, kg_type(&variant, "live_exit"), body);
        if r.shares > 1e-9 {
            self.kg_pm_errors = 0;
        } else if let Some(e) = r.error {
            self.kg_pm_errors += 1;
            if self.kg_pm_errors >= PM_ERRORS_HALT {
                self.kg_halt(format!("polymarket: {} errors in a row, last exit {e}", self.kg_pm_errors), true, t_ns);
            }
        }
        if booked.abs() > 0.0 {
            self.kg_book(&variant, booked, t_ns);
        }
    }

    /// Sells position `n` into the bids at `delay_ms` (paper; each delay is
    /// scored as if the whole position were sold then).
    fn kg_exit(&mut self, n: usize, delay_ms: i64, late: bool, t_ns: i64) {
        let p = self.p.kg[n].clone();
        // Live positions are held to settlement; their exits are paper.
        let traded = !p.live && delay_ms == self.cfg.kg.exit_ms;
        let ai = self.asset_index(&p.asset).unwrap_or(0);
        let (rate, exponent) = self.windows.get(&(ai, p.open)).map_or((0.0, 1.0), |w| (w.fee_rate, w.fee_exponent));
        let book = self.books.get(&p.token);
        let fresh = book.is_some_and(|b| {
            b.last_update_ns.is_some_and(|u| t_ns - u <= self.cfg.max_book_age_ms * 1_000_000)
                && t_ns - self.poly_last_frame_ns <= self.cfg.max_poly_silence_ms * 1_000_000
        });
        let (sold, proceeds, fee) = match book {
            Some(b) if !late && fresh => walk_bids(b, p.shares, rate, exponent),
            _ => (0.0, 0.0, 0.0),
        };
        let best_bid = book.and_then(Book::best_bid);
        let entry_cost = p.usd + p.fee;
        let pnl_sold = proceeds - fee - entry_cost * sold / p.shares.max(1e-9);
        // The spot-lead shadow: where Kalshi and this side's ask stand now (how far they followed).
        let follow = (p.variant == SPOT_LEAD).then(|| {
            json!({"k_mid": self.kalshi_quote(ai, p.open, t_ns).map(|q| r4(q.mid)), "ask_side": book.and_then(Book::best_ask)})
        });
        self.record(
            t_ns,
            kg_type(&p.variant, "exit"),
            json!({"id": p.id, "asset": p.asset, "open": p.open, "side": if p.up { "up" } else { "down" },
                   "delay_ms": delay_ms, "traded": traded, "held_ms": (t_ns - p.entry_ns) / 1_000_000,
                   "missed": if late { Some("late") } else if !fresh { Some("stale_book") } else { None },
                   "shares": r4(p.shares), "entry_avg": r4(p.usd / p.shares.max(1e-9)), "best_bid": best_bid,
                   "sold": r4(sold), "proceeds": r4(proceeds), "fee": r6(fee),
                   "avg": if sold > 1e-9 { r4(proceeds / sold) } else { Value::Null },
                   "pnl_sold": r4(pnl_sold), "per_share_sold": if sold > 1e-9 { r4(pnl_sold / sold) } else { Value::Null },
                   "epoch": p.epoch, "variant": p.variant, "live": p.live, "follow": follow}),
        );
        let p = &mut self.p.kg[n];
        p.due.retain(|&d| d != delay_ms);
        p.exits.push(KgExit { delay_ms, traded, sold, proceeds, fee });
        self.dirty = true;
    }

    /// Polymarket resolved `asset`'s window at `open`: settle its Kalshi-lead positions.
    pub(super) fn kg_resolved(&mut self, asset: &str, open: i64, outcome: &str, kalshi: Option<&str>, t_ns: i64) {
        let (done, keep): (Vec<KgPos>, Vec<KgPos>) =
            std::mem::take(&mut self.p.kg).into_iter().partition(|p| p.asset == asset && p.open == open);
        self.p.kg = keep;
        for p in done {
            let won = (outcome == "yes") == p.up;
            let payout = if won { 1.0 } else { 0.0 };
            let cost = p.usd + p.fee;
            let hold = p.shares * payout - cost;
            // Each exit: shares sold at the bid, any remainder held to settlement.
            let exit_pnl = |x: &KgExit| x.proceeds - x.fee + (p.shares - x.sold) * payout - cost;
            let exits: serde_json::Map<String, Value> =
                p.exits.iter().map(|x| (x.delay_ms.to_string(), json!({"pnl": r4(exit_pnl(x)), "sold": r4(x.sold)}))).collect();
            let traded = p.exits.iter().find(|x| x.traded);
            // Live: held to settlement with its Kalshi hedge (settled on Kalshi's own outcome).
            let k_leg = kalshi_leg(p.hedge.as_ref(), p.up, outcome, kalshi);
            // Live: what the exit sold, plus what was still held, paid at settlement.
            let live_pnl = p.live_proceeds - p.live_exit_fee + p.live_left() * payout - cost;
            let pnl = if p.live { live_pnl + k_leg } else { traded.map_or(hold, exit_pnl) };
            self.dirty = true;
            if p.live {
                // The exit's share of it was booked when it sold.
                self.kg_book(&p.variant, pnl - p.live_booked, t_ns);
            }
            self.record(
                t_ns,
                kg_type(&p.variant, "settle"),
                json!({"id": p.id, "asset": p.asset, "open": p.open, "side": if p.up { "up" } else { "down" },
                       "outcome": outcome, "won": won, "shares": r4(p.shares), "cost": r4(cost), "edge": r6(p.edge),
                       "pnl": r4(pnl), "per_share": r4(pnl / p.shares.max(1e-9)),
                       "sold": traded.map(|x| r4(x.sold)), "hold_pnl": r4(hold), "exits": exits, "epoch": p.epoch,
                       "variant": p.variant, "live": p.live, "kalshi": kalshi, "k_leg": r4(k_leg),
                       "live_sold": p.live.then(|| r4(p.live_sold)), "live_held": p.live.then(|| r4(p.live_left())),
                       "hedge": p.hedge.as_ref().map(|h| json!({"want": h.want, "got": r4(h.got), "usd": r4(h.usd), "fee": r4(h.fee)}))}),
            );
        }
    }

    pub(super) fn kg_prune(&mut self, now_s: i64) {
        let n = self.p.kg.len();
        self.p.kg.retain(|p| p.open + WINDOW_S + RESOLVE_FOR_S + 600 >= now_s);
        if self.p.kg.len() != n {
            self.dirty = true;
        }
    }
}
