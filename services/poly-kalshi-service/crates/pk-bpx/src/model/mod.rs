// Guard, σ and EWMA logic ported from crates/pk-predict/src/spot.rs @ 3fb590e (Spot::update,
// guard, sigma); the binary-option fair functions are not used here.
//! Per-asset fair value from Binance spot.
//!
//! ```text
//! c        = mid(USDCUSDT)
//! F_raw    = microprice(<A>USDT) / c          (or mid, PK_BPX_FAIR_MICRO=no)
//! b        = ln mid_bpx − ln F_raw            (1 Hz, Backpack synced, spread ≤ max)
//! F        = F_raw · exp(w · EWMA(b))
//! ```
//! σ is the EWMA of squared 1 s log returns of `F_raw`. The guard pulls asks on
//! a rise of `pause_bps` within 1 s, bids on a fall, both on twice that.

pub mod leadlag;

use std::collections::VecDeque;

use serde_json::{Value, json};

use crate::bpx::book::microprice;
use crate::config::Params;
use crate::types::Level;

pub const GUARD_WINDOW_MS: i64 = 1_000;
pub const MIN_VOL_SAMPLES: u32 = 120;
pub const VOL_HALF_LIFE: f64 = 300.0;
pub const CONV_MAX_AGE_MS: i64 = 5_000;
pub const CONV_BAND: (f64, f64) = (0.995, 1.005);

#[derive(Clone, Copy, Debug, Default)]
pub struct L1 {
    pub bid: Option<Level>,
    pub ask: Option<Level>,
    pub ms: i64,
}

impl L1 {
    pub fn mid(&self) -> Option<f64> {
        let (b, a) = (self.bid?, self.ask?);
        (b.px > 0.0 && a.px >= b.px).then(|| (b.px + a.px) / 2.0)
    }

    pub fn micro(&self) -> Option<f64> {
        let (b, a) = (self.bid?, self.ask?);
        if b.px > 0.0 && a.px >= b.px { microprice(b, a) } else { None }
    }
}

/// The USDT/USDC conversion, shared by every asset.
#[derive(Clone, Copy, Debug, Default)]
pub struct Conversion {
    pub l1: L1,
}

impl Conversion {
    /// `c_t` if fresh and inside the stablecoin band.
    pub fn rate(&self, now: i64) -> Result<f64, &'static str> {
        let c = self.l1.mid().ok_or("no USDCUSDT book")?;
        if now - self.l1.ms > CONV_MAX_AGE_MS {
            return Err("USDCUSDT stale");
        }
        if !(CONV_BAND.0..=CONV_BAND.1).contains(&c) {
            return Err("USDCUSDT outside [0.995, 1.005]");
        }
        Ok(c)
    }
}

#[derive(Clone, Debug, Default)]
pub struct AssetModel {
    pub primary: L1,
    pub check: L1,
    pub f_raw: Option<f64>,
    pub f_raw_ms: i64,
    /// Last good conversion used.
    pub c: Option<f64>,
    pub stable_err: Option<&'static str>,
    // basis
    pub basis: Option<f64>,
    pub basis_last: Option<f64>,
    pub basis_ms: i64,
    pub basis_samples: u64,
    // σ
    last_vol: Option<(i64, f64)>,
    var_per_s: f64,
    vol_samples: u32,
    // guard
    trail: VecDeque<(i64, f64)>,
    pub signed_bps: f64,
    pub rise_until: i64,
    pub fall_until: i64,
    pub pauses: u64,
    // cross-check
    xcheck_since: Option<i64>,
    pub xcheck_active: bool,
    pub xcheck_bps: Option<f64>,
}

impl AssetModel {
    /// A new primary L1: recompute `F_raw`, the guard and σ. Returns the new `F_raw`.
    pub fn on_primary(&mut self, l1: L1, conv: &Conversion, now: i64, p: &Params) -> Option<f64> {
        self.primary = l1;
        match conv.rate(now) {
            Ok(c) => {
                self.c = Some(c);
                self.stable_err = None;
            }
            Err(e) => self.stable_err = Some(e),
        }
        let s = if p.fair_micro { l1.micro() } else { l1.mid() }?;
        let c = self.c?;
        let f = s / c;
        self.f_raw = Some(f);
        self.f_raw_ms = now;
        self.update_guard(f.ln(), now, p);
        self.update_vol(f.ln(), now);
        Some(f)
    }

