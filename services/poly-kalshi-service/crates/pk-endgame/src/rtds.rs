//! Chainlink prices from Polymarket's PolyBolt socket
//! (`wss://ws-live-v2.polymarket.com/ws`). The old public RTDS topic
//! `crypto_prices_chainlink` on `ws-live-data` stopped on 2026-11-30 13:49Z and
//! now answers every subscribe with "Price topics moved to PolyBolt".
//!
//! PolyBolt needs an auth frame first: the CLOB API key set, plus a Chainlink
//! Data Streams key for `provider: chainlink`. Then one batched subscribe of
//! `price.crypto` per symbol (`btcusd`, …). Each subscription gets a snapshot
//! of the last two minutes, then one update per second:
//!
//! ```json
//! {"v":1,"channel":"price.crypto","seq":2,"ts":1788973001000,
//!  "payload":{"symbol":"btcusd","value":64126.0,"full_accuracy_value":"64126.00000000",
//!             "timestamp":1788973001000,"source":"chainlink"}}
//! ```
//!
//! Only `source == "chainlink"` is fed to the model: PolyBolt silently falls
//! back to another provider when it cannot serve the pin, and Polymarket's
//! 15-minute markets settle on Chainlink. Server pings every 25 s (answered by
//! the client library); `seq` gaps and `dropped` counts are kept.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

/// `(asset in upper case, second, price, arrival ns, from a snapshot)`.
/// Snapshot ticks fill history only: they are not news and trigger nothing.
pub type OnTick = Arc<dyn Fn(&str, i64, f64, i64, bool) + Send + Sync>;

/// How PolyBolt is reached and authenticated.
#[derive(Clone, Default)]
pub struct RtdsCfg {
    pub url: String,
    pub assets: Vec<String>,
    /// CLOB API key, secret, passphrase.
    pub clob: Option<(String, String, String)>,
    pub chainlink_key: Option<String>,
}

#[derive(Default)]
pub struct RtdsStats {
    pub connected: AtomicBool,
    pub connects: AtomicU64,
    pub ticks: AtomicU64,
    pub errors: AtomicU64,
    /// Frames PolyBolt dropped for us, and `seq` gaps seen.
    pub dropped: AtomicU64,
    pub seq_gaps: AtomicU64,
    /// Updates refused because another provider served them.
    pub wrong_source: AtomicU64,
    /// Why there are no prices, when known (`chainlink_key_required`, `auth_invalid`, …).
    pub problem: Mutex<Option<String>>,
}

impl RtdsStats {
    pub fn problem(&self) -> Option<String> {
        self.problem.lock().ok().and_then(|p| p.clone())
    }
    fn set_problem(&self, p: Option<String>) {
        if let Ok(mut g) = self.problem.lock() {
            *g = p;
        }
    }
}

pub fn now_ns() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as i64).unwrap_or(0)
}

/// One parsed PolyBolt frame.
#[derive(Debug, PartialEq)]
pub enum Frame {
    /// Price points `(asset, second, price)`; `snapshot` for the subscribe-time history.
    Prices { seq: Option<u64>, dropped: u64, snapshot: bool, source: String, points: Vec<(String, i64, f64)> },
    Authed,
    Subscribed { provider: Option<String> },
    Error { code: String, status: Option<i64> },
    Other,
}

