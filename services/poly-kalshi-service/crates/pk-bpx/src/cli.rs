// netprobe ported from crates/pk-cli/src/netprobe.rs @ 3fb590e (warm HTTP/2 GETs, p50/p99/max,
// JSON out), extended with DNS, TCP connect, cold HTTPS, WebSocket handshake and CDN headers.
//! One-shot commands: `netprobe`, `preflight`, `probe-orders`, `cancel-all`, `flatten`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use reqwest::Method;
use serde_json::{Value, json};

use crate::app::{resolve_fees, signer, validate_markets};
use crate::bpx::instruments::Instrument;
use crate::bpx::rest::{BpxRest, CACHE_HEADERS, order_params};
use crate::bpx::sign::CancelId;
use crate::bpx::types::parse_order_update;
use crate::config::Config;
use crate::net::warm::{WarmConfig, WarmHttp};
use crate::types::{Lane, NewOrder, Side, Tif, jnum};

fn pct(mut v: Vec<f64>) -> Value {
    if v.is_empty() {
        return json!({"n": 0});
    }
    v.sort_by(f64::total_cmp);
    let at = |q: f64| (v[((v.len() - 1) as f64 * q) as usize] * 100.0).round() / 100.0;
    json!({"n": v.len(), "min": at(0.0), "p50": at(0.5), "p90": at(0.9), "p99": at(0.99), "max": at(1.0)})
}

fn stamp() -> String {
    chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string()
}

fn hostname() -> String {
    std::process::Command::new("hostname")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default()
}

/// Azure / AWS instance metadata (location, zone, size), if reachable.
async fn cloud_metadata() -> Value {
    let http =
        reqwest::Client::builder().timeout(Duration::from_millis(800)).no_proxy().build().unwrap_or_default();
    if let Ok(r) = http
        .get("http://169.254.169.254/metadata/instance/compute?api-version=2021-02-01")
        .header("Metadata", "true")
        .send()
        .await
        && let Ok(v) = r.json::<Value>().await
    {
        return json!({"cloud": "azure", "location": v.get("location"), "zone": v.get("zone"), "vm_size": v.get("vmSize"),
                      "platform_fault_domain": v.get("platformFaultDomain")});
    }
    if let Ok(r) =
        http.get("http://169.254.169.254/latest/meta-data/placement/availability-zone-id").send().await
        && let Ok(t) = r.text().await
    {
        return json!({"cloud": "aws", "az_id": t});
    }
    Value::Null
}

// ------------------------------------------------------------------ netprobe

#[derive(clap::Args, Debug)]
pub struct NetprobeArgs {
    #[arg(long, default_value_t = 60.0)]
    pub minutes: f64,
    #[arg(long, default_value_t = 1.0)]
    pub every: f64,
    /// Cold checks (DNS, TCP, TLS, WS handshake) every this many seconds.
    #[arg(long, default_value_t = 60.0)]
    pub cold_every: f64,
    #[arg(long, default_value = "research/data/bpx-netprobe")]
    pub out: PathBuf,
}

async fn cold(host: &str, port: u16, https_path: Option<&str>) -> Value {
    let t0 = Instant::now();
    let addrs: Vec<std::net::SocketAddr> = match tokio::net::lookup_host((host, port)).await {
        Ok(a) => a.collect(),
        Err(e) => return json!({"host": host, "dns_error": e.to_string()}),
    };
    let dns_ms = t0.elapsed().as_secs_f64() * 1e3;
    let mut tcp_ms = None;
    if let Some(a) = addrs.first() {
        let t = Instant::now();
        if tokio::time::timeout(Duration::from_secs(3), tokio::net::TcpStream::connect(a))
            .await
            .is_ok_and(|r| r.is_ok())
        {
            tcp_ms = Some(t.elapsed().as_secs_f64() * 1e3);
        }
    }
    let mut https = Value::Null;
    if let Some(p) = https_path {
        let client = reqwest::Client::builder().timeout(Duration::from_secs(5)).build().unwrap_or_default();
        let t = Instant::now();
        if let Ok(r) = client.get(format!("https://{host}{p}")).send().await {
            let headers: BTreeMap<String, String> = CACHE_HEADERS
                .iter()
                .filter_map(|h| {
                    r.headers().get(*h).and_then(|v| v.to_str().ok()).map(|v| ((*h).to_owned(), v.to_owned()))
                })
                .collect();
            https = json!({"status": r.status().as_u16(), "cold_ms": t.elapsed().as_secs_f64() * 1e3, "headers": headers});
        }
    }
    json!({"host": host, "addrs": addrs.iter().map(ToString::to_string).collect::<Vec<_>>(), "dns_ms": dns_ms, "tcp_connect_ms": tcp_ms, "https": https})
}

