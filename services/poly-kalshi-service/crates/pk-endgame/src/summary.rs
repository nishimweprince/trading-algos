//! What the monitoring page shows: the run's results so far, rebuilt from the
//! journal at start and kept up to date from every record written after.
//! The per-second `eg_sec` lines are skipped (they are the forward tape, not
//! results), so the summary stays small however long the run.
//!
//! The statistics are `eg_review.py`'s: net ¢ per share after fees, with a
//! standard error clustered by window (positions in one window share its
//! outcome), and the same bands.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::Path;

use serde_json::{Value, json};

use crate::engine::NS;

/// The bar before going live (README).
pub const GATE_SETTLED: usize = 150;
pub const GATE_DAYS: f64 = 3.0;
pub const GATE_T: f64 = 2.0;
pub const GATE_AGREE: f64 = 0.99;
/// The Kalshi-lead rule's read (PREREG "KG-1"): the traded exit over this many settled fills.
pub const KG_NEED: usize = 300;
pub const KG_T: f64 = 2.0;
/// PREREG epoch 7 phase A: settled live trades before the read, and the mean slip floor (¢).
pub const KG_LIVE_NEED: usize = 150;
pub const KG_LIVE_SLIP_C: f64 = -1.0;
const LIVE_RECENT: usize = 25;
const KEEP_CLOSES: usize = 7 * 96;
const RECENT: usize = 40;
const SERIES_POINTS: usize = 1_500;

/// Results are read per epoch (PREREG.md): the current epoch's records drive
/// the page; earlier epochs' settled positions are kept as the baseline.
#[derive(Default)]
pub struct Summary {
    epoch: String,
    epoch_start_ns: Option<i64>,
    baseline: Vec<Value>,
    decisions: BTreeMap<u64, Value>,
    fills: HashMap<u64, Value>,
    no_fills: HashMap<u64, Value>,
    settles: Vec<Value>,
    resolved_both: u64,
    agree: u64,
    closes: VecDeque<Value>,
    halts: Vec<Value>,
    /// Shadow rules: rule → (decisions, fills, misses, settles).
    shadows: BTreeMap<String, ShadowTally>,
    kg_decisions: Vec<Value>,
    kg_fills: u64,
    kg_no_fills: u64,
    kg_settles: Vec<Value>,
    /// The `ask3` shadow on the same decisions: fills, misses, settles.
    kg_shadow_fills: u64,
    kg_shadow_no_fills: u64,
    kg_shadow_settles: Vec<Value>,
    /// The spot-lead shadow: decisions, fills, settlements, and exits by id.
    sl_decisions: Vec<Value>,
    sl_fills: u64,
    sl_no_fills: u64,
    sl_settles: Vec<Value>,
    sl_exits: HashMap<u64, Vec<Value>>,
    /// Live Kalshi lead: hedges sent / skipped, contracts wanted / got, errors, the last halt.
    kg_hedge_sent: u64,
    kg_hedge_skipped: BTreeMap<String, u64>,
    kg_hedge_want: f64,
    kg_hedge_got: f64,
    kg_hedge_errors: u64,
    kg_hedge_last_error: Option<String>,
    kg_halts: Vec<Value>,
    /// Live Kalshi-lead entries (`kg_fill` with mode live) and their live exits, by id.
    kg_live_fills: BTreeMap<u64, Value>,
    kg_live_exits: BTreeMap<u64, Vec<Value>>,
    kg_live_no_fills: u64,
    /// Live entries' timings (µs), the last [`LIVE_LAT_KEEP`]: Kalshi frame →
    /// wire, decision → wire, signing.
    kg_lat: [VecDeque<f64>; 3],
    /// Live spot lead (`sl_fill`/`sl_no_fill` with mode live, `sl_live_exit`,
    /// `sl_settle` with live): the same tallies as the kg rule's.
    sl_live_fills: BTreeMap<u64, Value>,
    sl_live_exits: BTreeMap<u64, Vec<Value>>,
    sl_live_no_fills: u64,
    sl_live_settles: Vec<Value>,
    sl_lat: [VecDeque<f64>; 3],
    windows: u64,
    first_ns: Option<i64>,
    /// The sizing and hedge study: strategy → its fills and settles.
    study: BTreeMap<String, StudyTally>,
    /// `PK_EG_EXEC=sim`: probes, signatures, and the two Kalshi-lead fill models.
    sim: SimTally,
}

const SIM_KEEP: usize = 500;

#[derive(Default)]
struct SimTally {
    posts_ok: u64,
    posts_err: u64,
    cancels_ok: u64,
    cancels_err: u64,
    refused: u64,
    probe_fills: u64,
    last_error: Option<String>,
    rtt_ms: VecDeque<f64>,
    sign_ms: VecDeque<f64>,
    sign_err: u64,
    warm_n: u64,
    warm_err: u64,
    /// Kalshi-lead id → shares the sim fill got / the fixed-latency fill got.
    kg_sim: HashMap<u64, f64>,
    kg_ref: HashMap<u64, f64>,
}

/// Live entries kept for the timing line.
const LIVE_LAT_KEEP: usize = 50;

fn push_keep(q: &mut VecDeque<f64>, x: f64) {
    q.push_back(x);
    while q.len() > SIM_KEEP {
        q.pop_front();
    }
}

fn quantile(q: &VecDeque<f64>, p: f64) -> Value {
    if q.is_empty() {
        return Value::Null;
    }
    let mut v: Vec<f64> = q.iter().copied().collect();
    v.sort_by(f64::total_cmp);
    round(v[((v.len() - 1) as f64 * p).round() as usize], 1)
}

impl SimTally {
    fn view(&self) -> Value {
        let both: Vec<u64> = self.kg_ref.keys().filter(|k| self.kg_sim.contains_key(k)).copied().collect();
        let filled = |m: &HashMap<u64, f64>| both.iter().filter(|k| m.get(k).copied().unwrap_or(0.0) > 1e-9).count();
        json!({
            "probes": {"posted": self.posts_ok, "post_errors": self.posts_err, "cancelled": self.cancels_ok,
                       "cancel_errors": self.cancels_err, "refused": self.refused, "fills": self.probe_fills,
                       "last_error": self.last_error,
                       "rtt_p50": quantile(&self.rtt_ms, 0.5), "rtt_p95": quantile(&self.rtt_ms, 0.95), "n": self.rtt_ms.len()},
            "sign": {"p50": quantile(&self.sign_ms, 0.5), "p95": quantile(&self.sign_ms, 0.95), "n": self.sign_ms.len(), "errors": self.sign_err},
            "warm": {"n": self.warm_n, "errors": self.warm_err},
            "kg_compare": {"decisions": both.len(), "filled_sim": filled(&self.kg_sim), "filled_fixed": filled(&self.kg_ref)},
        })
    }
}

#[derive(Default)]
struct StudyTally {
    fills: Vec<Value>,
    settles: Vec<Value>,
}

#[derive(Default)]
struct ShadowTally {
    decisions: u64,
    fills: u64,
    no_fills: u64,
    settles: Vec<Value>,
}

fn f(v: &Value, k: &str) -> f64 {
    v.get(k).and_then(Value::as_f64).unwrap_or(f64::NAN)
}

fn i(v: &Value, k: &str) -> i64 {
    v.get(k).and_then(Value::as_i64).unwrap_or(0)
}

fn round(x: f64, dp: i32) -> Value {
    if x.is_finite() {
        let m = 10f64.powi(dp);
        ((x * m).round() / m).into()
    } else {
        Value::Null
    }
}

struct Row {
    key: (String, i64),
    shares: f64,
    pnl: f64,
}

/// Share-weighted ¢/share, its window-clustered s.e., windows, P&L.
fn clustered(rows: &[Row]) -> Value {
    let q: f64 = rows.iter().map(|r| r.shares).sum();
    let pnl: f64 = rows.iter().map(|r| r.pnl).sum();
    if q <= 0.0 {
        return json!({"n": 0, "windows": 0, "net_c": null, "se_c": null, "t": null, "pnl": 0.0});
    }
    let mean = pnl / q;
    let mut by: HashMap<&(String, i64), f64> = HashMap::new();
    for r in rows {
        *by.entry(&r.key).or_default() += r.pnl - mean * r.shares;
    }
    let windows = by.len();
    let se = if windows > 1 { by.values().map(|v| v * v).sum::<f64>().sqrt() / q } else { f64::NAN };
    // Under 20 windows the clustered s.e. means little (all wins give s.e. ≈ 0).
    let t = if windows >= 20 && se > 0.0 { mean / se } else { f64::NAN };
    json!({"n": rows.len(), "windows": windows, "net_c": round(100.0 * mean, 2), "se_c": round(100.0 * se, 2),
           "t": round(t, 2), "pnl": round(pnl, 2)})
}

