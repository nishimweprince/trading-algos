// Ported from crates/pk-venue-core/src/service.rs @ 3fb590e (MarkoutTracker), with a side
// sign, bps units, horizons 1/5/30/60 s, and both fair and Backpack-mid references.
//! Post-fill markouts: `side · (ref(t+h) − fill_px) / fill_px · 1e4`, + = the
//! fill was good for us.

use std::collections::{BTreeMap, VecDeque};

use pk_stats::Sample;
use serde_json::{Value, json};

use crate::types::{Side, SymbolId};

pub const HORIZONS_MS: [i64; 4] = [1_000, 5_000, 30_000, 60_000];

#[derive(Clone, Debug)]
struct Pending {
    fill_ref: String,
    symbol: SymbolId,
    side: Side,
    lane: &'static str,
    px: f64,
    t: i64,
    done: [bool; 4],
}

#[derive(Clone, Debug, Default)]
pub struct Markouts {
    pending: VecDeque<Pending>,
    /// `(lane, horizon_s)` → samples vs fair.
    pub vs_fair: BTreeMap<(&'static str, i64), Sample>,
    pub vs_mid: BTreeMap<(&'static str, i64), Sample>,
    /// Last 20 maker 5 s markouts vs fair per symbol (the adverse guard).
    pub recent5: BTreeMap<SymbolId, VecDeque<f64>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    pub fill_ref: String,
    pub symbol: SymbolId,
    pub lane: &'static str,
    pub horizon_s: i64,
    pub vs_fair_bps: Option<f64>,
    pub vs_mid_bps: Option<f64>,
}

impl Markouts {
    pub fn watch(
        &mut self,
        fill_ref: String,
        symbol: SymbolId,
        side: Side,
        lane: &'static str,
        px: f64,
        t: i64,
    ) {
        if self.pending.len() >= 5_000 {
            self.pending.pop_front();
        }
        self.pending.push_back(Pending { fill_ref, symbol, side, lane, px, t, done: [false; 4] });
    }

    /// `refs[sym] = (fair, bpx_mid)`.
    pub fn poll(&mut self, now: i64, refs: &dyn Fn(SymbolId) -> (Option<f64>, Option<f64>)) -> Vec<Record> {
        let mut out = Vec::new();
        for p in self.pending.iter_mut() {
            for (i, h) in HORIZONS_MS.iter().enumerate() {
                if p.done[i] || now - p.t < *h {
                    continue;
                }
                p.done[i] = true;
                let (fair, mid) = refs(p.symbol);
                let mk = |r: f64| p.side.sign() * (r - p.px) / p.px * 1e4;
                let rec = Record {
                    fill_ref: p.fill_ref.clone(),
                    symbol: p.symbol,
                    lane: p.lane,
                    horizon_s: h / 1000,
                    vs_fair_bps: fair.map(mk),
                    vs_mid_bps: mid.map(mk),
                };
                if let Some(v) = rec.vs_fair_bps {
                    self.vs_fair.entry((p.lane, h / 1000)).or_default().push(v);
                    if *h == 5_000 && p.lane == "maker" {
                        let r = self.recent5.entry(p.symbol).or_default();
                        r.push_back(v);
                        while r.len() > 20 {
                            r.pop_front();
                        }
                    }
                }
                if let Some(v) = rec.vs_mid_bps {
                    self.vs_mid.entry((p.lane, h / 1000)).or_default().push(v);
                }
                out.push(rec);
            }
        }
        self.pending.retain(|p| p.done.iter().any(|d| !d) && now - p.t < 300_000);
        out
    }

    /// Average 5 s markout of the last 20 maker fills, once there are 20.
    pub fn adverse_avg(&self, symbol: SymbolId) -> Option<f64> {
        self.recent5.get(&symbol).filter(|r| r.len() >= 20).map(|r| r.iter().sum::<f64>() / r.len() as f64)
    }

    pub fn reset_adverse(&mut self, symbol: SymbolId) {
        self.recent5.remove(&symbol);
    }

    pub fn status(&self) -> Value {
        let agg = |m: &BTreeMap<(&'static str, i64), Sample>| {
            Value::Array(
                m.iter()
                    .map(|((lane, h), s)| json!({"lane": lane, "horizon_s": h, "n": s.n(), "mean_bps": s.mean(), "se_bps": s.se()}))
                    .collect(),
            )
        };
        json!({"vs_fair": agg(&self.vs_fair), "vs_bpx_mid": agg(&self.vs_mid), "pending": self.pending.len()})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_and_horizons() {
        let mut m = Markouts::default();
        m.watch("a".into(), 0, Side::Bid, "maker", 100.0, 0);
        m.watch("b".into(), 0, Side::Ask, "maker", 100.0, 0);
        assert!(m.poll(500, &|_| (Some(101.0), Some(101.0))).is_empty());
        let r = m.poll(1_000, &|_| (Some(101.0), None));
        assert_eq!(r.len(), 2);
        assert!((r[0].vs_fair_bps.unwrap() - 100.0).abs() < 1e-9, "a bid marked up is good");
        assert!((r[1].vs_fair_bps.unwrap() + 100.0).abs() < 1e-9, "an ask marked up is bad");
        assert_eq!(m.poll(60_000, &|_| (Some(100.0), None)).len(), 6);
        assert_eq!(m.poll(70_000, &|_| (Some(100.0), None)).len(), 0);
    }
}
