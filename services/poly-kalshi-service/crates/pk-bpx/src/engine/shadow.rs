//! The shadow venue (spec §13): deterministic, driven by event time.
//!
//! - Post-only orders go live at `decision + rtt/2`; a crossing one expires
//!   with `PostOnlyTaker`. Others arrive at `decision + rtt/2 + 100 ms` (the
//!   speed bump) and sweep the book as it is then. Cancels act at `+ rtt/2`.
//!   REST acks come back at `+ rtt` (plus the bump for non-post-only).
//! - Maker fills are queue-aware: on placement `queue_ahead` = displayed qty at
//!   our price. A print at our price eats the queue first, then us; a print
//!   through our price fills us fully. A depth decrease at our price that is
//!   not explained by prints counts `PK_BPX_SIM_CANCEL_AHEAD` (50%) as cancels
//!   ahead of us. A book jump through our price with no print fills nothing
//!   (conservative) and is counted as `jump_through`.
//! - Our simulated orders are not in the real book, so they cannot change
//!   prints (`sim_optimism`). Liquidity our sweeps took stays taken until the
//!   venue updates that level.
//!
//! Output is the same events the live venue sends: REST results and
//! `account.orderUpdate`s.

use std::collections::{BTreeMap, HashMap};

use rust_decimal::prelude::ToPrimitive;
use serde_json::{Value, json};

use super::taker::sweep;
use crate::bpx::book::L2Book;
use crate::types::{
    BpxOrderUpdate, Command, Event, GatewayResult, Level, NewOrder, PlaceOutcome, Side, Stamp, SymbolId,
};

pub const SPEED_BUMP_MS: i64 = 100;

#[derive(Clone, Debug)]
enum Action {
    Ack { cmd_id: u64, client_id: u32, order_id: String },
    Activate { order: NewOrder, order_id: String },
    Arrive { order: NewOrder, order_id: String },
    Cancel { cmd_id: u64, client_id: u32, ack_at: i64 },
    CancelAll { cmd_id: u64, symbol: SymbolId, ack_at: i64 },
    Reply(GatewayResult),
}

#[derive(Clone, Debug)]
struct SimOrder {
    order: NewOrder,
    order_id: String,
    px: f64,
    qty: f64,
    filled: f64,
    queue_ahead: f64,
    traded_at_px: f64,
    jumped: bool,
}

#[derive(Clone, Debug)]
pub struct ShadowVenue {
    pub rtt_ms: f64,
    pub cancel_ahead: f64,
    pub fee_maker_bps: f64,
    pub fee_taker_bps: f64,
    actions: BTreeMap<(i64, u64), Action>,
    seq: u64,
    resting: BTreeMap<u32, SimOrder>,
    /// Orders sent but not yet live (activation or arrival scheduled).
    pending: HashMap<u32, i64>,
    consumed: HashMap<(SymbolId, Side, i64), f64>,
    next_oid: u64,
    next_trade: u64,
    pub fills: u64,
    pub jump_through: u64,
    pub post_only_taker: u64,
}

fn half(rtt: f64) -> i64 {
    (rtt / 2.0).round() as i64
}

impl ShadowVenue {
    pub fn new(rtt_ms: f64, cancel_ahead: f64, fee_maker_bps: f64, fee_taker_bps: f64) -> Self {
        Self {
            rtt_ms,
            cancel_ahead,
            fee_maker_bps,
            fee_taker_bps,
            actions: BTreeMap::new(),
            seq: 0,
            resting: BTreeMap::new(),
            pending: HashMap::new(),
            consumed: HashMap::new(),
            next_oid: 0,
            next_trade: 0,
            fills: 0,
            jump_through: 0,
            post_only_taker: 0,
        }
    }

    fn at(&mut self, t: i64, a: Action) {
        self.seq += 1;
        self.actions.insert((t, self.seq), a);
    }