/// At most 400 points, keeping the last.
fn thin(pts: Vec<Value>) -> Vec<Value> {
    if pts.len() <= 400 {
        return pts;
    }
    let step = pts.len().div_ceil(400);
    let last = pts.last().cloned();
    let mut v: Vec<Value> = pts.into_iter().step_by(step).collect();
    v.extend(last);
    v
}

/// Within US trading hours (13:30–20:00 UTC, weekdays).
fn us_hours(t_s: i64) -> bool {
    let dow = (t_s.div_euclid(86_400) + 4).rem_euclid(7); // 0 = Sunday
    let m = t_s.rem_euclid(86_400) / 60;
    (1..=5).contains(&dow) && (13 * 60 + 30..20 * 60).contains(&m)
}

impl Summary {
    /// Every record already in the journal (oldest file first).
    pub fn load(dir: &Path, epoch: &str) -> Self {
        let mut s = Summary { epoch: epoch.to_owned(), ..Summary::default() };
        let Ok(rd) = std::fs::read_dir(dir) else { return s };
        let mut files: Vec<_> =
            rd.filter_map(Result::ok).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "jsonl")).collect();
        files.sort();
        for p in files {
            let Ok(text) = std::fs::read_to_string(&p) else { continue };
            for line in text.lines() {
                if line.contains("\"type\":\"eg_sec\"") {
                    continue;
                }
                if let Ok(v) = serde_json::from_str::<Value>(line) {
                    s.ingest(&v);
                }
            }
        }
        s
    }

    pub fn ingest(&mut self, r: &Value) {
        let kind = r.get("type").and_then(Value::as_str).unwrap_or_default();
        let id = r.get("id").and_then(Value::as_u64).unwrap_or(0);
        // Records from before epochs were written are epoch "1".
        let mine = r.get("epoch").and_then(Value::as_str).unwrap_or("1") == self.epoch;
        match kind {
            "eg_window" => {
                self.windows += 1;
                self.first_ns.get_or_insert(i(r, "t_ns"));
                if mine {
                    self.epoch_start_ns.get_or_insert(i(r, "t_ns"));
                }
            }
            "eg_decision" if mine => {
                self.decisions.insert(id, r.clone());
            }
            // Fills belong to the epoch of their decision.
            "eg_fill" if self.decisions.contains_key(&id) => {
                self.fills.insert(id, r.clone());
            }
            "eg_no_fill" if self.decisions.contains_key(&id) => {
                self.no_fills.insert(id, r.clone());
            }
            "eg_settle" if mine => self.settles.push(r.clone()),
            "eg_settle" => self.baseline.push(r.clone()),
            "eg_resolution" => {
                if let Some(a) = r.get("agree").and_then(Value::as_bool) {
                    self.resolved_both += 1;
                    self.agree += u64::from(a);
                }
            }
            "eg_close" if mine => {
                self.closes.push_back(r.clone());
                while self.closes.len() > KEEP_CLOSES {
                    self.closes.pop_front();
                }
            }
            "eg_halt" => self.halts.push(r.clone()),
            "st_fill" | "st_settle" if mine => {
                let strat = r.get("strat").and_then(Value::as_str).unwrap_or("?").to_owned();
                let t = self.study.entry(strat).or_default();
                if kind == "st_fill" { t.fills.push(r.clone()) } else { t.settles.push(r.clone()) }
            }
            "kg_decision" if mine => self.kg_decisions.push(r.clone()),
            "kg_fill" if mine => {
                if r.get("mode").and_then(Value::as_str) == Some("live") {
                    self.kg_live_fills.insert(id, r.clone());
                    self.kg_lat_push(r);
                }
                self.kg_fills += 1;
                self.sim.kg_sim.insert(id, f(r, "shares"));
            }
            "kg_no_fill" if mine => {
                if r.get("mode").and_then(Value::as_str) == Some("live") {
                    self.kg_live_no_fills += 1;
                    self.kg_lat_push(r);
                }
                self.kg_no_fills += 1;
                self.sim.kg_sim.insert(id, 0.0);
            }
            "kg_ref_fill" if mine => {
                self.sim.kg_ref.insert(id, f(r, "shares"));
            }
            "eg_sign" => match r.get("sign_us").and_then(Value::as_f64) {
                // Cold first-signature-per-token times are journaled but not the sim's sign time.
                Some(_) if r.get("cold").and_then(Value::as_bool) == Some(true) => {}
                Some(us) => push_keep(&mut self.sim.sign_ms, us / 1e3),
                None => self.sim.sign_err += 1,
            },
            "eg_warm" => match r.get("sign_us") {
                Some(_) => self.sim.warm_n += 1,
                None => self.sim.warm_err += 1,
            },
            "eg_probe_fill" => self.sim.probe_fills += 1,
            "eg_probe" => {
                let t = &mut self.sim;
                if r.get("refused").is_some() {
                    t.refused += 1;
                } else if let Some(e) = r.get("error").and_then(Value::as_str).filter(|_| r.get("kind").is_none()) {
                    t.posts_err += 1;
                    t.last_error = Some(e.to_owned());
                } else {
                    let ok = r.get("ok").and_then(Value::as_bool) == Some(true);
                    match (r.get("kind").and_then(Value::as_str), ok) {
                        (Some("post"), true) => {
                            t.posts_ok += 1;
                            if let Some(us) = r.get("rtt_us").and_then(Value::as_f64) {
                                push_keep(&mut t.rtt_ms, us / 1e3);
                            }
                        }
                        (Some("post"), false) => {
                            t.posts_err += 1;
                            t.last_error = r.get("error").and_then(Value::as_str).map(str::to_owned);
                        }
                        (Some("cancel"), true) => t.cancels_ok += 1,
                        _ => {
                            t.cancels_err += 1;
                            t.last_error = r.get("error").and_then(Value::as_str).map(str::to_owned);
                        }
                    }
                }
            }
            "kg_settle" if mine => self.kg_settles.push(r.clone()),
            "kg_hedge" if mine => {
                if r.get("sent").and_then(Value::as_bool) == Some(true) {
                    self.kg_hedge_sent += 1;
                } else {
                    *self.kg_hedge_skipped.entry(r["why"].as_str().unwrap_or("?").to_owned()).or_default() += 1;
                }
            }
            "kg_hedge_fill" if mine => {
                self.kg_hedge_want += f(r, "want");
                self.kg_hedge_got += f(r, "got");
                if let Some(e) = r.get("error").and_then(Value::as_str) {
                    self.kg_hedge_errors += 1;
                    self.kg_hedge_last_error = Some(e.to_owned());
                }
            }
            "kg_halt" if mine => self.kg_halts.push(r.clone()),
            "kg_live_exit" if mine => self.kg_live_exits.entry(id).or_default().push(r.clone()),
            "kg_shadow_fill" if mine => self.kg_shadow_fills += 1,
            "kg_shadow_no_fill" if mine => self.kg_shadow_no_fills += 1,
            "kg_shadow_settle" if mine => self.kg_shadow_settles.push(r.clone()),
            "sl_decision" if mine => self.sl_decisions.push(r.clone()),
            "sl_fill" | "sl_no_fill" if mine && r.get("mode").and_then(Value::as_str) == Some("live") => {
                if kind == "sl_fill" {
                    self.sl_live_fills.insert(id, r.clone());
                } else {
                    self.sl_live_no_fills += 1;
                }
                push_lat(&mut self.sl_lat, r);
            }
            "sl_fill" if mine => self.sl_fills += 1,
            "sl_no_fill" if mine => self.sl_no_fills += 1,
            "sl_live_exit" if mine => self.sl_live_exits.entry(id).or_default().push(r.clone()),
            "sl_settle" if mine && r.get("live").and_then(Value::as_bool) == Some(true) => self.sl_live_settles.push(r.clone()),
            // The paper twin's exits (a live position's paper probes are not the shadow's).
            "sl_exit" if mine && r.get("live").and_then(Value::as_bool) != Some(true) => {
                self.sl_exits.entry(id).or_default().push(r.clone())
            }
            "sl_settle" if mine => self.sl_settles.push(r.clone()),
            "eg_shadow_decision" | "eg_shadow_fill" | "eg_shadow_no_fill" | "eg_shadow_settle" if mine => {
                let rule = r.get("rule").and_then(Value::as_str).unwrap_or("?").to_owned();
                let t = self.shadows.entry(rule).or_default();
                match kind {
                    "eg_shadow_decision" => t.decisions += 1,
                    "eg_shadow_fill" => t.fills += 1,
                    "eg_shadow_no_fill" => t.no_fills += 1,
                    _ => t.settles.push(r.clone()),
                }
            }
            _ => {}
        }
    }

    fn rows<'a>(&self, keep: impl Fn(&Value) -> bool + 'a) -> Vec<Row> {
        Self::rows_of(&self.settles, keep)
    }

    fn rows_of<'a>(settles: &[Value], keep: impl Fn(&Value) -> bool + 'a) -> Vec<Row> {
        settles
            .iter()
            .filter(|s| keep(s))
            .map(|s| Row {
                key: (s["asset"].as_str().unwrap_or_default().to_owned(), i(s, "open")),
                shares: f(s, "shares"),
                pnl: f(s, "pnl"),
            })
            .collect()
    }

    /// The traded rule beside each shadow rule (PREREG epoch 3): decisions,
    /// fill rate, and settled net ¢/share clustered by window.
    fn shadow_table(&self) -> Vec<Value> {
        let mut out = Vec::new();
        let mut traded = clustered(&self.rows(|_| true));
        traded["label"] = "traded".into();
        traded["decisions"] = self.decisions.len().into();
        traded["fill_rate"] = if self.decisions.is_empty() {
            Value::Null
        } else {
            round(self.fills.len() as f64 / self.decisions.len() as f64, 3)
        };
        out.push(traded);
        for (rule, t) in &self.shadows {
            let mut v = clustered(&Self::rows_of(&t.settles, |_| true));
            v["label"] = rule.clone().into();
            v["decisions"] = t.decisions.into();
            let tried = t.fills + t.no_fills;
            v["fill_rate"] = if tried > 0 { round(t.fills as f64 / tried as f64, 3) } else { Value::Null };
            out.push(v);
        }
        out
    }

    fn kg_lat_push(&mut self, r: &Value) {
        push_lat(&mut self.kg_lat, r);
    }

    /// Live Kalshi-lead trades (epoch 7).
    fn kg_live_view(&self) -> Value {
        let settled: Vec<&Value> = self.kg_settles.iter().filter(|s| s["live"].as_bool() == Some(true)).collect();
        live_view(&self.kg_live_fills, &self.kg_live_exits, self.kg_live_no_fills, &self.kg_lat, settled)
    }

    /// Live spot-lead trades (the same view, its own records).
    fn sl_live_view(&self) -> Value {
        live_view(&self.sl_live_fills, &self.sl_live_exits, self.sl_live_no_fills, &self.sl_lat, self.sl_live_settles.iter().collect())
    }
}

