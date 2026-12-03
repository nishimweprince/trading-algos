//! The order state machine (spec §6.6).
//!
//! ```text
//! New → Pending →(orderAccepted)→ Open →(fill z<q)→ PartiallyFilled →(fill z==q)→ Filled
//!         │ REST reject → Rejected          ├─ orderCancelled → Cancelled
//!         │ timeout (no ack, no WS 2 s) → Unknown → reconcile → Open/Filled | absent twice → Lost
//!         └ cancel sent → CancelPending → Cancelled | Filled | (202 + silence) Unknown
//!                                      orderExpired(R) → Expired (PostOnlyTaker counted)
//! ```
//! The WS event is the truth for fills, the REST response for `orderId`;
//! the two join on `clientId`. Fills dedupe on `(orderId, tradeId)`.

use std::collections::{BTreeMap, HashSet, VecDeque};

use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde::Serialize;
use serde_json::{Value, json};

use crate::types::{BpxOrderUpdate, Lane, NewOrder, Side, SymbolId, Tif};

pub const ACK_TIMEOUT_MS: i64 = 2_000;
pub const TERMINAL_KEEP_MS: i64 = 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum OrderState {
    Pending,
    Open,
    PartiallyFilled,
    CancelPending,
    Filled,
    Cancelled,
    Expired,
    Rejected,
    Unknown,
    Lost,
}

impl OrderState {
    pub fn terminal(self) -> bool {
        matches!(self, Self::Filled | Self::Cancelled | Self::Expired | Self::Rejected | Self::Lost)
    }

    /// Resting (or possibly resting) on the venue.
    pub fn live(self) -> bool {
        !self.terminal()
    }