    pub fn submit(&mut self, cmd: &Command, now: i64) {
        let h = half(self.rtt_ms);
        let rtt = self.rtt_ms.round() as i64;
        match cmd {
            Command::Place { cmd_id, orders } => {
                for o in orders {
                    self.next_oid += 1;
                    let order_id = format!("sim-{}", self.next_oid);
                    let bump = if o.post_only { 0 } else { SPEED_BUMP_MS };
                    self.pending.insert(o.client_id, now);
                    if o.post_only {
                        self.at(now + h, Action::Activate { order: o.clone(), order_id: order_id.clone() });
                    } else {
                        self.at(
                            now + h + bump,
                            Action::Arrive { order: o.clone(), order_id: order_id.clone() },
                        );
                    }
                    self.at(
                        now + rtt + bump,
                        Action::Ack { cmd_id: *cmd_id, client_id: o.client_id, order_id },
                    );
                }
            }
            Command::Cancel { cmd_id, client_id, .. } => {
                self.at(
                    now + h,
                    Action::Cancel { cmd_id: *cmd_id, client_id: *client_id, ack_at: now + rtt },
                );
            }
            Command::CancelAll { cmd_id, symbol, .. } => {
                self.at(now + h, Action::CancelAll { cmd_id: *cmd_id, symbol: *symbol, ack_at: now + rtt });
            }
        }
    }

    /// Run every action due by `now`. `books[sym]` is Backpack's book.
    pub fn advance(&mut self, now: i64, books: &[L2Book]) -> Vec<Event> {
        let mut out = Vec::new();
        while let Some((&(t, s), _)) = self.actions.first_key_value() {
            if t > now {
                break;
            }
            let a = self.actions.remove(&(t, s)).expect("present");
            let recv = Stamp { wall_ms: t, mono_ns: 0 };
            match a {
                Action::Ack { cmd_id, client_id, order_id } => out.push(Event::Gateway {
                    result: GatewayResult::Placed {
                        cmd_id,
                        outcomes: vec![PlaceOutcome::Ack { client_id, order_id, status: "New".into() }],
                        latency_us: (self.rtt_ms * 1000.0) as u64,
                    },
                    recv,
                }),
                Action::Reply(result) => out.push(Event::Gateway { result, recv }),
                Action::Activate { order, order_id } => {
                    self.pending.remove(&order.client_id);
                    let book = &books[order.symbol];
                    let px = order.px.to_f64().unwrap_or(0.0);
                    let crosses = match order.side {
                        Side::Bid => book.best_ask().is_some_and(|a| px >= a.px),
                        Side::Ask => book.best_bid().is_some_and(|b| px <= b.px),
                    };
                    if crosses {
                        self.post_only_taker += 1;
                        out.push(update("orderExpired", &order, &order_id, t, |u| {
                            u.expiry_reason = Some("PostOnlyTaker".into())
                        }));
                        continue;
                    }
                    out.push(update("orderAccepted", &order, &order_id, t, |_| {}));
                    let queue_ahead = book.qty_at(order.side, px);
                    let qty = order.qty.to_f64().unwrap_or(0.0);
                    self.resting.insert(
                        order.client_id,
                        SimOrder {
                            order,
                            order_id,
                            px,
                            qty,
                            filled: 0.0,
                            queue_ahead,
                            traded_at_px: 0.0,
                            jumped: false,
                        },
                    );
                }
                Action::Arrive { order, order_id } => {
                    self.pending.remove(&order.client_id);
                    out.push(update("orderAccepted", &order, &order_id, t, |_| {}));
                    let book = &books[order.symbol];
                    let lim = order.px.to_f64().unwrap_or(0.0);
                    let levels: Vec<Level> = book
                        .levels_to(order.side, lim)
                        .into_iter()
                        .map(|l| {
                            let key = (order.symbol, order.side, (l.px * 1e8).round() as i64);
                            Level {
                                px: l.px,
                                qty: (l.qty - self.consumed.get(&key).copied().unwrap_or(0.0)).max(0.0),
                            }
                        })
                        .collect();
                    let want = order.qty.to_f64().unwrap_or(0.0);
                    let fok_short =
                        order.tif == crate::types::Tif::Fok && sweep(&levels, want).0 + 1e-12 < want;
                    let mut left = if fok_short { 0.0 } else { want };
                    let mut filled = 0.0;
                    for l in &levels {
                        if left <= 1e-12 {
                            break;
                        }
                        let take = l.qty.min(left);
                        if take <= 0.0 {
                            continue;
                        }
                        left -= take;
                        filled += take;
                        *self
                            .consumed
                            .entry((order.symbol, order.side, (l.px * 1e8).round() as i64))
                            .or_default() += take;
                        self.next_trade += 1;
                        self.fills += 1;
                        let fee = take * l.px * self.fee_taker_bps / 1e4;
                        let tid = self.next_trade;
                        out.push(update("orderFill", &order, &order_id, t, |u| {
                            u.trade_id = Some(tid);
                            u.fill_qty = Some(take);
                            u.fill_px = Some(l.px);
                            u.executed_qty = Some(filled);
                            u.is_maker = Some(false);
                            u.fee = Some(fee);
                            u.fee_symbol = Some("USDC".into());
                        }));
                    }
                    if filled + 1e-12 < want {
                        out.push(update("orderCancelled", &order, &order_id, t, |_| {}));
                    }
                }
                Action::Cancel { cmd_id, client_id, ack_at } => {
                    if let Some(o) = self.resting.remove(&client_id) {
                        out.push(update("orderCancelled", &o.order, &o.order_id, t, |_| {}));
                        self.at(
                            ack_at,
                            Action::Reply(GatewayResult::Cancelled {
                                cmd_id,
                                client_id,
                                http: 200,
                                latency_us: (self.rtt_ms * 1000.0) as u64,
                            }),
                        );
                    } else if self.pending.contains_key(&client_id) {
                        // Still in flight to the venue: cancel lands after it is live.
                        let retry = t + 1;
                        self.at(retry, Action::Cancel { cmd_id, client_id, ack_at: ack_at.max(retry) });
                    } else {
                        self.at(
                            ack_at,
                            Action::Reply(GatewayResult::CancelFailed {
                                cmd_id,
                                client_id,
                                http: 400,
                                code: "RESOURCE_NOT_FOUND".into(),
                                message: "order not found".into(),
                            }),
                        );
                    }
                }
                Action::CancelAll { cmd_id, symbol, ack_at } => {
                    let ids: Vec<u32> = self
                        .resting
                        .iter()
                        .filter(|(_, o)| o.order.symbol == symbol)
                        .map(|(k, _)| *k)
                        .collect();
                    for id in ids {
                        if let Some(o) = self.resting.remove(&id) {
                            out.push(update("orderCancelled", &o.order, &o.order_id, t, |_| {}));
                        }
                    }
                    self.at(
                        ack_at,
                        Action::Reply(GatewayResult::CancelAllDone { cmd_id, symbol, http: 200 }),
                    );
                }
            }
        }
        out
    }

