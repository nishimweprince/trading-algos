//! `pk-endgame`: in the last minute of a Polymarket 15-minute Up/Down window,
//! most of the settlement average (the Chainlink 60 s TWAP) is already
//! printed. This process prices what is left from exchange spot (Coinbase,
//! Binance fallback; no Chainlink feed since epoch 4), buys the side the book
//! still underprices and, on paper, hedges it on Kalshi. Paper by default; a process of its own (own sockets,
//! state, journal), sharing nothing with pkm or the trader.
//!
//! | Command | |
//! |---|---|
//! | `pk-endgame --env FILE run` | run (paper unless `PK_EG_MODE=live` and `PK_EG_LIVE_CONFIRM=yes`) |
//! | `pk-endgame --env FILE check` | live: authenticate, read the cash, send nothing; sim: also sign one order and run one probe (post-only, cancelled) |
//! | `touch <state>/KILL` | stop new entries (remove the file to resume) |
//! | `touch <state>/ACK` | clear today's loss halt and any Kalshi-lead halt |
//! | `http://<PK_EG_UI_ADDR>/` | the monitoring page (`/api/summary` is its JSON) |
//!
//! The journal is `<state>/journal/YYYY-MM-DD.jsonl`; `scripts/eg_review.py`
//! reads it.

mod config;
mod engine;
mod kalshi_trade;
mod live;
mod hot;
mod model;
mod summary;
mod web;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};
use parking_lot::Mutex;
use pk_core::journal::{JsonlDaily, Sink};
use pk_core::window::{Window, poly_slug};
use pk_feeds::{Discovery, FeedHandle, FeedKind, KalshiSigner, spawn_feed};
use serde_json::Value;

use crate::config::{Config, Exec as ExecMode, Mode};
use crate::engine::{Action, Engine, NS, Persisted, SignReq, WINDOW_S, WindowInfo};
use crate::live::{Exec, KgExec, SimExec};
/// Wall-clock nanoseconds.
pub fn now_ns() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as i64).unwrap_or(0)
}
use crate::summary::Summary;

#[derive(Parser)]
#[command(name = "pk-endgame", about = "Chainlink-TWAP endgame entries on Polymarket's 15-minute markets")]
struct Args {
    /// Settings file (KEY=VALUE); the process environment wins over it.
    #[arg(long)]
    env: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand, Clone, Copy)]
enum Cmd {
    Run,
    Check,
    /// Live Kalshi lead: Kalshi balance and one IOC that cannot fill (YES bid
    /// at 1¢ on a market whose YES ask is at least 5¢), plus Polymarket cash.
    CheckKalshi,
    /// Live Kalshi lead, unhedged (the live exit): geoblock, the wallet signs
    /// in, and its cash covers a trade. Sends no order.
    CheckKg,
}

/// A socket frame, queued by the feed's reader and applied by one task, so
/// the readers never wait on the engine lock (Polymarket closes slow
/// consumers with 1013).
enum Frame {
    Poly(char, String, i64),
    Kalshi(char, String, i64),
    Spot(&'static str, String, i64),
}

struct App {
    engine: Mutex<Engine>,
    journal: Mutex<JsonlDaily>,
    exec: Option<Arc<Exec>>,
    /// Live Kalshi lead: Polymarket entries and Kalshi hedges.
    kg_exec: Option<Arc<KgExec>>,
    /// Sim: decisions' orders to sign (never sent).
    sign_tx: Option<tokio::sync::mpsc::UnboundedSender<SignReq>>,
    discovery: Discovery,
    state_path: PathBuf,
    summary: Mutex<Summary>,
    started_ns: i64,
    poly: Mutex<Option<FeedHandle>>,
    kalshi: Mutex<Option<FeedHandle>>,
    spot: Mutex<Vec<FeedHandle>>,
    /// Records to the writer thread (summary, journal, log), off the engine lock.
    rec_tx: std::sync::mpsc::Sender<Vec<Value>>,
    /// The engine's state changed since the writer last saved it.
    state_dirty: std::sync::atomic::AtomicBool,
}

/// The state file is written at most this often (the writer thread).
const STATE_SAVE_EVERY: Duration = Duration::from_secs(1);

fn load_state(p: &Path) -> anyhow::Result<Persisted> {
    if !p.is_file() {
        return Ok(Persisted::default());
    }
    Ok(serde_json::from_str(&std::fs::read_to_string(p)?)?)
}

fn save_state(p: &Path, s: &Persisted) {
    match serde_json::to_vec(s) {
        Ok(b) => save_state_bytes(p, &b),
        Err(e) => tracing::error!(error = %e, "state_write"),
    }
}

fn save_state_bytes(p: &Path, b: &[u8]) {
    let tmp = p.with_extension("json.tmp");
    let r = std::fs::write(&tmp, b).and_then(|()| std::fs::rename(&tmp, p));
    if let Err(e) = r {
        tracing::error!(error = %e, "state_write");
    }
}

/// A Gamma market as this process needs it.
fn window_info(asset: &str, open: i64, m: &Value) -> anyhow::Result<WindowInfo> {
    let list = |k: &str| -> Vec<String> {
        m.get(k)
            .and_then(Value::as_str)
            .and_then(|s| serde_json::from_str::<Vec<Value>>(s).ok())
            .unwrap_or_default()
            .into_iter()
            .map(|v| v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string()))
            .collect()
    };
    let outcomes: Vec<String> = list("outcomes").iter().map(|o| o.to_lowercase()).collect();
    let tokens = list("clobTokenIds");
    anyhow::ensure!(outcomes == ["up", "down"] && tokens.len() == 2, "{asset} {open}: outcomes {outcomes:?}");
    let fees_enabled = m.get("feesEnabled").and_then(Value::as_bool).unwrap_or(true);
    let fees = m.get("feeSchedule").cloned().unwrap_or(Value::Null);
    let exponent = fees.get("exponent").and_then(Value::as_f64).unwrap_or(pk_core::fees::DEFAULT_EXPONENT);
    let rate = if fees_enabled { fees.get("rate").and_then(Value::as_f64).unwrap_or(pk_core::fees::DEFAULT_RATE) } else { 0.0 };
    Ok(WindowInfo {
        asset: asset.to_owned(),
        open,
        up_token: tokens[0].clone(),
        down_token: tokens[1].clone(),
        condition_id: m.get("conditionId").and_then(Value::as_str).unwrap_or_default().to_owned(),
        slug: poly_slug(asset, open),
        fee_rate: rate,
        fee_exponent: exponent,
        kalshi_ticker: None,
    })
}

