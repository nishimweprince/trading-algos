//! A Polymarket position hedged on Kalshi, and the counterfactual sizing rules
//! scored beside a flat paper size (the pk-pmus sizing study, shared so other
//! bots journal the same numbers).
//!
//! A Polymarket Up share bought at all-in `c` plus a Kalshi No bought at `p`
//! pays exactly $1 whichever way the window settles (when both venues agree),
//! so each hedged share locks `1 − c − p − kalshi_fee(p)`.

use serde::{Deserialize, Serialize};

/// The opposite side bought on Kalshi: `want` shares (the Polymarket size),
/// `got` of them while each still locked at least the minimum after both fees.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Hedge {
    pub want: f64,
    pub got: f64,
    pub usd: f64,
    pub fee: f64,
}

/// Kalshi's taker fee for an order that took `taken` (price, qty) levels:
/// rate · C · p(1 − p) summed, rounded up to the cent.
pub fn kalshi_fee(rate: f64, taken: &[(f64, f64)]) -> f64 {
    let raw: f64 = taken.iter().map(|(p, q)| rate * q * p * (1.0 - p)).sum();
    if raw <= 0.0 { 0.0 } else { (raw * 100.0 - 1e-9).ceil() / 100.0 }
}

/// What one Kalshi share at `p` locks against a Polymarket share costing `pm_cost`.
pub fn lock_at(pm_cost: f64, p: f64, rate: f64) -> f64 {
    1.0 - pm_cost - p - rate * p * (1.0 - p)
}

/// Hedges `want` shares bought at all-in `pm_cost` each on Kalshi `levels`
/// (cheapest first), level by level while each share still locks at least `min_lock`.
pub fn hedge_walk(levels: &[(f64, f64)], want: f64, pm_cost: f64, rate: f64, min_lock: f64) -> Hedge {
    let mut taken = Vec::new();
    let (mut got, mut usd) = (0.0, 0.0);
    for &(p, q) in levels {
        let take = q.min(want - got);
        if take <= 1e-9 || lock_at(pm_cost, p, rate) < min_lock - 1e-12 {
            break;
        }
        got += take;
        usd += take * p;
        taken.push((p, take));
    }
    Hedge { want, got, usd, fee: kalshi_fee(rate, &taken) }
}

/// The sizing rules, in the order pages show them.
pub const RULES: [&str; 9] =
    ["flat", "tiers", "kelly_q", "kelly_t", "kelly_s", "kelly_c", "kelly_cal", "usd_flat", "usd_tiers"];

/// Kelly fraction for a $1 binary bought at all-in cost `c` with win probability `q`.
pub fn kelly_f(q: f64, c: f64) -> f64 {
    if !(0.0..1.0).contains(&c) || !q.is_finite() { 0.0 } else { ((q - c) / (1.0 - c)).max(0.0) }
}

/// Edge tiers (after fee): under 8¢ → 10 shares, 8–11¢ → 20, 11¢ and up → 30.
pub fn tier_shares(edge: f64) -> f64 {
    if edge < 0.08 {
        10.0
    } else if edge < 0.11 {
        20.0
    } else {
        30.0
    }
}

/// Dollar tiers on the return per dollar (edge / cost): under 10% → 1× the
/// stake, 10–20% → 2×, 20% and up → 3×.
pub fn usd_tier_mult(rpd: f64) -> f64 {
    if rpd < 0.10 {
        1.0
    } else if rpd < 0.20 {
        2.0
    } else {
        3.0
    }
}

/// A typical gap (6¢): the calibration prior's pseudo-positions sit here.
const CAL_PRIOR_X: f64 = 0.06;

/// The fit of q_cal = c + β·(q − c) on settled positions, through the origin:
/// x = q − c (the claimed edge), r = won − c (the realized one).
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct Cal {
    pub n: u64,
    pub sxx: f64,
    pub sxr: f64,
}

impl Cal {
    pub fn add(&mut self, x: f64, r: f64) {
        if x.is_finite() && r.is_finite() {
            self.n += 1;
            self.sxx += x * x;
            self.sxr += x * r;
        }
    }

    /// β shrunk toward `prior` by `prior_n` pseudo-positions at a 6¢ gap, in [0, 1].
    pub fn beta(&self, prior: f64, prior_n: f64) -> f64 {
        let lam = prior_n * CAL_PRIOR_X * CAL_PRIOR_X;
        let d = self.sxx + lam;
        if d <= 0.0 { prior } else { ((self.sxr + lam * prior) / d).clamp(0.0, 1.0) }
    }
}

/// What the rules size from, for one decision.
#[derive(Clone, Copy, Debug)]
pub struct SizeInput {
    /// All-in cost per share (ask + fee).
    pub c: f64,
    /// The rule's win probability for the side.
    pub q: f64,
    /// A conservative probability (Kalshi's near side, decayed by book age); NaN when unknown.
    pub q_cons: f64,
    /// The calibrated shrink β for `kelly_cal`.
    pub beta: f64,
    /// The flat rule's shares.
    pub flat: f64,
}

/// Sizing knobs (pk-pmus defaults: $1,000 bankroll, ⅛-Kelly shrink 0.5, $5 stake,
/// 2% / 5% trade / window risk, Kelly caps $50 / $100).
#[derive(Clone, Copy, Debug)]
pub struct SizeCaps {
    pub bankroll_usd: f64,
    pub kelly_shrink: f64,
    pub stake_usd: f64,
    pub trade_risk_frac: f64,
    pub window_risk_frac: f64,
    pub kelly_trade_usd: f64,
    pub kelly_window_usd: f64,
}