    /// A Backpack print: fill resting orders on the other side.
    pub fn on_trade(
        &mut self,
        symbol: SymbolId,
        px: f64,
        qty: f64,
        taker: Side,
        now: i64,
        tick: f64,
    ) -> Vec<Event> {
        let mut out = Vec::new();
        let maker_side = taker.opposite();
        let mut ids: Vec<(u32, f64)> = self
            .resting
            .iter()
            .filter(|(_, o)| o.order.symbol == symbol && o.order.side == maker_side)
            .map(|(k, o)| (*k, o.px))
            .collect();
        // Price priority: best first.
        ids.sort_by(|a, b| match maker_side {
            Side::Bid => b.1.total_cmp(&a.1),
            Side::Ask => a.1.total_cmp(&b.1),
        });
        let mut left_at = qty;
        let eps = tick / 2.0;
        for (id, opx) in ids {
            let through = match maker_side {
                Side::Bid => px < opx - eps,
                Side::Ask => px > opx + eps,
            };
            let at = (px - opx).abs() <= eps;
            if !through && !at {
                continue;
            }
            let o = self.resting.get_mut(&id).expect("resting");
            let remaining = o.qty - o.filled;
            let fill = if through {
                remaining
            } else {
                o.traded_at_px += left_at;
                let eat = o.queue_ahead.min(left_at);
                o.queue_ahead -= eat;
                let f = (left_at - eat).min(remaining);
                left_at -= eat + f;
                f
            };
            if fill <= 1e-12 {
                continue;
            }
            o.filled += fill;
            self.next_trade += 1;
            self.fills += 1;
            let fee = fill * o.px * self.fee_maker_bps / 1e4;
            let (tid, z, fpx) = (self.next_trade, o.filled, o.px);
            let done = o.filled + 1e-12 >= o.qty;
            out.push(update("orderFill", &o.order, &o.order_id, now, |u| {
                u.trade_id = Some(tid);
                u.fill_qty = Some(fill);
                u.fill_px = Some(fpx);
                u.executed_qty = Some(z);
                u.is_maker = Some(true);
                u.fee = Some(fee);
                u.fee_symbol = Some("USDC".into());
            }));
            if done {
                self.resting.remove(&id);
            }
        }
        out
    }

