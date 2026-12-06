//! S1, the maker quote (spec §9.2.2). Pure: inputs in, target ladder out.
//!
//! ```text
//! h     = max(h_min, fee_m + edge_min, k_vol·σ_1s·√T_hold) + widen
//! r     = F · (1 − skew·x/1e4)
//! bid_i = floor(r·(1 − h/1e4)) · (1 − (i−1)·gap/1e4)    ask_i mirrored, ceil
//! size_i= floor(QUOTE_USD·m_i / F)                       m = 1, 1.5, 2
//! ```
//! Then post-only clamps (`bid ≤ best_ask − tick`, `ask ≥ best_bid + tick`),
//! inventory suppression at `|x| ≥ 1`, guard pulls, balance caps.

use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde::Serialize;

use crate::bpx::instruments::Instrument;
use crate::config::Params;
use crate::types::Side;

pub const SIZE_MULT: [f64; 3] = [1.0, 1.5, 2.0];

#[derive(Clone, Debug)]
pub struct QuoteInputs<'a> {
    pub fair: f64,
    pub sigma_bps: Option<f64>,
    pub fee_maker_bps: f64,
    /// Inventory ratio `q / q_max`, clamped to [−1, 1] by the caller or not.
    pub x: f64,
    /// Extra half-spread (cross-check widen, PostOnlyTaker widen).
    pub widen_bps: f64,
    pub best_bid: Option<f64>,
    pub best_ask: Option<f64>,
    /// Our own resting best prices. Not used by the join rule: an order already
    /// at the touch stays there. (Skipping our own price made the target drop
    /// back to `r·(1−h)` while we sat at the touch, then rejoin on the next
    /// tick: a requote every ~400 ms that ate the request budget, 12-06.)
    pub own_bid: Option<f64>,
    pub own_ask: Option<f64>,
    pub inst: &'a Instrument,
    pub p: &'a Params,
    pub pull_bids: bool,
    pub pull_asks: bool,
    /// Base the asks may offer (available − reserve, plus our own ask locks).
    pub base_free: f64,
    /// USDC the bids may spend.
    pub usdc_free: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Target {
    pub bids: Vec<(Decimal, Decimal)>,
    pub asks: Vec<(Decimal, Decimal)>,
    pub h_bps: f64,
    pub r: f64,
    /// Why a side is empty, if it is.
    pub bid_why: Option<&'static str>,
    pub ask_why: Option<&'static str>,
}

impl Target {
    pub fn side(&self, s: Side) -> &[(Decimal, Decimal)] {
        match s {
            Side::Bid => &self.bids,
            Side::Ask => &self.asks,
        }
    }
}

pub fn half_spread_bps(q: &QuoteInputs) -> f64 {
    let p = q.p;
    let h_vol = q.sigma_bps.map_or(0.0, |s| p.k_vol * s * p.hold_s.max(0.0).sqrt());
    p.min_half_spread_bps.max(q.fee_maker_bps + p.edge_min_bps).max(h_vol) + q.widen_bps
}

