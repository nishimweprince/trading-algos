// Kill-file loop, clock loop and SIGTERM handling ported from crates/pk-hip4/src/main.rs @ 3fb590e.
//! `pk-bpx run`: wire feeds, the engine thread, the gateway, reconcile, the
//! recorder and the API together.
//!
//! Live start (spec §10.3): config checks → clock → markets and symbol map →
//! account fee tier and balances → cancel our open orders and wait until none
//! are left → private stream → public feeds → `start` record → quoting.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossbeam_channel::{RecvTimeoutError, TrySendError};
use parking_lot::{Mutex, RwLock};
use pk_svc::alerts::{Alerts, Notifier};
use pk_venue_core::{Series, VenueMode, atomic_write};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::api::{self, ApiState, Published};
use crate::bpx::budget::{Budget, Class};
use crate::bpx::rest::BpxRest;
use crate::bpx::sign::BpxSigner;
use crate::bpx::types::{MarketInfo, account_spot_fees_bps, parse_depth};
use crate::config::Config;
use crate::engine::{Engine, EngineInit};
use crate::feeds::{BinanceProto, BookTable, BpxPrivateProto, BpxPublicProto, snapshot_line, tick_line};
use crate::gateway::Gateway;
use crate::journal::{FileSink, Sink as _};
use crate::net::ws::{self, Sink};
use crate::types::{BookId, Command, ControlMsg, Envelope, Event, ReconcileSnapshot, Stamp, Venue};

pub const QUEUE: usize = 65_536;