impl Default for SizeCaps {
    fn default() -> Self {
        Self {
            bankroll_usd: 1_000.0,
            kelly_shrink: 0.5,
            stake_usd: 5.0,
            trade_risk_frac: 0.02,
            window_risk_frac: 0.05,
            kelly_trade_usd: 50.0,
            kelly_window_usd: 100.0,
        }
    }
}

/// A rule's uncapped target in shares.
pub fn target(rule: &str, x: &SizeInput, caps: &SizeCaps) -> f64 {
    let (c, b) = (x.c, caps.bankroll_usd);
    if c <= 0.0 {
        return 0.0;
    }
    let edge = x.q - c;
    match rule {
        "flat" => x.flat,
        "tiers" => tier_shares(edge),
        "kelly_q" => 0.25 * kelly_f(x.q, c) * b / c,
        "kelly_t" => 0.10 * kelly_f(x.q, c) * b / c,
        "kelly_s" => 0.25 * kelly_f(c + caps.kelly_shrink * edge, c) * b / c,
        "kelly_c" => 0.25 * kelly_f(x.q_cons, c) * b / c,
        "kelly_cal" => 0.25 * kelly_f(c + x.beta * edge, c) * b / c,
        "usd_flat" => caps.stake_usd / c,
        "usd_tiers" => caps.stake_usd * usd_tier_mult(edge / c) / c,
        _ => 0.0,
    }
}

/// A rule's shares to ask for: the target under its per-trade cap and what is
/// left of its per-window cap (`used` dollars so far). The flat rule is uncapped.
pub fn capped(rule: &str, target: f64, c: f64, used: f64, caps: &SizeCaps) -> f64 {
    if rule == "flat" {
        return target.max(0.0);
    }
    let (trade, window) = if rule.starts_with("kelly") {
        (caps.kelly_trade_usd, caps.kelly_window_usd)
    } else {
        (caps.trade_risk_frac * caps.bankroll_usd, caps.window_risk_frac * caps.bankroll_usd)
    };
    let room = (window - used).max(0.0);
    target.min(trade / c).min(room / c).max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hedge_walks_while_it_locks_and_rounds_the_fee_up() {
        // Polymarket Up at 0.60 all-in; Kalshi No levels 0.30 (50), 0.36 (100), 0.40 (100).
        let lv = [(0.30, 50.0), (0.36, 100.0), (0.40, 100.0)];
        let h = hedge_walk(&lv, 120.0, 0.60, 0.07, 0.01);
        // 0.40 locks 1 − 0.6 − 0.4 − fee < 0: stops after 0.36.
        assert_eq!(h.got, 120.0);
        assert!((h.usd - (50.0 * 0.30 + 70.0 * 0.36)).abs() < 1e-9);
        let raw: f64 = 0.07 * (50.0 * 0.3 * 0.7 + 70.0 * 0.36 * 0.64);
        assert!((h.fee - (raw * 100.0).ceil() / 100.0).abs() < 1e-9);
        assert_eq!(hedge_walk(&lv, 10.0, 0.75, 0.07, 0.01).got, 0.0);
        assert_eq!(kalshi_fee(0.07, &[]), 0.0);
    }

    #[test]
    fn rules_size_and_cap() {
        let caps = SizeCaps::default();
        let x = SizeInput { c: 0.50, q: 0.60, q_cons: 0.55, beta: 1.0, flat: 10.0 };
        // f = 0.1 / 0.5 = 0.2 → quarter Kelly 0.05 · 1000 / 0.5 = 100 shares.
        assert!((target("kelly_q", &x, &caps) - 100.0).abs() < 1e-9);
        assert!((target("kelly_t", &x, &caps) - 40.0).abs() < 1e-9);
        assert!((target("kelly_s", &x, &caps) - 50.0).abs() < 1e-9);
        assert!((target("kelly_cal", &x, &caps) - 100.0).abs() < 1e-9);
        assert_eq!(target("tiers", &x, &caps), 20.0); // 10¢ edge: the 8–11¢ tier
        let rich = SizeInput { q: 0.62, ..x };
        assert_eq!(target("tiers", &rich, &caps), 30.0);
        assert!((target("usd_tiers", &rich, &caps) - 30.0).abs() < 1e-9); // 24% per $ → 3 × $5 / 0.5
        // Kelly cap $50 → 100 shares; window room $30 → 60.
        assert!((capped("kelly_q", 200.0, 0.5, 0.0, &caps) - 100.0).abs() < 1e-9);
        assert!((capped("kelly_q", 200.0, 0.5, 70.0, &caps) - 60.0).abs() < 1e-9);
        // Others: $20 a trade.
        assert!((capped("usd_tiers", 100.0, 0.5, 0.0, &caps) - 40.0).abs() < 1e-9);
        assert_eq!(capped("flat", 10.0, 0.5, 1e9, &caps), 10.0);
        let nan = SizeInput { q_cons: f64::NAN, ..x };
        assert_eq!(target("kelly_c", &nan, &caps), 0.0);
    }

    #[test]
    fn calibration_shrinks_toward_the_prior() {
        let mut cal = Cal::default();
        assert!((cal.beta(0.5, 20.0) - 0.5).abs() < 1e-12);
        for _ in 0..1000 {
            cal.add(0.06, 0.0);
        }
        assert!(cal.beta(0.5, 20.0) < 0.02);
    }
}