/// A live order's timings into the last [`LIVE_LAT_KEEP`]: Kalshi frame → wire, decision → wire, signing.
fn push_lat(lat: &mut [VecDeque<f64>; 3], r: &Value) {
    for (q, k) in lat.iter_mut().zip(["frame_to_send_us", "to_send_us", "sign_us"]) {
        if let Some(x) = r.get(k).and_then(Value::as_f64) {
            q.push_back(x);
            while q.len() > LIVE_LAT_KEEP {
                q.pop_front();
            }
        }
    }
}

/// A live rule's trades: real fills, their real exits and settled P&L, the
/// mean slip against the paper exit, the read, timings and the latest trades.
fn live_view(
    fills: &BTreeMap<u64, Value>,
    exits_by: &BTreeMap<u64, Vec<Value>>,
    no_fills: u64,
    lat: &[VecDeque<f64>; 3],
    settled: Vec<&Value>,
) -> Value {
    {
        let key = |s: &Value| (s["asset"].as_str().unwrap_or_default().to_owned(), i(s, "open"));
        let st = clustered(
            &settled
                .iter()
                .map(|s| Row { key: key(s), shares: f(s, "shares"), pnl: f(s, "pnl") })
                .filter(|r| r.pnl.is_finite() && r.shares > 0.0)
                .collect::<Vec<_>>(),
        );
        let exits = exits_by.values().flatten();
        let (mut slip_w, mut slip_sh, mut sold, mut errors, mut notes, mut sent) = (0.0, 0.0, 0.0, 0u64, 0u64, 0u64);
        let mut last_error: Option<String> = None;
        for x in exits {
            sent += 1;
            let got = f(x, "sold");
            if got.is_finite() && got > 0.0 {
                sold += got;
                if let Some(sl) = x["slip"].as_f64() {
                    slip_w += sl * got;
                    slip_sh += got;
                }
            }
            if let Some(e) = x["error"].as_str() {
                errors += 1;
                last_error = Some(e.to_owned());
            } else if x["note"].is_string() {
                notes += 1;
            }
        }
        let slip_c = (slip_sh > 0.0).then(|| 100.0 * slip_w / slip_sh);
        let bought: f64 = fills.values().map(|x| f(x, "shares")).filter(|x| x.is_finite()).sum();
        let spent: f64 = fills.values().map(|x| f(x, "usd")).filter(|x| x.is_finite()).sum();
        let held = settled.iter().filter(|s| s["live_held"].as_f64().is_some_and(|h| h > 1e-6)).count();
        let n = settled.len();
        let pnl = st["pnl"].as_f64();
        let t = st["t"].as_f64();
        let verdict = if n < KG_LIVE_NEED {
            "collecting"
        } else if pnl.is_some_and(|p| p > 0.0) && t.is_some_and(|t| t >= KG_T) && slip_c.is_some_and(|c| c >= KG_LIVE_SLIP_C) {
            "pass"
        } else {
            "fail"
        };
        let settle_of: HashMap<i64, &Value> = settled.iter().map(|s| (i(s, "id"), *s)).collect();
        let recent: Vec<Value> = fills
            .iter()
            .rev()
            .take(LIVE_RECENT)
            .map(|(id, x)| {
                let xs = exits_by.get(id).map(Vec::as_slice).unwrap_or_default();
                let got: f64 = xs.iter().map(|e| f(e, "sold")).filter(|v| v.is_finite()).sum();
                let usd: f64 = xs.iter().map(|e| f(e, "usd")).filter(|v| v.is_finite()).sum();
                let s = settle_of.get(&(*id as i64));
                let left = xs.last().and_then(|e| e["left"].as_f64());
                let status = match (s, xs.is_empty()) {
                    (Some(_), _) => "settled",
                    (None, true) => "open",
                    (None, false) if left.is_some_and(|l| l > 1e-6) => "held",
                    _ => "sold",
                };
                json!({
                    "id": id, "t_ns": x["t_ns"], "asset": x["asset"], "side": x["side"],
                    "shares": x["shares"], "avg": x["avg"], "usd": x["usd"],
                    "sold": round(got, 4), "sell_avg": if got > 1e-9 { round(usd / got, 4) } else { Value::Null },
                    "slip": xs.iter().find_map(|e| e["slip"].as_f64()).map(|v| round(v, 4)),
                    "tries": xs.iter().map(|e| e["tries"].as_u64().unwrap_or(0)).sum::<u64>(),
                    "error": xs.iter().rev().find_map(|e| e["error"].as_str().or(e["note"].as_str())),
                    "status": status, "won": s.map(|v| v["won"].clone()),
                    "pnl": s.map(|v| v["pnl"].clone())
                        .unwrap_or_else(|| xs.iter().map(|e| f(e, "pnl_sold")).filter(|v| v.is_finite()).reduce(|a, b| a + b).map_or(Value::Null, |v| round(v, 4))),
                })
            })
            .collect();
        json!({
            "entries": fills.len(), "missed": no_fills,
            "bought_shares": round(bought, 2), "spent_usd": round(spent, 2),
            "exits_sent": sent, "sold_shares": round(sold, 2), "exit_errors": errors, "exit_notes": notes,
            "last_error": last_error, "held_to_settle": held,
            "slip_c": slip_c.map(|c| round(c, 2)),
            "settled": st,
            "read": {"need": KG_LIVE_NEED, "have": n, "need_t": KG_T, "slip_floor_c": KG_LIVE_SLIP_C, "verdict": verdict},
            "lat": {"n": lat[1].len(),
                    "frame_to_send_p50": quantile(&lat[0], 0.5), "frame_to_send_p95": quantile(&lat[0], 0.95),
                    "to_send_p50": quantile(&lat[1], 0.5), "to_send_p95": quantile(&lat[1], 0.95),
                    "sign_p50": quantile(&lat[2], 0.5), "sign_p95": quantile(&lat[2], 0.95)},
            "recent": recent,
        })
    }
}

impl Summary {