    pub fn on_check(&mut self, l1: L1, now: i64, p: &Params) {
        self.check = l1;
        self.update_xcheck(now, p);
    }

    fn update_xcheck(&mut self, now: i64, p: &Params) {
        let (Some(f), Some(x)) = (self.f_raw, self.check.mid()) else { return };
        let d = (f.ln() - x.ln()).abs() * 1e4;
        self.xcheck_bps = Some(d);
        if d > p.xcheck_bps {
            let since = *self.xcheck_since.get_or_insert(now);
            self.xcheck_active = now - since > 2_000;
        } else {
            self.xcheck_since = None;
            self.xcheck_active = false;
        }
    }

    fn update_guard(&mut self, ln: f64, now: i64, p: &Params) {
        self.trail.push_back((now, ln));
        while self.trail.front().is_some_and(|(t, _)| now - t > GUARD_WINDOW_MS) {
            self.trail.pop_front();
        }
        let low = self.trail.iter().map(|(_, x)| *x).fold(f64::INFINITY, f64::min);
        let high = self.trail.iter().map(|(_, x)| *x).fold(f64::NEG_INFINITY, f64::max);
        let (rise, fall) = ((ln - low) * 1e4, (high - ln) * 1e4);
        self.signed_bps = self.trail.front().map_or(0.0, |(_, x)| (ln - x) * 1e4);
        if p.pause_bps > 0.0 {
            let was = now < self.rise_until.max(self.fall_until);
            if rise >= p.pause_bps {
                self.rise_until = now + p.pause_ms;
            }
            if fall >= p.pause_bps {
                self.fall_until = now + p.pause_ms;
            }
            if rise >= 2.0 * p.pause_bps || fall >= 2.0 * p.pause_bps {
                self.rise_until = now + p.pause_ms;
                self.fall_until = now + p.pause_ms;
            }
            if !was && now < self.rise_until.max(self.fall_until) {
                self.pauses += 1;
            }
        }
    }

    fn update_vol(&mut self, ln: f64, now: i64) {
        match self.last_vol {
            None => self.last_vol = Some((now, ln)),
            Some((t0, l0)) if now - t0 >= 1_000 => {
                let dt = (now - t0) as f64 / 1_000.0;
                let x = (ln - l0).powi(2) / dt;
                let lambda = 0.5_f64.powf(1.0 / VOL_HALF_LIFE);
                self.var_per_s =
                    if self.vol_samples == 0 { x } else { lambda * self.var_per_s + (1.0 - lambda) * x };
                self.vol_samples = self.vol_samples.saturating_add(1);
                self.last_vol = Some((now, ln));
            }
            Some(_) => {}
        }
    }

    /// σ per √second in bp, once warm.
    pub fn sigma_bps(&self) -> Option<f64> {
        (self.vol_samples >= MIN_VOL_SAMPLES && self.var_per_s > 0.0).then(|| self.var_per_s.sqrt() * 1e4)
    }

    /// One basis sample (call at 1 Hz with the Backpack L1, only when synced).
    pub fn sample_basis(&mut self, bpx_mid: f64, bpx_spread_bps: f64, now: i64, p: &Params) {
        let Some(f) = self.f_raw else { return };
        if bpx_spread_bps > p.basis_max_spread_bps || bpx_mid <= 0.0 {
            return;
        }
        let b = bpx_mid.ln() - f.ln();
        self.basis_last = Some(b);
        self.basis = Some(match self.basis {
            None => b,
            Some(prev) => {
                let lambda =
                    0.5_f64.powf((now - self.basis_ms).max(0) as f64 / (p.basis_halflife_s * 1000.0));
                lambda * prev + (1.0 - lambda) * b
            }
        });
        self.basis_ms = now;
        self.basis_samples += 1;
    }

    pub fn basis_warm(&self, p: &Params) -> bool {
        self.basis_samples >= p.basis_warmup_s
    }

    /// `F` once the basis is warm.
    pub fn fair(&self, p: &Params) -> Option<f64> {
        let f = self.f_raw?;
        if !self.basis_warm(p) {
            return None;
        }
        Some(f * (p.basis_weight * self.basis.unwrap_or(0.0)).exp())
    }

    /// The fair for marking and markouts: `F` if warm, else `F_raw`.
    pub fn mark(&self, p: &Params) -> Option<f64> {
        self.fair(p).or(self.f_raw)
    }