fn num(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

/// `btcusd` → `BTC`.
fn asset_of(sym: &str) -> Option<String> {
    let s = sym.to_lowercase();
    let base = s.strip_suffix("usd")?;
    (!base.is_empty()).then(|| base.to_uppercase())
}

/// The price of a point: `full_accuracy_value` (a decimal string) when present, else `value`.
fn price(p: &Value) -> Option<f64> {
    p.get("full_accuracy_value").and_then(num).or_else(|| p.get("value").and_then(num)).filter(|x| x.is_finite() && *x > 0.0)
}

pub fn parse(text: &str) -> Frame {
    let Ok(v) = serde_json::from_str::<Value>(text) else { return Frame::Other };
    if let Some(op) = v.get("op").and_then(Value::as_str) {
        return match op {
            "authed" => Frame::Authed,
            "subscribed" => Frame::Subscribed { provider: v.get("provider").and_then(Value::as_str).map(str::to_owned) },
            "error" => Frame::Error {
                code: v.get("code").and_then(Value::as_str).unwrap_or("error").to_owned(),
                status: v.get("status").and_then(Value::as_i64),
            },
            _ => Frame::Other,
        };
    }
    if v.get("channel").and_then(Value::as_str) != Some("price.crypto") {
        return Frame::Other;
    }
    let Some(p) = v.get("payload") else { return Frame::Other };
    let Some(asset) = p.get("symbol").and_then(Value::as_str).and_then(asset_of) else { return Frame::Other };
    let source = p.get("source").and_then(Value::as_str).unwrap_or_default().to_lowercase();
    let snapshot = v.get("snapshot").and_then(Value::as_bool).unwrap_or(false);
    let point = |x: &Value| Some((asset.clone(), x.get("timestamp")?.as_i64()?.div_euclid(1_000), price(x)?));
    let points: Vec<(String, i64, f64)> = if snapshot {
        p.get("data").and_then(Value::as_array).map(|d| d.iter().filter_map(point).collect()).unwrap_or_default()
    } else {
        point(p).into_iter().collect()
    };
    Frame::Prices {
        seq: v.get("seq").and_then(Value::as_u64),
        dropped: v.get("dropped").and_then(Value::as_u64).unwrap_or(0),
        snapshot,
        source,
        points,
    }
}

/// The frames sent after connecting: auth (when there are credentials), then one batched subscribe.
pub fn hello(cfg: &RtdsCfg) -> Vec<String> {
    let mut out = Vec::new();
    if let Some((key, secret, pass)) = &cfg.clob {
        let mut auth = json!({"op": "auth", "rid": "a1", "auth": {"apiKey": key, "secret": secret, "passphrase": pass}});
        if let Some(k) = &cfg.chainlink_key {
            auth["chainlink_api_key"] = k.clone().into();
        }
        out.push(auth.to_string());
    }
    let subs: Vec<Value> = cfg
        .assets
        .iter()
        .map(|a| json!({"channel": "price.crypto", "filter": {"symbol": format!("{}usd", a.to_lowercase()), "provider": "chainlink"}}))
        .collect();
    out.push(json!({"op": "subscribe", "rid": "s1", "subscriptions": subs}).to_string());
    out
}

pub fn spawn(cfg: RtdsCfg, on_tick: OnTick) -> Arc<RtdsStats> {
    let stats = Arc::new(RtdsStats::default());
    let st = stats.clone();
    if cfg.clob.is_none() {
        st.set_problem(Some("no POLY_API_KEY/SECRET/PASSPHRASE: PolyBolt needs them".into()));
    } else if cfg.chainlink_key.is_none() {
        st.set_problem(Some("no CHAINLINK_API_KEY: PolyBolt serves Chainlink only with one".into()));
    }
    tokio::spawn(async move {
        let mut backoff = Duration::from_secs(1);
        loop {
            match session(&cfg, &on_tick, &st).await {
                Ok(()) => backoff = Duration::from_secs(1),
                Err(e) => {
                    st.errors.fetch_add(1, Ordering::Relaxed);
                    tracing::warn!(error = %e, "rtds_error");
                }
            }
            st.connected.store(false, Ordering::Relaxed);
            // Full jitter keeps reconnects from bunching (PolyBolt asks for it on 1006/4002).
            let jitter = Duration::from_millis(now_ns().unsigned_abs() % 1_000);
            tokio::time::sleep(backoff + jitter).await;
            // Auth or key problems will not fix themselves quickly: back off further.
            let cap = if st.problem().is_some() { 300 } else { 30 };
            backoff = (backoff * 2).min(Duration::from_secs(cap));
        }
    });
    stats
}

async fn session(cfg: &RtdsCfg, on_tick: &OnTick, st: &RtdsStats) -> Result<(), String> {
    let (mut ws, _) = tokio_tungstenite::connect_async(cfg.url.as_str()).await.map_err(|e| format!("connect: {e}"))?;
    for f in hello(cfg) {
        ws.send(Message::text(f)).await.map_err(|e| format!("hello: {e}"))?;
    }
    st.connected.store(true, Ordering::Relaxed);
    st.connects.fetch_add(1, Ordering::Relaxed);
    tracing::info!(url = cfg.url, auth = cfg.clob.is_some(), chainlink_key = cfg.chainlink_key.is_some(), "rtds_connected");
    let mut check = tokio::time::interval(Duration::from_secs(5));
    let mut last_data = tokio::time::Instant::now();
    let mut last_seq: Option<u64> = None;
    let mut fresh: HashMap<String, tokio::time::Instant> = HashMap::new();
    loop {
        tokio::select! {
            _ = check.tick() => {
                // One update a second per symbol: 15 s of nothing at all is a dead session.
                if last_data.elapsed() > Duration::from_secs(15) {
                    return Err("silent for 15 s".into());
                }
                let quiet: Vec<&String> = fresh.iter().filter(|(_, t)| t.elapsed() > Duration::from_secs(15)).map(|(a, _)| a).collect();
                if !quiet.is_empty() {
                    tracing::warn!(assets = ?quiet, "rtds_symbol_quiet");
                }
            }
            msg = ws.next() => {
                let Some(msg) = msg else { return Err("closed".into()) };
                match msg.map_err(|e| format!("read: {e}"))? {
                    Message::Text(t) => match parse(&t) {
                        Frame::Prices { seq, dropped, snapshot, source, points } => {
                            if let (Some(s), Some(l)) = (seq, last_seq) && s != l + 1 {
                                st.seq_gaps.fetch_add(1, Ordering::Relaxed);
                            }
                            last_seq = seq.or(last_seq);
                            st.dropped.fetch_add(dropped, Ordering::Relaxed);
                            if source != "chainlink" {
                                st.wrong_source.fetch_add(1, Ordering::Relaxed);
                                st.set_problem(Some(format!("PolyBolt served {source}, not chainlink")));
                                continue;
                            }
                            st.set_problem(None);
                            let t = now_ns();
                            for (asset, sec, px) in points {
                                if !snapshot {
                                    last_data = tokio::time::Instant::now();
                                    fresh.insert(asset.clone(), last_data);
                                    st.ticks.fetch_add(1, Ordering::Relaxed);
                                }
                                on_tick(&asset, sec, px, t, snapshot);
                            }
                        }
                        Frame::Authed => tracing::info!("rtds_authed"),
                        Frame::Subscribed { provider } => {
                            if provider.as_deref().is_some_and(|p| p != "chainlink") {
                                st.set_problem(Some(format!("PolyBolt subscribed with provider {provider:?}")));
                            }
                        }
                        Frame::Error { code, status } => {
                            tracing::warn!(code, status, "rtds_server_error");
                            st.set_problem(Some(code.clone()));
                            if matches!(code.as_str(), "auth_invalid" | "auth_required" | "chainlink_key_required" | "auth_unavailable") {
                                return Err(format!("server: {code}"));
                            }
                        }
                        Frame::Other => {}
                    },
                    Message::Close(c) => return Err(format!("close {c:?}")),
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_an_update_with_full_accuracy() {
        let t = r#"{"v":1,"channel":"price.crypto","seq":2,"ts":1788973001000,"payload":{"symbol":"btcusd","value":64126.0,"full_accuracy_value":"64126.12500000","timestamp":1788973001000,"source":"chainlink"}}"#;
        assert_eq!(
            parse(t),
            Frame::Prices {
                seq: Some(2),
                dropped: 0,
                snapshot: false,
                source: "chainlink".into(),
                points: vec![("BTC".into(), 1_788_973_001, 64126.125)]
            }
        );
    }

    #[test]
    fn parses_a_snapshot_and_a_fallback_provider() {
        let t = r#"{"v":1,"channel":"price.crypto","seq":1,"ts":1788973000000,"snapshot":true,"dropped":3,"payload":{"symbol":"ethusd","source":"pyth","data":[{"timestamp":1788972880000,"value":3123.5},{"timestamp":1788972881000,"value":"3125.1"}]}}"#;
        let Frame::Prices { snapshot, source, points, dropped, .. } = parse(t) else { panic!() };
        assert!(snapshot);
        assert_eq!((source.as_str(), dropped), ("pyth", 3));
        assert_eq!(points, vec![("ETH".into(), 1_788_972_880, 3123.5), ("ETH".into(), 1_788_972_881, 3125.1)]);
    }

    #[test]
    fn parses_control_frames_and_ignores_the_rest() {
        assert_eq!(parse(r#"{"op":"authed","rid":"a1"}"#), Frame::Authed);
        assert_eq!(
            parse(r#"{"op":"subscribed","channel":"price.crypto","rid":"s1","provider":"chainlink"}"#),
            Frame::Subscribed { provider: Some("chainlink".into()) }
        );
        assert_eq!(
            parse(r#"{"op":"error","code":"chainlink_key_required","status":4010}"#),
            Frame::Error { code: "chainlink_key_required".into(), status: Some(4010) }
        );
        // The old RTDS answer, and the old topic, are not prices.
        assert_eq!(parse(r#"{"body":{"message":"Price topics moved to PolyBolt"},"statusCode":400}"#), Frame::Other);
        assert_eq!(parse(r#"{"topic":"crypto_prices_chainlink","payload":{"symbol":"btc/usd","timestamp":1,"value":2}}"#), Frame::Other);
        assert_eq!(parse(""), Frame::Other);
    }

    #[test]
    fn hello_authenticates_then_subscribes_every_asset_to_chainlink() {
        let cfg = RtdsCfg {
            url: String::new(),
            assets: vec!["BTC".into(), "HYPE".into()],
            clob: Some(("k".into(), "s".into(), "p".into())),
            chainlink_key: Some("cl".into()),
        };
        let h = hello(&cfg);
        assert_eq!(h.len(), 2);
        let auth: Value = serde_json::from_str(&h[0]).unwrap();
        assert_eq!(auth["op"], "auth");
        assert_eq!(auth["auth"]["apiKey"], "k");
        assert_eq!(auth["chainlink_api_key"], "cl");
        let sub: Value = serde_json::from_str(&h[1]).unwrap();
        assert_eq!(sub["subscriptions"][1]["filter"], json!({"symbol": "hypeusd", "provider": "chainlink"}));
        let anon = hello(&RtdsCfg { assets: vec!["BTC".into()], ..RtdsCfg::default() });
        assert_eq!(anon.len(), 1);
    }
}