    /// The Kalshi-lead rule: counts, then the traded exit, holding and each
    /// probe delay as net ¢/share over the same settled fills, clustered by window.
    /// The spot-lead shadow: counts, the exits and holding (net ¢/share,
    /// clustered by window), how often it decided before the kg rule on the
    /// same window and side (and by how much), how far Kalshi's mid and the
    /// side's ask had followed the spot move at each exit delay (median share
    /// of the shift), and why windows did not fire.
    fn sl_table(&self, now_s: i64) -> Value {
        let key = |s: &Value| (s["asset"].as_str().unwrap_or_default().to_owned(), i(s, "open"));
        let rows_by = |pnl: &dyn Fn(&Value) -> f64| -> Vec<Row> {
            self.sl_settles
                .iter()
                .map(|s| Row { key: key(s), shares: f(s, "shares"), pnl: pnl(s) })
                .filter(|r| r.pnl.is_finite() && r.shares > 0.0)
                .collect()
        };
        let mut rows = Vec::new();
        let mut hold = clustered(&rows_by(&|s| f(s, "hold_pnl")));
        hold["label"] = "hold".into();
        rows.push(hold);
        let mut delays: Vec<i64> = self
            .sl_settles
            .iter()
            .filter_map(|s| s["exits"].as_object())
            .flat_map(|m| m.keys().filter_map(|k| k.parse::<i64>().ok()).collect::<Vec<_>>())
            .collect();
        delays.sort_unstable();
        delays.dedup();
        for d in &delays {
            let k = d.to_string();
            let mut v = clustered(&rows_by(&|s| s["exits"][&k]["pnl"].as_f64().unwrap_or(f64::NAN)));
            v["label"] = format!("exit_{d}").into();
            v["delay_ms"] = (*d).into();
            rows.push(v);
        }
        // Before the kg rule: a kg decision on the same coin-window and side after this one.
        let mut leads: Vec<f64> = Vec::new();
        for d in &self.sl_decisions {
            let later = self.kg_decisions.iter().find(|k| {
                k["asset"] == d["asset"] && k["open"] == d["open"] && k["side"] == d["side"] && i(k, "t_ns") >= i(d, "t_ns")
            });
            if let Some(k) = later {
                leads.push((i(k, "t_ns") - i(d, "t_ns")) as f64 / 1e6);
            }
        }
        let med = |mut v: Vec<f64>| -> Value {
            v.retain(|x| x.is_finite());
            if v.is_empty() {
                return Value::Null;
            }
            v.sort_by(f64::total_cmp);
            round(v[v.len() / 2], 3)
        };
        // Follow-through at each delay: (Kalshi mid then − at the decision) / shift, and the side's ask likewise.
        let dec: HashMap<i64, &Value> = self.sl_decisions.iter().map(|d| (i(d, "id"), d)).collect();
        let mut follow = Vec::new();
        let mut follow_delays: Vec<i64> = self.sl_exits.values().flatten().map(|x| i(x, "delay_ms")).collect();
        follow_delays.sort_unstable();
        follow_delays.dedup();
        for dl in follow_delays {
            let (mut kr, mut ar) = (Vec::new(), Vec::new());
            for (id, xs) in &self.sl_exits {
                let Some(d) = dec.get(&(*id as i64)) else { continue };
                let shift = f(d, "shift");
                let side_shift = if d["side"] == "up" { shift } else { -shift };
                for x in xs.iter().filter(|x| i(x, "delay_ms") == dl) {
                    if let Some(k) = x["follow"]["k_mid"].as_f64() {
                        kr.push((k - f(d, "k_mid")) / shift);
                    }
                    if let Some(a) = x["follow"]["ask_side"].as_f64() {
                        ar.push((a - f(d, "ask")) / side_shift);
                    }
                }
            }
            follow.push(json!({"delay_ms": dl, "n": kr.len().max(ar.len()), "kalshi": med(kr), "poly_ask": med(ar)}));
        }
        let today = now_s - now_s.rem_euclid(86_400);
        let mut gates: BTreeMap<String, u64> = BTreeMap::new();
        for c in self.closes.iter().filter(|c| i(c, "t_ns") / NS >= now_s - 86_400) {
            *gates.entry(c["sl_gate"].as_str().unwrap_or("not reached").to_owned()).or_default() += 1;
        }
        let mut gates: Vec<(String, u64)> = gates.into_iter().collect();
        gates.sort_by_key(|g| std::cmp::Reverse(g.1));
        let tried = self.sl_fills + self.sl_no_fills;
        json!({
            "decisions": self.sl_decisions.len(),
            "decisions_today": self.sl_decisions.iter().filter(|d| i(d, "t_ns") / NS >= today).count(),
            "fills": self.sl_fills,
            "fill_rate": if tried > 0 { round(self.sl_fills as f64 / tried as f64, 3) } else { Value::Null },
            "settled": self.sl_settles.len(),
            "rows": rows,
            "before_kg": {"n": leads.len(), "median_lead_ms": med(leads)},
            "follow": follow,
            "gates_24h": gates.iter().map(|(g, c)| json!({"gate": g, "n": c})).collect::<Vec<_>>(),
        })
    }

    fn kg_table(&self, now_s: i64) -> Value {
        let key = |s: &Value| (s["asset"].as_str().unwrap_or_default().to_owned(), i(s, "open"));
        let rows_in = |set: &[&Value], pnl: &dyn Fn(&Value) -> f64| -> Vec<Row> {
            set.iter()
                .map(|s| Row { key: key(s), shares: f(s, "shares"), pnl: pnl(s) })
                .filter(|r| r.pnl.is_finite() && r.shares > 0.0)
                .collect()
        };
        let rows_by = |pnl: &dyn Fn(&Value) -> f64| -> Vec<Row> {
            self.kg_settles
                .iter()
                .map(|s| Row { key: key(s), shares: f(s, "shares"), pnl: pnl(s) })
                .filter(|r| r.pnl.is_finite() && r.shares > 0.0)
                .collect()
        };
        let mut rows = Vec::new();
        let mut traded = clustered(&rows_by(&|s| f(s, "pnl")));
        traded["label"] = "traded".into();
        rows.push(traded.clone());
        let mut hold = clustered(&rows_by(&|s| f(s, "hold_pnl")));
        hold["label"] = "hold".into();
        rows.push(hold);
        let mut delays: Vec<i64> = self
            .kg_settles
            .iter()
            .filter_map(|s| s["exits"].as_object())
            .flat_map(|m| m.keys().filter_map(|k| k.parse::<i64>().ok()).collect::<Vec<_>>())
            .collect();
        delays.sort_unstable();
        delays.dedup();
        for d in delays {
            let k = d.to_string();
            let mut v = clustered(&rows_by(&|s| s["exits"][&k]["pnl"].as_f64().unwrap_or(f64::NAN)));
            v["label"] = format!("exit_{d}").into();
            v["delay_ms"] = d.into();
            rows.push(v);
        }
        let n = self.kg_settles.len();
        let t = traded["t"].as_f64();
        let m = traded["net_c"].as_f64();
        let verdict = if n < KG_NEED {
            "collecting"
        } else if t.is_some_and(|t| t >= KG_T) && m.is_some_and(|m| m > 0.0) {
            "pass"
        } else {
            "fail"
        };
        let tried = self.kg_fills + self.kg_no_fills;
        let today = now_s - now_s.rem_euclid(86_400);
        let mut triggers: BTreeMap<String, u64> = BTreeMap::new();
        for d in &self.kg_decisions {
            *triggers.entry(d["trigger"].as_str().unwrap_or("?").to_owned()).or_default() += 1;
        }
        let mut gates: BTreeMap<String, u64> = BTreeMap::new();
        for c in self.closes.iter().filter(|c| i(c, "t_ns") / NS >= now_s - 86_400) {
            *gates.entry(c["kg_gate"].as_str().unwrap_or("not reached").to_owned()).or_default() += 1;
        }
        let mut gates: Vec<(String, u64)> = gates.into_iter().collect();
        gates.sort_by_key(|g| std::cmp::Reverse(g.1));
        // The ask3 shadow: all its settled fills, and those on decisions the traded order missed.
        let traded_ids: std::collections::HashSet<i64> = self.kg_settles.iter().map(|s| i(s, "id")).collect();
        let sh_all: Vec<&Value> = self.kg_shadow_settles.iter().collect();
        let sh_extra: Vec<&Value> = sh_all.iter().copied().filter(|s| !traded_ids.contains(&i(s, "id"))).collect();
        let sh_tried = self.kg_shadow_fills + self.kg_shadow_no_fills;
        let mut sh_rows = Vec::new();
        for (label, set) in [("all", &sh_all), ("extra", &sh_extra)] {
            let mut v = clustered(&rows_in(set, &|s| f(s, "pnl")));
            v["label"] = format!("{label}_traded").into();
            sh_rows.push(v);
            let mut v = clustered(&rows_in(set, &|s| f(s, "hold_pnl")));
            v["label"] = format!("{label}_hold").into();
            sh_rows.push(v);
        }
        json!({
            "live": {"hedges_sent": self.kg_hedge_sent, "hedges_skipped": self.kg_hedge_skipped,
                     "contracts_wanted": round(self.kg_hedge_want, 2), "contracts_got": round(self.kg_hedge_got, 2),
                     "hedge_errors": self.kg_hedge_errors, "last_error": self.kg_hedge_last_error,
                     "halts": self.kg_halts.iter().rev().take(5).cloned().collect::<Vec<_>>()},
            "shadow": {"name": "ask3", "fills": self.kg_shadow_fills,
                       "fill_rate": if sh_tried > 0 { round(self.kg_shadow_fills as f64 / sh_tried as f64, 3) } else { Value::Null },
                       "settled": sh_all.len(), "extra_settled": sh_extra.len(), "rows": sh_rows},
            "decisions": self.kg_decisions.len(),
            "decisions_today": self.kg_decisions.iter().filter(|d| i(d, "t_ns") / NS >= today).count(),
            "fills": self.kg_fills,
            "fill_rate": if tried > 0 { round(self.kg_fills as f64 / tried as f64, 3) } else { Value::Null },
            "settled": n,
            "triggers": triggers,
            "rows": rows,
            "read": {"need": KG_NEED, "have": n, "need_t": KG_T, "t": traded["t"], "net_c": traded["net_c"], "verdict": verdict},
            "gates_24h": gates.iter().map(|(g, c)| json!({"gate": g, "n": c})).collect::<Vec<_>>(),
        })
    }