pub fn read_counter(state_dir: &Path) -> u32 {
    let saved = std::fs::read(state_dir.join("client_id.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v.get("counter").and_then(Value::as_u64))
        .unwrap_or(0) as u32;
    // A crash may have used up to 1,000 ids past the last save.
    (saved.wrapping_add(10_000)) & 0x0FFF_FFFF
}

pub fn write_counter(state_dir: &Path, counter: u32) {
    let _ =
        atomic_write(&state_dir.join("client_id.json"), json!({"counter": counter}).to_string().as_bytes());
}

fn read_ledger(state_dir: &Path, mode: VenueMode) -> Option<crate::engine::ledger::Ledger> {
    let v: Value = serde_json::from_slice(&std::fs::read(state_dir.join("ledger.json")).ok()?).ok()?;
    if v.get("mode")?.as_str()? != mode.as_str() {
        return None;
    }
    serde_json::from_value(v.get("ledger")?.clone()).ok()
}

fn touch(path: &Path) {
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path);
    if let Ok(f) = f {
        let _ = f.set_modified(std::time::SystemTime::now());
    }
}

pub fn make_sink(tx: crossbeam_channel::Sender<Envelope>, overflow: Arc<AtomicBool>) -> Sink {
    Arc::new(move |env: Envelope| match tx.try_send(env) {
        Ok(()) => true,
        Err(TrySendError::Full(_)) => {
            overflow.store(true, Ordering::Relaxed);
            false
        }
        Err(TrySendError::Disconnected(_)) => false,
    })
}

/// Fees: config wins, then the account (if keys), then Tier 1.
pub async fn resolve_fees(cfg: &Config, rest: Option<&BpxRest>) -> (f64, f64, String, Option<Value>) {
    let mut account = None;
    if let Some(r) = rest.filter(|r| r.signer().is_some()) {
        account = r.account().await.ok();
    }
    if let (Some(m), Some(t)) = (cfg.params.fee_maker_bps, cfg.params.fee_taker_bps) {
        return (m, t, "config".into(), account);
    }
    if let Some((m, t)) = account.as_ref().and_then(account_spot_fees_bps) {
        return (
            cfg.params.fee_maker_bps.unwrap_or(m),
            cfg.params.fee_taker_bps.unwrap_or(t),
            "account".into(),
            account,
        );
    }
    (
        cfg.params.fee_maker_bps.unwrap_or(8.0),
        cfg.params.fee_taker_bps.unwrap_or(10.0),
        "default_tier1".into(),
        account,
    )
}

/// Every configured symbol must be an open USDC spot market.
pub fn validate_markets(cfg: &Config, markets: &[MarketInfo]) -> anyhow::Result<()> {
    for s in &cfg.map.symbols {
        let m = markets
            .iter()
            .find(|m| m.symbol == s.bpx)
            .ok_or_else(|| anyhow::anyhow!("{} not in /api/v1/markets", s.bpx))?;
        anyhow::ensure!(
            m.market_type.eq_ignore_ascii_case("SPOT"),
            "{} is {}, not SPOT",
            s.bpx,
            m.market_type
        );
        anyhow::ensure!(m.state.eq_ignore_ascii_case("Open"), "{} order book is {}", s.bpx, m.state);
    }
    Ok(())
}

pub fn signer(cfg: &Config) -> anyhow::Result<Option<Arc<BpxSigner>>> {
    let (Some(key), Some(secret)) = (&cfg.bpx_key, &cfg.bpx_secret) else { return Ok(None) };
    let s = BpxSigner::from_seed_b64(secret)?;
    anyhow::ensure!(s.matches(key), "BPX_API_KEY is not the public key of BPX_API_SECRET");
    Ok(Some(Arc::new(s)))
}

async fn fetch_snapshot(
    book: BookId,
    table: &BookTable,
    bpx: &BpxRest,
    http: &reqwest::Client,
    binance_rest: &str,
) -> anyhow::Result<Event> {
    let m = table.meta(book);
    let snap = match m.venue {
        Venue::Bpx => bpx.depth(&m.symbol).await?.0,
        Venue::Binance => {
            let url = format!("{binance_rest}/api/v3/depth?symbol={}&limit=1000", m.symbol);
            let v: Value = http
                .get(url)
                .timeout(Duration::from_secs(5))
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            parse_depth(&v)?
        }
    };
    Ok(Event::BookSnapshot {
        book,
        last_update_id: snap.last_update_id,
        bids: snap.bids,
        asks: snap.asks,
        recv: Stamp::now(),
    })
}

struct Persist {
    dir: PathBuf,
    mode: VenueMode,
    last_counter: u32,
    last_ledger_ms: i64,
}

impl Persist {
    fn tick(&mut self, e: &mut Engine, now: i64, force: bool) {
        let c = e.orders.counter();
        if force || c.wrapping_sub(self.last_counter) >= 1_000 {
            write_counter(&self.dir, c);
            self.last_counter = c;
        }
        if force
            || (e.ledger_dirty && now - self.last_ledger_ms >= 1_000)
            || now - self.last_ledger_ms >= 10_000
        {
            let body = json!({"mode": self.mode.as_str(), "ledger": e.ledger});
            let _ = atomic_write(&self.dir.join("ledger.json"), body.to_string().as_bytes());
            e.ledger_dirty = false;
            self.last_ledger_ms = now;
        }
    }
}

/// Open orders on our symbols that carry no lane tag in their client id: another
/// process trades this account. A live start refuses unless explicitly allowed.
pub fn foreign_orders(cfg: &Config, open: &[crate::types::OpenOrder]) -> usize {
    open.iter()
        .filter(|o| cfg.map.symbols.iter().any(|s| s.bpx == o.symbol))
        .filter(|o| o.client_id.and_then(crate::types::Lane::from_client_id).is_none())
        .count()
}

pub async fn run(cfg: Config) -> anyhow::Result<()> {
    anyhow::ensure!(cfg.enabled, "PK_BPX_ENABLED=no");
    std::fs::create_dir_all(&cfg.state_dir)?;
    let cfg = Arc::new(cfg);
    let live = cfg.mode == VenueMode::Live;
    let signer = signer(&cfg)?;
    anyhow::ensure!(!live || signer.is_some(), "live needs keys");

    // ---- clock gate
    match pk_venue_core::service::chrony_offset_ms() {
        Ok(o) if o > 100 => anyhow::bail!("clock offset {o} ms > 100 ms"),
        Err(e) if cfg!(target_os = "linux") => {
            anyhow::bail!("chrony check failed: {}", pk_venue_core::service::public_error(&e))
        }
        _ => {}
    }

    // ---- REST, markets, fees, balances
    let rest = Arc::new(
        BpxRest::connect(&cfg.bpx_api_url, &cfg.bpx_warm_path, signer.clone(), cfg.order_window_ms).await?,
    );
    rest.http.spawn_maintenance();
    let markets = rest.markets().await?;
    validate_markets(&cfg, &markets)?;
    let (maker_bps, taker_bps, fee_source, account) = resolve_fees(&cfg, Some(&rest)).await;
    let mut balances = None;
    if signer.is_some() {
        balances = rest.balances().await.ok();
    }

    let table = Arc::new(BookTable::from_config(&cfg));
    let (tx, rx) = crossbeam_channel::bounded::<Envelope>(QUEUE);
    let overflow = Arc::new(AtomicBool::new(false));
    let sink = make_sink(tx.clone(), overflow.clone());
    let push = |msg: ControlMsg| api::control(&sink, msg);

    push(ControlMsg::Instruments { markets: markets.clone() });
    push(ControlMsg::Fees { maker_bps, taker_bps, source: fee_source.clone() });

    if live {
        let open = rest.open_orders(None).await?;
        let foreign = foreign_orders(&cfg, &open);
        anyhow::ensure!(
            foreign == 0 || cfg.allow_foreign_orders,
            "{foreign} open order(s) without our lane tags: another process trades this account (PK_BPX_ALLOW_FOREIGN_ORDERS=yes to override)"
        );
        for s in &cfg.map.symbols {
            let _ = rest.cancel_all(Some(&s.bpx)).await;
        }
        let t0 = Instant::now();
        loop {
            let left = rest
                .open_orders(None)
                .await?
                .into_iter()
                .filter(|o| cfg.map.symbols.iter().any(|s| s.bpx == o.symbol))
                .count();
            if left == 0 {
                break;
            }
            if t0.elapsed() > Duration::from_secs(10) {
                push(ControlMsg::Kill { reason: format!("{left} orders left after start cancel-all") });
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        let b = balances.clone().ok_or_else(|| anyhow::anyhow!("live start: balances unavailable"))?;
        push(ControlMsg::StartBalances { balances: b });
        atomic_write(&cfg.state_dir.join("live.flag"), b"live\n")?;
    }

    // ---- engine
    let series = Arc::new(RwLock::new(Series::new(86_400)));
    let mut engine = Engine::new(EngineInit {
        cfg: cfg.clone(),
        client_counter: read_counter(&cfg.state_dir),
        ledger: read_ledger(&cfg.state_dir, cfg.mode),
        risk_path: cfg.state_dir.join("risk.json"),
        series: Some(series.clone()),
    })?;
    if engine.risk.halted() {
        tracing::warn!(reason = ?engine.risk.halt_reason(), "starting halted (persisted latch)");
    }
    if cfg.kill_file.exists() {
        push(ControlMsg::Kill { reason: "kill file present at start".into() });
    }
    let notifier = Notifier::new(cfg.notify.clone());
    let alerts = Alerts::new(Some(notifier), Duration::from_secs(300));
    let start = json!({
        "build_id": pk_svc::build::build_id(),
        "config_hash": cfg.fingerprint,
        "mode": cfg.mode.as_str(),
        "lanes": {"maker": cfg.maker, "taker": cfg.taker, "taker_live": cfg.taker_live},
        "limits": cfg.risk,
        "params": cfg.params,
        "fees": {"maker_bps": maker_bps, "taker_bps": taker_bps, "source": fee_source, "account_fee_fields": account.as_ref().map(crate::bpx::types::fee_fields)},
        "balances": balances,
        "symbols": cfg.map.symbols,
        "instruments": markets.iter().filter(|m| cfg.map.symbols.iter().any(|s| s.bpx == m.symbol)).collect::<Vec<_>>(),
        "verifying_key": signer.as_ref().map(|s| s.verifying_key_b64().to_owned()),
    });
    alerts.send(
        "start",
        "pk-bpx started",
        vec![format!("{} {} fees {maker_bps}/{taker_bps}", cfg.mode.as_str(), cfg.fingerprint)],
        true,
    );

    let recorder = if cfg.record {
        Some(Arc::new(Mutex::new(pk_tape::writer::Recorder::start(
            &cfg.record_dir,
            "bpx",
            5 << 30,
            1 << 16,
        )?)))
    } else {
        None
    };

    // ---- API state
    let api_state = Arc::new(ApiState {
        published: RwLock::new(Published::default()),
        series: series.clone(),
        ready: AtomicBool::new(false),
        sink: sink.clone(),
        kill_file: cfg.kill_file.clone(),
        extra: RwLock::new(Value::Null),
    });

    // ---- gateway, snapshots
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<Command>();
    let gw_budget = Arc::new(Mutex::new(Budget::new(cfg.params.reserved_weight, crate::bpx::rest::now_ms())));
    if live {
        Gateway {
            rest: rest.clone(),
            budget: gw_budget.clone(),
            symbols: cfg.map.symbols.iter().map(|s| s.bpx.clone()).collect(),
            sink: sink.clone(),
        }
        .spawn(cmd_rx);
    }
    let (snap_tx, mut snap_rx) = mpsc::unbounded_channel::<BookId>();
    {
        let (table, rest, sink, binance) =
            (table.clone(), rest.clone(), sink.clone(), cfg.binance_rest_url.clone());
        tokio::spawn(async move {
            let http = reqwest::Client::new();
            while let Some(book) = snap_rx.recv().await {
                match fetch_snapshot(book, &table, &rest, &http, &binance).await {
                    Ok(ev) => {
                        let raw = match &ev {
                            Event::BookSnapshot { book, last_update_id, bids, asks, .. } => {
                                snapshot_line(&table, *book, *last_update_id, bids, asks)
                            }
                            _ => String::new(),
                        };
                        sink(Envelope::from(ev).with_raw('c', raw));
                    }
                    Err(e) => {
                        tracing::warn!(book, error = %pk_venue_core::service::public_error(&e), "snapshot_failed")
                    }
                }
            }
        });
    }

    // ---- engine thread
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    let handle = tokio::runtime::Handle::current();
    let journal = pk_venue_core::service::Journal::open(cfg.state_dir.join("journal"))?;
    {
        let (api_state, recorder, cfg, alerts) =
            (api_state.clone(), recorder.clone(), cfg.clone(), alerts.clone());
        let overflow = overflow.clone();
        let mut persist = Persist {
            dir: cfg.state_dir.clone(),
            mode: cfg.mode,
            last_counter: engine.orders.counter(),
            last_ledger_ms: 0,
        };
        std::thread::Builder::new().name("pk-bpx-engine".into()).spawn(move || {
            let _g = handle.enter();
            let mut journal = FileSink(journal);
            if let Err(e) = journal.record("start", start) {
                tracing::error!(error = %e, "journal start failed");
            }
            let mut local: VecDeque<Envelope> = VecDeque::new();
            let mut last_pub = Instant::now() - Duration::from_secs(1);
            let mut last_beat = Instant::now() - Duration::from_secs(1);
            let mut shutdown_at: Option<Instant> = None;
            let heartbeat = cfg.state_dir.join("heartbeat");
            loop {
                if overflow.swap(false, Ordering::Relaxed) {
                    local.push_back(Envelope::from(Event::Control {
                        msg: ControlMsg::QueueOverflow,
                        recv: Stamp::now(),
                    }));
                }
                let env = match local.pop_front() {
                    Some(e) => Some(e),
                    None => match rx.recv_timeout(Duration::from_millis(50)) {
                        Ok(e) => Some(e),
                        Err(RecvTimeoutError::Timeout) => None,
                        Err(RecvTimeoutError::Disconnected) => break,
                    },
                };
                if let Some(env) = env {
                    if let (Some((c, text)), Some(rec)) = (&env.raw, &recorder) {
                        rec.lock().write(*c, env.event.stamp().recv_ns(), text);
                    }
                    if let Event::Control { msg: ControlMsg::Shutdown, .. } = &env.event {
                        shutdown_at = Some(Instant::now());
                    }
                    engine.handle(env.event);
                    let out = engine.take_out();
                    for (kind, v) in out.journal {
                        if let Err(e) = journal.record(&kind, v) {
                            local.push_back(Envelope::from(Event::Control {
                                msg: ControlMsg::JournalFailed {
                                    error: pk_venue_core::service::public_error(&e),
                                },
                                recv: Stamp::now(),
                            }));
                        }
                    }
                    for c in out.commands {
                        let _ = cmd_tx.send(c);
                    }
                    for b in out.snapshot_requests {
                        let _ = snap_tx.send(b);
                    }
                    for (k, subj, lines, always) in out.alerts {
                        alerts.send(&k, &subj, lines, always);
                    }
                    let now = engine.now;
                    persist.tick(&mut engine, now, false);
                }
                if last_pub.elapsed() >= Duration::from_millis(250) {
                    last_pub = Instant::now();
                    let mut p = api_state.published.write();
                    p.status = engine.status();
                    p.recent = engine.recent();
                    p.leadlag = engine.leadlag_panel();
                    p.markouts = engine.markouts_status();
                    api_state.ready.store(engine.ready(), Ordering::Relaxed);
                }
                if last_beat.elapsed() >= Duration::from_millis(500) {
                    last_beat = Instant::now();
                    touch(&heartbeat);
                }
                if let Some(t) = shutdown_at
                    && (!engine.has_live_orders() || t.elapsed() > Duration::from_secs(10))
                {
                    let left = engine.orders.open_count();
                    let _ = journal
                        .record("stop", json!({"reason": "shutdown", "open_orders_after_cancel": left}));
                    let now = engine.now;
                    persist.tick(&mut engine, now, true);
                    break;
                }
            }
            let _ = done_tx.send(());
        })?;
    }

    // ---- feeds
    let mut feeds = vec![
        ws::spawn(
            BinanceProto {
                table: table.clone(),
                base_url: cfg.binance_ws_url.clone(),
                raw_depth: cfg.raw_depth,
            },
            sink.clone(),
        ),
        ws::spawn(
            BpxPublicProto {
                table: table.clone(),
                url: cfg.bpx_ws_url.clone(),
                symbols: cfg.map.symbols.iter().map(|s| s.bpx.clone()).collect(),
                raw_depth: cfg.raw_depth,
            },
            sink.clone(),
        ),
    ];
    if live && let Some(signer) = signer.clone() {
        let mut streams = vec!["account.orderUpdate".to_owned()];
        if let Some(b) = &cfg.balance_stream {
            streams.push(b.clone());
        }
        feeds.push(ws::spawn(BpxPrivateProto { url: cfg.bpx_ws_url.clone(), signer, streams }, sink.clone()));
    }

    // ---- timers: ticks, kill file, clock, markets, reconcile
    {
        let sink = sink.clone();
        std::thread::Builder::new().name("pk-bpx-tick".into()).spawn(move || {
            loop {
                std::thread::sleep(Duration::from_millis(50));
                let now = Stamp::now();
                if !sink(Envelope::from(Event::Tick { now }).with_raw('c', tick_line(now))) {
                    // queue full: the overflow latch is already set
                }
            }
        })?;
    }
    {
        let (sink, kill_file) = (sink.clone(), cfg.kill_file.clone());
        tokio::spawn(async move {
            let mut sent = false;
            let mut t = tokio::time::interval(Duration::from_millis(250));
            loop {
                t.tick().await;
                let exists = kill_file.exists();
                if exists && !sent {
                    api::control(&sink, ControlMsg::Kill { reason: "kill file".into() });
                }
                sent = exists;
            }
        });
    }
    {
        let sink = sink.clone();
        tokio::spawn(async move {
            let mut t = tokio::time::interval(Duration::from_secs(60));
            loop {
                t.tick().await;
                let msg = match pk_venue_core::service::chrony_offset_ms() {
                    Ok(o) => ControlMsg::Clock { offset_ms: Some(o), error: None },
                    Err(e) if cfg!(target_os = "linux") => ControlMsg::Clock {
                        offset_ms: None,
                        error: Some(pk_venue_core::service::public_error(&e)),
                    },
                    Err(_) => continue,
                };
                api::control(&sink, msg);
            }
        });
    }
    {
        let (sink, rest) = (sink.clone(), rest.clone());
        tokio::spawn(async move {
            let mut t = tokio::time::interval(Duration::from_secs(600));
            t.tick().await;
            loop {
                t.tick().await;
                match rest.markets().await {
                    Ok(m) => {
                        api::control(&sink, ControlMsg::Instruments { markets: m });
                    }
                    Err(e) => {
                        tracing::warn!(error = %pk_venue_core::service::public_error(&e), "markets_refresh_failed")
                    }
                }
            }
        });
    }
    if live {
        let (rsink, rest, budget, cfg) = (sink.clone(), rest.clone(), gw_budget.clone(), cfg.clone());
        tokio::spawn(async move {
            let mut t = tokio::time::interval(Duration::from_secs(15));
            let mut last_fills = Instant::now();
            let mut fills_from = crate::bpx::rest::now_ms() - 60_000;
            loop {
                t.tick().await;
                let now = crate::bpx::rest::now_ms();
                let mut snap = ReconcileSnapshot::default();
                if budget.lock().try_spend(Class::Safety, 1.0, now) {
                    snap.balances = rest.balances().await.ok();
                }
                if budget.lock().try_spend(Class::Safety, 1.0, now) {
                    snap.open_orders = rest.open_orders(None).await.ok().map(|v| {
                        v.into_iter().filter(|o| cfg.map.symbols.iter().any(|s| s.bpx == o.symbol)).collect()
                    });
                }
                if last_fills.elapsed() >= Duration::from_secs(60) && budget.lock().try_history(now) {
                    last_fills = Instant::now();
                    if let Ok(f) = rest.fills(Some(fills_from), 1000).await {
                        if let Some(max) = f.iter().map(|x| x.ts_ms).max() {
                            fills_from = fills_from.max(max - 5_000);
                        }
                        snap.fills = Some(f);
                    }
                }
                rsink(Envelope::from(Event::Reconcile { snap, recv: Stamp::now() }));
            }
        });
        api::control(&sink, ControlMsg::LiveReady);
    }

    // ---- API
    {
        let st = api_state.clone();
        let feeds = feeds.clone();
        let budget = gw_budget.clone();
        let rest = rest.clone();
        let recorder = recorder.clone();
        tokio::spawn(async move {
            let mut t = tokio::time::interval(Duration::from_secs(1));
            loop {
                t.tick().await;
                let f: BTreeMap<&str, Value> = feeds.iter().map(|h| (h.name, h.stats())).collect();
                *st.extra.write() = json!({
                    "feeds": f,
                    "gateway_budget": crate::gateway::budget_status(&budget),
                    "rest": rest.http.stats(),
                    "recorder": recorder.as_ref().map(|r| serde_json::to_value(r.lock().stats()).unwrap_or_default()),
                });
            }
        });
    }
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], cfg.port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(%addr, mode = cfg.mode.as_str(), fingerprint = %cfg.fingerprint, "pk-bpx listening");
    let app = api::router(api_state.clone(), cfg.api_key.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    shutdown_signal().await;
    tracing::info!("shutdown: cancelling all");
    api::control(&sink, ControlMsg::Shutdown);
    let _ = tokio::time::timeout(Duration::from_secs(15), done_rx).await;
    if live {
        // Belt and braces: a direct cancel-all per symbol, then drop the live flag.
        for s in &cfg.map.symbols {
            let _ = rest.cancel_all(Some(&s.bpx)).await;
        }
        let _ = std::fs::remove_file(cfg.state_dir.join("live.flag"));
    }
    if let Some(r) = recorder {
        r.lock().stop();
    }
    alerts.send("stop", "pk-bpx stopped", vec![cfg.mode.as_str().into()], true);
    tokio::time::sleep(Duration::from_millis(300)).await;
    Ok(())
}

pub async fn shutdown_signal() {
    let mut term =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM");
    tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = term.recv() => {} }
}