    /// Sides the guard pulls now: `(bids, asks)`.
    pub fn guard(&self, now: i64) -> (bool, bool) {
        (now < self.fall_until, now < self.rise_until)
    }

    pub fn ref_age_ms(&self, now: i64) -> i64 {
        now - self.primary.ms
    }

    pub fn status(&self, now: i64, p: &Params) -> Value {
        json!({
            "f_raw": self.f_raw,
            "fair": self.fair(p),
            "c": self.c,
            "stable_err": self.stable_err,
            "basis_bps": self.basis_last.map(|b| b * 1e4),
            "basis_ewma_bps": self.basis.map(|b| b * 1e4),
            "basis_samples": self.basis_samples,
            "basis_warm": self.basis_warm(p),
            "sigma_1s_bps": self.sigma_bps(),
            "ref_age_ms": self.ref_age_ms(now),
            "bin_bid": self.primary.bid.map(|l| l.px),
            "bin_ask": self.primary.ask.map(|l| l.px),
            "move_1s_bps": self.signed_bps,
            "guard": {"pull_bids": now < self.fall_until, "pull_asks": now < self.rise_until, "pauses": self.pauses},
            "xcheck_bps": self.xcheck_bps,
            "xcheck_active": self.xcheck_active,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn params() -> Params {
        let dir = std::env::temp_dir().join(format!("pk-bpx-model-{}", std::process::id()));
        Config::for_tests(&dir).params
    }

    fn l1(b: f64, a: f64, ms: i64) -> L1 {
        L1 { bid: Some(Level { px: b, qty: 1.0 }), ask: Some(Level { px: a, qty: 1.0 }), ms }
    }

    #[test]
    fn stable_guard_blocks_fair() {
        let p = params();
        let mut m = AssetModel::default();
        let conv = Conversion { l1: l1(0.98, 0.981, 0) };
        assert_eq!(m.on_primary(l1(100.0, 100.02, 0), &conv, 0, &p), None);
        assert!(m.stable_err.is_some());
        let conv = Conversion { l1: l1(1.0001, 1.0002, 0) };
        let f = m.on_primary(l1(100.0, 100.02, 10), &conv, 10, &p).unwrap();
        assert!((f - 100.01 / 1.00015).abs() < 1e-9);
        let stale = m.on_primary(l1(100.0, 100.02, 6_000), &conv, 6_000, &p);
        assert!(stale.is_some(), "last good c is kept for recording");
        assert!(m.stable_err.is_some(), "but the asset is flagged");
    }

    #[test]
    fn guard_is_directional() {
        let p = params();
        let mut m = AssetModel::default();
        let conv = Conversion { l1: l1(1.0, 1.0, 0) };
        m.on_primary(l1(100.0, 100.0, 0), &conv, 0, &p);
        m.on_primary(l1(100.06, 100.06, 500), &conv, 500, &p); // +6 bp
        assert_eq!(m.guard(600), (false, true), "a rise pulls asks");
        m.on_primary(l1(100.0, 100.0, 3_000), &conv, 3_000, &p);
        m.on_primary(l1(99.94, 99.94, 3_500), &conv, 3_500, &p);
        assert_eq!(m.guard(3_600), (true, false), "a fall pulls bids");
        m.on_primary(l1(100.06, 100.06, 3_900), &conv, 3_900, &p); // +12 bp
        assert_eq!(m.guard(4_000), (true, true));
        assert_eq!(m.guard(10_000), (false, false));
    }

    #[test]
    fn basis_needs_warmup_then_moves_fair() {
        let mut p = params();
        p.basis_warmup_s = 3;
        let mut m = AssetModel::default();
        let conv = Conversion { l1: l1(1.0, 1.0, 0) };
        m.on_primary(l1(100.0, 100.0, 0), &conv, 0, &p);
        for i in 0..3 {
            assert_eq!(m.fair(&p), None);
            m.sample_basis(100.1, 2.0, i * 1000, &p);
        }
        let f = m.fair(&p).unwrap();
        assert!((f - 100.1).abs() < 1e-6, "w = 1 quotes where Backpack trades: {f}");
        m.sample_basis(100.1, 50.0, 4_000, &p);
        assert_eq!(m.basis_samples, 3, "a wide Backpack spread is not sampled");
    }
}
