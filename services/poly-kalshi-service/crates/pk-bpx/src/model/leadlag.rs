//! Lead–lag, recorded and never traded directly (spec §8.6).
//!
//! For each Binance move of ≥ k bp within 1 s (k ∈ {2, 3, 5}): the time until
//! Backpack's mid moves ≥ k/2 bp the same way (a hit), a miss after 5 s, or
//! "Backpack first" when Backpack's own 1 s range crossed k the same way
//! before Binance's did (within the second before).
//!
//! Each k has its own Binance window, reset whenever a move is counted, so
//! one move is one count. (Before 2026-12-05 a "Backpack first" move did not
//! reset the window and was recounted on every Binance tick for up to 1 s,
//! and Backpack following within the same second also counted as first: the
//! panel showed ~6M moves a day and Binance leading ~1% of them.)

use std::collections::VecDeque;

use pk_stats::Rolling;
use serde_json::{Value, json};

pub const KS: [f64; 3] = [2.0, 3.0, 5.0];
const WINDOW_MS: i64 = 1_000;
const TIMEOUT_MS: i64 = 5_000;

#[derive(Clone, Debug)]
struct Episode {
    t0: i64,
    dir: f64,
    mid0: f64,
}

#[derive(Clone, Debug)]
struct PerK {
    open: Option<Episode>,
    /// This k's Binance window (log prices), restarted after each counted move.
    ref_trail: VecDeque<(i64, f64)>,
    /// When Backpack's 1 s range first crossed k up / down, while it stays crossed.
    bpx_onset: [Option<i64>; 2],
    lags: Rolling,
    n: u64,
    hits: u64,
    misses: u64,
    bpx_first: u64,
}