    /// The sizing and Kalshi-hedge study, per strategy: each rule's P&L unhedged,
    /// hedged at the decision and hedged at the fill (return on risk, worst
    /// drawdown, t clustered by window), the decision-vs-fill lock of the flat
    /// size, and each rule's cumulative P&L for the chart.
    fn study_table(&self) -> Value {
        let order = ["endgame", "edge9", "fav40", "sd11", "spread10", "kg"];
        let mut strats: Vec<&String> = self.study.keys().collect();
        strats.sort_by_key(|k| order.iter().position(|o| o == k).unwrap_or(order.len()));
        let mut out = Vec::new();
        let mut series = serde_json::Map::new();
        for strat in strats {
            let t = &self.study[strat];
            let mut settles: Vec<&Value> = t.settles.iter().collect();
            settles.sort_by_key(|s| i(s, "t_ns"));
            let key = |s: &Value| (s["asset"].as_str().unwrap_or_default().to_owned(), i(s, "open"));
            // (rows, cost, max drawdown, cumulative series) of one P&L variant of one rule.
            let stat = |rule: &str, pnl_of: &dyn Fn(&Value) -> Option<f64>| {
                let (mut rows, mut cost, mut cum, mut peak, mut dd) = (Vec::new(), 0.0, 0.0, 0.0f64, 0.0f64);
                let mut pts = Vec::new();
                for s in &settles {
                    let r = &s["rules"][rule];
                    let (Some(sh), Some(pnl)) = (r["shares"].as_f64(), pnl_of(r)) else { continue };
                    cost += f(r, "cost");
                    cum += pnl;
                    peak = peak.max(cum);
                    dd = dd.max(peak - cum);
                    rows.push(Row { key: key(s), shares: sh, pnl });
                    pts.push(json!([i(s, "t_ns") / 1_000_000, round(cum, 2)]));
                }
                (rows, cost, dd, pts)
            };
            let summarize = |rows: &[Row], cost: f64, dd: f64| {
                let mut v = clustered(rows);
                let pnl: f64 = rows.iter().map(|r| r.pnl).sum();
                v["shares"] = round(rows.iter().map(|r| r.shares).sum(), 1);
                v["cost"] = round(cost, 2);
                v["ret"] = if cost > 0.0 { round(pnl / cost, 4) } else { Value::Null };
                v["max_dd"] = round(dd, 2);
                v["pnl_dd"] = if dd > 0.0 { round(pnl / dd, 2) } else { Value::Null };
                v
            };
            let mut rules = Vec::new();
            let mut ser = serde_json::Map::new();
            for rule in pk_core::hedge::RULES {
                let (rows, cost, dd, pts) = stat(rule, &|r| r["pnl"].as_f64());
                if rows.is_empty() {
                    continue;
                }
                let mut v = summarize(&rows, cost, dd);
                v["rule"] = rule.into();
                for leg in ["dec", "fill"] {
                    let (rows, _, dd, _) = stat(rule, &|r| r[leg]["pnl"].as_f64().or_else(|| r["pnl"].as_f64()));
                    let mut h = summarize(&rows, cost, dd);
                    let (got, want): (f64, f64) = settles
                        .iter()
                        .map(|s| &s["rules"][rule])
                        .filter(|r| r["shares"].as_f64().is_some())
                        .map(|r| (r[leg]["got"].as_f64().unwrap_or(0.0), f(r, "shares")))
                        .fold((0.0, 0.0), |a, b| (a.0 + b.0, a.1 + b.1));
                    h["hedged"] = if want > 0.0 { round(got / want, 3) } else { Value::Null };
                    v[leg] = h;
                }
                ser.insert(rule.into(), thin(pts).into());
                rules.push(v);
            }
            // The flat size's lock per share, at the decision and at the fill.
            let locks: Vec<(f64, f64)> = t
                .fills
                .iter()
                .filter(|x| x["filled"].as_bool() == Some(true))
                .map(|x| (f(&x["rules"]["flat"], "dec_lock"), f(&x["rules"]["flat"], "fill_lock")))
                .collect();
            let mean = |v: Vec<f64>| if v.is_empty() { Value::Null } else { round(100.0 * v.iter().sum::<f64>() / v.len() as f64, 2) };
            let n = locks.len();
            let pct = |k: usize| if n > 0 { round(k as f64 / n as f64, 3) } else { Value::Null };
            let lock = json!({
                "n": n,
                "dec_c": mean(locks.iter().map(|l| l.0).filter(|x| x.is_finite()).collect()),
                "fill_c": mean(locks.iter().map(|l| l.1).filter(|x| x.is_finite()).collect()),
                "dec_ok": pct(locks.iter().filter(|l| l.0.is_finite()).count()),
                "fill_ok": pct(locks.iter().filter(|l| l.1.is_finite()).count()),
            });
            let kalshi_known = settles.iter().filter(|s| s["kalshi_outcome"].is_string()).count();
            let disagree = settles
                .iter()
                .filter(|s| s["kalshi_outcome"].as_str().is_some_and(|k| Some(k) != s["outcome"].as_str()))
                .count();
            out.push(json!({"strat": strat, "fills": t.fills.iter().filter(|x| x["filled"].as_bool() == Some(true)).count(),
                            "settled": settles.len(), "kalshi_known": kalshi_known, "disagree": disagree,
                            "lock": lock, "rules": rules}));
            series.insert(strat.clone(), ser.into());
        }
        json!({"strats": out, "series": series})
    }