    /// A displayed quantity change at one price (before → after).
    pub fn on_level(&mut self, symbol: SymbolId, side: Side, px: f64, before: f64, after: f64, tick: f64) {
        self.consumed.remove(&(symbol, side, (px * 1e8).round() as i64));
        let removed = before - after;
        for o in self.resting.values_mut() {
            if o.order.symbol != symbol || o.order.side != side || (o.px - px).abs() > tick / 2.0 {
                continue;
            }
            if removed > 0.0 {
                let by_trades = removed.min(o.traded_at_px);
                o.traded_at_px -= by_trades;
                let cancels = removed - by_trades;
                o.queue_ahead -= self.cancel_ahead * cancels;
            }
            o.queue_ahead = o.queue_ahead.clamp(0.0, after.max(0.0));
        }
    }

    /// Count book jumps through our resting prices (no fill assumed).
    pub fn check_jumps(&mut self, symbol: SymbolId, book: &L2Book) {
        let (bb, ba) = (book.best_bid().map(|l| l.px), book.best_ask().map(|l| l.px));
        for o in self.resting.values_mut() {
            if o.order.symbol != symbol || o.jumped {
                continue;
            }
            let through = match o.order.side {
                Side::Bid => ba.is_some_and(|a| a <= o.px),
                Side::Ask => bb.is_some_and(|b| b >= o.px),
            };
            if through {
                o.jumped = true;
                self.jump_through += 1;
            }
        }
    }

    pub fn resting_count(&self) -> usize {
        self.resting.len()
    }

    pub fn status(&self) -> Value {
        json!({
            "rtt_ms": self.rtt_ms,
            "resting": self.resting.len(),
            "scheduled": self.actions.len(),
            "fills": self.fills,
            "jump_through": self.jump_through,
            "post_only_taker": self.post_only_taker,
            "cancel_ahead": self.cancel_ahead,
            "caveat": "sim_optimism: simulated orders are not in the real book and cannot change prints",
        })
    }
}