async fn ws_handshake(url: &str) -> Option<f64> {
    let t = Instant::now();
    let r = tokio::time::timeout(Duration::from_secs(5), tokio_tungstenite::connect_async(url))
        .await
        .ok()?
        .ok()?;
    let ms = t.elapsed().as_secs_f64() * 1e3;
    let mut ws = r.0;
    let _ = ws.close(None).await;
    Some(ms)
}

pub async fn netprobe(cfg: &Config, args: NetprobeArgs) -> anyhow::Result<()> {
    let start = stamp();
    let bpx = url::Url::parse(&cfg.bpx_api_url)?;
    let bin = url::Url::parse(&cfg.binance_rest_url)?;
    let targets: Vec<(&str, url::Url, Vec<&str>)> = vec![
        ("backpack", bpx.clone(), vec!["/api/v1/status", "/api/v1/ping", "/api/v1/time"]),
        ("binance", bin.clone(), vec!["/api/v3/ping", "/api/v3/time"]),
    ];
    let mut conns = Vec::new();
    for (name, base, paths) in &targets {
        let mut c = WarmConfig::new(base.clone());
        c.warm_path = paths[0].to_owned();
        conns.push((*name, WarmHttp::connect(c).await?, paths.clone()));
    }
    let mut rtt: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    let mut errors: BTreeMap<String, u64> = BTreeMap::new();
    let mut headers: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut header_changes: BTreeMap<String, u64> = BTreeMap::new();
    let mut colds = Vec::new();
    let mut ws_ms: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
    let end = Instant::now() + Duration::from_secs_f64(args.minutes * 60.0);
    let mut tick = tokio::time::interval(Duration::from_secs_f64(args.every));
    let mut last_cold = Instant::now() - Duration::from_secs(3600);
    let bpx_ws_host =
        url::Url::parse(&cfg.bpx_ws_url)?.host_str().unwrap_or("ws.backpack.exchange").to_owned();
    while Instant::now() < end {
        tick.tick().await;
        for (name, http, paths) in &conns {
            for p in paths {
                let key = format!("{name}{p}");
                let t0 = Instant::now();
                match http.send(Method::GET, p, &[], None).await {
                    Ok(r) if r.status().is_success() => {
                        let h: BTreeMap<String, String> = CACHE_HEADERS
                            .iter()
                            .filter(|h| **h != "cf-ray")
                            .filter_map(|h| {
                                r.headers()
                                    .get(*h)
                                    .and_then(|v| v.to_str().ok())
                                    .map(|v| ((*h).to_owned(), v.to_owned()))
                            })
                            .collect();
                        let ray = r.headers().get("cf-ray").and_then(|v| v.to_str().ok()).map(str::to_owned);
                        if r.bytes().await.is_ok() {
                            rtt.entry(key.clone()).or_default().push(t0.elapsed().as_secs_f64() * 1e3);
                        }
                        let mut h = h;
                        if let Some(ray) = ray {
                            // The suffix is the edge (colo) code, e.g. NRT.
                            h.insert("cf-ray-colo".into(), ray.rsplit('-').next().unwrap_or("").to_owned());
                        }
                        if headers.get(&key).is_some_and(|old| {
                            old.get("age") != h.get("age")
                                || old.get("cf-cache-status") != h.get("cf-cache-status")
                        }) {
                            *header_changes.entry(key.clone()).or_default() += 1;
                        }
                        headers.insert(key, h);
                    }
                    _ => *errors.entry(key).or_default() += 1,
                }
            }
        }
        if last_cold.elapsed().as_secs_f64() >= args.cold_every {
            last_cold = Instant::now();
            let t = chrono::Utc::now().to_rfc3339();
            colds.push(json!({
                "t": t,
                "backpack_api": cold(bpx.host_str().unwrap_or_default(), 443, Some("/api/v1/status")).await,
                "backpack_ws": cold(&bpx_ws_host, 443, None).await,
                "binance_api": cold(bin.host_str().unwrap_or_default(), 443, Some("/api/v3/ping")).await,
                "binance_ws": cold("stream.binance.com", 9443, None).await,
            }));
            if let Some(ms) = ws_handshake(&cfg.bpx_ws_url).await {
                ws_ms.entry("backpack").or_default().push(ms);
            }
            if let Some(ms) = ws_handshake("wss://stream.binance.com:9443/ws/btcusdt@bookTicker").await {
                ws_ms.entry("binance").or_default().push(ms);
            }
        }
    }
    let result = json!({
        "start": start,
        "host": hostname(),
        "cloud": cloud_metadata().await,
        "minutes": args.minutes,
        "method": "HTTP/2 GET on a warm pinned connection (set up before the first sample); not ICMP",
        "rtt_ms": rtt.into_iter().map(|(k, v)| (k, pct(v))).collect::<BTreeMap<_, _>>(),
        "errors": errors,
        "cache_headers_last": headers,
        "cache_header_changes": header_changes,
        "ws_handshake_ms": ws_ms.into_iter().map(|(k, v)| (k, pct(v))).collect::<BTreeMap<_, _>>(),
        "cold": colds,
        "connections": conns.iter().map(|(n, h, _)| (n.to_string(), serde_json::to_value(h.stats()).unwrap_or_default())).collect::<BTreeMap<_, _>>(),
        "g0": {"backpack_warm_p50_le_10": null, "note": "read rtt_ms.backpack/api/v1/status p50/p99 against G0 (≤ 10 / ≤ 40 ms)"},
    });
    std::fs::create_dir_all(&args.out)?;
    let path = args.out.join(format!("netprobe_{start}.json"));
    std::fs::write(&path, serde_json::to_vec_pretty(&result)?)?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    eprintln!("wrote {}", path.display());
    Ok(())
}

