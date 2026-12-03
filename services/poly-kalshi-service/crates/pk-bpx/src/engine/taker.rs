//! S2, the taker signal (spec §9.3). Shadow-measured by default: a signal is
//! "sent" at decision time, arrives `rtt/2 + 100 ms` later (the speed bump),
//! sweeps the Backpack book as it is then, and is scored 5 s later against F.
//! The measurement never touches the ledger; only a confirmed live taker
//! sends real orders.

use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde::Serialize;

use crate::bpx::book::L2Book;
use crate::bpx::instruments::Instrument;
use crate::config::Params;
use crate::types::{Level, Side};

pub const SPEED_BUMP_MS: f64 = 100.0;
pub const COOLDOWN_MS: i64 = 1_000;
pub const SCORE_AFTER_MS: i64 = 5_000;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Signal {
    pub side: Side,
    pub edge_bps: f64,
    pub cost_bps: f64,
    pub limit: Decimal,
    pub qty: Decimal,
    pub depth_usd: f64,
    /// Every condition held (depth, Binance lead).
    pub fire: bool,
    pub why_not: Option<&'static str>,
}

/// `lead_bps`: Binance's signed move over the last `taker_lead_ms`.
#[allow(clippy::too_many_arguments)]
pub fn evaluate(
    fair: f64,
    sigma_bps: Option<f64>,
    rtt_p50_ms: f64,
    fee_taker_bps: f64,
    book: &L2Book,
    inst: &Instrument,
    p: &Params,
    lead_bps: f64,
) -> Option<Signal> {
    let sigma = sigma_bps?;
    let adverse = p.taker_z * sigma * ((rtt_p50_ms + SPEED_BUMP_MS) / 1000.0).sqrt();
    let cost = fee_taker_bps + p.taker_buffer_bps + adverse;
    let (bb, ba) = (book.best_bid()?, book.best_ask()?);
    let buy_edge = (fair - ba.px) / fair * 1e4;
    let sell_edge = (bb.px - fair) / fair * 1e4;
    let (side, edge) = if buy_edge >= sell_edge { (Side::Bid, buy_edge) } else { (Side::Ask, sell_edge) };
    if edge < cost {
        return None;
    }
    let limit = match side {
        Side::Bid => inst.bid_px(fair * (1.0 - cost / 1e4))?,
        Side::Ask => inst.ask_px(fair * (1.0 + cost / 1e4))?,
    };
    let lim_f = limit.to_f64().unwrap_or(0.0);
    let depth_usd: f64 = book.levels_to(side, lim_f).iter().map(|l| l.px * l.qty).sum();
    let qty = inst.qty(depth_usd.min(p.taker_max_usd) / fair);
    let led = match side {
        Side::Bid => lead_bps > 0.0,
        Side::Ask => lead_bps < 0.0,
    };
    let why_not = if qty.is_none() {
        Some("depth")
    } else if !led {
        Some("no_lead")
    } else {
        None
    };
    Some(Signal {
        side,
        edge_bps: edge,
        cost_bps: cost,
        limit,
        qty: qty.unwrap_or(Decimal::ZERO),
        depth_usd,
        fire: why_not.is_none(),
        why_not,
    })
}

/// Sweep `levels` (best first) for up to `qty`: `(filled, vwap)`.
pub fn sweep(levels: &[Level], qty: f64) -> (f64, Option<f64>) {
    let mut left = qty;
    let mut cost = 0.0;
    for l in levels {
        if left <= 1e-12 {
            break;
        }
        let take = l.qty.min(left);
        cost += take * l.px;
        left -= take;
    }
    let filled = qty - left;
    (filled, (filled > 0.0).then(|| cost / filled))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn params() -> Params {
        let dir = std::env::temp_dir().join(format!("pk-bpx-taker-{}", std::process::id()));
        Config::for_tests(&dir).params
    }

    #[test]
    fn fires_only_past_fee_bump_and_lead() {
        let p = params();
        let inst = Instrument::synthetic("SOL_USDC", "0.01", "0.01", "0.01");
        let mut book = L2Book::new(0.01);
        book.on_snapshot(1, &[Level { px: 99.70, qty: 5.0 }], &[Level { px: 99.80, qty: 5.0 }], 0);
        // ask 20 bp under fair; cost = 10 + 2 + 2·1·√0.11 ≈ 12.7
        let s = evaluate(100.0, Some(1.0), 10.0, 10.0, &book, &inst, &p, 1.0).unwrap();
        assert_eq!(s.side, Side::Bid);
        assert!(s.fire);
        assert!(s.limit.to_f64().unwrap() <= 100.0 * (1.0 - s.cost_bps / 1e4) + 1e-9);
        let s = evaluate(100.0, Some(1.0), 10.0, 10.0, &book, &inst, &p, -1.0).unwrap();
        assert_eq!(s.why_not, Some("no_lead"));
        assert!(evaluate(99.81, Some(1.0), 10.0, 10.0, &book, &inst, &p, 1.0).is_none(), "1 bp is no edge");
        assert!(evaluate(100.0, None, 10.0, 10.0, &book, &inst, &p, 1.0).is_none(), "no σ, no signal");
    }

    #[test]
    fn sweep_vwap() {
        let (f, v) = sweep(&[Level { px: 10.0, qty: 1.0 }, Level { px: 11.0, qty: 1.0 }], 1.5);
        assert_eq!(f, 1.5);
        assert!((v.unwrap() - 31.0 / 3.0).abs() < 1e-12);
    }
}
