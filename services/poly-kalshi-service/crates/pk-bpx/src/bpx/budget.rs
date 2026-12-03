// Ported from crates/pk-predict/src/client.rs @ 3fb590e (429 back-off: 1 s doubling to 8 s),
// extended to Backpack's weight model.
//! Request budgets. Time is passed in (ms) so the engine's copy is
//! deterministic in replay and the gateway's copy runs on the wall clock.
//!
//! - account: 1,000 weight per minute, continuous refill, shared by every key
//!   and subaccount. `Strategy` spends only above the reserve; `Safety`
//!   (cancels, cancel-all, open-order reconcile) spends down to zero.
//! - IP: 2,000 requests per minute (all REST, public included).
//! - history: 60 requests per 120 s (fills).

use std::collections::VecDeque;

use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Class {
    Strategy,
    Safety,
}

#[derive(Clone, Debug, Serialize)]
pub struct Bucket {
    pub capacity: f64,
    pub tokens: f64,
    /// Tokens per ms.
    rate: f64,
    last_ms: i64,
}

impl Bucket {
    pub fn new(capacity: f64, per_ms: f64, now_ms: i64) -> Self {
        Self { capacity, tokens: capacity, rate: capacity / per_ms, last_ms: now_ms }
    }

    fn refill(&mut self, now_ms: i64) {
        let dt = (now_ms - self.last_ms).max(0) as f64;
        self.tokens = (self.tokens + dt * self.rate).min(self.capacity);
        self.last_ms = self.last_ms.max(now_ms);
    }

    pub fn available(&mut self, now_ms: i64) -> f64 {
        self.refill(now_ms);
        self.tokens
    }

    fn take(&mut self, n: f64, floor: f64, now_ms: i64) -> bool {
        self.refill(now_ms);
        if self.tokens - n >= floor {
            self.tokens -= n;
            true
        } else {
            false
        }
    }
}

pub const BACKOFF_FIRST_MS: u64 = 1_000;
pub const BACKOFF_MAX_MS: u64 = 8_000;

#[derive(Clone, Debug, Serialize)]
pub struct Budget {
    pub account: Bucket,
    pub ip: Bucket,
    pub history: Bucket,
    pub reserve: f64,
    /// No request before this (a 429 back-off).
    pub backoff_until_ms: i64,
    backoff_ms: u64,
    recent_429: VecDeque<i64>,
    pub total_429: u64,
    pub denied: u64,
}

impl Budget {
    pub fn new(reserve: f64, now_ms: i64) -> Self {
        Self {
            account: Bucket::new(1_000.0, 60_000.0, now_ms),
            ip: Bucket::new(2_000.0, 60_000.0, now_ms),
            history: Bucket::new(60.0, 120_000.0, now_ms),
            reserve: reserve.clamp(0.0, 900.0),
            backoff_until_ms: 0,
            backoff_ms: 0,
            recent_429: VecDeque::new(),
            total_429: 0,
            denied: 0,
        }
    }

    /// Spend `weight` on the account (and one IP request). Strategy calls stop
    /// at the reserve and during a back-off; Safety calls only stop at zero.
    pub fn try_spend(&mut self, class: Class, weight: f64, now_ms: i64) -> bool {
        if class == Class::Strategy && now_ms < self.backoff_until_ms {
            self.denied += 1;
            return false;
        }
        let floor = if class == Class::Strategy { self.reserve } else { 0.0 };
        if self.ip.available(now_ms) < 1.0 || !self.account.take(weight, floor, now_ms) {
            self.denied += 1;
            return false;
        }
        self.ip.take(1.0, 0.0, now_ms);
        true
    }

    /// A public request: IP budget only.
    pub fn try_public(&mut self, now_ms: i64) -> bool {
        self.ip.take(1.0, 0.0, now_ms)
    }

    pub fn try_history(&mut self, now_ms: i64) -> bool {
        self.ip.available(now_ms) >= 1.0
            && self.history.take(1.0, 0.0, now_ms)
            && self.ip.take(1.0, 0.0, now_ms)
    }

    /// Account headroom as a fraction of capacity, 0..1.
    pub fn headroom(&mut self, now_ms: i64) -> f64 {
        self.account.available(now_ms) / self.account.capacity
    }

    /// Record a 429: start or double the back-off. Returns the back-off (ms)
    /// and how many 429s fell in the last minute.
    pub fn on_429(&mut self, now_ms: i64) -> (u64, usize) {
        self.backoff_ms = if now_ms < self.backoff_until_ms + 10_000 && self.backoff_ms > 0 {
            (self.backoff_ms * 2).min(BACKOFF_MAX_MS)
        } else {
            BACKOFF_FIRST_MS
        };
        self.backoff_until_ms = now_ms + self.backoff_ms as i64;
        self.total_429 += 1;
        self.recent_429.push_back(now_ms);
        while self.recent_429.front().is_some_and(|t| now_ms - t > 60_000) {
            self.recent_429.pop_front();
        }
        (self.backoff_ms, self.recent_429.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strategy_stops_at_the_reserve_safety_does_not() {
        let mut b = Budget::new(200.0, 0);
        for _ in 0..800 {
            assert!(b.try_spend(Class::Strategy, 1.0, 0));
        }
        assert!(!b.try_spend(Class::Strategy, 1.0, 0), "reserve kept for safety");
        for _ in 0..200 {
            assert!(b.try_spend(Class::Safety, 1.0, 0));
        }
        assert!(!b.try_spend(Class::Safety, 1.0, 0));
        // Continuous refill: 1000 per 60 s → 60 ms per token.
        assert!(b.try_spend(Class::Safety, 1.0, 61));
        assert!(b.headroom(61) < 0.01);
        assert!(b.headroom(60_061) > 0.99);
    }

    #[test]
    fn backoff_doubles_to_eight_seconds_and_counts_per_minute() {
        let mut b = Budget::new(200.0, 0);
        assert_eq!(b.on_429(0), (1_000, 1));
        assert!(!b.try_spend(Class::Strategy, 1.0, 500));
        assert!(b.try_spend(Class::Safety, 1.0, 500), "cancels are never backed off");
        assert_eq!(b.on_429(1_000).0, 2_000);
        assert_eq!(b.on_429(3_000).0, 4_000);
        assert_eq!(b.on_429(7_000).0, 8_000);
        assert_eq!(b.on_429(15_000), (8_000, 5));
        assert_eq!(b.on_429(200_000), (1_000, 1), "a quiet spell starts over");
    }

    #[test]
    fn history_bucket_is_sixty_per_two_minutes() {
        let mut b = Budget::new(200.0, 0);
        for _ in 0..60 {
            assert!(b.try_history(0));
        }
        assert!(!b.try_history(0));
        assert!(b.try_history(2_001));
    }
}