impl App {
    /// Takes the engine's new records and sign requests (all that happens
    /// under the lock) and hands the records to the writer thread.
    fn flush(&self) {
        let (records, dirty, signs) = {
            let mut e = self.engine.lock();
            let d = std::mem::take(&mut e.dirty);
            (e.take_records(), d, e.take_sign_requests())
        };
        if dirty {
            self.state_dirty.store(true, std::sync::atomic::Ordering::Release);
        }
        if let Some(tx) = &self.sign_tx {
            for r in signs {
                let _ = tx.send(r);
            }
        }
        if !records.is_empty() && self.rec_tx.send(records).is_err() {
            tracing::error!("eg_writer_gone");
        }
    }

    /// The writer's work for one batch of records: the page's summary, the
    /// journal and the log.
    fn write_records(&self, records: &[Value]) {
        {
            let mut sm = self.summary.lock();
            for r in records.iter().filter(|r| r["type"] != "eg_sec") {
                sm.ingest(r);
            }
        }
        let mut j = self.journal.lock();
        for r in records {
            j.write(r.get("t_ns").and_then(Value::as_i64).unwrap_or_else(now_ns), r);
            if matches!(r["type"].as_str(), Some("eg_decision" | "eg_fill" | "eg_no_fill" | "eg_settle" | "eg_halt" | "eg_kill")) {
                tracing::info!(target: "eg", "{r}");
            }
        }
    }

    /// Saves the state when it changed: serialised (compact) under the lock,
    /// written after it.
    fn save_if_dirty(&self) {
        if self.state_dirty.swap(false, std::sync::atomic::Ordering::AcqRel) {
            let bytes = serde_json::to_vec(&self.engine.lock().p);
            match bytes {
                Ok(b) => save_state_bytes(&self.state_path, &b),
                Err(e) => tracing::error!(error = %e, "state_write"),
            }
        }
    }