// ------------------------------------------------------------------ preflight

pub async fn preflight(cfg: &Config) -> anyhow::Result<()> {
    let mut checks: Vec<(String, bool, Value)> = Vec::new();
    let mut add = |name: &str, ok: bool, v: Value| checks.push((name.to_owned(), ok, v));
    add(
        "config",
        true,
        json!({"mode": cfg.mode.as_str(), "fingerprint": cfg.fingerprint, "symbols": cfg.map.symbols,
        "profile": cfg.profile_file.as_ref().map(|p| p.display().to_string()), "taker_live": cfg.taker_live}),
    );
    match pk_venue_core::service::chrony_offset_ms() {
        Ok(o) => add("clock", o <= 100, json!({"chrony_offset_ms": o})),
        Err(e) => add(
            "clock",
            !cfg!(target_os = "linux"),
            json!({"error": pk_venue_core::service::public_error(&e)}),
        ),
    }
    let signer = match signer(cfg) {
        Ok(s) => {
            add("keys", true, json!({"present": s.is_some(), "verifying_key_matches": s.is_some()}));
            s
        }
        Err(e) => {
            add("keys", false, json!({"error": e.to_string()}));
            None
        }
    };
    let rest =
        BpxRest::connect(&cfg.bpx_api_url, "/api/v1/markets", signer.clone(), cfg.order_window_ms).await?;
    // Warm path: status code and whether a CDN caches it.
    for p in ["/api/v1/status", "/api/v1/ping", "/api/v1/time"] {
        match rest.get_public(p).await {
            Ok(r) => add(
                &format!("route {p}"),
                r.ok(),
                json!({"status": r.status, "latency_ms": r.latency_us as f64 / 1e3,
                "headers": r.cache_headers, "body": r.body.chars().take(120).collect::<String>()}),
            ),
            Err(e) => add(&format!("route {p}"), false, json!({"error": e.to_string()})),
        }
    }
    if let Ok(r) = rest.get_public("/api/v1/time").await
        && let Ok(server) = r.body.trim().trim_matches('"').parse::<i64>()
    {
        let skew = server - crate::bpx::rest::now_ms();
        add(
            "server_time_skew",
            skew.abs() < 1_000,
            json!({"server_minus_local_ms": skew, "note": "includes one-way latency"}),
        );
    }
    let markets = rest.markets().await;
    match &markets {
        Ok(m) => {
            let ok = validate_markets(cfg, m);
            let ours: Vec<&crate::bpx::types::MarketInfo> =
                m.iter().filter(|x| cfg.map.symbols.iter().any(|s| s.bpx == x.symbol)).collect();
            add(
                "markets",
                ok.is_ok(),
                json!({"error": ok.err().map(|e| e.to_string()), "instruments": ours}),
            );
        }
        Err(e) => add("markets", false, json!({"error": e.to_string()})),
    }
    for s in &cfg.map.symbols {
        match rest.depth(&s.bpx).await {
            Ok((d, _)) => add(
                &format!("depth {}", s.bpx),
                !d.bids.is_empty() && !d.asks.is_empty(),
                json!({"last_update_id": d.last_update_id, "levels": [d.bids.len(), d.asks.len()], "best": [d.bids.first().map(|l| l.px), d.asks.first().map(|l| l.px)]}),
            ),
            Err(e) => add(&format!("depth {}", s.bpx), false, json!({"error": e.to_string()})),
        }
    }
    // Binance symbols.
    let http = reqwest::Client::builder().timeout(Duration::from_secs(10)).build()?;
    let mut syms: Vec<String> = cfg
        .map
        .symbols
        .iter()
        .flat_map(|s| std::iter::once(s.binance.clone()).chain(s.binance_check.clone()))
        .collect();
    syms.push(cfg.map.conversion.clone());
    let list = serde_json::to_string(&syms)?;
    match http
        .get(format!("{}/api/v3/exchangeInfo", cfg.binance_rest_url))
        .query(&[("symbols", list.as_str())])
        .send()
        .await
    {
        Ok(r) => {
            let v: Value = r.json().await.unwrap_or_default();
            let status: BTreeMap<String, String> = v
                .get("symbols")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|s| {
                            Some((
                                s.get("symbol")?.as_str()?.to_owned(),
                                s.get("status")?.as_str()?.to_owned(),
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let ok = syms.iter().all(|s| status.get(s).is_some_and(|x| x == "TRADING"));
            add("binance_symbols", ok, json!(status));
        }
        Err(e) => add("binance_symbols", false, json!({"error": e.to_string()})),
    }
    if signer.is_some() {
        let (m, t, src, account) = resolve_fees(cfg, Some(&rest)).await;
        add(
            "account",
            account.is_some(),
            json!({"fee_fields": account.as_ref().map(crate::bpx::types::fee_fields), "maker_bps": m, "taker_bps": t, "fee_source": src}),
        );
        match rest.balances().await {
            Ok(b) => add("balances", true, json!(b)),
            Err(e) => add("balances", false, json!({"error": e.to_string()})),
        }
        match rest.open_orders(None).await {
            Ok(o) => {
                let foreign =
                    o.iter().filter(|x| x.client_id.and_then(Lane::from_client_id).is_none()).count();
                add(
                    "open_orders",
                    foreign == 0 || cfg.allow_foreign_orders,
                    json!({"count": o.len(), "without_lane_tag": foreign}),
                );
            }
            Err(e) => add("open_orders", false, json!({"error": e.to_string()})),
        }
        match rest.fills(None, 5).await {
            Ok(f) => add("fills_history", true, json!({"recent": f.len()})),
            Err(e) => add("fills_history", false, json!({"error": e.to_string()})),
        }
        add(
            "withdrawal_permission",
            true,
            json!({"status": "unknown", "note": "[VERIFY] in the Backpack key UI that this key cannot withdraw; preflight never calls a withdrawal route"}),
        );
    }
    let failed: Vec<&str> = checks.iter().filter(|(_, ok, _)| !ok).map(|(n, _, _)| n.as_str()).collect();
    let out = json!({
        "t": chrono::Utc::now().to_rfc3339(),
        "host": hostname(),
        "cloud": cloud_metadata().await,
        "ok": failed.is_empty(),
        "failed": failed,
        "checks": checks.iter().map(|(n, ok, v)| json!({"check": n, "ok": ok, "detail": v})).collect::<Vec<_>>(),
    });
    std::fs::create_dir_all(&cfg.state_dir)?;
    let path = cfg.state_dir.join(format!("preflight_{}.json", stamp()));
    std::fs::write(&path, serde_json::to_vec_pretty(&out)?)?;
    println!("{}", serde_json::to_string_pretty(&out)?);
    eprintln!("wrote {}", path.display());
    anyhow::ensure!(failed.is_empty(), "preflight failed: {failed:?}");
    Ok(())
}

// ------------------------------------------------------------------ probe-orders

#[derive(clap::Args, Debug)]
pub struct ProbeArgs {
    /// Required: these are real orders on the real account.
    #[arg(long)]
    pub confirm: bool,
    #[arg(long, default_value_t = 20)]
    pub n: u32,
    /// Default: the first configured symbol.
    #[arg(long)]
    pub symbol: Option<String>,
    #[arg(long, default_value = "research/data/bpx-probe")]
    pub out: PathBuf,
}

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn wait_event(
    ws: &mut Ws,
    client_id: u32,
    event: &str,
    samples: &mut BTreeMap<String, Value>,
    ms: u64,
) -> Option<Instant> {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
    loop {
        let msg = tokio::time::timeout_at(deadline, ws.next()).await.ok()??.ok()?;
        let text = match msg {
            tokio_tungstenite::tungstenite::Message::Text(t) => t.as_str().to_owned(),
            _ => continue,
        };
        let at = Instant::now();
        let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };
        let Some(d) = v.get("data") else { continue };
        if let Some(e) = d.get("e").and_then(Value::as_str) {
            samples.entry(e.to_owned()).or_insert_with(|| d.clone());
        }
        if let Some(u) = parse_order_update(d)
            && u.client_id == Some(client_id)
            && u.event.eq_ignore_ascii_case(event)
        {
            return Some(at);
        }
    }
}

pub async fn probe_orders(cfg: &Config, args: ProbeArgs) -> anyhow::Result<()> {
    anyhow::ensure!(args.confirm, "probe-orders places real orders: pass --confirm");
    let signer =
        signer(cfg)?.ok_or_else(|| anyhow::anyhow!("probe-orders needs BPX_API_KEY and BPX_API_SECRET"))?;
    let symbol = args.symbol.clone().unwrap_or_else(|| cfg.map.symbols[0].bpx.clone());
    let rest =
        BpxRest::connect(&cfg.bpx_api_url, &cfg.bpx_warm_path, Some(signer.clone()), cfg.order_window_ms)
            .await?;
    rest.http.spawn_maintenance();
    let market = rest
        .markets()
        .await?
        .into_iter()
        .find(|m| m.symbol == symbol)
        .ok_or_else(|| anyhow::anyhow!("{symbol} not listed"))?;
    let inst = Instrument::from_market(&market)?;
    // Private stream first, so no event is missed.
    let (mut ws, _) = tokio_tungstenite::connect_async(&cfg.bpx_ws_url).await?;
    let ts = crate::bpx::rest::now_ms();
    let sub = json!({"method": "SUBSCRIBE", "params": ["account.orderUpdate"], "signature": signer.ws_signature(ts, 5000), "id": 1});
    ws.send(tokio_tungstenite::tungstenite::Message::text(sub.to_string())).await?;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let mut counter = crate::app::read_counter(&cfg.state_dir);
    let mut samples: BTreeMap<String, Value> = BTreeMap::new();
    let (mut rest_ack, mut ws_ack, mut rest_cancel, mut ws_cancel) = (vec![], vec![], vec![], vec![]);
    let mut errors = Vec::new();
    for i in 0..args.n {
        let (depth, _) = rest.depth(&symbol).await?;
        let best = depth.bids.iter().map(|l| l.px).fold(f64::NAN, f64::max);
        anyhow::ensure!(best.is_finite() && best > 0.0, "no bid on {symbol}");
        let px = inst.bid_px(best * 0.95).ok_or_else(|| anyhow::anyhow!("price off grid"))?;
        let qty = inst
            .qty(inst.min_qty.to_string().parse::<f64>().unwrap_or(0.0))
            .ok_or_else(|| anyhow::anyhow!("min qty"))?;
        counter = (counter + 1) & 0x0FFF_FFFF;
        let client_id = ((Lane::Probe as u32) << 28) | counter;
        let o = NewOrder {
            client_id,
            symbol: 0,
            side: Side::Bid,
            px,
            qty,
            post_only: true,
            tif: Tif::Gtc,
            lane: Lane::Probe,
        };
        let t0 = Instant::now();
        let resp = rest.place(&order_params(&o, &symbol)).await;
        let order_id = match resp {
            Ok(r) if r.ok() => {
                rest_ack.push(t0.elapsed().as_secs_f64() * 1e3);
                r.json().ok().and_then(|v| v.get("id").and_then(crate::types::jstr))
            }
            Ok(r) => {
                errors.push(json!({"i": i, "stage": "place", "status": r.status, "body": r.body.chars().take(200).collect::<String>()}));
                None
            }
            Err(e) => {
                errors.push(json!({"i": i, "stage": "place", "error": e.to_string()}));
                None
            }
        };
        if let Some(at) = wait_event(&mut ws, client_id, "orderAccepted", &mut samples, 2_000).await {
            ws_ack.push(at.duration_since(t0).as_secs_f64() * 1e3);
        }
        let t1 = Instant::now();
        let id = order_id.clone().map_or(CancelId::Client(client_id), CancelId::Order);
        match rest.cancel(&symbol, &id).await {
            Ok(r) if r.status == 200 || r.status == 202 => rest_cancel.push(t1.elapsed().as_secs_f64() * 1e3),
            Ok(r) => errors.push(json!({"i": i, "stage": "cancel", "status": r.status, "body": r.body.chars().take(200).collect::<String>()})),
            Err(e) => errors.push(json!({"i": i, "stage": "cancel", "error": e.to_string()})),
        }
        if let Some(at) = wait_event(&mut ws, client_id, "orderCancelled", &mut samples, 2_000).await {
            ws_cancel.push(at.duration_since(t1).as_secs_f64() * 1e3);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    crate::app::write_counter(&cfg.state_dir, counter);
    let _ = rest.cancel_all(Some(&symbol)).await;
    let left = rest.open_orders(Some(&symbol)).await.map(|v| v.len()).unwrap_or(usize::MAX);
    let out = json!({
        "t": chrono::Utc::now().to_rfc3339(),
        "host": hostname(),
        "symbol": symbol,
        "n": args.n,
        "send_to_rest_ack_ms": pct(rest_ack),
        "send_to_ws_accepted_ms": pct(ws_ack),
        "cancel_to_rest_ms": pct(rest_cancel),
        "cancel_to_ws_cancelled_ms": pct(ws_cancel),
        "errors": errors,
        "open_orders_after": left,
        "ws_event_samples": samples,
        "verify": "check ws_event_samples for enum casing (o, X, R) and record it in VERIFIED.md",
    });
    std::fs::create_dir_all(&args.out)?;
    let path = args.out.join(format!("probe_{}.json", stamp()));
    std::fs::write(&path, serde_json::to_vec_pretty(&out)?)?;
    println!("{}", serde_json::to_string_pretty(&out)?);
    eprintln!("wrote {}", path.display());
    Ok(())
}

// ------------------------------------------------------------------ cancel-all and flatten

pub async fn cancel_all(cfg: &Config, confirm: bool) -> anyhow::Result<()> {
    anyhow::ensure!(confirm, "cancel-all acts on the real account: pass --confirm");
    let signer = signer(cfg)?.ok_or_else(|| anyhow::anyhow!("cancel-all needs keys"))?;
    let rest =
        BpxRest::connect(&cfg.bpx_api_url, "/api/v1/markets", Some(signer), cfg.order_window_ms).await?;
    let mut results = BTreeMap::new();
    for s in &cfg.map.symbols {
        let r = rest.cancel_all(Some(&s.bpx)).await;
        results.insert(s.bpx.clone(), r.map(|r| r.status).map_err(|e| e.to_string()));
    }
    let t0 = Instant::now();
    let mut left = usize::MAX;
    while t0.elapsed() < Duration::from_secs(10) {
        left = rest
            .open_orders(None)
            .await?
            .into_iter()
            .filter(|o| cfg.map.symbols.iter().any(|s| s.bpx == o.symbol))
            .count();
        if left == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    println!("{}", json!({"cancel_all": results, "open_orders_left": left}));
    anyhow::ensure!(left == 0, "{left} orders still open");
    Ok(())
}

#[derive(clap::Args, Debug)]
pub struct FlattenArgs {
    #[arg(long)]
    pub confirm: bool,
    #[arg(long, default_value_t = 20.0)]
    pub max_slip_bps: f64,
}

async fn binance_mid(http: &reqwest::Client, base: &str, symbol: &str) -> anyhow::Result<f64> {
    let v: Value = http
        .get(format!("{base}/api/v3/ticker/bookTicker"))
        .query(&[("symbol", symbol)])
        .send()
        .await?
        .json()
        .await?;
    let b = v.get("bidPrice").and_then(jnum).ok_or_else(|| anyhow::anyhow!("no bid"))?;
    let a = v.get("askPrice").and_then(jnum).ok_or_else(|| anyhow::anyhow!("no ask"))?;
    Ok((a + b) / 2.0)
}

/// Move each asset back to its target base (`PK_BPX_TARGET_BASE_<A>`) with IOC
/// orders priced at F ∓ the slippage cap; never crosses beyond it.
pub async fn flatten(cfg: &Config, args: FlattenArgs) -> anyhow::Result<()> {
    anyhow::ensure!(args.confirm, "flatten trades on the real account: pass --confirm");
    let signer = signer(cfg)?.ok_or_else(|| anyhow::anyhow!("flatten needs keys"))?;
    let rest = Arc::new(
        BpxRest::connect(&cfg.bpx_api_url, "/api/v1/markets", Some(signer), cfg.order_window_ms).await?,
    );
    let http = reqwest::Client::builder().timeout(Duration::from_secs(5)).build()?;
    let markets = rest.markets().await?;
    let mut counter = crate::app::read_counter(&cfg.state_dir);
    let mut report = BTreeMap::new();
    for s in &cfg.map.symbols {
        let target = cfg.asset_cfg(&s.asset).target_base.ok_or_else(|| {
            anyhow::anyhow!("PK_BPX_TARGET_BASE_{} is not set: flatten needs a target", s.asset)
        })?;
        let inst = Instrument::from_market(
            markets
                .iter()
                .find(|m| m.symbol == s.bpx)
                .ok_or_else(|| anyhow::anyhow!("{} not listed", s.bpx))?,
        )?;
        let _ = rest.cancel_all(Some(&s.bpx)).await;
        let mut sent = 0;
        for _ in 0..20 {
            let bal = rest.balances().await?;
            let q = bal.get(&s.asset).map_or(0.0, |b| b.total()) - target;
            let f = binance_mid(&http, &cfg.binance_rest_url, &s.binance).await?
                / binance_mid(&http, &cfg.binance_rest_url, &cfg.map.conversion).await?;
            let qty = inst.qty(q.abs().min(cfg.params.unwind_chunk_usd / f));
            let Some(qty) = qty else {
                report.insert(s.bpx.clone(), json!({"remaining_base": q, "orders": sent}));
                break;
            };
            let slip = args.max_slip_bps / 1e4;
            let (side, px) = if q > 0.0 {
                (Side::Ask, inst.ask_px(f * (1.0 - slip)))
            } else {
                (Side::Bid, inst.bid_px(f * (1.0 + slip)))
            };
            let Some(px) = px else { break };
            counter = (counter + 1) & 0x0FFF_FFFF;
            let o = NewOrder {
                client_id: ((Lane::Unwind as u32) << 28) | counter,
                symbol: 0,
                side,
                px,
                qty,
                post_only: false,
                tif: Tif::Ioc,
                lane: Lane::Unwind,
            };
            let r = rest.place(&order_params(&o, &s.bpx)).await;
            sent += 1;
            if !r.as_ref().is_ok_and(|r| r.ok()) {
                report.insert(s.bpx.clone(), json!({"remaining_base": q, "orders": sent, "error": r.map(|r| r.body).unwrap_or_else(|e| e.to_string())}));
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
            report.insert(s.bpx.clone(), json!({"remaining_base": q, "orders": sent}));
        }
    }
    crate::app::write_counter(&cfg.state_dir, counter);
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}