impl PerK {
    fn new() -> Self {
        Self {
            open: None,
            ref_trail: VecDeque::new(),
            bpx_onset: [None; 2],
            lags: Rolling::new(2_000),
            n: 0,
            hits: 0,
            misses: 0,
            bpx_first: 0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct LeadLag {
    bpx_trail: VecDeque<(i64, f64)>,
    bpx_mid: Option<f64>,
    ks: Vec<PerK>,
}

impl Default for LeadLag {
    fn default() -> Self {
        Self { bpx_trail: VecDeque::new(), bpx_mid: None, ks: KS.iter().map(|_| PerK::new()).collect() }
    }
}

fn push(trail: &mut VecDeque<(i64, f64)>, now: i64, ln: f64) -> (f64, f64) {
    trail.push_back((now, ln));
    while trail.front().is_some_and(|(t, _)| now - t > WINDOW_MS) {
        trail.pop_front();
    }
    let low = trail.iter().map(|(_, x)| *x).fold(f64::INFINITY, f64::min);
    let high = trail.iter().map(|(_, x)| *x).fold(f64::NEG_INFINITY, f64::max);
    ((ln - low) * 1e4, (high - ln) * 1e4)
}

impl LeadLag {
    pub fn on_ref(&mut self, f_raw: f64, now: i64) {
        let ln = f_raw.ln();
        let mid0 = self.bpx_mid;
        for (i, k) in KS.iter().enumerate() {
            let pk = &mut self.ks[i];
            let (rise, fall) = push(&mut pk.ref_trail, now, ln);
            let Some(mid0) = mid0 else { continue };
            if pk.open.is_some() {
                continue;
            }
            let dir = if rise >= *k {
                1.0
            } else if fall >= *k {
                -1.0
            } else {
                continue;
            };
            pk.n += 1;
            // Restart this k's window so one move is one count, whoever led.
            pk.ref_trail.clear();
            pk.ref_trail.push_back((now, ln));
            let idx = if dir > 0.0 { 0 } else { 1 };
            if pk.bpx_onset[idx].is_some_and(|t| now - t <= WINDOW_MS) {
                pk.bpx_first += 1;
                continue;
            }
            pk.open = Some(Episode { t0: now, dir, mid0 });
        }
    }

    pub fn on_bpx_mid(&mut self, mid: f64, now: i64) {
        self.bpx_mid = Some(mid);
        let (rise, fall) = push(&mut self.bpx_trail, now, mid.ln());
        for (i, k) in KS.iter().enumerate() {
            let pk = &mut self.ks[i];
            for (idx, crossed) in [rise >= *k, fall >= *k].into_iter().enumerate() {
                if !crossed {
                    pk.bpx_onset[idx] = None;
                } else if pk.bpx_onset[idx].is_none() {
                    pk.bpx_onset[idx] = Some(now);
                }
            }
            if let Some(e) = &pk.open {
                let moved = (mid.ln() - e.mid0.ln()) * 1e4 * e.dir;
                if moved >= k / 2.0 {
                    pk.lags.push((now - e.t0) as f64);
                    pk.hits += 1;
                    pk.open = None;
                }
            }
        }
    }

    pub fn on_tick(&mut self, now: i64) {
        for pk in &mut self.ks {
            if pk.open.as_ref().is_some_and(|e| now - e.t0 > TIMEOUT_MS) {
                pk.misses += 1;
                pk.open = None;
            }
        }
    }

    /// Fraction of ≥ k bp moves (k = 3) that Binance led, and the p50 lag (ms).
    pub fn summary_k3(&self) -> (Option<f64>, Option<f64>) {
        let pk = &self.ks[1];
        let led = pk.hits + pk.misses;
        let frac = (pk.n > 0).then(|| led as f64 / pk.n as f64);
        (frac, pk.lags.quantile(0.5))
    }

    pub fn status(&self) -> Value {
        Value::Array(
            KS.iter()
                .zip(&self.ks)
                .map(|(k, pk)| {
                    let resolved = pk.hits + pk.misses + pk.bpx_first;
                    json!({
                        "k_bps": k,
                        "moves": pk.n,
                        "hits": pk.hits,
                        "misses": pk.misses,
                        "bpx_first": pk.bpx_first,
                        "binance_led_frac": (resolved > 0).then(|| (pk.hits + pk.misses) as f64 / resolved as f64),
                        "hit_rate": (pk.hits + pk.misses > 0).then(|| pk.hits as f64 / (pk.hits + pk.misses) as f64),
                        "lag_ms": {"p10": pk.lags.quantile(0.1), "p50": pk.lags.quantile(0.5), "p90": pk.lags.quantile(0.9)},
                    })
                })
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_binance_lead_is_timed_and_a_backpack_lead_is_counted() {
        let mut ll = LeadLag::default();
        ll.on_bpx_mid(100.0, 0);
        ll.on_ref(100.0, 0);
        ll.on_ref(100.06, 100); // +6 bp: opens k = 2, 3, 5
        ll.on_bpx_mid(100.016, 150); // +1.6 bp: hits k = 2 and 3 (k/2 = 1, 1.5)
        ll.on_bpx_mid(100.03, 180); // +3 bp: hits k = 5
        let s = ll.status();
        assert_eq!(s[0]["hits"], 1);
        assert_eq!(s[1]["lag_ms"]["p50"], 50.0);
        assert_eq!(s[2]["lag_ms"]["p50"], 80.0);

        // Backpack moves first, then Binance follows.
        ll.on_bpx_mid(100.0, 5_000);
        ll.on_bpx_mid(99.9, 5_100);
        ll.on_ref(100.06, 5_200);
        ll.on_ref(99.95, 5_300);
        assert_eq!(ll.status()[2]["bpx_first"], 1);
        ll.on_tick(20_000);
    }

    #[test]
    fn one_move_is_one_count_and_following_is_not_leading() {
        // Binance jumps 6 bp, Backpack follows 80 ms later, then Binance
        // keeps ticking at the new level for the rest of the second.
        let mut ll = LeadLag::default();
        ll.on_bpx_mid(100.0, 0);
        ll.on_ref(100.0, 0);
        ll.on_ref(100.06, 100);
        ll.on_bpx_mid(100.06, 180);
        for t in (200..1_000).step_by(20) {
            ll.on_ref(100.06, t);
        }
        let s = ll.status();
        for k in 0..3 {
            assert_eq!(s[k]["moves"], 1, "k index {k}: {}", s[k]);
            assert_eq!(s[k]["bpx_first"], 0, "following within the second is not leading");
            assert_eq!(s[k]["hits"], 1);
        }
        assert_eq!(s[1]["binance_led_frac"], 1.0);

        // Backpack crosses first, Binance follows 100 ms later: one bpx_first,
        // and the trailing Binance ticks do not recount it.
        ll.on_bpx_mid(100.06, 10_000);
        ll.on_ref(100.06, 10_000);
        ll.on_bpx_mid(100.12, 10_050);
        ll.on_ref(100.12, 10_150);
        for t in (10_200..11_000).step_by(20) {
            ll.on_ref(100.12, t);
        }
        let s = ll.status();
        assert_eq!(s[2]["moves"], 2);
        assert_eq!(s[2]["bpx_first"], 1);
    }
}