    /// The writer thread: records as they come, the state at most every
    /// [`STATE_SAVE_EVERY`]. Ends when every sender is gone.
    fn writer(self: Arc<Self>, rx: std::sync::mpsc::Receiver<Vec<Value>>) {
        let mut last_save = Instant::now();
        loop {
            match rx.recv_timeout(STATE_SAVE_EVERY) {
                Ok(records) => self.write_records(&records),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if last_save.elapsed() >= STATE_SAVE_EVERY {
                self.save_if_dirty();
                last_save = Instant::now();
            }
        }
    }

    /// The page's data: the summary, with the engine and feeds as they are now.
    fn snapshot(&self) -> Value {
        let t = now_ns();
        let (mut live, refit) = {
            let e = self.engine.lock();
            let mut v = e.status_value(t);
            v["host"] = e.cfg.host_tag.clone().into();
            (v, e.cfg.state_dir.join("refit.json"))
        };
        live["uptime_s"] = ((t - self.started_ns) / NS).into();
        live["poly_connected"] = self.poly.lock().as_ref().is_some_and(FeedHandle::connected).into();
        live["kalshi_connected"] = self.kalshi.lock().as_ref().map(FeedHandle::connected).into();
        live["spot_connected"] = self.spot.lock().iter().map(FeedHandle::connected).collect::<Vec<_>>().into();
        let mut out = self.summary.lock().snapshot(live, t);
        out["refit"] =
            std::fs::read_to_string(refit).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
        out
    }

    /// Applies queued frames, Kalshi's first (`biased`): a Kalshi batch is
    /// applied, the Kalshi-lead rule evaluated on the assets it moved, and
    /// its orders dispatched before anything else; Polymarket and spot frames
    /// follow in batches of at most [`BATCH`].
    async fn apply_frames(
        self: Arc<Self>,
        mut rx: tokio::sync::mpsc::UnboundedReceiver<Frame>,
        mut krx: tokio::sync::mpsc::UnboundedReceiver<Frame>,
    ) {
        const BATCH: usize = 64;
        let mut buf = Vec::with_capacity(BATCH);
        let mut kbuf = Vec::with_capacity(BATCH);
        loop {
            tokio::select! {
                biased;
                n = krx.recv_many(&mut kbuf, BATCH) => {
                    if n == 0 {
                        break;
                    }
                    self.apply_kalshi(&mut kbuf);
                }
                n = rx.recv_many(&mut buf, BATCH) => {
                    if n == 0 {
                        break;
                    }
                    self.apply_batch(&mut buf);
                }
            }
        }
    }

    /// Kalshi frames: apply, evaluate the Kalshi-lead rule, send, then the bookkeeping.
    fn apply_kalshi(self: &Arc<Self>, buf: &mut Vec<Frame>) {
        let acts = {
            let mut e = self.engine.lock();
            let mut k_touched: BTreeSet<usize> = BTreeSet::new();
            for f in buf.drain(..) {
                match f {
                    Frame::Kalshi('k', text, t) => k_touched.extend(e.on_kalshi(&text, t)),
                    Frame::Kalshi('c', text, t) if text.contains("\"venue\":\"k\"") => {
                        e.invalidate_kalshi();
                        e.on_feed_event("kalshi", if text.contains("resync") { "resync" } else { "reconnect" }, &text, t);
                    }
                    _ => {}
                }
            }
            let t = now_ns();
            for &i in &k_touched {
                e.evaluate_kg(i, t, "kalshi");
            }
            e.take_kg_actions()
        };
        if !acts.is_empty() {
            self.dispatch(acts);
            self.engine.lock().finish_kg();
        }
    }

    /// Polymarket and spot frames: the Kalshi-lead rule on moved books (sent
    /// first), then the endgame rule.
    fn apply_batch(self: &Arc<Self>, buf: &mut Vec<Frame>) {
        {
            let actions = {
                let mut e = self.engine.lock();
                let mut touched: BTreeSet<usize> = BTreeSet::new();
                // Assets whose Kalshi book changed (the Kalshi-lead rule's trigger).
                let mut k_touched: BTreeSet<usize> = BTreeSet::new();
                // Assets whose spot price (the model's price) changed.
                let mut s_touched: BTreeSet<usize> = BTreeSet::new();
                for f in buf.drain(..) {
                    match f {
                        Frame::Poly('p', text, t) => touched.extend(e.on_poly(&text, t).into_iter().map(|w| w.0)),
                        Frame::Poly('c', text, t) if text.contains("\"venue\":\"p\"") => {
                            if text.contains("\"reconnect\"") {
                                e.invalidate_books();
                            }
                            e.on_feed_event("poly", "reconnect", &text, t);
                        }
                        Frame::Kalshi('k', text, t) => k_touched.extend(e.on_kalshi(&text, t)),
                        Frame::Kalshi('c', text, t) if text.contains("\"venue\":\"k\"") => {
                            e.invalidate_kalshi();
                            e.on_feed_event("kalshi", if text.contains("resync") { "resync" } else { "reconnect" }, &text, t);
                        }
                        Frame::Spot(venue, text, t) => {
                            if text.contains("pk_reconnect") {
                                e.on_feed_event(venue, "reconnect", &text, t);
                            } else {
                                s_touched.extend(e.on_spot_frames(venue, &text, t));
                            }
                        }
                        _ => {}
                    }
                }
                let t = now_ns();
                for &i in &k_touched {
                    e.evaluate_kg(i, t, "kalshi");
                }
                for &i in &touched {
                    e.evaluate_kg(i, t, "book");
                }
                // The spot lead on every spot-moved coin (live orders, when on, go out with kg's).
                for &i in &s_touched {
                    e.evaluate_sl(i, t);
                }
                // Live orders first: they are the latency-sensitive ones.
                let kg = e.take_kg_actions();
                if !kg.is_empty() {
                    drop(e);
                    self.dispatch(kg);
                    e = self.engine.lock();
                }
                e.finish_kg();
                let mut acts = Vec::new();
                acts.extend(s_touched.difference(&touched).filter_map(|&i| e.evaluate_now(i, t, "spot")));
                acts.extend(touched.into_iter().filter_map(|i| e.evaluate_now(i, t, "book")));
                acts
            };
            self.dispatch(actions);
        }
    }

    fn dispatch(self: &Arc<Self>, actions: Vec<Action>) {
        for a in actions {
            if matches!(a, Action::KgEnter { .. } | Action::KgHedge { .. } | Action::KgExit { .. }) {
                self.dispatch_kg(a);
                continue;
            }
            let Some(exec) = self.exec.clone() else { continue };
            let app = self.clone();
            tokio::spawn(async move {
                match a {
                    Action::Enter { id, asset, token, limit, shares } => {
                        let r = exec.enter(&token, limit, shares).await;
                        tracing::info!(id, asset, shares = r.shares, usd = r.usd, error = ?r.error, "eg_live_ack");
                        app.engine.lock().on_live(id, r, now_ns());
                    }
                    Action::Redeem { condition_id } => {
                        let r = exec.redeem(&condition_id).await.map_err(|e| format!("{e:#}"));
                        app.engine.lock().on_redeemed(&condition_id, r, now_ns());
                    }
                    Action::KgEnter { .. } | Action::KgHedge { .. } | Action::KgExit { .. } => {}
                }
                app.flush();
            });
        }
    }

    /// Live Kalshi lead: the Polymarket entry, then (from its fill) the Kalshi hedge.
    fn dispatch_kg(self: &Arc<Self>, a: Action) {
        let Some(kx) = self.kg_exec.clone() else { return };
        let app = self.clone();
        tokio::spawn(async move {
            match a {
                Action::KgEnter { id, asset, token, limit, shares, ask } => {
                    let r = kx.enter(&token, limit, shares, ask).await;
                    tracing::warn!(id, asset, shares = r.shares, usd = r.usd, error = ?r.error, "kg_live_ack");
                    let next = {
                        let mut e = app.engine.lock();
                        e.on_kg_live(id, r, now_ns());
                        e.take_kg_actions()
                    };
                    app.flush();
                    app.dispatch(next);
                }
                Action::KgExit { id, asset, token, shares, ticks, floor, retry_ms } => {
                    let r = kx.sell(&token, shares, ticks, floor, retry_ms).await;
                    tracing::warn!(id, asset, sold = r.shares, usd = r.usd, tries = r.tries, error = ?r.error,
                                   note = ?r.note, held_after = ?r.held_after, "kg_exit_ack");
                    app.engine.lock().on_kg_exit(id, r, now_ns());
                    app.flush();
                }
                Action::KgHedge { id, ticker, bid, yes_price, count } => {
                    let Some(kalshi) = kx.kalshi.as_ref() else { return };
                    let cid = format!("eg-{id}-{}", now_ns() / 1_000_000);
                    let f = kalshi.ioc(&ticker, bid, yes_price, count, &cid).await;
                    tracing::warn!(id, ticker, got = f.got, error = ?f.error, ack_us = f.ack_us, "kg_hedge_ack");
                    app.engine.lock().on_kg_hedge(id, bid, count, f, now_ns());
                    app.flush();
                }
                _ => {}
            }
        });
    }

    async fn discover(&self, assets: &[String]) {
        let now = now_ns() / NS;
        let open = now - now.rem_euclid(WINDOW_S);
        for asset in assets {
            for o in [open, open + WINDOW_S] {
                let known = {
                    let e = self.engine.lock();
                    let Some(i) = e.asset_index(asset) else { continue };
                    e.has_window(i, o)
                };
                if known {
                    continue;
                }
                match self.discovery.poly_market(asset, o).await {
                    Ok(Some(m)) => match window_info(asset, o, &m) {
                        Ok(w) => {
                            if let Some(kx) = self.kg_exec.clone() {
                                let tokens = [w.up_token.clone(), w.down_token.clone()];
                                tokio::spawn(async move {
                                    for t in tokens {
                                        match kx.warm(&t).await {
                                            Ok(d) => tracing::info!(token = %t, sign_ms = d.as_secs_f64() * 1e3, "kg_warm"),
                                            Err(e) => tracing::warn!(token = %t, error = %format!("{e:#}"), "kg_warm"),
                                        }
                                    }
                                });
                            }
                            self.engine.lock().set_window(w, now_ns())
                        }
                        Err(e) => tracing::warn!(error = %e, "eg_window_parse"),
                    },
                    Ok(None) => {}
                    Err(e) => tracing::warn!(asset, open = o, error = %e, "eg_discovery"),
                }
            }
        }
        // The Kalshi market on each window (series KX<ASSET>15M, closing at the same instant).
        if self.kalshi.lock().is_some() {
            let missing = self.engine.lock().missing_kalshi(now);
            for (asset, o) in missing {
                match self.discovery.kalshi_market(&asset, o).await {
                    Ok(Some(m)) => {
                        if let Some(t) = m.get("ticker").and_then(Value::as_str) {
                            self.engine.lock().set_kalshi_ticker(&asset, o, t, now_ns());
                        }
                    }
                    Ok(None) => {}
                    Err(e) => tracing::warn!(asset, open = o, error = %e, "eg_kalshi_discovery"),
                }
            }
        }
    }

    async fn resolve(self: &Arc<Self>) {
        let due = self.engine.lock().to_resolve(now_ns() / NS);
        for w in due.into_iter().take(30) {
            let win = Window {
                asset: w.asset.clone(),
                open_unix: w.open,
                kalshi_ticker: w.kalshi_ticker.clone().unwrap_or_default(),
                yes_token: w.up_token.clone(),
                no_token: w.down_token.clone(),
                condition_id: w.condition_id.clone(),
                fee_rate: w.fee_rate,
                fee_exponent: w.fee_exponent,
            };
            match self.discovery.poly_outcome(&win).await {
                Ok(Some(outcome)) => {
                    // Kalshi's result on the same window, for the hedge study's Kalshi leg.
                    let kalshi = if win.kalshi_ticker.is_empty() {
                        None
                    } else {
                        self.discovery.kalshi_outcome(&win).await.ok().flatten()
                    };
                    let acts = self.engine.lock().on_resolved(&w.asset, w.open, outcome, kalshi, now_ns());
                    self.dispatch(acts);
                }
                Ok(None) => {}
                Err(e) => tracing::warn!(asset = w.asset, open = w.open, error = %e, "eg_outcome"),
            }
        }
        self.flush();
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    // Both rustls providers are compiled in through the dependencies: pick one.
    let _ = rustls::crypto::ring::default_provider().install_default();
    let args = Args::parse();
    let cfg = Config::load(args.env.as_deref())?;
    std::fs::create_dir_all(&cfg.state_dir)?;
    match args.cmd.unwrap_or(Cmd::Run) {
        Cmd::Check => check(cfg).await,
        Cmd::CheckKalshi => check_kalshi(cfg).await,
        Cmd::CheckKg => check_kg(cfg).await,
        Cmd::Run => run(cfg).await,
    }
}

/// Polymarket's geoblock answer → the country, or why this host may not open
/// positions. `allow` lists countries whose flag is known to cover the website
/// only (Ireland: blocked on polymarket.com, while the CLOB API trades from
/// AWS/Azure Dublin; verified live 2026-10/11).
fn geoblock_verdict(v: &Value, allow: &[String]) -> anyhow::Result<String> {
    let country = v.get("country").and_then(Value::as_str).unwrap_or("?").to_owned();
    let flagged = |k: &str| v.get(k).and_then(Value::as_bool) == Some(true);
    let any = flagged("blocked") || flagged("closeOnly") || flagged("close_only");
    anyhow::ensure!(
        !any || allow.iter().any(|a| a.eq_ignore_ascii_case(&country)),
        "Polymarket does not allow opening positions from this host ({country}): {v}"
    );
    Ok(if any { format!("{country} (website flag, API allowed by PK_EG_GEO_ALLOW)") } else { country })
}

/// Orders only where Polymarket allows them from this host, failing closed.
/// France, the UK, the US and others are blocked or close-only; plain paper never asks.
async fn geoblock_ok(allow: &[String]) -> anyhow::Result<String> {
    let v: Value = reqwest::Client::builder()
        .user_agent(pk_feeds::discovery::USER_AGENT)
        .timeout(Duration::from_secs(10))
        .build()?
        .get("https://polymarket.com/api/geoblock")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    geoblock_verdict(&v, allow)
}

/// An order-path record (`OrderTiming`) as a journal body.
fn timing_body(t: &pk_exec::OrderTiming) -> Value {
    let mut v = serde_json::to_value(t).unwrap_or(Value::Null);
    if let Some(m) = v.as_object_mut() {
        m.remove("type");
        m.remove("t_ns");
    }
    v
}

/// Sim: one probe (post-only far under the bid, then its cancel), journaled as
/// `eg_probe`; returns the post's round trip (decision → ack minus signing), µs.
async fn probe_round(app: &App, sim: &SimExec, token: &str) -> Option<u64> {
    match sim.probe_once(token).await {
        Ok(out) => {
            let mut rtt = None;
            let mut e = app.engine.lock();
            let t = now_ns();
            if let Some(r) = &out.refused {
                e.note(t, "eg_probe", serde_json::json!({"refused": r.to_string(), "token": token}));
            }
            for rec in &out.records {
                if rec.kind == pk_exec::clob::Kind::Post && rec.ok {
                    rtt = Some(rec.decision_to_ack_us.saturating_sub(rec.sign_us));
                }
                let mut b = timing_body(rec);
                b["rtt_us"] = rtt.filter(|_| rec.kind == pk_exec::clob::Kind::Post).into();
                e.note(t, "eg_probe", b);
            }
            if out.filled {
                tracing::error!(token, "probe order FILLED: probes halted");
                e.note(t, "eg_probe_fill", serde_json::json!({"token": token}));
            }
            rtt
        }
        Err(err) => {
            app.engine.lock().note(now_ns(), "eg_probe", serde_json::json!({"error": format!("{err:#}"), "token": token}));
            None
        }
    }
}

async fn check(cfg: Config) -> anyhow::Result<()> {
    anyhow::ensure!(
        cfg.mode == Mode::Live || cfg.exec == ExecMode::Sim,
        "check is for live (PK_EG_MODE=live, PK_EG_LIVE_CONFIRM=yes) or sim (PK_EG_EXEC=sim) settings"
    );
    println!("geoblock: allowed from {}", geoblock_ok(&cfg.geo_allow).await?);
    if cfg.mode == Mode::Live {
        let exec = Exec::connect(&cfg).await?;
        println!("authenticated; cash {:.2} pUSD; nothing was sent", exec.cash().await?);
        return Ok(());
    }
    let sim = SimExec::connect(&cfg).await?;
    println!("authenticated; cash {:.2} pUSD", sim.cash().await?);
    // A live BTC window's tokens, to sign against and probe.
    let discovery = Discovery::new(&cfg.gamma_url, &cfg.kalshi_rest_url);
    let now = now_ns() / NS;
    let open = now - now.rem_euclid(WINDOW_S);
    let m = discovery.poly_market("BTC", open).await?.ok_or_else(|| anyhow::anyhow!("no BTC window at {open}"))?;
    let w = window_info("BTC", open, &m)?;
    for _ in 0..3 {
        println!("signed one FAK buy (not sent) in {} µs", sim.sign_only(&w.up_token, 0.5, 5.0).await?);
    }
    for tok in [&w.up_token, &w.down_token] {
        let top = sim.clob.top(tok).await?;
        let bid = top.best_bid.map(|b| b.to_string()).unwrap_or_default();
        match pk_exec::probe::probe_spec(tok, &top, &sim.probe.limits, 0) {
            Ok(spec) => {
                println!("probe on {} (bid {bid}): post-only BUY {} @ {}", &tok[..12], spec.size, spec.price);
                let out = sim.probe.run_once(tok, &top, std::time::Instant::now(), pk_exec::Trigger::Cadence).await;
                for r in &out.records {
                    println!("  {:?} ok={} status={} ack {} µs (sign {} µs) {}", r.kind, r.ok, r.status,
                             r.decision_to_ack_us, r.sign_us, r.error.clone().unwrap_or_default());
                }
                anyhow::ensure!(!out.filled, "the probe FILLED: stop and look");
                println!("open orders now: {}", sim.clob.open_orders().await?.len());
                return Ok(());
            }
            Err(r) => println!("no probe on {} (bid {bid}): {r}", &tok[..12]),
        }
    }
    println!("no side qualified for a probe now (both refused); signing worked");
    Ok(())
}

async fn check_kg(cfg: Config) -> anyhow::Result<()> {
    anyhow::ensure!(cfg.kg.live, "check-kg is for PK_EG_KG_LIVE=yes settings");
    println!("geoblock: allowed from {}", geoblock_ok(&cfg.geo_allow).await?);
    let kx = KgExec::connect(&cfg).await?;
    let cash = kx.cash().await?;
    println!("Polymarket: authenticated; cash {cash:.2} pUSD");
    println!(
        "kg: hedge {}, live exit {} at {} ms ({} ticks under the bid, floor entry − {:.2}), coins {:?}, size {} ≤ ${:.2}/trade, open ≤ ${:.2}, day loss ${:.2}",
        cfg.kg.hedge, cfg.kg.live_exit, cfg.kg.exit_ms, cfg.kg.exit_ticks, cfg.kg.exit_max_loss,
        cfg.kg.assets, cfg.kg.size, cfg.kg.trade_usd, cfg.kg.max_open_cost_usd, cfg.kg.day_loss_usd
    );
    anyhow::ensure!(cash >= cfg.kg.trade_usd, "cash {cash:.2} is under PK_EG_KG_TRADE_USD");
    if cfg.kg.direct_sign {
        // The direct signer against the SDK on this window's BTC tokens: signed
        // here, never sent.
        let discovery = Discovery::new(&cfg.gamma_url, &cfg.kalshi_rest_url);
        let now = now_ns() / NS;
        let open = now - now.rem_euclid(WINDOW_S);
        let m = discovery.poly_market("BTC", open).await?.ok_or_else(|| anyhow::anyhow!("no BTC window at {open}"))?;
        let w = window_info("BTC", open, &m)?;
        for token in [&w.up_token, &w.down_token] {
            let warm = kx.warm(token).await?;
            anyhow::ensure!(kx.clob.signer.is_warm(token), "{token}: the direct signer failed its parity check (see the log)");
            let spec = pk_exec::OrderSpec {
                token: token.clone(),
                side: pk_exec::Side::Buy,
                price: rust_decimal::Decimal::new(50, 2),
                size: rust_decimal::Decimal::new(5, 0),
                tif: pk_exec::Tif::Fak,
                post_only: false,
            };
            let sdk = kx.clob.signer.sdk_sign(&spec).await?.sign_time;
            let direct = kx.clob.signer.sign_now(&spec).ok_or_else(|| anyhow::anyhow!("not warm"))??.sign_time;
            println!("direct signer: {}… parity OK (warm {warm:?}); a FAK signs in {direct:?} direct vs {sdk:?} SDK", &token[..12]);
        }
    }
    Ok(())
}

async fn check_kalshi(cfg: Config) -> anyhow::Result<()> {
    anyhow::ensure!(cfg.kg.live, "check-kalshi is for PK_EG_KG_LIVE=yes settings");
    println!("geoblock: allowed from {}", geoblock_ok(&cfg.geo_allow).await?);
    anyhow::ensure!(cfg.kg.hedge, "check-kalshi checks the hedge's key: PK_EG_KG_HEDGE=no needs none");
    let kx = KgExec::connect(&cfg).await?;
    let kalshi = kx.kalshi.as_ref().ok_or_else(|| anyhow::anyhow!("no Kalshi trader"))?;
    println!("Polymarket: authenticated; cash {:.2} pUSD", kx.cash().await?);
    println!("Kalshi: balance ${:.2}", kalshi.balance().await?);
    // A live BTC window's Kalshi market; an IOC YES bid at 1¢ cannot fill while the YES ask is ≥ 5¢.
    let discovery = Discovery::new(&cfg.gamma_url, &cfg.kalshi_rest_url);
    let now = now_ns() / NS;
    let open = now - now.rem_euclid(WINDOW_S);
    let m = discovery.kalshi_market("BTC", open).await?.ok_or_else(|| anyhow::anyhow!("no Kalshi BTC market for the window at {open}"))?;
    let ticker = m.get("ticker").and_then(Value::as_str).ok_or_else(|| anyhow::anyhow!("no ticker in {m}"))?.to_owned();
    let px = |k: &str| match m.get(k) {
        Some(Value::String(s)) => s.parse::<f64>().ok(),
        Some(v) => v.as_f64(),
        None => None,
    };
    let yes_ask = px("yes_ask_dollars").or_else(|| px("yes_ask").map(|c| c / 100.0));
    anyhow::ensure!(yes_ask.is_some_and(|a| a >= 0.05), "{ticker}: YES ask {yes_ask:?} is under 5¢ (or unknown): a 1¢ bid could fill, retry later");
    let f = kalshi.ioc(&ticker, true, 0.01, 1.0, &format!("eg-check-{now}")).await;
    println!("IOC YES bid 1 @ 0.01 on {ticker}: got {} fee {:.4} ack {} µs error {:?}", f.got, f.fee, f.ack_us, f.error);
    anyhow::ensure!(f.error.is_none(), "the Kalshi order was refused");
    Ok(())
}

async fn run(cfg: Config) -> anyhow::Result<()> {
    let state_path = cfg.state_dir.join("state.json");
    let persisted = load_state(&state_path)?;
    let exec = if cfg.mode == Mode::Live {
        let country = geoblock_ok(&cfg.geo_allow).await?;
        tracing::info!(country, "geoblock: allowed");
        let e = Arc::new(Exec::connect(&cfg).await?);
        tracing::warn!(cash = ?e.cash().await.ok(), "pk-endgame LIVE: real orders");
        Some(e)
    } else {
        tracing::info!("pk-endgame paper: decisions and fills are simulated, nothing is sent");
        None
    };
    // Sim: the real wallet signs every decision's order (never sent) and probes
    // that cannot fill time the order path; paper fills land at that arrival.
    let sim = if cfg.exec == ExecMode::Sim {
        let country = geoblock_ok(&cfg.geo_allow).await?;
        let s = Arc::new(SimExec::connect(&cfg).await?);
        tracing::warn!(country, cash = ?s.cash().await.ok(), hold_ms = cfg.taker_hold_ms,
                       "pk-endgame SIM: orders signed, probes sent (post-only, cancelled), nothing can fill");
        Some(s)
    } else {
        None
    };
    // Live Kalshi lead: real entries and hedges (everything else stays paper).
    let kg_exec = if cfg.kg.live {
        let country = geoblock_ok(&cfg.geo_allow).await?;
        let k = Arc::new(KgExec::connect(&cfg).await?);
        let pm = k.cash().await?;
        let ks = match k.kalshi.as_ref() {
            Some(kalshi) => Some(kalshi.balance().await?),
            None => None,
        };
        let how = if cfg.kg.live_exit {
            "pk-endgame kg LIVE: real Polymarket entries, sold into the bids at the exit (unhedged)"
        } else if cfg.kg.hedge {
            "pk-endgame kg LIVE: real Polymarket entries, hedged on Kalshi, held to settlement"
        } else {
            "pk-endgame kg LIVE: real Polymarket entries, unhedged, held to settlement"
        };
        tracing::warn!(country, pm_cash = pm, kalshi_cash = ?ks, trade_usd = cfg.kg.trade_usd, exit_ms = cfg.kg.exit_ms,
                       assets = ?cfg.kg.assets, max_open = cfg.kg.max_open_cost_usd, day_loss = cfg.kg.day_loss_usd,
                       size = cfg.kg.size, "{how}");
        anyhow::ensure!(pm >= cfg.kg.trade_usd, "kg live needs at least PK_EG_KG_TRADE_USD on Polymarket ({pm:.2})");
        if let Some(ks) = ks {
            anyhow::ensure!(ks >= cfg.kg.trade_usd, "kg live hedging needs at least PK_EG_KG_TRADE_USD on Kalshi ({ks:.2})");
        }
        Some(k)
    } else {
        None
    };
    let (sign_tx, sign_rx) = tokio::sync::mpsc::unbounded_channel::<SignReq>();
    let (rec_tx, rec_rx) = std::sync::mpsc::channel::<Vec<Value>>();
    let app = Arc::new(App {
        engine: Mutex::new(Engine::new(cfg.clone(), persisted)),
        journal: Mutex::new(JsonlDaily::new(cfg.state_dir.join("journal"))),
        exec,
        kg_exec,
        sign_tx: sim.as_ref().map(|_| sign_tx),
        discovery: Discovery::new(&cfg.gamma_url, &cfg.kalshi_rest_url),
        summary: Mutex::new(Summary::load(&cfg.state_dir.join("journal"), &cfg.epoch)),
        started_ns: now_ns(),
        state_path,
        poly: Mutex::new(None),
        kalshi: Mutex::new(None),
        spot: Mutex::new(Vec::new()),
        rec_tx,
        state_dirty: std::sync::atomic::AtomicBool::new(false),
    });
    {
        let a = app.clone();
        std::thread::Builder::new().name("eg-writer".into()).spawn(move || a.writer(rec_rx))?;
    }
    if let Some(addr) = cfg.ui_addr {
        let a = app.clone();
        let token = cfg.ui_token.clone();
        tokio::spawn(async move {
            if let Err(e) = web::serve(addr, token, Arc::new(move || a.snapshot())).await {
                tracing::error!(error = %e, "eg_ui_failed");
            }
        });
    }

    // Socket frames go to one applier task: Kalshi's on their own queue,
    // drained first.
    let (ftx, frx) = tokio::sync::mpsc::unbounded_channel::<Frame>();
    let (ktx, krx) = tokio::sync::mpsc::unbounded_channel::<Frame>();
    // PK_EG_HOT_CORE: the applier (and so the kg entries it dispatches) and
    // the Kalshi feed on their own pinned thread; else the shared runtime.
    let hot = match cfg.hot_core {
        Some(core) => Some(hot::HotThread::start(core, cfg.hot_spin)?),
        None => None,
    };
    match &hot {
        Some(h) => drop(h.handle.spawn(app.clone().apply_frames(frx, krx))),
        None => drop(tokio::spawn(app.clone().apply_frames(frx, krx))),
    }
    // Polymarket books.
    let tx = ftx.clone();
    let poly = spawn_feed(
        cfg.poly_ws_url.clone(),
        FeedKind::Poly { shard: None, silence: Some(Duration::from_secs(30)) },
        Arc::new(move |venue, text| {
            let _ = tx.send(Frame::Poly(venue, text, now_ns()));
        }),
    );
    *app.poly.lock() = Some(poly.clone());
    // Spot: Coinbase and Binance best bid/ask, the model's price (epoch 4).
    let mut spot_feeds: Vec<FeedHandle> = Vec::new();
    if cfg.spot {
        for (venue, url, kind, ids) in [
            ("cb", cfg.coinbase_ws_url.clone(), FeedKind::Coinbase,
             cfg.assets.iter().map(|a| format!("{a}-USD")).collect::<std::collections::BTreeSet<_>>()),
            ("bn", cfg.binance_ws_url.clone(), FeedKind::Binance { futures: false },
             cfg.assets.iter().map(|a| format!("{}usdt@bookTicker", a.to_lowercase())).collect()),
            // Kraken v2 ticker (bbo), public: no keys. Coins it does not list are skipped.
            ("kr", cfg.kraken_ws_url.clone(), FeedKind::Kraken,
             if cfg.kraken {
                 cfg.assets.iter().filter_map(|a| pk_feeds::ws::kraken_symbol(a).map(str::to_owned)).collect()
             } else {
                 std::collections::BTreeSet::new()
             }),
        ] {
            if ids.is_empty() {
                continue;
            }
            let tx = ftx.clone();
            let h = spawn_feed(
                url,
                kind,
                Arc::new(move |_venue, text| {
                    let _ = tx.send(Frame::Spot(venue, text, now_ns()));
                }),
            );
            h.set_wanted(ids);
            spot_feeds.push(h);
        }
        tracing::info!(kraken = cfg.kraken, "spot feeds on (the model's price)");
    }
    *app.spot.lock() = spot_feeds;
    // Kalshi order books (read-only), when a key is configured.
    if let (Some(id), Some(path)) = (&cfg.kalshi_key_id, &cfg.kalshi_key_path) {
        let pem = std::fs::read_to_string(path)
            .map_err(|e| anyhow::anyhow!("KALSHI_PRIVATE_KEY_PATH {}: {e}", path.display()))?;
        let signer = Arc::new(KalshiSigner::from_pem(id, &pem)?);
        let tx = ktx.clone();
        // On the hot thread when there is one: spawn_feed spawns on the entered runtime.
        let _hot = hot.as_ref().map(|h| h.handle.enter());
        let feed = spawn_feed(
            cfg.kalshi_ws_url.clone(),
            FeedKind::Kalshi { signer },
            Arc::new(move |venue, text| {
                let _ = tx.send(Frame::Kalshi(venue, text, now_ns()));
            }),
        );
        *app.kalshi.lock() = Some(feed);
        tracing::info!("kalshi feed on");
    } else {
        tracing::warn!("no Kalshi key: the Kalshi filter cannot pass (PK_EG_KALSHI_FILTER=no to run without it)");
    }
    // Discovery, every 15 s.
    let a = app.clone();
    let assets = cfg.assets.clone();
    tokio::spawn(async move {
        loop {
            a.discover(&assets).await;
            let (wanted, wanted_k) = {
                let e = a.engine.lock();
                (e.wanted_tokens(now_ns() / NS), e.wanted_kalshi(now_ns() / NS))
            };
            poly.set_wanted(wanted);
            if let Some(k) = a.kalshi.lock().as_ref() {
                k.set_wanted(wanted_k);
            }
            a.flush();
            tokio::time::sleep(Duration::from_secs(15)).await;
        }
    });
    // Resolutions, every 15 s; redemption retries every 5 min.
    let a = app.clone();
    tokio::spawn(async move {
        let mut n = 0u64;
        loop {
            tokio::time::sleep(Duration::from_secs(15)).await;
            a.resolve().await;
            n += 1;
            if n.is_multiple_of(20) {
                let due = a.engine.lock().redeem_due();
                a.dispatch(due.into_iter().map(|condition_id| Action::Redeem { condition_id }).collect());
            }
        }
    });

    // Paper fills and exits at their own times, not the 100 ms clock's (5 ms resolution).
    {
        let a = app.clone();
        tokio::spawn(async move {
            let mut step = tokio::time::interval(Duration::from_millis(5));
            step.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                step.tick().await;
                let t = now_ns();
                let ran = {
                    let mut e = a.engine.lock();
                    let due = e.next_due_ns().is_some_and(|d| d <= t);
                    if due {
                        e.fills_due(t);
                    }
                    due
                };
                if ran {
                    a.flush();
                }
            }
        });
    }
    if let Some(sim) = sim.clone() {
        // Signing: every decision's order, timed; the running median is the sim's sign time.
        let a = app.clone();
        let s = sim.clone();
        let mut rx = sign_rx;
        tokio::spawn(async move {
            // The first signature on a token waits for the SDK to fetch its market data (tick,
            // neg-risk: 50-100 ms). Each window's tokens are warmed at discovery ("warm"
            // requests, signed in their own task so they never delay a decision); a decision
            // on a token not yet warm is journaled `cold` and kept out of the estimate.
            let mut est = pk_exec::LatencyEstimator::new(2.0, 200, 3);
            let warm: Arc<Mutex<std::collections::HashSet<String>>> = Arc::default();
            while let Some(r) = rx.recv().await {
                if r.strat == "warm" {
                    let (a, s, warm) = (a.clone(), s.clone(), warm.clone());
                    tokio::spawn(async move {
                        let res = s.sign_only(&r.token, r.limit, r.shares).await;
                        let v = match res {
                            Ok(us) => {
                                warm.lock().insert(r.token.clone());
                                serde_json::json!({"token": r.token, "sign_us": us})
                            }
                            Err(err) => serde_json::json!({"token": r.token, "error": format!("{err:#}")}),
                        };
                        a.engine.lock().note(now_ns(), "eg_warm", v);
                    });
                    continue;
                }
                let cold = !warm.lock().contains(&r.token);
                let res = s.sign_only(&r.token, r.limit, r.shares).await;
                if res.is_ok() {
                    warm.lock().insert(r.token.clone());
                }
                let t = now_ns();
                let mut e = a.engine.lock();
                match res {
                    Ok(us) => {
                        if !cold {
                            est.record(us);
                            let now = est.current();
                            if now.source == "measured" {
                                e.set_sim_latency(Some((now.ms, now.n)), None);
                            }
                        }
                        e.note(t, "eg_sign", serde_json::json!({"strat": r.strat, "id": r.id, "sign_us": us, "cold": cold,
                                                                "limit": r.limit, "shares": r.shares}));
                    }
                    Err(err) => e.note(t, "eg_sign", serde_json::json!({"strat": r.strat, "id": r.id, "error": format!("{err:#}")})),
                }
            }
        });
        // Probes: one every PK_EG_PROBE_EVERY_S on the cheapest qualifying live book.
        if cfg.probe_every_s > 0 {
            let a = app.clone();
            let (every, back, max_usd) = (cfg.probe_every_s, cfg.probe_back_ticks, cfg.probe_max_usd);
            tokio::spawn(async move {
                let mut est = pk_exec::LatencyEstimator::new(25.0, 200, 5);
                loop {
                    tokio::time::sleep(Duration::from_secs(every)).await;
                    if sim.probe.halted() {
                        continue;
                    }
                    let token = a.engine.lock().probe_token(now_ns(), back, max_usd);
                    let Some(token) = token else { continue };
                    if let Some(rtt) = probe_round(&a, &sim, &token).await {
                        est.record(rtt);
                        let now = est.current();
                        if now.source == "measured" {
                            a.engine.lock().set_sim_latency(None, Some((now.ms, now.n)));
                        }
                    }
                    a.flush();
                }
            });
        }
        // The geoblock answer, every 10 minutes (journaled; a block shows on the page).
        let a = app.clone();
        let allow = cfg.geo_allow.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(600)).await;
                let v = match geoblock_ok(&allow).await {
                    Ok(c) => serde_json::json!({"ok": true, "country": c}),
                    Err(e) => serde_json::json!({"ok": false, "error": format!("{e:#}")}),
                };
                a.engine.lock().note(now_ns(), "eg_geoblock", v);
            }
        });
    } else {
        drop(sign_rx);
    }

    // The clock: entries, paper fills, kill and ack files, status.
    let kill = cfg.kill_file.clone();
    let ack = cfg.state_dir.join("ACK");
    let mut step = tokio::time::interval(Duration::from_millis(100));
    step.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_status = 0i64;
    let shutdown = tokio::signal::ctrl_c();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            _ = &mut shutdown => break,
            _ = step.tick() => {}
        }
        let t = now_ns();
        let actions = {
            let mut e = app.engine.lock();
            e.set_kill(kill.exists(), t);
            if ack.exists() {
                e.ack(t);
                let _ = std::fs::remove_file(&ack);
            }
            e.tick(t)
        };
        app.dispatch(actions);
        if t - last_status >= 60 * NS {
            last_status = t;
            let mut e = app.engine.lock();
            e.prune(t / NS);
            e.status(t);
            drop(e);
            tracing::info!("eg_alive");
        }
        app.flush();
    }
    tracing::info!("stopping");
    // Inline, not through the writer: the process is about to end.
    let records = app.engine.lock().take_records();
    app.write_records(&records);
    save_state(&app.state_path, &app.engine.lock().p);
    // Give the writer a moment for batches already sent.
    std::thread::sleep(Duration::from_millis(200));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geoblock_allows_only_the_listed_website_flags() {
        let allow = vec!["IE".to_string()];
        let ie = serde_json::json!({"blocked": true, "ip": "x", "country": "IE", "region": "L"});
        assert!(geoblock_verdict(&ie, &allow).unwrap().starts_with("IE"));
        for c in ["US", "FR", "GB"] {
            let v = serde_json::json!({"blocked": true, "country": c});
            assert!(geoblock_verdict(&v, &allow).is_err(), "{c}");
        }
        let close = serde_json::json!({"blocked": false, "closeOnly": true, "country": "DE"});
        assert!(geoblock_verdict(&close, &allow).is_err());
        assert!(geoblock_verdict(&ie, &[]).is_err());
        assert_eq!(geoblock_verdict(&serde_json::json!({"blocked": false, "country": "PT"}), &allow).unwrap(), "PT");
    }
}