pub fn quote(q: &QuoteInputs) -> Target {
    let p = q.p;
    let mut t = Target::default();
    let h = half_spread_bps(q);
    let skew = p.skew_bps.unwrap_or(h);
    let x = q.x.clamp(-1.0, 1.0);
    let r = q.fair * (1.0 - skew * x / 1e4);
    t.h_bps = h;
    t.r = r;
    let tick = q.inst.tick_f();
    let mut bid_ok = !q.pull_bids && q.x < 1.0;
    let mut ask_ok = !q.pull_asks && q.x > -1.0;
    if q.pull_bids {
        t.bid_why = Some("guard");
    } else if q.x >= 1.0 {
        t.bid_why = Some("inventory");
    }
    if q.pull_asks {
        t.ask_why = Some("guard");
    } else if q.x <= -1.0 {
        t.ask_why = Some("inventory");
    }
    if !q.inst.quotable() || q.fair.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) {
        bid_ok = false;
        ask_ok = false;
        t.bid_why = Some("unquotable");
        t.ask_why = Some("unquotable");
    }
    let mid = q.best_bid.zip(q.best_ask).map(|(b, a)| (a + b) / 2.0);
    let mut usdc_left = q.usdc_free;
    let mut base_left = q.base_free;
    for (i, mult) in SIZE_MULT.iter().enumerate().take(p.levels.clamp(1, 3)) {
        let gap = i as f64 * p.level_gap_bps / 1e4;
        let size = |px: f64| q.inst.qty(p.quote_usd * mult / px.max(1e-12));
        if bid_ok {
            let mut x_px = r * (1.0 - h / 1e4) * (1.0 - gap);
            if i == 0
                && p.join_touch
                && let Some(bb) = q.best_bid
                && (bb - x_px) / bb * 1e4 <= p.join_bps
                && bb > x_px
            {
                x_px = bb;
            }
            if let Some(ba) = q.best_ask {
                x_px = x_px.min(ba - tick);
            }
            match (q.inst.bid_px(x_px), size(x_px)) {
                (Some(px), Some(qty)) => {
                    let pxf = px.to_f64().unwrap_or(0.0);
                    let cost = pxf * qty.to_f64().unwrap_or(0.0);
                    let in_band = mid.is_none_or(|m| q.inst.in_band(pxf, m));
                    if cost <= usdc_left + 1e-9 && in_band {
                        usdc_left -= cost;
                        t.bids.push((px, qty));
                    } else if t.bids.is_empty() {
                        t.bid_why = Some(if in_band { "usdc" } else { "band" });
                    }
                }
                _ => {
                    if t.bids.is_empty() {
                        t.bid_why = Some("size");
                    }
                }
            }
        }
        if ask_ok {
            let mut x_px = r * (1.0 + h / 1e4) * (1.0 + gap);
            if i == 0
                && p.join_touch
                && let Some(ba) = q.best_ask
                && (x_px - ba) / ba * 1e4 <= p.join_bps
                && ba < x_px
            {
                x_px = ba;
            }
            if let Some(bb) = q.best_bid {
                x_px = x_px.max(bb + tick);
            }
            match (q.inst.ask_px(x_px), size(x_px)) {
                (Some(px), Some(qty)) => {
                    let qf = qty.to_f64().unwrap_or(0.0);
                    let in_band = mid.is_none_or(|m| q.inst.in_band(px.to_f64().unwrap_or(0.0), m));
                    if qf <= base_left + 1e-12 && in_band {
                        base_left -= qf;
                        t.asks.push((px, qty));
                    } else if t.asks.is_empty() {
                        t.ask_why = Some(if in_band { "base" } else { "band" });
                    }
                }
                _ => {
                    if t.asks.is_empty() {
                        t.ask_why = Some("size");
                    }
                }
            }
        }
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn params() -> Params {
        let dir = std::env::temp_dir().join(format!("pk-bpx-maker-{}", std::process::id()));
        Config::for_tests(&dir).params
    }

    fn inputs<'a>(inst: &'a Instrument, p: &'a Params) -> QuoteInputs<'a> {
        QuoteInputs {
            fair: 100.0,
            sigma_bps: None,
            fee_maker_bps: 8.0,
            x: 0.0,
            widen_bps: 0.0,
            best_bid: Some(99.99),
            best_ask: Some(100.01),
            own_bid: None,
            own_ask: None,
            inst,
            p,
            pull_bids: false,
            pull_asks: false,
            base_free: 100.0,
            usdc_free: 10_000.0,
        }
    }

    #[test]
    fn half_spread_is_fee_plus_edge_at_tier_one() {
        let p = params();
        let inst = Instrument::synthetic("SOL_USDC", "0.01", "0.01", "0.01");
        let t = quote(&inputs(&inst, &p));
        assert_eq!(t.h_bps, 9.0);
        assert_eq!(t.bids[0].0.to_string(), "99.91");
        assert_eq!(t.asks[0].0.to_string(), "100.09");
        assert_eq!(t.bids[0].1.to_string(), "2.5");
    }

    #[test]
    fn post_only_clamps_never_cross() {
        let mut p = params();
        p.min_half_spread_bps = 0.0;
        p.edge_min_bps = 0.0;
        let inst = Instrument::synthetic("SOL_USDC", "0.01", "0.01", "0.01");
        let mut q = inputs(&inst, &p);
        q.fee_maker_bps = 0.0;
        q.best_bid = Some(100.0);
        q.best_ask = Some(100.01);
        let t = quote(&q);
        assert!(t.bids[0].0.to_f64().unwrap() <= 100.0);
        assert!(t.asks[0].0.to_f64().unwrap() >= 100.01);
        // A fair far above the book: the bid stays one tick under the ask.
        q.fair = 101.0;
        let t = quote(&q);
        assert_eq!(t.bids[0].0.to_string(), "100");
    }

    #[test]
    fn inventory_and_guard_suppress_the_right_side() {
        let p = params();
        let inst = Instrument::synthetic("SOL_USDC", "0.01", "0.01", "0.01");
        let mut q = inputs(&inst, &p);
        q.x = 1.0;
        let t = quote(&q);
        assert!(t.bids.is_empty() && !t.asks.is_empty());
        assert_eq!(t.bid_why, Some("inventory"));
        q.x = 0.5;
        let skewed = quote(&q);
        assert!(skewed.r < 100.0, "long inventory skews the reservation price down");
        q.x = 0.0;
        q.pull_asks = true;
        let t = quote(&q);
        assert!(t.asks.is_empty() && !t.bids.is_empty());
    }

    #[test]
    fn ladder_is_monotonic_and_balance_capped() {
        let mut p = params();
        p.levels = 3;
        let inst = Instrument::synthetic("SOL_USDC", "0.01", "0.01", "0.01");
        let mut q = inputs(&inst, &p);
        q.base_free = 6.0; // 2.5 + 3.75 > 6: only the first ask fits
        let t = quote(&q);
        assert_eq!(t.bids.len(), 3);
        assert!(t.bids.windows(2).all(|w| w[0].0 > w[1].0));
        assert_eq!(t.asks.len(), 1);
        q.usdc_free = 10.0;
        let t = quote(&q);
        assert!(t.bids.is_empty());
        assert_eq!(t.bid_why, Some("usdc"));
    }

    #[test]
    fn sigma_widens() {
        let p = params();
        let inst = Instrument::synthetic("SOL_USDC", "0.01", "0.01", "0.01");
        let mut q = inputs(&inst, &p);
        q.sigma_bps = Some(5.0); // 5·√10 ≈ 15.8 bp
        assert!((half_spread_bps(&q) - 5.0 * 10f64.sqrt()).abs() < 1e-9);
    }

    #[test]
    fn join_touch_keeps_an_order_already_at_the_touch() {
        let inst = Instrument::synthetic("SOL_USDC", "0.01", "0.01", "0.01");
        let mut p = params();
        p.join_touch = true;
        p.join_bps = 1000.0;
        let mut q = inputs(&inst, &p);
        let first = quote(&q);
        q.own_bid = first.bids.first().map(|(px, _)| px.to_f64().unwrap());
        q.own_ask = first.asks.first().map(|(px, _)| px.to_f64().unwrap());
        let again = quote(&q);
        assert_eq!(first.bids[0].0.to_string(), "99.99");
        assert_eq!(first.asks[0].0.to_string(), "100.01");
        assert_eq!(again.bids, first.bids, "our own order at the touch must not move away");
        assert_eq!(again.asks, first.asks);
    }
}