fn update(event: &str, o: &NewOrder, order_id: &str, t: i64, f: impl FnOnce(&mut BpxOrderUpdate)) -> Event {
    let mut u = BpxOrderUpdate {
        event: event.into(),
        event_us: t * 1000,
        symbol: String::new(),
        client_id: Some(o.client_id),
        order_id: order_id.into(),
        side: Some(o.side),
        status: None,
        expiry_reason: None,
        price: o.px.to_f64(),
        qty: o.qty.to_f64(),
        trade_id: None,
        fill_qty: None,
        fill_px: None,
        executed_qty: None,
        is_maker: None,
        fee: None,
        fee_symbol: None,
        post_only: Some(o.post_only),
    };
    f(&mut u);
    Event::OrderUpdate { update: u, recv: Stamp { wall_ms: t, mono_ns: 0 } }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Lane, Tif};
    use rust_decimal::Decimal;
    use std::str::FromStr;

    fn book() -> L2Book {
        let mut b = L2Book::new(0.01);
        b.on_snapshot(1, &[Level { px: 99.99, qty: 3.0 }], &[Level { px: 100.01, qty: 2.0 }], 0);
        b
    }

    fn bid(px: &str, qty: &str, id: u32, post_only: bool) -> NewOrder {
        NewOrder {
            client_id: id,
            symbol: 0,
            side: Side::Bid,
            px: Decimal::from_str(px).unwrap(),
            qty: Decimal::from_str(qty).unwrap(),
            post_only,
            tif: if post_only { Tif::Gtc } else { Tif::Ioc },
            lane: Lane::Maker,
        }
    }

    fn kinds(ev: &[Event]) -> Vec<String> {
        ev.iter()
            .map(|e| match e {
                Event::OrderUpdate { update, .. } => update.event.clone(),
                Event::Gateway { .. } => "gateway".into(),
                _ => "other".into(),
            })
            .collect()
    }

    #[test]
    fn queue_then_fill_at_price() {
        let books = vec![book()];
        let mut v = ShadowVenue::new(10.0, 0.5, 8.0, 10.0);
        v.submit(&Command::Place { cmd_id: 1, orders: vec![bid("99.99", "1", 7, true)] }, 0);
        assert!(v.advance(4, &books).is_empty());
        assert_eq!(kinds(&v.advance(5, &books)), ["orderAccepted"]);
        assert_eq!(kinds(&v.advance(10, &books)), ["gateway"]);
        // 2 of the 3 ahead trade: no fill yet.
        assert!(v.on_trade(0, 99.99, 2.0, Side::Ask, 20, 0.01).is_empty());
        // Depth shows 3 → 0.5: 2 explained by the print, 0.5 cancels → 0.25 off the queue.
        v.on_level(0, Side::Bid, 99.99, 3.0, 0.5, 0.01);
        // queue = min(1 − 0.25, 0.5) = 0.5; a 1.0 print eats 0.5 then fills us 0.5.
        let ev = v.on_trade(0, 99.99, 1.0, Side::Ask, 30, 0.01);
        match &ev[0] {
            Event::OrderUpdate { update, .. } => assert_eq!(update.fill_qty, Some(0.5)),
            _ => panic!(),
        }
        // A print through our price fills the rest.
        let ev = v.on_trade(0, 99.98, 0.1, Side::Ask, 40, 0.01);
        match &ev[0] {
            Event::OrderUpdate { update, .. } => assert_eq!(update.executed_qty, Some(1.0)),
            _ => panic!(),
        }
        assert_eq!(v.resting_count(), 0);
    }

    #[test]
    fn crossing_post_only_expires_and_ioc_waits_for_the_bump() {
        let books = vec![book()];
        let mut v = ShadowVenue::new(10.0, 0.5, 8.0, 10.0);
        v.submit(&Command::Place { cmd_id: 1, orders: vec![bid("100.01", "1", 1, true)] }, 0);
        assert_eq!(kinds(&v.advance(5, &books)), ["orderExpired"]);
        assert_eq!(v.post_only_taker, 1);
        v.submit(&Command::Place { cmd_id: 2, orders: vec![bid("100.01", "3", 2, false)] }, 100);
        assert!(kinds(&v.advance(200, &books)).iter().all(|k| k == "gateway"), "not arrived before the bump");
        let k = kinds(&v.advance(205, &books));
        assert_eq!(k, ["orderAccepted", "orderFill", "orderCancelled"], "2 filled, 1 cancelled");
        // Liquidity we took stays taken until the level updates.
        v.submit(&Command::Place { cmd_id: 3, orders: vec![bid("100.01", "1", 3, false)] }, 300);
        assert_eq!(kinds(&v.advance(500, &books)), ["gateway", "orderAccepted", "orderCancelled", "gateway"]);
    }

    #[test]
    fn cancel_and_cancel_all() {
        let books = vec![book()];
        let mut v = ShadowVenue::new(10.0, 0.5, 8.0, 10.0);
        v.submit(
            &Command::Place {
                cmd_id: 1,
                orders: vec![bid("99.90", "1", 1, true), bid("99.80", "1", 2, true)],
            },
            0,
        );
        v.advance(20, &books);
        v.submit(&Command::Cancel { cmd_id: 2, symbol: 0, client_id: 1, order_id: None }, 20);
        assert_eq!(kinds(&v.advance(30, &books)), ["orderCancelled", "gateway"]);
        v.submit(&Command::CancelAll { cmd_id: 3, symbol: 0, reason: "t".into() }, 30);
        assert_eq!(kinds(&v.advance(40, &books)), ["orderCancelled", "gateway"]);
        v.submit(&Command::Cancel { cmd_id: 4, symbol: 0, client_id: 9, order_id: None }, 40);
        assert!(matches!(
            v.advance(50, &books)[0],
            Event::Gateway { result: GatewayResult::CancelFailed { .. }, .. }
        ));
    }
}
