//! Accounting (spec §11). Strategy P&L is measured on the inventory the
//! service manages, `q = base − q0`, marked at fair:
//!
//! `pnl = (usdc − usdc0) + Σ (base − base0) · F`
//!
//! so the price drift of the starting inventory is not counted as the
//! strategy's. Fees in base (spot buys, `[VERIFY]`) reduce base and are
//! converted to USDC at F for the fee tally.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::types::Side;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AssetLedger {
    pub base: f64,
    pub base0: f64,
    /// Target inventory `q0`.
    pub q0: f64,
    /// Signed managed position for average cost (`base − q0` after fills).
    pub pos: f64,
    pub avg_cost: f64,
    pub realised: f64,
    pub fees_usdc: f64,
    pub volume_usdc: f64,
    pub maker_volume: f64,
    pub taker_volume: f64,
    pub fills: u64,
    pub max_abs_q_usd: f64,
}

impl AssetLedger {
    pub fn q(&self) -> f64 {
        self.base - self.q0
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Ledger {
    pub assets: BTreeMap<String, AssetLedger>,
    pub usdc: f64,
    pub usdc0: f64,
    pub day: String,
    pub day_start_pnl: f64,
    pub pnl_high: f64,
    pub initialised: bool,
}

impl Ledger {
    /// Start from balances: `(asset → base)`, USDC, and each asset's `q0`.
    pub fn init(&mut self, usdc: f64, bases: &BTreeMap<String, (f64, f64)>) {
        self.usdc = usdc;
        self.usdc0 = usdc;
        for (asset, (base, q0)) in bases {
            let a = self.assets.entry(asset.clone()).or_default();
            a.base = *base;
            a.base0 = *base;
            a.q0 = *q0;
            a.pos = base - q0;
        }
        self.initialised = true;
    }

    /// Apply one fill. Returns the realised P&L change (USDC).
    #[allow(clippy::too_many_arguments)]
    pub fn apply_fill(
        &mut self,
        asset: &str,
        side: Side,
        px: f64,
        qty: f64,
        fee: f64,
        fee_symbol: &str,
        fair: f64,
        maker: bool,
    ) -> f64 {
        let a = self.assets.entry(asset.to_owned()).or_default();
        let signed = side.sign() * qty;
        a.base += signed;
        self.usdc -= signed * px;
        let fee_usdc = if fee_symbol.eq_ignore_ascii_case(asset) {
            a.base -= fee;
            fee * fair
        } else {
            self.usdc -= fee;
            fee
        };
        a.fees_usdc += fee_usdc;
        a.volume_usdc += qty * px;
        if maker {
            a.maker_volume += qty * px;
        } else {
            a.taker_volume += qty * px;
        }
        a.fills += 1;
        // Average cost on the signed managed position.
        let mut realised = 0.0;
        if a.pos == 0.0 || a.pos.signum() == signed.signum() {
            let new = a.pos + signed;
            a.avg_cost = if new != 0.0 { (a.avg_cost * a.pos.abs() + px * qty) / new.abs() } else { 0.0 };
            a.pos = new;
        } else {
            let closing = qty.min(a.pos.abs());
            realised = closing * (px - a.avg_cost) * a.pos.signum();
            let new = a.pos + signed;
            if new.signum() != a.pos.signum() && new != 0.0 {
                a.avg_cost = px;
            } else if new == 0.0 {
                a.avg_cost = 0.0;
            }
            a.pos = new;
        }
        a.realised += realised - fee_usdc;
        a.max_abs_q_usd = a.max_abs_q_usd.max((a.base - a.q0).abs() * fair);
        realised
    }

    /// Adopt a venue balance (reconcile). Returns the drift (venue − ledger).
    pub fn adopt_base(&mut self, asset: &str, base: f64) -> f64 {
        let a = self.assets.entry(asset.to_owned()).or_default();
        let d = base - a.base;
        a.base = base;
        d
    }

    pub fn adopt_usdc(&mut self, usdc: f64) -> f64 {
        let d = usdc - self.usdc;
        self.usdc = usdc;
        d
    }

    /// Marked P&L at the given fairs.
    pub fn pnl(&self, fairs: &BTreeMap<String, f64>) -> f64 {
        let inv: f64 = self
            .assets
            .iter()
            .map(|(k, a)| (a.base - a.base0) * fairs.get(k).copied().unwrap_or(a.avg_cost))
            .sum();
        (self.usdc - self.usdc0) + inv
    }

    pub fn equity(&self, prices: &BTreeMap<String, f64>) -> f64 {
        self.usdc
            + self.assets.iter().map(|(k, a)| a.base * prices.get(k).copied().unwrap_or(0.0)).sum::<f64>()
    }

    /// Roll the UTC day; returns the finished day's P&L if it rolled.
    pub fn roll_day(&mut self, day: &str, pnl_now: f64) -> Option<(String, f64)> {
        if self.day.is_empty() {
            self.day = day.to_owned();
            self.day_start_pnl = pnl_now;
            return None;
        }
        if self.day != day {
            let done = (std::mem::replace(&mut self.day, day.to_owned()), pnl_now - self.day_start_pnl);
            self.day_start_pnl = pnl_now;
            return Some(done);
        }
        None
    }

    pub fn status(&self, fairs: &BTreeMap<String, f64>, mids: &BTreeMap<String, f64>) -> Value {
        let pnl = self.pnl(fairs);
        json!({
            "usdc": self.usdc,
            "assets": self.assets,
            "pnl_at_fair": pnl,
            "pnl_at_bpx_mid": self.pnl(mids),
            "basis_mark": pnl - self.pnl(mids),
            "equity_at_fair": self.equity(fairs),
            "day": self.day,
            "day_pnl": pnl - self.day_start_pnl,
            "drawdown": (self.pnl_high - pnl).max(0.0),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_realises_spread_minus_fees() {
        let mut l = Ledger::default();
        l.init(1000.0, &BTreeMap::from([("SOL".to_owned(), (10.0, 10.0))]));
        l.apply_fill("SOL", Side::Bid, 100.0, 1.0, 0.08, "USDC", 100.0, true);
        let r = l.apply_fill("SOL", Side::Ask, 100.2, 1.0, 0.08, "USDC", 100.0, true);
        assert!((r - 0.2).abs() < 1e-9);
        let a = &l.assets["SOL"];
        assert!((a.realised - (0.2 - 0.16)).abs() < 1e-9);
        let fairs = BTreeMap::from([("SOL".to_owned(), 105.0)]);
        assert!(
            (l.pnl(&fairs) - 0.04).abs() < 1e-9,
            "flat inventory: the start inventory's drift is not P&L"
        );
    }

    #[test]
    fn fee_in_base_reduces_base() {
        let mut l = Ledger::default();
        l.init(1000.0, &BTreeMap::from([("SOL".to_owned(), (0.0, 0.0))]));
        l.apply_fill("SOL", Side::Bid, 100.0, 1.0, 0.0008, "SOL", 100.0, true);
        assert!((l.assets["SOL"].base - 0.9992).abs() < 1e-12);
        assert!((l.assets["SOL"].fees_usdc - 0.08).abs() < 1e-9);
    }

    #[test]
    fn day_roll() {
        let mut l = Ledger::default();
        assert_eq!(l.roll_day("2026-12-03", 1.0), None);
        assert_eq!(l.roll_day("2026-12-03", 2.0), None);
        assert_eq!(l.roll_day("2026-12-04", 3.5), Some(("2026-12-03".into(), 2.5)));
    }
}