    /// Something is in flight: no new order on this side until it resolves.
    pub fn in_flight(self) -> bool {
        matches!(self, Self::Pending | Self::CancelPending | Self::Unknown)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct TrackedOrder {
    pub client_id: u32,
    pub order_id: Option<String>,
    pub lane: Lane,
    pub symbol: SymbolId,
    pub side: Side,
    pub px: Decimal,
    pub qty: Decimal,
    pub filled: f64,
    pub post_only: bool,
    pub tif: Tif,
    pub state: OrderState,
    pub sent_ms: i64,
    pub ack_ms: Option<i64>,
    pub changed_ms: i64,
    pub cancel_sent_ms: Option<i64>,
    pub cancel_202: bool,
    pub absent_sweeps: u8,
    pub expiry_reason: Option<String>,
}

impl TrackedOrder {
    pub fn px_f(&self) -> f64 {
        self.px.to_f64().unwrap_or(0.0)
    }

    pub fn qty_f(&self) -> f64 {
        self.qty.to_f64().unwrap_or(0.0)
    }

    pub fn remaining(&self) -> f64 {
        (self.qty_f() - self.filled).max(0.0)
    }

    pub fn notional(&self) -> f64 {
        self.remaining() * self.px_f()
    }
}

/// A fill applied once.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Fill {
    pub client_id: Option<u32>,
    pub order_id: String,
    pub trade_id: u64,
    pub symbol: SymbolId,
    pub side: Side,
    pub px: f64,
    pub qty: f64,
    pub maker: bool,
    pub fee: f64,
    pub fee_symbol: String,
    pub lane: Option<Lane>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Transition {
    Accepted {
        client_id: u32,
    },
    Filled(Fill),
    Cancelled {
        client_id: u32,
    },
    Expired {
        client_id: u32,
        reason: Option<String>,
    },
    /// An event for an order we do not track (foreign or pre-restart).
    Untracked {
        order_id: String,
        client_id: Option<u32>,
        event: String,
    },
    /// An event we do not understand: journaled, the order goes Unknown.
    Unrecognised {
        client_id: Option<u32>,
        event: String,
    },
}

#[derive(Clone, Debug, Default)]
pub struct Orders {
    pub map: BTreeMap<u32, TrackedOrder>,
    counter: u32,
    seen_fills: HashSet<(String, u64)>,
    seen_order: VecDeque<(String, u64)>,
    pub post_only_expiries: VecDeque<i64>,
    pub placements: u64,
    pub expiries_post_only: u64,
    pub lost: u64,
}

impl Orders {
    pub fn new(counter_start: u32) -> Self {
        Self { counter: counter_start & 0x0FFF_FFFF, ..Default::default() }
    }

    pub fn counter(&self) -> u32 {
        self.counter
    }

    /// `(lane << 28) | (counter & 0x0FFF_FFFF)`.
    pub fn next_client_id(&mut self, lane: Lane) -> u32 {
        self.counter = (self.counter + 1) & 0x0FFF_FFFF;
        ((lane as u32) << 28) | self.counter
    }

    pub fn track(&mut self, o: &NewOrder, now: i64) {
        self.placements += 1;
        self.map.insert(
            o.client_id,
            TrackedOrder {
                client_id: o.client_id,
                order_id: None,
                lane: o.lane,
                symbol: o.symbol,
                side: o.side,
                px: o.px,
                qty: o.qty,
                filled: 0.0,
                post_only: o.post_only,
                tif: o.tif,
                state: OrderState::Pending,
                sent_ms: now,
                ack_ms: None,
                changed_ms: now,
                cancel_sent_ms: None,
                cancel_202: false,
                absent_sweeps: 0,
                expiry_reason: None,
            },
        );
    }

    pub fn get(&self, client_id: u32) -> Option<&TrackedOrder> {
        self.map.get(&client_id)
    }

    pub fn get_mut(&mut self, client_id: u32) -> Option<&mut TrackedOrder> {
        self.map.get_mut(&client_id)
    }

    pub fn by_order_id(&self, order_id: &str) -> Option<u32> {
        self.map.values().find(|o| o.order_id.as_deref() == Some(order_id)).map(|o| o.client_id)
    }

    fn set(&mut self, client_id: u32, state: OrderState, now: i64) {
        if let Some(o) = self.map.get_mut(&client_id)
            && o.state != state
        {
            o.state = state;
            o.changed_ms = now;
        }
    }

    /// REST accepted the order: the `orderId`. The WS may already have opened it.
    pub fn on_ack(&mut self, client_id: u32, order_id: &str, status: &str, now: i64) {
        if let Some(o) = self.map.get_mut(&client_id) {
            o.order_id = Some(order_id.to_owned());
            o.ack_ms.get_or_insert(now);
            if matches!(o.state, OrderState::Pending | OrderState::Unknown) {
                let s = status.to_ascii_lowercase();
                o.state = if s.contains("expired") {
                    OrderState::Expired
                } else if s.contains("cancel") {
                    OrderState::Cancelled
                } else if s == "filled" {
                    OrderState::Filled
                } else if s.contains("partial") {
                    OrderState::PartiallyFilled
                } else {
                    OrderState::Open
                };
                o.changed_ms = now;
            }
        }
    }

    pub fn on_reject(&mut self, client_id: u32, now: i64) {
        self.set(client_id, OrderState::Rejected, now);
    }

    pub fn on_timeout(&mut self, client_id: u32, now: i64) {
        if self.map.get(&client_id).is_some_and(|o| o.state == OrderState::Pending) {
            self.set(client_id, OrderState::Unknown, now);
        }
    }

    pub fn on_cancel_sent(&mut self, client_id: u32, now: i64) {
        if let Some(o) = self.map.get_mut(&client_id)
            && o.state.live()
            && o.state != OrderState::Unknown
        {
            o.state = OrderState::CancelPending;
            o.cancel_sent_ms = Some(now);
            o.cancel_202 = false;
            o.changed_ms = now;
        }
    }

    /// 200: cancelled now; 202: accepted, resolved by the WS or reconcile.
    pub fn on_cancel_result(&mut self, client_id: u32, http: u16, now: i64) {
        if http == 200 {
            if self.map.get(&client_id).is_some_and(|o| o.state == OrderState::CancelPending) {
                self.set(client_id, OrderState::Cancelled, now);
            }
        } else if http == 202
            && let Some(o) = self.map.get_mut(&client_id)
        {
            o.cancel_202 = true;
        }
    }

    /// The cancel failed (e.g. the order already finished): back to Open,
    /// unless a WS event already moved it on; reconcile settles the rest.
    pub fn on_cancel_failed(&mut self, client_id: u32, now: i64) {
        if self.map.get(&client_id).is_some_and(|o| o.state == OrderState::CancelPending) {
            self.set(client_id, OrderState::Unknown, now);
        }
    }

    /// Apply one `account.orderUpdate`.
    pub fn on_update(&mut self, u: &BpxOrderUpdate, symbol: Option<SymbolId>, now: i64) -> Vec<Transition> {
        let mut out = Vec::new();
        let cid = u.client_id.filter(|c| self.map.contains_key(c)).or_else(|| self.by_order_id(&u.order_id));
        let ev = u.event.to_ascii_lowercase();
        if ev == "orderfill" {
            let (Some(trade_id), Some(qty), Some(px)) = (u.trade_id, u.fill_qty, u.fill_px) else {
                out.push(Transition::Unrecognised { client_id: cid, event: u.event.clone() });
                return out;
            };
            let key = (u.order_id.clone(), trade_id);
            if !self.seen_fills.insert(key.clone()) {
                return out; // duplicate
            }
            self.seen_order.push_back(key);
            while self.seen_order.len() > 20_000 {
                if let Some(k) = self.seen_order.pop_front() {
                    self.seen_fills.remove(&k);
                }
            }
            let tracked = cid.and_then(|c| self.map.get(&c));
            let Some(sym) = tracked.map(|o| o.symbol).or(symbol) else {
                out.push(Transition::Untracked {
                    order_id: u.order_id.clone(),
                    client_id: u.client_id,
                    event: u.event.clone(),
                });
                return out;
            };
            let side = tracked.map(|o| o.side).or(u.side).unwrap_or(Side::Bid);
            out.push(Transition::Filled(Fill {
                client_id: cid.or(u.client_id),
                order_id: u.order_id.clone(),
                trade_id,
                symbol: sym,
                side,
                px,
                qty,
                maker: u.is_maker.unwrap_or(false),
                fee: u.fee.unwrap_or(0.0),
                fee_symbol: u.fee_symbol.clone().unwrap_or_default(),
                lane: tracked.map(|o| o.lane).or_else(|| u.client_id.and_then(Lane::from_client_id)),
            }));
            if let Some(c) = cid
                && let Some(o) = self.map.get_mut(&c)
            {
                o.order_id.get_or_insert_with(|| u.order_id.clone());
                o.filled = u.executed_qty.unwrap_or(o.filled + qty);
                let done = o.filled + 1e-12 >= o.qty_f();
                if done {
                    o.state = OrderState::Filled;
                } else if o.state != OrderState::CancelPending {
                    o.state = OrderState::PartiallyFilled;
                }
                o.changed_ms = now;
            }
            return out;
        }
        let Some(c) = cid else {
            out.push(Transition::Untracked {
                order_id: u.order_id.clone(),
                client_id: u.client_id,
                event: u.event.clone(),
            });
            return out;
        };
        let o = self.map.get_mut(&c).expect("tracked");
        o.order_id.get_or_insert_with(|| u.order_id.clone());
        match ev.as_str() {
            "orderaccepted" => {
                if matches!(o.state, OrderState::Pending | OrderState::Unknown) {
                    o.state = OrderState::Open;
                    o.changed_ms = now;
                }
                o.ack_ms.get_or_insert(now);
                out.push(Transition::Accepted { client_id: c });
            }
            "ordercancelled" => {
                o.state = OrderState::Cancelled;
                o.changed_ms = now;
                out.push(Transition::Cancelled { client_id: c });
            }
            "orderexpired" => {
                o.state = OrderState::Expired;
                o.changed_ms = now;
                o.expiry_reason = u.expiry_reason.clone();
                if u.expiry_reason.as_deref().is_some_and(|r| r.eq_ignore_ascii_case("PostOnlyTaker")) {
                    self.expiries_post_only += 1;
                    self.post_only_expiries.push_back(now);
                }
                out.push(Transition::Expired { client_id: c, reason: u.expiry_reason.clone() });
            }
            "ordermodified" => {
                if let Some(p) = u.price.and_then(rust_decimal::Decimal::from_f64_retain) {
                    o.px = p.normalize();
                }
                if let Some(q) = u.qty.and_then(rust_decimal::Decimal::from_f64_retain) {
                    o.qty = q.normalize();
                }
            }
            _ => {
                o.state = OrderState::Unknown;
                o.changed_ms = now;
                out.push(Transition::Unrecognised { client_id: Some(c), event: u.event.clone() });
            }
        }
        out
    }

    /// Pending orders with no answer for 2 s become Unknown; CancelPending
    /// after a 202 and 2 s of silence too. Returns the ids that changed.
    pub fn expire_timeouts(&mut self, now: i64) -> Vec<u32> {
        let mut changed = Vec::new();
        for o in self.map.values_mut() {
            let stale_pending = o.state == OrderState::Pending && now - o.sent_ms > ACK_TIMEOUT_MS;
            let stale_cancel = o.state == OrderState::CancelPending
                && o.cancel_sent_ms.is_some_and(|t| now - t > ACK_TIMEOUT_MS);
            if stale_pending || stale_cancel {
                o.state = OrderState::Unknown;
                o.changed_ms = now;
                changed.push(o.client_id);
            }
        }
        changed
    }

    /// Drop terminal orders older than [`TERMINAL_KEEP_MS`] and forget
    /// PostOnlyTaker expiries older than 10 s.
    pub fn prune(&mut self, now: i64) {
        self.map.retain(|_, o| !(o.state.terminal() && now - o.changed_ms > TERMINAL_KEEP_MS));
        while self.post_only_expiries.front().is_some_and(|t| now - t > 10_000) {
            self.post_only_expiries.pop_front();
        }
    }

    pub fn live(&self) -> impl Iterator<Item = &TrackedOrder> {
        self.map.values().filter(|o| o.state.live())
    }

    pub fn live_side(&self, symbol: SymbolId, side: Side, lane: Option<Lane>) -> Vec<&TrackedOrder> {
        self.live()
            .filter(|o| o.symbol == symbol && o.side == side && lane.is_none_or(|l| o.lane == l))
            .collect()
    }

    pub fn side_in_flight(&self, symbol: SymbolId, side: Side) -> bool {
        self.live().any(|o| o.symbol == symbol && o.side == side && o.state.in_flight())
    }

    pub fn open_notional(&self) -> f64 {
        self.live().map(TrackedOrder::notional).sum()
    }

    pub fn open_count(&self) -> usize {
        self.live().count()
    }

    pub fn summary(&self) -> Value {
        let live: Vec<Value> = self
            .live()
            .map(|o| {
                json!({"client_id": o.client_id, "order_id": o.order_id, "lane": o.lane.as_str(), "symbol": o.symbol,
                       "side": o.side, "px": o.px.to_string(), "qty": o.qty.to_string(), "filled": o.filled, "state": o.state})
            })
            .collect();
        json!({"live": live, "placements": self.placements, "post_only_expiries": self.expiries_post_only, "lost": self.lost,
               "counter": self.counter})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn order(o: &mut Orders, side: Side) -> u32 {
        let id = o.next_client_id(Lane::Maker);
        o.track(
            &NewOrder {
                client_id: id,
                symbol: 0,
                side,
                px: Decimal::from_str("100.00").unwrap(),
                qty: Decimal::from_str("2").unwrap(),
                post_only: true,
                tif: Tif::Gtc,
                lane: Lane::Maker,
            },
            0,
        );
        id
    }

    fn upd(event: &str, cid: u32, oid: &str) -> BpxOrderUpdate {
        BpxOrderUpdate {
            event: event.into(),
            event_us: 0,
            symbol: "SOL_USDC".into(),
            client_id: Some(cid),
            order_id: oid.into(),
            side: Some(Side::Bid),
            status: None,
            expiry_reason: None,
            price: None,
            qty: None,
            trade_id: None,
            fill_qty: None,
            fill_px: None,
            executed_qty: None,
            is_maker: Some(true),
            fee: Some(0.01),
            fee_symbol: Some("USDC".into()),
            post_only: Some(true),
        }
    }

    fn fill(cid: u32, oid: &str, t: u64, qty: f64, z: f64) -> BpxOrderUpdate {
        BpxOrderUpdate {
            trade_id: Some(t),
            fill_qty: Some(qty),
            fill_px: Some(100.0),
            executed_qty: Some(z),
            ..upd("orderFill", cid, oid)
        }
    }

    #[test]
    fn client_ids_carry_the_lane() {
        let mut o = Orders::new(41);
        let id = o.next_client_id(Lane::Taker);
        assert_eq!(id, (2 << 28) | 42);
        assert_eq!(Lane::from_client_id(id), Some(Lane::Taker));
    }

    #[test]
    fn lifecycle_with_partial_fill_and_duplicates() {
        let mut o = Orders::new(0);
        let id = order(&mut o, Side::Bid);
        assert!(o.side_in_flight(0, Side::Bid));
        o.on_update(&upd("orderAccepted", id, "9"), Some(0), 1);
        assert_eq!(o.get(id).unwrap().state, OrderState::Open);
        o.on_ack(id, "9", "New", 2); // late REST ack keeps Open
        assert_eq!(o.get(id).unwrap().state, OrderState::Open);
        let t = o.on_update(&fill(id, "9", 1, 0.5, 0.5), Some(0), 3);
        assert!(matches!(&t[0], Transition::Filled(f) if f.qty == 0.5));
        assert!(o.on_update(&fill(id, "9", 1, 0.5, 0.5), Some(0), 4).is_empty(), "duplicate ignored");
        assert_eq!(o.get(id).unwrap().state, OrderState::PartiallyFilled);
        o.on_update(&fill(id, "9", 2, 1.5, 2.0), Some(0), 5);
        assert_eq!(o.get(id).unwrap().state, OrderState::Filled);
    }

    #[test]
    fn cancel_202_then_fill_and_timeouts() {
        let mut o = Orders::new(0);
        let id = order(&mut o, Side::Ask);
        o.on_ack(id, "7", "New", 1);
        o.on_cancel_sent(id, 2);
        o.on_cancel_result(id, 202, 3);
        assert_eq!(o.get(id).unwrap().state, OrderState::CancelPending);
        o.on_update(&fill(id, "7", 5, 2.0, 2.0), Some(0), 4);
        assert_eq!(o.get(id).unwrap().state, OrderState::Filled);

        let id2 = order(&mut o, Side::Ask);
        assert!(o.expire_timeouts(1_000).is_empty());
        assert_eq!(o.expire_timeouts(2_500), vec![id2]);
        assert!(o.side_in_flight(0, Side::Ask), "Unknown blocks the side");
        o.on_update(&upd("orderAccepted", id2, "8"), Some(0), 2_600);
        assert_eq!(o.get(id2).unwrap().state, OrderState::Open, "a late WS accept resolves Unknown");
    }

    #[test]
    fn post_only_expiry_is_counted_and_unknown_events_flag_unknown() {
        let mut o = Orders::new(0);
        let id = order(&mut o, Side::Bid);
        let mut u = upd("orderExpired", id, "1");
        u.expiry_reason = Some("PostOnlyTaker".into());
        o.on_update(&u, Some(0), 1);
        assert_eq!(o.expiries_post_only, 1);
        let id = order(&mut o, Side::Bid);
        let t = o.on_update(&upd("somethingNew", id, "2"), Some(0), 1);
        assert!(matches!(t[0], Transition::Unrecognised { .. }));
        assert_eq!(o.get(id).unwrap().state, OrderState::Unknown);
    }
}
