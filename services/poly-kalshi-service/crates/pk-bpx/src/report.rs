//! `pk-bpx report`: daily results, the fee-tier viability table and the
//! pre-registered gates (G2 maker shadow, G4 taker) from the journal.

use std::collections::{BTreeMap, HashMap};
use std::io::BufRead;
use std::path::{Path, PathBuf};

use pk_stats::Sample;
use serde_json::{Value, json};

#[derive(clap::Args, Debug)]
pub struct ReportArgs {
    #[arg(long)]
    pub journal: PathBuf,
    #[arg(long, default_value_t = 7)]
    pub days: usize,
    /// The maker fee the account will actually pay (bps); default: the journal's `fees` record.
    #[arg(long)]
    pub fee_bps: Option<f64>,
}

pub const TIERS: [(&str, f64); 7] = [
    ("tier1", 8.0),
    ("tier3", 6.0),
    ("tier6", 3.0),
    ("vip2", 0.0),
    ("mm1", 0.0),
    ("mm3", -0.25),
    ("mm5", -0.5),
];

#[derive(Default)]
struct Day {
    maker_fills: u64,
    notional: f64,
    fees: f64,
    edge: Sample,
    m5: Sample,
    m30: Sample,
    /// Σ notional × 30 s markout (bps·$) to price a day at any fee.
    m30_usd_bps: f64,
    placements: u64,
    post_only_taker: u64,
    cancels: u64,
    guards: BTreeMap<String, u64>,
    h: Sample,
    pnl: Option<f64>,
    taker_scored: Sample,
    rate_limited: u64,
    lost: u64,
    reconcile_adjust: u64,
    halts: u64,
}

pub fn read_journal(dir: &Path, days: usize) -> anyhow::Result<Vec<(String, Vec<Value>)>> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .collect();
    files.sort();
    let take = files.len().saturating_sub(days);
    let mut out = Vec::new();
    for f in &files[take..] {
        let day = f.file_stem().and_then(|s| s.to_str()).unwrap_or_default().to_owned();
        let rd = std::io::BufReader::new(std::fs::File::open(f)?);
        let recs = rd.lines().map_while(Result::ok).filter_map(|l| serde_json::from_str(&l).ok()).collect();
        out.push((day, recs));
    }
    Ok(out)
}