    /// The page's data. `live` is the engine's status at this instant.
    pub fn snapshot(&self, live: Value, now_ns: i64) -> Value {
        let now_s = now_ns / NS;
        let all = clustered(&self.rows(|_| true));
        // The Kalshi hedge (epoch 4): the same positions on Polymarket alone, and how much was hedged.
        let unhedged = clustered(
            &self
                .settles
                .iter()
                .map(|s| Row {
                    key: (s["asset"].as_str().unwrap_or_default().to_owned(), i(s, "open")),
                    shares: f(s, "shares"),
                    pnl: s["pnl_pm"].as_f64().unwrap_or(f(s, "pnl")),
                })
                .collect::<Vec<_>>(),
        );
        let (hedged_sh, filled_sh): (f64, f64) = self
            .settles
            .iter()
            .map(|s| (s["hedged_shares"].as_f64().unwrap_or(0.0), f(s, "shares")))
            .filter(|x| x.1.is_finite())
            .fold((0.0, 0.0), |a, b| (a.0 + b.0, a.1 + b.1));
        let hedge = json!({
            "unhedged": unhedged,
            "hedged_share": if filled_sh > 0.0 { round(hedged_sh / filled_sh, 3) } else { Value::Null },
            "k_pnl": round(self.settles.iter().filter_map(|s| s["k_pnl"].as_f64()).sum(), 2),
            "kalshi_fallbacks": self.settles.iter().filter(|s| s["kalshi_fallback"].as_bool() == Some(true)).count(),
            "venues_disagree": self.settles.iter()
                .filter(|s| s["kalshi_outcome"].as_str().is_some_and(|k| Some(k) != s["outcome"].as_str())).count(),
        });
        let n = self.settles.len();
        let t_first = self.settles.iter().map(|s| i(s, "t_ns")).min();
        let t_last = self.settles.iter().map(|s| i(s, "t_ns")).max();
        let days = match (t_first, t_last) {
            (Some(a), Some(b)) => (b - a) as f64 / (86_400.0 * NS as f64),
            _ => 0.0,
        };
        let us = self.settles.iter().filter(|s| us_hours(i(s, "open") + 900)).count();
        let agree_rate = (self.resolved_both > 0).then(|| self.agree as f64 / self.resolved_both as f64);
        let decisions = self.decisions.len();
        let fill_rate = (decisions > 0).then(|| self.fills.len() as f64 / decisions as f64);
        let filled_sh: f64 = self.fills.values().map(|x| f(x, "shares")).filter(|x| x.is_finite()).sum();
        let instant_sh: f64 = self.decisions.values().map(|x| f(x, "instant_shares")).filter(|x| x.is_finite()).sum();
        let today = now_s - now_s.rem_euclid(86_400);
        let decisions_today = self.decisions.values().filter(|d| i(d, "t_ns") / NS >= today).count();
        let pnl_today: f64 =
            self.settles.iter().filter(|s| i(s, "t_ns") / NS >= today).map(|s| f(s, "pnl")).filter(|x| x.is_finite()).sum();

        // Cumulative P&L after each settle, thinned to at most SERIES_POINTS.
        let mut ordered: Vec<&Value> = self.settles.iter().collect();
        ordered.sort_by_key(|s| i(s, "t_ns"));
        let mut cum = 0.0;
        let mut series: Vec<Value> = Vec::with_capacity(ordered.len());
        for s in &ordered {
            cum += f(s, "pnl");
            series.push(json!([i(s, "t_ns") / 1_000_000, round(cum, 2)]));
        }
        if series.len() > SERIES_POINTS {
            let step = series.len().div_ceil(SERIES_POINTS);
            let last = series.last().cloned();
            series = series.into_iter().step_by(step).collect();
            if let Some(l) = last {
                series.push(l);
            }
        }

        let dec_of = |s: &Value| self.decisions.get(&s.get("id").and_then(Value::as_u64).unwrap_or(0));
        let by_asset: Vec<Value> = {
            let mut assets: Vec<String> =
                self.settles.iter().filter_map(|s| s["asset"].as_str().map(str::to_owned)).collect();
            assets.sort();
            assets.dedup();
            assets
                .into_iter()
                .map(|a| {
                    let mut v = clustered(&self.rows(|s| s["asset"].as_str() == Some(a.as_str())));
                    v["label"] = a.into();
                    v
                })
                .collect()
        };
        let band = |label: String, keep: &dyn Fn(&Value) -> bool| {
            let mut v = clustered(&self.rows(|s| keep(s)));
            v["label"] = label.into();
            v
        };
        let by_left: Vec<Value> = [(0.0, 10.0), (10.0, 20.0), (20.0, 30.0), (30.0, 45.0), (45.0, 61.0)]
            .iter()
            .map(|&(lo, hi)| {
                band(format!("{lo:.0}–{hi:.0} s"), &|s| {
                    dec_of(s).is_some_and(|d| (lo..hi).contains(&f(d, "left")))
                })
            })
            .filter(|v| v["n"].as_u64().unwrap_or(0) > 0)
            .collect();
        let calibration: Vec<Value> = [(0.5, 0.8), (0.8, 0.9), (0.9, 0.95), (0.95, 0.99), (0.99, 1.01)]
            .iter()
            .filter_map(|&(lo, hi)| {
                let rows: Vec<(&Value, &Value)> = self
                    .settles
                    .iter()
                    .filter_map(|s| dec_of(s).map(|d| (s, d)))
                    .filter(|(_, d)| (lo..hi).contains(&f(d, "p_side")))
                    .collect();
                if rows.is_empty() {
                    return None;
                }
                let k = rows.len() as f64;
                let won = rows.iter().filter(|(s, _)| s["won"].as_bool() == Some(true)).count() as f64;
                let model = rows.iter().map(|(_, d)| f(d, "p_side")).sum::<f64>() / k;
                let paid: Vec<f64> = rows
                    .iter()
                    .filter_map(|(s, _)| self.fills.get(&s["id"].as_u64().unwrap_or(0)).map(|x| f(x, "avg")))
                    .filter(|x| x.is_finite())
                    .collect();
                let paid = if paid.is_empty() { f64::NAN } else { paid.iter().sum::<f64>() / paid.len() as f64 };
                Some(json!({"label": format!("{lo:.2}–{:.2}", hi.min(1.0)), "n": rows.len(),
                            "model": round(model, 3), "won": round(won / k, 3), "paid": round(paid, 3)}))
            })
            .collect();

        // Why the windows of the last 24 h did not trade.
        let mut gates: BTreeMap<String, u64> = BTreeMap::new();
        let mut closes_24h = 0;
        for c in self.closes.iter().filter(|c| i(c, "t_ns") / NS >= now_s - 86_400) {
            closes_24h += 1;
            *gates.entry(c["last_gate"].as_str().unwrap_or("not reached").to_owned()).or_default() += 1;
        }
        let mut gates: Vec<(String, u64)> = gates.into_iter().collect();
        gates.sort_by_key(|g| std::cmp::Reverse(g.1));

        let settle_of: HashMap<u64, &Value> =
            self.settles.iter().filter_map(|s| Some((s.get("id")?.as_u64()?, s))).collect();
        let recent: Vec<Value> = self
            .decisions
            .values()
            .rev()
            .take(RECENT)
            .map(|d| {
                let id = d["id"].as_u64().unwrap_or(0);
                let fill = self.fills.get(&id);
                let s = settle_of.get(&id);
                json!({
                    "id": id, "t_ns": d["t_ns"], "asset": d["asset"], "side": d["side"], "left": d["left"],
                    "p_side": d["p_side"], "kalshi_side": d["kalshi_side"], "ask": d["ask"], "edge": d["edge"], "limit": d["limit"],
                    "filled": fill.map(|x| x["shares"].clone()), "avg": fill.map(|x| x["avg"].clone()),
                    "ask_now": self.no_fills.get(&id).or(fill).map(|x| x["ask_now"].clone()),
                    "status": if s.is_some() { "settled" } else if fill.is_some() { "open" }
                              else if self.no_fills.contains_key(&id) { "missed" } else { "waiting" },
                    "won": s.map(|x| x["won"].clone()), "pnl": s.map(|x| x["pnl"].clone()),
                })
            })
            .collect();

        let mut base_epochs: Vec<&str> = self.baseline.iter().map(|s| s["epoch"].as_str().unwrap_or("1")).collect();
        base_epochs.sort_unstable();
        base_epochs.dedup();
        let t_ok = all["t"].as_f64().is_some_and(|t| t >= GATE_T) && all["net_c"].as_f64().is_some_and(|m| m > 0.0);
        json!({
            "now_ms": now_ns / 1_000_000,
            "live": live,
            "kpi": {
                "settled": n, "days": round(days, 2), "us_hours_settled": us, "decisions": decisions,
                "decisions_today": decisions_today, "pnl_today": round(pnl_today, 2),
                "fill_rate": fill_rate.map(|x| round(x, 3)),
                "delay_kept": if instant_sh > 0.0 { round(filled_sh / instant_sh, 3) } else { Value::Null },
                "agree": agree_rate.map(|x| round(x, 4)), "resolved": self.resolved_both,
                "windows": self.windows, "closes_24h": closes_24h,
                "since_ms": self.first_ns.map(|t| t / 1_000_000),
            },
            "all": all,
            "hedge": hedge,
            "epoch": self.epoch,
            "epoch_since_ms": self.epoch_start_ns.map(|t| t / 1_000_000),
            "baseline": {
                "epochs": base_epochs,
                "all": clustered(&Self::rows_of(&self.baseline, |_| true)),
            },
            "gate": {
                "settled": {"need": GATE_SETTLED, "have": n, "ok": n >= GATE_SETTLED},
                "days": {"need": GATE_DAYS, "have": round(days, 2), "ok": days >= GATE_DAYS},
                "us_hours": {"have": us, "ok": us >= 30},
                "edge": {"need_t": GATE_T, "ok": t_ok},
                "agree": {"need": GATE_AGREE, "have": agree_rate.map(|x| round(x, 4)),
                          "ok": agree_rate.is_some_and(|a| a >= GATE_AGREE) && self.resolved_both >= 100},
            },
            "series": series,
            "by_asset": by_asset,
            "by_left": by_left,
            "calibration": calibration,
            "gates_24h": gates.iter().map(|(g, c)| json!({"gate": g, "n": c})).collect::<Vec<_>>(),
            "recent": recent,
            "halts": self.halts,
            "shadows": self.shadow_table(),
            "kg": self.kg_table(now_s),
            "sl": self.sl_table(now_s),
            "kg_live": self.kg_live_view(),
            "sl_live": self.sl_live_view(),
            "sim": self.sim.view(),
            "study": self.study_table(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settle(id: u64, asset: &str, open: i64, pnl: f64, won: bool, t_ns: i64) -> Value {
        json!({"type": "eg_settle", "id": id, "asset": asset, "open": open, "shares": 10.0, "pnl": pnl, "won": won, "t_ns": t_ns})
    }

    #[test]
    fn results_show_the_hedged_and_the_polymarket_only_pnl() {
        let mut s = Summary { epoch: "4".into(), ..Summary::default() };
        for (k, (pnl_pm, k_pnl, ko)) in [(1.73, -1.07, "yes"), (-8.27, 8.93, "no"), (1.73, -1.07, "no")].into_iter().enumerate() {
            s.ingest(&json!({"type": "eg_settle", "epoch": "4", "id": k, "asset": "BTC", "open": 1_800_000_000 + 900 * k as i64,
                             "outcome": "yes", "kalshi_outcome": ko, "shares": 10.0, "hedged_shares": 10.0,
                             "pnl": pnl_pm + k_pnl, "pnl_pm": pnl_pm, "k_pnl": k_pnl, "kalshi_fallback": false, "t_ns": k}));
        }
        let v = s.snapshot(json!({}), 0);
        assert_eq!(v["all"]["pnl"].as_f64().unwrap(), 1.98); // each window locks +0.66
        assert_eq!(v["hedge"]["unhedged"]["pnl"].as_f64().unwrap(), -4.81);
        assert_eq!(v["hedge"]["k_pnl"].as_f64().unwrap(), 6.79);
        assert_eq!(v["hedge"]["hedged_share"].as_f64().unwrap(), 1.0);
        assert_eq!(v["hedge"]["venues_disagree"].as_u64().unwrap(), 2);
    }

    #[test]
    fn study_table_scores_rules_hedges_and_locks() {
        let mut s = Summary { epoch: "4".into(), ..Summary::default() };
        // Three windows: +4, −8.27, +4 on the flat rule; hedged at the decision each locks +0.6.
        for (k, (won, pnl)) in [(true, 4.0), (false, -8.27), (true, 4.0)].into_iter().enumerate() {
            let open = 1_800_000_000 + 900 * k as i64;
            s.ingest(&json!({"type": "st_fill", "epoch": "4", "strat": "endgame", "filled": true, "t_ns": k,
                             "rules": {"flat": {"dec_lock": 0.06, "fill_lock": null}}}));
            s.ingest(&json!({"type": "st_settle", "epoch": "4", "strat": "endgame", "asset": "BTC", "open": open,
                             "outcome": if won { "yes" } else { "no" }, "kalshi_outcome": if won { "yes" } else { "no" },
                             "t_ns": 10 + k as i64,
                             "rules": {"flat": {"shares": 10.0, "cost": 8.27, "pnl": pnl,
                                                "dec": {"got": 10.0, "k_cost": 1.13, "pnl": 0.6}, "fill": null}}}));
        }
        // Another epoch's records are not counted.
        s.ingest(&json!({"type": "st_settle", "epoch": "3", "strat": "endgame", "rules": {}}));
        let t = s.study_table();
        let e = &t["strats"][0];
        assert_eq!(e["strat"], "endgame");
        assert_eq!((e["fills"].as_u64(), e["settled"].as_u64(), e["disagree"].as_u64()), (Some(3), Some(3), Some(0)));
        let flat = &e["rules"][0];
        assert_eq!(flat["rule"], "flat");
        assert_eq!(flat["pnl"].as_f64().unwrap(), -0.27);
        assert_eq!(flat["max_dd"].as_f64().unwrap(), 8.27);
        assert_eq!(flat["dec"]["pnl"].as_f64().unwrap(), 1.8);
        assert_eq!(flat["dec"]["max_dd"].as_f64().unwrap(), 0.0);
        assert_eq!(flat["dec"]["hedged"].as_f64().unwrap(), 1.0);
        // No Kalshi book at the fill: scored unhedged, 0% hedged.
        assert_eq!(flat["fill"]["pnl"].as_f64().unwrap(), -0.27);
        assert_eq!(flat["fill"]["hedged"].as_f64().unwrap(), 0.0);
        assert_eq!((e["lock"]["dec_c"].as_f64(), e["lock"]["fill_ok"].as_f64()), (Some(6.0), Some(0.0)));
        assert_eq!(t["series"]["endgame"]["flat"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn scores_and_bands() {
        let mut s = Summary { epoch: "1".into(), ..Summary::default() };
        for k in 0..30u64 {
            let open = 1_800_000_000 + 900 * k as i64;
            let t = (open + 930) * NS;
            s.ingest(&json!({"type": "eg_decision", "id": k + 1, "asset": "BTC", "left": 25.0, "p_side": 0.85,
                             "instant_shares": 10.0, "t_ns": t - 30 * NS}));
            s.ingest(&json!({"type": "eg_fill", "id": k + 1, "shares": 10.0, "avg": 0.85, "t_ns": t - 30 * NS}));
            let won = k % 10 != 0;
            s.ingest(&settle(k + 1, "BTC", open, if won { 1.4 } else { -8.6 }, won, t));
            s.ingest(&json!({"type": "eg_resolution", "agree": true, "t_ns": t}));
        }
        let v = s.snapshot(json!({}), (1_800_000_000 + 900 * 31) * NS);
        assert_eq!(v["kpi"]["settled"], 30);
        assert_eq!(v["all"]["windows"], 30);
        // 27 × 1.4 − 3 × 8.6 = 12 over 300 shares = 4¢.
        assert!((v["all"]["net_c"].as_f64().unwrap() - 4.0).abs() < 1e-9);
        assert!(v["all"]["t"].as_f64().is_some());
        assert_eq!(v["kpi"]["fill_rate"], 1.0);
        assert_eq!(v["calibration"][0]["label"], "0.80–0.90");
        assert_eq!(v["calibration"][0]["won"], 0.9);
        assert_eq!(v["by_left"][0]["label"], "20–30 s");
        assert_eq!(v["series"].as_array().unwrap().len(), 30);
        assert_eq!(v["recent"].as_array().unwrap().len(), 30);
        assert_eq!(v["gate"]["settled"]["ok"], false);
    }

    #[test]
    fn shadow_rules_are_tallied_per_rule() {
        let mut s = Summary { epoch: "3".into(), ..Summary::default() };
        for (kind, rule) in [("eg_shadow_decision", "edge9"), ("eg_shadow_fill", "edge9"), ("eg_shadow_decision", "fav40"),
                             ("eg_shadow_no_fill", "fav40")] {
            s.ingest(&json!({"type": kind, "rule": rule, "epoch": "3", "t_ns": NS}));
        }
        s.ingest(&json!({"type": "eg_shadow_settle", "rule": "edge9", "epoch": "3", "asset": "BTC", "open": 0,
                         "shares": 10.0, "pnl": 4.0, "t_ns": 2 * NS}));
        s.ingest(&json!({"type": "eg_shadow_settle", "rule": "edge9", "epoch": "2", "asset": "BTC", "open": 0,
                         "shares": 10.0, "pnl": 9.0, "t_ns": 2 * NS})); // another epoch: ignored
        let v = s.snapshot(json!({}), 3 * NS);
        let rows = v["shadows"].as_array().unwrap();
        assert_eq!(rows[0]["label"], "traded");
        let e9 = rows.iter().find(|r| r["label"] == "edge9").unwrap();
        assert_eq!((e9["decisions"].as_u64(), e9["fill_rate"].as_f64(), e9["pnl"].as_f64()), (Some(1), Some(1.0), Some(4.0)));
        let f40 = rows.iter().find(|r| r["label"] == "fav40").unwrap();
        assert_eq!(f40["fill_rate"], 0.0);
    }

    #[test]
    fn kalshi_lead_table_scores_traded_hold_and_each_exit() {
        let mut s = Summary { epoch: "3".into(), ..Summary::default() };
        s.ingest(&json!({"type": "kg_decision", "epoch": "3", "id": 1, "trigger": "kalshi", "t_ns": NS}));
        s.ingest(&json!({"type": "kg_fill", "epoch": "3", "id": 1, "t_ns": NS}));
        s.ingest(&json!({"type": "kg_decision", "epoch": "3", "id": 2, "trigger": "book", "t_ns": NS}));
        s.ingest(&json!({"type": "kg_no_fill", "epoch": "3", "id": 2, "t_ns": NS}));
        s.ingest(&json!({"type": "kg_settle", "epoch": "3", "id": 1, "asset": "BTC", "open": 0, "shares": 10.0,
                         "pnl": 0.5, "hold_pnl": -5.0, "exits": {"1000": {"pnl": 0.2}, "2000": {"pnl": 0.5}}, "t_ns": 2 * NS}));
        let v = s.snapshot(json!({}), 3 * NS);
        let kg = &v["kg"];
        assert_eq!((kg["decisions"].as_u64(), kg["fill_rate"].as_f64(), kg["settled"].as_u64()), (Some(2), Some(0.5), Some(1)));
        assert_eq!(kg["triggers"]["kalshi"], 1);
        let rows = kg["rows"].as_array().unwrap();
        let by = |l: &str| rows.iter().find(|r| r["label"] == l).unwrap()["pnl"].as_f64().unwrap();
        assert_eq!((by("traded"), by("hold"), by("exit_1000"), by("exit_2000")), (0.5, -5.0, 0.2, 0.5));
        assert_eq!(kg["read"]["verdict"], "collecting");
    }

    #[test]
    fn epochs_are_scored_apart() {
        let mut s = Summary { epoch: "2".into(), ..Summary::default() };
        s.ingest(&settle(1, "BTC", 0, 1.0, true, NS)); // no epoch: "1"
        s.ingest(&json!({"type": "eg_decision", "id": 2, "epoch": "2", "t_ns": NS}));
        s.ingest(&json!({"type": "eg_fill", "id": 2, "shares": 10.0, "avg": 0.5, "t_ns": NS}));
        let mut two = settle(2, "BTC", 900, -2.0, false, 2 * NS);
        two["epoch"] = "2".into();
        s.ingest(&two);
        let v = s.snapshot(json!({}), 3 * NS);
        assert_eq!(v["all"]["n"], 1);
        assert_eq!(v["all"]["pnl"], -2.0);
        assert_eq!(v["baseline"]["all"]["pnl"], 1.0);
        assert_eq!(v["baseline"]["epochs"][0], "1");
        assert_eq!(v["kpi"]["fill_rate"], 1.0);
    }

    #[test]
    fn live_kg_trades_show_their_exit_slip_and_settled_pnl() {
        let mut s = Summary { epoch: "7".into(), ..Summary::default() };
        let e = |mut v: Value| {
            v["epoch"] = "7".into();
            v
        };
        s.ingest(&e(json!({"type": "kg_fill", "id": 1, "mode": "live", "asset": "SOL", "open": 0, "side": "down",
                            "shares": 9.0, "usd": 2.52, "avg": 0.28, "t_ns": NS})));
        s.ingest(&e(json!({"type": "kg_fill", "id": 2, "mode": "paper", "shares": 10.0, "t_ns": NS})));
        s.ingest(&e(json!({"type": "kg_no_fill", "id": 3, "mode": "live", "t_ns": NS})));
        s.ingest(&e(json!({"type": "kg_live_exit", "id": 1, "sold": 9.0, "usd": 1.71, "slip": -0.01, "pnl_sold": -0.842,
                            "left": 0.0, "tries": 1, "error": null, "note": null, "t_ns": 2 * NS})));
        let v = s.snapshot(json!({}), 3 * NS);
        let l = &v["kg_live"];
        assert_eq!((l["entries"].as_u64(), l["missed"].as_u64(), l["exits_sent"].as_u64()), (Some(1), Some(1), Some(1)));
        assert_eq!(l["slip_c"], -1.0);
        assert_eq!(l["recent"][0]["status"], "sold");
        assert_eq!(l["recent"][0]["pnl"], -0.842);
        assert_eq!(l["recent"][0]["sell_avg"], 0.19);
        s.ingest(&e(json!({"type": "kg_settle", "id": 1, "live": true, "asset": "SOL", "open": 0, "shares": 9.0,
                            "pnl": -0.842, "won": false, "live_held": 0.0, "t_ns": 3 * NS})));
        let v = s.snapshot(json!({}), 4 * NS);
        let l = &v["kg_live"];
        assert_eq!(l["recent"][0]["status"], "settled");
        assert_eq!(l["settled"]["pnl"], -0.84);
        assert_eq!(l["read"]["have"], 1);
        assert_eq!(l["read"]["verdict"], "collecting");
    }

    #[test]
    fn the_spot_lead_shadow_has_its_own_tally_lead_and_follow_through() {
        let mut s = Summary { epoch: "7".into(), ..Summary::default() };
        let e = |mut v: Value| {
            v["epoch"] = "7".into();
            v
        };
        s.ingest(&e(json!({"type": "sl_decision", "id": 5, "asset": "BTC", "open": 0, "side": "up", "shift": 0.10,
                            "k_mid": 0.53, "ask": 0.53, "t_ns": NS})));
        s.ingest(&e(json!({"type": "kg_decision", "id": 6, "asset": "BTC", "open": 0, "side": "up", "trigger": "kalshi",
                            "t_ns": NS + 400_000_000})));
        s.ingest(&e(json!({"type": "sl_fill", "id": 5, "t_ns": NS})));
        s.ingest(&e(json!({"type": "sl_exit", "id": 5, "delay_ms": 1000, "follow": {"k_mid": 0.58, "ask_side": 0.61}, "t_ns": 2 * NS})));
        s.ingest(&e(json!({"type": "sl_settle", "id": 5, "asset": "BTC", "open": 0, "shares": 10.0, "hold_pnl": 4.0,
                            "exits": {"1000": {"pnl": 0.5}}, "variant": "sl", "t_ns": 3 * NS})));
        let v = s.snapshot(json!({}), 4 * NS);
        let sl = &v["sl"];
        assert_eq!((sl["decisions"].as_u64(), sl["fills"].as_u64(), sl["settled"].as_u64()), (Some(1), Some(1), Some(1)));
        assert_eq!(sl["before_kg"]["n"], 1);
        assert_eq!(sl["before_kg"]["median_lead_ms"], 400.0);
        let rows = sl["rows"].as_array().unwrap();
        let by = |l: &str| rows.iter().find(|r| r["label"] == l).unwrap()["pnl"].as_f64().unwrap();
        assert_eq!((by("hold"), by("exit_1000")), (4.0, 0.5));
        // Kalshi followed half the shift by 1 s, Polymarket's ask 80%.
        assert_eq!(sl["follow"][0]["kalshi"], 0.5);
        assert_eq!(sl["follow"][0]["poly_ask"], 0.8);
        // Nothing of it in the ask3 shadow's tallies.
        assert_eq!(v["kg"]["shadow"]["settled"], 0);
    }

    #[test]
    fn live_spot_lead_records_have_their_own_view() {
        let mut s = Summary { epoch: "7".into(), ..Summary::default() };
        let e = |mut v: Value| {
            v["epoch"] = "7".into();
            v
        };
        s.ingest(&e(json!({"type": "sl_fill", "id": 9, "mode": "live", "variant": "slL", "asset": "ETH", "open": 0,
                            "side": "up", "shares": 9.0, "usd": 4.77, "avg": 0.53, "to_send_us": 150, "t_ns": NS})));
        s.ingest(&e(json!({"type": "sl_no_fill", "id": 10, "mode": "live", "t_ns": NS})));
        s.ingest(&e(json!({"type": "sl_fill", "id": 9, "variant": "sl", "t_ns": NS}))); // the paper twin
        s.ingest(&e(json!({"type": "sl_live_exit", "id": 9, "sold": 9.0, "usd": 5.13, "slip": -0.01, "pnl_sold": 0.3,
                            "left": 0.0, "tries": 1, "t_ns": 2 * NS})));
        s.ingest(&e(json!({"type": "sl_exit", "id": 9, "live": true, "delay_ms": 1000, "t_ns": 2 * NS})));
        s.ingest(&e(json!({"type": "sl_settle", "id": 9, "live": true, "variant": "slL", "asset": "ETH", "open": 0,
                            "shares": 9.0, "pnl": 0.3, "t_ns": 3 * NS})));
        let v = s.snapshot(json!({}), 4 * NS);
        let l = &v["sl_live"];
        assert_eq!((l["entries"].as_u64(), l["missed"].as_u64(), l["exits_sent"].as_u64()), (Some(1), Some(1), Some(1)));
        assert_eq!(l["read"]["have"], 1);
        assert_eq!(l["slip_c"], -1.0);
        assert_eq!(l["lat"]["n"], 1);
        // The kg live view and the paper shadow's tallies are untouched.
        assert_eq!(v["kg_live"]["entries"], 0);
        assert_eq!((v["sl"]["fills"].as_u64(), v["sl"]["settled"].as_u64()), (Some(1), Some(0)));
        assert!(v["sl"]["follow"].as_array().unwrap().is_empty());
    }

    #[test]
    fn us_hours_are_weekday_afternoons_utc() {
        // 2026-11-24 is a Tuesday.
        let tue = 1_795_478_400; // 2026-11-24T00:00Z
        assert!(us_hours(tue + 15 * 3600));
        assert!(!us_hours(tue + 3 * 3600));
        assert!(!us_hours(tue - 2 * 86_400 + 15 * 3600)); // Sunday
    }
}
