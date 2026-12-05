//! `BpxRisk` wraps `pk_venue_core::RiskGuard` (order/open/daily-loss/market/
//! order-count/rejection limits, persisted halt, UTC day roll) and adds the
//! spot limits: per-asset and gross inventory, drawdown, fill bursts and
//! adverse fills (both pause one symbol for 5 minutes), plus the latches set
//! from outside (kill, 429s, stale clock, reconcile drift, queue overflow,
//! journal failure).

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;

use pk_venue_core::{RiskGuard, RiskLimits};
use serde_json::{Value, json};

use crate::types::SymbolId;

pub const SYMBOL_PAUSE_MS: i64 = 5 * 60_000;

pub struct BpxRisk {
    pub guard: RiskGuard,
    pub paused_until: BTreeMap<SymbolId, (i64, String)>,
    fills: BTreeMap<SymbolId, VecDeque<i64>>,
    pub max_fills_per_min: u32,
    pub adverse_halt_bps: f64,
    pub max_dd_usd: f64,
    pub max_gross_inv_usd: f64,
}

impl BpxRisk {
    pub fn open(limits: RiskLimits, state_path: PathBuf, p: &crate::config::Params) -> anyhow::Result<Self> {
        Ok(Self {
            guard: RiskGuard::open(limits, state_path)?,
            paused_until: BTreeMap::new(),
            fills: BTreeMap::new(),
            max_fills_per_min: p.max_fills_per_min,
            adverse_halt_bps: p.adverse_halt_bps,
            max_dd_usd: p.max_dd_usd,
            max_gross_inv_usd: p.max_gross_inv_usd,
        })
    }

    pub fn halted(&self) -> bool {
        self.guard.state.halted
    }

    pub fn halt_reason(&self) -> Option<String> {
        self.guard.state.halt_reason.clone()
    }

    /// Latch a halt (idempotent; the first reason is kept).
    pub fn latch(&mut self, why: &str) -> bool {
        if self.guard.state.halted {
            return false;
        }
        self.guard.halt(why);
        true
    }

    pub fn acknowledge(&mut self) {
        self.guard.acknowledge();
    }

    /// Refresh the guard's live counters before a check.
    pub fn set_book(&mut self, open_usd: f64, open_orders: usize, active_markets: usize) {
        self.guard.state.open_usd = open_usd;
        self.guard.state.open_orders = open_orders;
        self.guard.state.active_markets = active_markets;
    }

    /// Day P&L (marked) and drawdown; latches on either limit. Returns a halt
    /// reason only on the tick that latches, not on every tick while halted
    /// (that journaled, alerted and cancelled ~1/s for a whole day).
    pub fn set_pnl(&mut self, day_pnl: f64, drawdown: f64) -> Option<String> {
        let was_halted = self.guard.state.halted;
        self.guard.state.realised_pnl = 0.0;
        self.guard.state.marked_pnl = day_pnl;
        if drawdown >= self.max_dd_usd {
            let why = format!("drawdown {drawdown:.2} >= {:.2}", self.max_dd_usd);
            if self.latch(&why) {
                return Some(why);
            }
        }
        if let Err(e) = self.guard.check_latches()
            && !e.is_empty()
            && !was_halted
            && self.guard.state.halted
            && self.guard.state.halt_reason.as_deref() == Some("daily loss limit reached")
        {
            return Some(e);
        }
        None
    }

    pub fn check_order(&mut self, cost: f64, new_market: bool) -> Result<(), String> {
        self.guard.check_order(cost, new_market)
    }

    pub fn on_reject(&mut self) {
        self.guard.state.consecutive_rejections += 1;
    }

    pub fn on_accept(&mut self) {
        self.guard.state.consecutive_rejections = 0;
    }

    /// A fill on `symbol`: returns a pause reason on a fill burst.
    pub fn on_fill(&mut self, symbol: SymbolId, now: i64) -> Option<String> {
        let f = self.fills.entry(symbol).or_default();
        f.push_back(now);
        while f.front().is_some_and(|t| now - t > 60_000) {
            f.pop_front();
        }
        if f.len() as u32 > self.max_fills_per_min {
            f.clear();
            let why = format!("{} fills in a minute", self.max_fills_per_min + 1);
            self.pause(symbol, now, &why);
            return Some(why);
        }
        None
    }

    pub fn pause(&mut self, symbol: SymbolId, now: i64, why: &str) {
        self.paused_until.insert(symbol, (now + SYMBOL_PAUSE_MS, why.to_owned()));
    }

    pub fn paused(&self, symbol: SymbolId, now: i64) -> bool {
        self.paused_until.get(&symbol).is_some_and(|(t, _)| now < *t)
    }

    pub fn status(&self, now: i64) -> Value {
        let paused: BTreeMap<String, Value> = self
            .paused_until
            .iter()
            .filter(|(_, (t, _))| now < *t)
            .map(|(s, (t, why))| (s.to_string(), json!({"until_ms": t, "why": why})))
            .collect();
        json!({"guard": self.guard.status(), "paused": paused, "max_dd_usd": self.max_dd_usd,
               "max_gross_inv_usd": self.max_gross_inv_usd})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn risk(name: &str) -> BpxRisk {
        let dir = std::env::temp_dir().join(format!("pk-bpx-risk-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let c = Config::for_tests(&dir);
        BpxRisk::open(c.risk, dir.join("risk.json"), &c.params).unwrap()
    }

    #[test]
    fn daily_loss_and_drawdown_latch_and_persist() {
        let mut r = risk("loss");
        assert!(r.set_pnl(-50.0, 10.0).is_none());
        assert!(r.set_pnl(-100.0, 10.0).is_some());
        assert!(r.halted());
        assert!(r.set_pnl(-101.0, 10.0).is_none(), "a latch is reported once, not on every tick");
        assert!(r.check_order(10.0, false).is_err());
        let reopened = BpxRisk::open(
            r.guard.limits,
            r.guard.state_path.clone(),
            &Config::for_tests(&std::env::temp_dir().join("pk-bpx-risk-cfg")).params,
        )
        .unwrap();
        assert!(reopened.halted(), "a halt survives a restart");
        r.acknowledge();
        assert!(!r.halted());
        assert!(r.set_pnl(0.0, 250.0).unwrap().contains("drawdown"));
    }

    #[test]
    fn fill_burst_pauses_the_symbol() {
        let mut r = risk("burst");
        for i in 0..30 {
            assert!(r.on_fill(1, i * 100).is_none());
        }
        assert!(r.on_fill(1, 3_100).is_some());
        assert!(r.paused(1, 3_200));
        assert!(!r.paused(1, 3_100 + SYMBOL_PAUSE_MS));
        assert!(!r.paused(0, 3_200));
    }

    #[test]
    fn rejections_latch_after_the_limit() {
        let mut r = risk("rej");
        for _ in 0..5 {
            r.on_reject();
        }
        assert!(r.check_order(10.0, false).is_err());
        assert!(r.halted());
    }
}