pub fn summarise(days: &[(String, Vec<Value>)], fee_override: Option<f64>) -> Value {
    let mut fee = fee_override;
    let mut per_day: BTreeMap<String, Day> = BTreeMap::new();
    // fill_ref → (day, notional) for markouts recorded on a later line.
    let mut fills: HashMap<String, (String, f64)> = HashMap::new();
    for (day, recs) in days {
        for r in recs {
            let d = per_day.entry(day.clone()).or_default();
            let kind = r.get("type").and_then(Value::as_str).unwrap_or_default();
            match kind {
                "fees" if fee_override.is_none() => fee = r.get("maker_bps").and_then(Value::as_f64),
                "fill" | "shadow_fill" if r.get("lane").and_then(Value::as_str) == Some("maker") => {
                    let n = r["px"].as_f64().unwrap_or(0.0) * r["qty"].as_f64().unwrap_or(0.0);
                    d.maker_fills += 1;
                    d.notional += n;
                    d.fees += n * r["fee_bps"].as_f64().unwrap_or(0.0) / 1e4;
                    if let Some(e) = r["edge_bps"].as_f64() {
                        d.edge.push(e);
                    }
                    let fref = format!("{}:{}", r["order_id"].as_str().unwrap_or_default(), r["trade_id"]);
                    fills.insert(fref, (day.clone(), n));
                }
                "markout" if r.get("lane").and_then(Value::as_str) == Some("maker") => {
                    let Some(v) = r["vs_fair_bps"].as_f64() else { continue };
                    let fref = r["fill_ref"].as_str().unwrap_or_default();
                    match r["horizon_s"].as_i64() {
                        Some(5) => d.m5.push(v),
                        Some(30) => {
                            d.m30.push(v);
                            if let Some((fd, n)) = fills.get(fref) {
                                per_day.entry(fd.clone()).or_default().m30_usd_bps += n * v;
                            }
                        }
                        _ => {}
                    }
                }
                "order"
                    if r.get("lane").and_then(Value::as_str) == Some("maker")
                        && r.get("sent_ms").is_some() =>
                {
                    d.placements += 1
                }
                "expired"
                    if r["reason"].as_str().is_some_and(|x| x.eq_ignore_ascii_case("PostOnlyTaker")) =>
                {
                    d.post_only_taker += 1
                }
                "cancel" if r.get("sent_ms").is_some() => d.cancels += 1,
                "guard" => *d.guards.entry(r["kind"].as_str().unwrap_or("?").to_owned()).or_default() += 1,
                "decision" if r.get("lane").and_then(Value::as_str) == Some("maker") => {
                    if let Some(h) = r["h_bps"].as_f64() {
                        d.h.push(h);
                    }
                }
                "daily" => {
                    if let (Some(dd), Some(p)) = (r["day"].as_str(), r["pnl"].as_f64()) {
                        per_day.entry(dd.to_owned()).or_default().pnl = Some(p);
                    }
                }
                "taker_signal" => {
                    if let Some(n) = r.pointer("/shadow_result/net_bps_5s").and_then(Value::as_f64) {
                        d.taker_scored.push(n);
                    }
                }
                "rate_limited" => d.rate_limited += 1,
                "lost" => d.lost += 1,
                "reconcile_adjust" => d.reconcile_adjust += 1,
                "risk" if r["latch"].as_bool() == Some(true) => d.halts += 1,
                _ => {}
            }
        }
    }
    let fee = fee.unwrap_or(8.0);
    let mut all_m5 = Sample::default();
    let mut all_m30 = Sample::default();
    let mut all_edge = Sample::default();
    let mut all_h = Sample::default();
    let mut taker = Sample::default();
    let (mut fills_n, mut notional, mut placements, mut pot) = (0u64, 0.0, 0u64, 0u64);
    let mut daily = Vec::new();
    let mut positive_days = 0;
    for (day, d) in &per_day {
        fills_n += d.maker_fills;
        notional += d.notional;
        placements += d.placements;
        pot += d.post_only_taker;
        let net_at_fee = (d.m30_usd_bps - d.notional * fee) / 1e4;
        if net_at_fee > 0.0 {
            positive_days += 1;
        }
        daily.push(json!({
            "day": day, "maker_fills": d.maker_fills, "notional": d.notional, "fees_paid": d.fees,
            "edge_bps": d.edge.mean(), "markout_5s_bps": d.m5.mean(), "markout_30s_bps": d.m30.mean(),
            "net_usd_at_fee_30s": net_at_fee, "ledger_pnl": d.pnl, "placements": d.placements,
            "post_only_taker": d.post_only_taker, "cancels": d.cancels, "guards": d.guards,
            "taker_scored": d.taker_scored.n(), "taker_net_bps": d.taker_scored.mean(),
            "rate_limited": d.rate_limited, "lost": d.lost, "reconcile_adjust": d.reconcile_adjust, "halts": d.halts,
        }));
    }
    // Pooled samples.
    for (_, recs) in days {
        for r in recs {
            let kind = r.get("type").and_then(Value::as_str).unwrap_or_default();
            if kind == "markout" && r.get("lane").and_then(Value::as_str) == Some("maker") {
                if let Some(v) = r["vs_fair_bps"].as_f64() {
                    match r["horizon_s"].as_i64() {
                        Some(5) => all_m5.push(v),
                        Some(30) => all_m30.push(v),
                        _ => {}
                    }
                }
            } else if (kind == "fill" || kind == "shadow_fill")
                && r.get("lane").and_then(Value::as_str) == Some("maker")
            {
                if let Some(e) = r["edge_bps"].as_f64() {
                    all_edge.push(e);
                }
            } else if kind == "decision" && r.get("lane").and_then(Value::as_str) == Some("maker") {
                if let Some(h) = r["h_bps"].as_f64() {
                    all_h.push(h);
                }
            } else if kind == "taker_signal"
                && let Some(n) = r.pointer("/shadow_result/net_bps_5s").and_then(Value::as_f64)
            {
                taker.push(n);
            }
        }
    }
    let m30_usd_bps: f64 = per_day.values().map(|d| d.m30_usd_bps).sum();
    let tiers: serde_json::Map<String, Value> = TIERS
        .iter()
        .map(|(k, f)| {
            ((*k).to_owned(), json!({"fee_bps": f, "net_bps_edge": all_edge.mean().map(|m| m - f), "net_bps_5s": all_m5.mean().map(|m| m - f),
                "net_bps_30s": all_m30.mean().map(|m| m - f), "net_usd_30s": (m30_usd_bps - notional * f) / 1e4}))
        })
        .collect();
    let net_bps = all_m30.mean().map(|m| m - fee);
    let pot_rate = if placements > 0 { pot as f64 / placements as f64 } else { 0.0 };
    let half_h = all_h.mean().map(|h| h / 2.0);
    let g2 = json!({
        "fills_ge_1000": fills_n >= 1000,
        "net_bps_per_fill_ge_0_5": net_bps.is_some_and(|n| n >= 0.5),
        "positive_days_ge_5_of_7": positive_days >= 5,
        "markout_5s_ge_minus_half_h": all_m5.mean().zip(half_h).is_some_and(|(m, h)| m >= -h),
        "post_only_taker_rate_lt_2pct": pot_rate < 0.02,
        "budget_headroom_never_lt_20pct": "see status budget.headroom (not journaled per tick)",
    });
    let ci_low = taker.mean().zip(taker.se()).map(|(m, s)| m - 1.96 * s);
    let g4 = json!({"opportunities_ge_300": taker.n() >= 300, "mean_gt_0": taker.mean().is_some_and(|m| m > 0.0), "ci95_low_gt_0": ci_low.is_some_and(|c| c > 0.0)});
    json!({
        "days": daily,
        "fee_bps_used": fee,
        "maker": {"fills": fills_n, "notional": notional, "edge_bps": all_edge.mean(), "markout_5s_bps": all_m5.mean(),
                  "markout_30s_bps": all_m30.mean(), "markout_30s_se": all_m30.se(), "net_bps_at_fee_30s": net_bps,
                  "avg_half_spread_bps": all_h.mean(), "post_only_taker_rate": pot_rate, "positive_days": positive_days},
        "viability": tiers,
        "taker": {"scored": taker.n(), "net_bps_mean": taker.mean(), "se": taker.se(), "ci95_low": ci_low},
        "gates": {"G2": g2, "G4": g4},
        "note": "net per fill uses the 30 s markout vs fair minus the fee; the gate thresholds are frozen in PREREG.md",
    })
}

