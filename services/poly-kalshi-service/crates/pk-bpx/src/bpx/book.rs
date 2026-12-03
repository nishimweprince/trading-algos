//! An L2 book synced from a REST snapshot plus sequenced diffs. Used for both
//! Backpack (`depth.<symbol>`) and Binance spot (`<sym>@depth@100ms`), which
//! share the rules:
//!
//! - buffer diffs until a snapshot arrives; drop buffered diffs with
//!   `u <= lastUpdateId`; the first applied diff must bridge,
//!   `U <= lastUpdateId + 1 <= u` (`[VERIFY]` for Backpack in M2);
//! - afterwards every diff must chain, `U == prev_u + 1`, else `Gap`;
//! - quantities are absolute, `0` deletes;
//! - a book crossed for longer than [`CROSSED_MAX_MS`] is a `Gap`;
//! - at most [`MAX_LEVELS`] per side are kept (the crossex rule).
//!
//! Prices are keyed on integer ticks, never on floats.

use std::collections::{BTreeMap, VecDeque};

use serde::Serialize;

use crate::types::Level;

pub const MAX_LEVELS: usize = 512;
pub const CROSSED_MAX_MS: i64 = 200;
pub const MAX_BUFFER: usize = 20_000;
/// At most one REST resnapshot per second per book.
pub const RESNAPSHOT_EVERY_MS: i64 = 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum SyncState {
    /// Waiting for the first snapshot (diffs buffered).
    Unsynced,
    Synced,
    /// Lost sync (sequence gap, crossed book, stale snapshot): pull quotes,
    /// resnapshot.
    Gap,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Applied {
    Applied,
    Buffered,
    /// Older than the book: ignored.
    Stale,
    /// Broke the chain: the book is now `Gap`.
    Gap,
}

#[derive(Clone, Debug)]
struct Diff {
    first: u64,
    last: u64,
    bids: Vec<Level>,
    asks: Vec<Level>,
}

#[derive(Clone, Debug)]
pub struct L2Book {
    scale: f64,
    bids: BTreeMap<i64, Level>,
    asks: BTreeMap<i64, Level>,
    pub state: SyncState,
    pub last_id: u64,
    buffer: VecDeque<Diff>,
    pub updated_ms: i64,
    crossed_since: Option<i64>,
    pub last_snapshot_req_ms: i64,
    pub gaps: u64,
    pub resyncs: u64,
    pub crossed_ms_total: i64,
    pub gap_reason: Option<&'static str>,
}

impl L2Book {
    /// `tick`: the price grid (Backpack's tickSize; 1e-8 for Binance).
    pub fn new(tick: f64) -> Self {
        Self {
            scale: if tick > 0.0 { 1.0 / tick } else { 1e8 },
            bids: BTreeMap::new(),
            asks: BTreeMap::new(),
            state: SyncState::Unsynced,
            last_id: 0,
            buffer: VecDeque::new(),
            updated_ms: 0,
            crossed_since: None,
            last_snapshot_req_ms: i64::MIN / 2,
            gaps: 0,
            resyncs: 0,
            crossed_ms_total: 0,
            gap_reason: None,
        }
    }

    pub fn set_tick(&mut self, tick: f64) {
        if tick > 0.0 {
            self.scale = 1.0 / tick;
            self.reset("tick changed");
        }
    }

    fn key(&self, px: f64) -> i64 {
        (px * self.scale).round() as i64
    }

    pub fn synced(&self) -> bool {
        self.state == SyncState::Synced
    }

    /// Drop everything and wait for a new snapshot.
    pub fn reset(&mut self, why: &'static str) {
        self.bids.clear();
        self.asks.clear();
        self.buffer.clear();
        self.crossed_since = None;
        if self.state == SyncState::Synced {
            self.gaps += 1;
        }
        self.state = SyncState::Gap;
        self.gap_reason = Some(why);
    }

    /// Whether to request a REST snapshot now (and mark that it was).
    pub fn want_snapshot(&mut self, now_ms: i64) -> bool {
        if self.state != SyncState::Synced && now_ms - self.last_snapshot_req_ms >= RESNAPSHOT_EVERY_MS {
            self.last_snapshot_req_ms = now_ms;
            self.resyncs += 1;
            return true;
        }
        false
    }

    fn apply_levels(&mut self, bids: &[Level], asks: &[Level]) {
        for l in bids {
            let k = self.key(l.px);
            if l.qty <= 0.0 {
                self.bids.remove(&k);
            } else {
                self.bids.insert(k, *l);
            }
        }
        for l in asks {
            let k = self.key(l.px);
            if l.qty <= 0.0 {
                self.asks.remove(&k);
            } else {
                self.asks.insert(k, *l);
            }
        }
        while self.bids.len() > MAX_LEVELS {
            let worst = *self.bids.keys().next().expect("non-empty");
            self.bids.remove(&worst);
        }
        while self.asks.len() > MAX_LEVELS {
            let worst = *self.asks.keys().next_back().expect("non-empty");
            self.asks.remove(&worst);
        }
    }

    pub fn on_snapshot(
        &mut self,
        last_update_id: u64,
        bids: &[Level],
        asks: &[Level],
        now_ms: i64,
    ) -> SyncState {
        self.bids.clear();
        self.asks.clear();
        self.crossed_since = None;
        self.apply_levels(bids, asks);
        self.last_id = last_update_id;
        self.updated_ms = now_ms;
        let buffered: Vec<Diff> = self.buffer.drain(..).collect();
        let mut bridged = false;
        for d in buffered {
            if d.last <= self.last_id {
                continue;
            }
            if !bridged {
                if d.first <= self.last_id + 1 && self.last_id < d.last {
                    bridged = true;
                } else {
                    // The snapshot is older than the oldest buffered diff.
                    self.state = SyncState::Gap;
                    self.gap_reason = Some("snapshot older than buffer");
                    return self.state;
                }
            } else if d.first != self.last_id + 1 {
                self.state = SyncState::Gap;
                self.gap_reason = Some("gap inside buffer");
                return self.state;
            }
            self.apply_levels(&d.bids, &d.asks);
            self.last_id = d.last;
        }
        self.state = SyncState::Synced;
        self.gap_reason = None;
        self.check_crossed(now_ms);
        self.state
    }

    pub fn on_diff(&mut self, first: u64, last: u64, bids: &[Level], asks: &[Level], now_ms: i64) -> Applied {
        match self.state {
            SyncState::Unsynced | SyncState::Gap => {
                if self.buffer.len() >= MAX_BUFFER {
                    self.buffer.pop_front();
                }
                self.buffer.push_back(Diff { first, last, bids: bids.to_vec(), asks: asks.to_vec() });
                Applied::Buffered
            }
            SyncState::Synced => {
                if last <= self.last_id {
                    return Applied::Stale;
                }
                if first != self.last_id + 1 {
                    self.reset("sequence gap");
                    self.buffer.push_back(Diff { first, last, bids: bids.to_vec(), asks: asks.to_vec() });
                    return Applied::Gap;
                }
                self.apply_levels(bids, asks);
                self.last_id = last;
                self.updated_ms = now_ms;
                if self.check_crossed(now_ms) { Applied::Applied } else { Applied::Gap }
            }
        }
    }

    /// Track crossed time; returns false (and goes `Gap`) when crossed too long.
    pub fn check_crossed(&mut self, now_ms: i64) -> bool {
        let crossed = matches!((self.best_bid(), self.best_ask()), (Some(b), Some(a)) if b.px >= a.px);
        match (crossed, self.crossed_since) {
            (true, None) => self.crossed_since = Some(now_ms),
            (true, Some(t)) if now_ms - t > CROSSED_MAX_MS => {
                self.crossed_ms_total += now_ms - t;
                self.reset("crossed book");
                return false;
            }
            (false, Some(t)) => {
                self.crossed_ms_total += now_ms - t;
                self.crossed_since = None;
            }
            _ => {}
        }
        true
    }

    pub fn best_bid(&self) -> Option<Level> {
        self.bids.values().next_back().copied()
    }

    pub fn best_ask(&self) -> Option<Level> {
        self.asks.values().next().copied()
    }

    pub fn mid(&self) -> Option<f64> {
        Some((self.best_bid()?.px + self.best_ask()?.px) / 2.0)
    }

    pub fn microprice(&self) -> Option<f64> {
        microprice(self.best_bid()?, self.best_ask()?)
    }

    pub fn spread_bps(&self) -> Option<f64> {
        let (b, a) = (self.best_bid()?.px, self.best_ask()?.px);
        Some((a - b) / ((a + b) / 2.0) * 1e4)
    }

    /// Displayed quantity at exactly `px`.
    pub fn qty_at(&self, side: crate::types::Side, px: f64) -> f64 {
        let k = self.key(px);
        let m = match side {
            crate::types::Side::Bid => &self.bids,
            crate::types::Side::Ask => &self.asks,
        };
        m.get(&k).map_or(0.0, |l| l.qty)
    }

    /// Base quantity within `bps` of the mid, per side: `(bids, asks)`.
    pub fn depth_within_bps(&self, bps: f64) -> (f64, f64) {
        let Some(mid) = self.mid() else { return (0.0, 0.0) };
        let lo = mid * (1.0 - bps / 1e4);
        let hi = mid * (1.0 + bps / 1e4);
        let b = self.bids.values().rev().take_while(|l| l.px >= lo).map(|l| l.qty).sum();
        let a = self.asks.values().take_while(|l| l.px <= hi).map(|l| l.qty).sum();
        (b, a)
    }

    /// Asks from best up to `limit` (for a buy sweep), or bids from best down (sell).
    pub fn levels_to(&self, taker: crate::types::Side, limit: f64) -> Vec<Level> {
        match taker {
            crate::types::Side::Bid => {
                self.asks.values().take_while(|l| l.px <= limit + 1e-12).copied().collect()
            }
            crate::types::Side::Ask => {
                self.bids.values().rev().take_while(|l| l.px >= limit - 1e-12).copied().collect()
            }
        }
    }

    pub fn age_ms(&self, now_ms: i64) -> i64 {
        now_ms - self.updated_ms
    }

    pub fn len(&self) -> (usize, usize) {
        (self.bids.len(), self.asks.len())
    }
}

pub fn microprice(bid: Level, ask: Level) -> Option<f64> {
    let q = bid.qty + ask.qty;
    if q > 0.0 { Some((bid.px * ask.qty + ask.px * bid.qty) / q) } else { Some((bid.px + ask.px) / 2.0) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Side;
    use proptest::prelude::*;

    fn l(px: f64, qty: f64) -> Level {
        Level { px, qty }
    }

    #[test]
    fn snapshot_then_bridging_diff_then_chain() {
        let mut b = L2Book::new(0.01);
        assert_eq!(b.on_diff(99, 100, &[l(10.0, 1.0)], &[], 0), Applied::Buffered);
        assert_eq!(b.on_diff(101, 103, &[l(10.01, 2.0)], &[], 1), Applied::Buffered);
        assert_eq!(b.on_snapshot(101, &[l(10.0, 5.0)], &[l(10.05, 1.0)], 2), SyncState::Synced);
        // 99-100 dropped (u <= 101); 101-103 bridges.
        assert_eq!(b.best_bid().unwrap().px, 10.01);
        assert_eq!(b.last_id, 103);
        assert_eq!(b.on_diff(104, 104, &[l(10.01, 0.0)], &[], 3), Applied::Applied);
        assert_eq!(b.best_bid().unwrap(), l(10.0, 5.0));
        assert_eq!(b.on_diff(100, 102, &[], &[], 4), Applied::Stale);
        assert_eq!(b.on_diff(106, 107, &[], &[], 5), Applied::Gap);
        assert_eq!(b.state, SyncState::Gap);
        assert!(b.want_snapshot(5));
        assert!(!b.want_snapshot(500), "at most one resnapshot per second");
    }

    #[test]
    fn snapshot_older_than_buffer_is_a_gap() {
        let mut b = L2Book::new(0.01);
        b.on_diff(200, 210, &[], &[], 0);
        assert_eq!(b.on_snapshot(150, &[l(1.0, 1.0)], &[l(1.1, 1.0)], 1), SyncState::Gap);
    }

    #[test]
    fn crossed_for_long_is_a_gap() {
        let mut b = L2Book::new(0.01);
        b.on_snapshot(1, &[l(10.0, 1.0)], &[l(10.1, 1.0)], 0);
        assert_eq!(b.on_diff(2, 2, &[l(10.2, 1.0)], &[], 10), Applied::Applied);
        assert_eq!(b.on_diff(3, 3, &[], &[], 100), Applied::Applied);
        assert_eq!(b.on_diff(4, 4, &[], &[], 300), Applied::Gap);
    }

    #[test]
    fn level_cap_keeps_the_best() {
        let mut b = L2Book::new(0.01);
        let bids: Vec<Level> = (0..600).map(|i| l(100.0 - i as f64 * 0.01, 1.0)).collect();
        b.on_snapshot(1, &bids, &[l(100.5, 1.0)], 0);
        assert_eq!(b.len().0, MAX_LEVELS);
        assert_eq!(b.best_bid().unwrap().px, 100.0);
        assert_eq!(b.qty_at(Side::Bid, 100.0 - 599.0 * 0.01), 0.0);
    }

    #[test]
    fn microprice_leans_to_the_thin_side() {
        let m = microprice(l(100.0, 9.0), l(101.0, 1.0)).unwrap();
        assert!(m > 100.5, "heavy bid pushes toward the ask: {m}");
    }

    proptest! {
        /// Any chained diff sequence after a snapshot keeps the book synced and
        /// equal to applying the same levels to a plain map.
        #[test]
        fn chained_diffs_match_a_reference_map(ops in proptest::collection::vec((0i64..50, 0u8..3), 1..200)) {
            let mut b = L2Book::new(0.01);
            b.on_snapshot(10, &[], &[], 0);
            let mut reference: BTreeMap<i64, f64> = BTreeMap::new();
            for (i, (tick, q)) in ops.iter().enumerate() {
                let px = 100.0 - *tick as f64 * 0.01;
                let qty = f64::from(*q);
                let id = 11 + i as u64;
                prop_assert_eq!(b.on_diff(id, id, &[l(px, qty)], &[], i as i64), Applied::Applied);
                if qty == 0.0 { reference.remove(tick); } else { reference.insert(*tick, qty); }
            }
            let best = reference.keys().next().map(|t| 100.0 - *t as f64 * 0.01);
            prop_assert_eq!(b.best_bid().map(|x| (x.px * 100.0).round()), best.map(|x| (x * 100.0).round()));
        }
    }
}