pub fn run(args: ReportArgs) -> anyhow::Result<()> {
    let days = read_journal(&args.journal, args.days)?;
    anyhow::ensure!(!days.is_empty(), "no journal files in {}", args.journal.display());
    println!("{}", serde_json::to_string_pretty(&summarise(&days, args.fee_bps))?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viability_prices_a_day_at_each_fee() {
        let recs = vec![
            json!({"type": "fees", "maker_bps": 8.0}),
            json!({"type": "shadow_fill", "lane": "maker", "px": 100.0, "qty": 10.0, "fee_bps": 8.0, "edge_bps": 9.0, "order_id": "a", "trade_id": 1}),
            json!({"type": "markout", "lane": "maker", "fill_ref": "a:1", "horizon_s": 30, "vs_fair_bps": 4.0}),
            json!({"type": "markout", "lane": "maker", "fill_ref": "a:1", "horizon_s": 5, "vs_fair_bps": 6.0}),
        ];
        let s = summarise(&[("2026-12-03".into(), recs)], None);
        assert_eq!(s["fee_bps_used"], 8.0);
        assert_eq!(s["maker"]["net_bps_at_fee_30s"], -4.0);
        assert_eq!(s["viability"]["mm5"]["net_bps_30s"], 4.5);
        assert!((s["viability"]["vip2"]["net_usd_30s"].as_f64().unwrap() - 0.4).abs() < 1e-9);
        assert_eq!(s["gates"]["G2"]["fills_ge_1000"], false);
    }
}
