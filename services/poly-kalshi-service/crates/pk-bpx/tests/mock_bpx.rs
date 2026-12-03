//! A mock Backpack REST venue (h2c, like the real client speaks to an http
//! base) that verifies every signed request's Ed25519 signature against the
//! `X-API-Key` and rebuilds the signing string from what actually arrived on
//! the wire. Scenarios run the real `BpxRest` and `Gateway` against it, and the
//! last one closes the loop: live engine → gateway → mock → engine.
//! The key is the fixed test seed; nothing here reaches the network.

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::routing::any;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use parking_lot::Mutex;
use pk_bpx::bpx::budget::Budget;
use pk_bpx::bpx::rest::BpxRest;
use pk_bpx::bpx::sign::{BpxSigner, CancelId};
use pk_bpx::gateway::Gateway;
use pk_bpx::net::ws::Sink;
use pk_bpx::types::{Command, Envelope, Event, GatewayResult, Lane, NewOrder, PlaceOutcome, Side, Tif};
use rust_decimal::Decimal;
use serde_json::{Value, json};

const SEED: [u8; 32] = [7u8; 32];

fn tls() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(pk_svc::tls::install_default_provider);
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
enum Mode {
    #[default]
    Normal,
    RejectPostOnly,
    RateLimit,
    Slow,
}

#[derive(Debug, Clone)]
struct Call {
    method: String,
    path: String,
    instruction: String,
    verified: bool,
}

#[derive(Default)]
struct St {
    mode: Mode,
    calls: Vec<Call>,
    next_id: u64,
    open: Vec<Value>,
}

type Shared = Arc<Mutex<St>>;

fn repr(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        x => x.to_string(),
    }
}

fn sorted_pairs(obj: &serde_json::Map<String, Value>) -> String {
    let m: BTreeMap<&String, String> = obj.iter().map(|(k, v)| (k, repr(v))).collect();
    m.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&")
}

fn instruction(method: &Method, path: &str, batch: bool) -> Option<&'static str> {
    Some(match (method.as_str(), path) {
        ("GET", "/api/v1/capital") => "balanceQuery",
        ("GET", "/api/v1/account") => "accountQuery",
        ("GET", "/api/v1/orders") => "orderQueryAll",
        ("POST", "/api/v1/order") => "orderExecute",
        ("POST", "/api/v1/orders") if batch => "orderExecute",
        ("DELETE", "/api/v1/order") => "orderCancel",
        ("DELETE", "/api/v1/orders") => "orderCancelAll",
        _ => return None,
    })
}

/// Rebuild the signing string from the request as received.
fn signing_string(instr: &str, method: &Method, uri: &Uri, body: &Value, ts: &str, w: &str) -> String {
    let tail = format!("timestamp={ts}&window={w}");
    let part = |obj: &serde_json::Map<String, Value>| {
        let p = sorted_pairs(obj);
        if p.is_empty() { format!("instruction={instr}") } else { format!("instruction={instr}&{p}") }
    };
    match body {
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(|o| part(o.as_object().unwrap())).collect();
            format!("{}&{tail}", parts.join("&"))
        }
        Value::Object(o) => format!("{}&{tail}", part(o)),
        _ if *method == Method::GET => {
            let mut q: BTreeMap<String, String> = BTreeMap::new();
            for kv in uri.query().unwrap_or_default().split('&').filter(|s| !s.is_empty()) {
                let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
                q.insert(k.into(), v.into());
            }
            let p = q.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&");
            if p.is_empty() {
                format!("instruction={instr}&{tail}")
            } else {
                format!("instruction={instr}&{p}&{tail}")
            }
        }
        _ => format!("instruction={instr}&{tail}"),
    }
}

fn verify(headers: &HeaderMap, msg: &str) -> bool {
    let h = |k: &str| headers.get(k).and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
    let Ok(vk) = B64.decode(h("X-API-Key")) else { return false };
    let Ok(sig) = B64.decode(h("X-Signature")) else { return false };
    let (Ok(vk), Ok(sig)) = (<[u8; 32]>::try_from(vk), <[u8; 64]>::try_from(sig)) else { return false };
    let Ok(key) = ed25519_dalek::VerifyingKey::from_bytes(&vk) else { return false };
    key.verify_strict(msg.as_bytes(), &ed25519_dalek::Signature::from_bytes(&sig)).is_ok()
}

fn order_ack(st: &mut St, o: &Value) -> Value {
    st.next_id += 1;
    let rec = json!({"id": st.next_id.to_string(), "clientId": o["clientId"], "symbol": o["symbol"], "side": o["side"],
                     "price": o["price"], "quantity": o["quantity"], "executedQuantity": "0", "status": "New"});
    st.open.push(rec.clone());
    rec
}

async fn handle(
    State(st): State<Shared>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, String) {
    let path = uri.path().to_owned();
    if path == "/api/v1/status" {
        return (StatusCode::OK, r#"{"status":"Ok"}"#.into());
    }
    let body: Value =
        if body.is_empty() { Value::Null } else { serde_json::from_slice(&body).unwrap_or(Value::Null) };
    let Some(instr) = instruction(&method, &path, body.is_array()) else {
        return (StatusCode::NOT_FOUND, r#"{"code":"NOT_FOUND"}"#.into());
    };
    let h = |k: &str| headers.get(k).and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
    let msg = signing_string(instr, &method, &uri, &body, &h("X-Timestamp"), &h("X-Window"));
    let verified = verify(&headers, &msg);
    let mode = {
        let mut s = st.lock();
        s.calls.push(Call {
            method: method.to_string(),
            path: path.clone(),
            instruction: instr.into(),
            verified,
        });
        s.mode
    };
    if !verified {
        return (
            StatusCode::UNAUTHORIZED,
            r#"{"code":"INVALID_SIGNATURE","message":"bad signature"}"#.into(),
        );
    }
    if instr == "orderExecute" {
        match mode {
            Mode::RateLimit => {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    r#"{"code":"TOO_MANY_REQUESTS","message":"slow down"}"#.into(),
                );
            }
            Mode::Slow => tokio::time::sleep(Duration::from_millis(2_500)).await,
            Mode::RejectPostOnly if !body.is_array() => {
                return (
                    StatusCode::BAD_REQUEST,
                    r#"{"code":"INVALID_ORDER","message":"Order would immediately match and take."}"#.into(),
                );
            }
            _ => {}
        }
    }
    let mut s = st.lock();
    let out = match instr {
        "balanceQuery" => json!({"USDC": {"available": "1000", "locked": "0", "staked": "0"}, "SOL": {"available": "5", "locked": "0", "staked": "0"}}),
        "accountQuery" => json!({"autoBorrowSettlements": false, "futuresMakerFee": "2", "spotMakerFee": "8", "spotTakerFee": "10"}),
        "orderQueryAll" => Value::Array(s.open.clone()),
        "orderExecute" => match &body {
            Value::Array(items) => Value::Array(
                items
                    .iter()
                    .map(|o| {
                        if s.mode == Mode::RejectPostOnly && o["side"] == "Bid" {
                            json!({"code": "INVALID_ORDER", "message": "Order would immediately match and take."})
                        } else {
                            order_ack(&mut s, o)
                        }
                    })
                    .collect(),
            ),
            o => order_ack(&mut s, o),
        },
        "orderCancel" => {
            let before = s.open.len();
            let id = body.get("orderId").map(repr);
            let cid = body.get("clientId").map(repr);
            s.open.retain(|o| Some(repr(&o["id"])) != id && Some(repr(&o["clientId"])) != cid);
            if s.open.len() == before {
                return (StatusCode::BAD_REQUEST, r#"{"code":"RESOURCE_NOT_FOUND","message":"Order not found"}"#.into());
            }
            json!({"status": "Cancelled"})
        }
        "orderCancelAll" => {
            let sym = body.get("symbol").map(repr);
            let gone: Vec<Value> = s.open.iter().filter(|o| sym.is_none() || Some(repr(&o["symbol"])) == sym).cloned().collect();
            s.open.retain(|o| !(sym.is_none() || Some(repr(&o["symbol"])) == sym));
            Value::Array(gone)
        }
        _ => unreachable!(),
    };
    (StatusCode::OK, out.to_string())
}

async fn mock() -> (String, Shared) {
    let st: Shared = Arc::default();
    let app = Router::new().fallback(any(handle)).with_state(st.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), st)
}

async fn rest(base: &str, seed: [u8; 32]) -> Arc<BpxRest> {
    Arc::new(
        BpxRest::connect(base, "/api/v1/status", Some(Arc::new(BpxSigner::from_seed(seed))), 1000)
            .await
            .unwrap(),
    )
}

fn order(client_id: u32, side: Side, px: &str) -> NewOrder {
    NewOrder {
        client_id,
        symbol: 0,
        side,
        px: px.parse::<Decimal>().unwrap(),
        qty: "1.25".parse::<Decimal>().unwrap(),
        post_only: true,
        tif: Tif::Gtc,
        lane: Lane::Maker,
    }
}

type Collected = Arc<Mutex<Vec<GatewayResult>>>;

fn gateway(rest: Arc<BpxRest>) -> (tokio::sync::mpsc::UnboundedSender<Command>, Collected) {
    let got: Collected = Arc::default();
    let g = got.clone();
    let sink: Sink = Arc::new(move |e: Envelope| {
        if let Event::Gateway { result, .. } = e.event {
            g.lock().push(result);
        }
        true
    });
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    Gateway {
        rest,
        budget: Arc::new(Mutex::new(Budget::new(100.0, pk_bpx::bpx::rest::now_ms()))),
        symbols: vec!["SOL_USDC".into()],
        sink,
    }
    .spawn(rx);
    (tx, got)
}

async fn wait_for(got: &Collected, n: usize) -> Vec<GatewayResult> {
    for _ in 0..400 {
        if got.lock().len() >= n {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    got.lock().clone()
}

// ---------------------------------------------------------------- scenarios

#[tokio::test]
async fn signed_reads_verify_and_parse() {
    tls();
    let (base, st) = mock().await;
    let r = rest(&base, SEED).await;
    let b = r.balances().await.unwrap();
    assert_eq!(b["SOL"].available, 5.0);
    assert!(r.open_orders(Some("SOL_USDC")).await.unwrap().is_empty());
    let a = r.account().await.unwrap();
    assert_eq!(pk_bpx::bpx::types::account_spot_fees_bps(&a).map(|x| x.0), Some(8.0));
    let calls = st.lock().calls.clone();
    assert_eq!(calls.len(), 3);
    assert!(calls.iter().all(|c| c.verified), "{calls:?}");
}

#[tokio::test]
async fn a_wrong_key_is_refused_by_the_mock() {
    tls();
    let (base, st) = mock().await;
    // Sign with one key but present another: the mock must reject (sanity of the verifier).
    let r = rest(&base, SEED).await;
    let honest = r.balances().await;
    assert!(honest.is_ok());
    let client = reqwest::Client::builder().http2_prior_knowledge().build().unwrap();
    let other = BpxSigner::from_seed([9u8; 32]);
    let me = BpxSigner::from_seed(SEED);
    let headers = other.sign_request("balanceQuery", &vec![], 1_764_763_200_000, 5000);
    let mut req = client.get(format!("{base}/api/v1/capital"));
    for (k, v) in headers {
        req = req.header(k, if k == "X-API-Key" { me.verifying_key_b64().to_owned() } else { v });
    }
    assert_eq!(req.send().await.unwrap().status(), 401);
    assert!(!st.lock().calls.last().unwrap().verified);
}

#[tokio::test]
async fn place_batch_cancel_and_cancel_all_through_the_gateway() {
    tls();
    let (base, st) = mock().await;
    let (tx, got) = gateway(rest(&base, SEED).await);
    let a = (1 << 28) | 1;
    let b = (1 << 28) | 2;
    tx.send(Command::Place { cmd_id: 1, orders: vec![order(a, Side::Bid, "142.31")] }).unwrap();
    let r = wait_for(&got, 1).await;
    assert!(
        matches!(&r[0], GatewayResult::Placed { outcomes, .. } if matches!(&outcomes[0], PlaceOutcome::Ack { client_id, .. } if *client_id == a))
    );
    tx.send(Command::Place {
        cmd_id: 2,
        orders: vec![order(b, Side::Ask, "142.45"), order(b + 1, Side::Ask, "142.46")],
    })
    .unwrap();
    let r = wait_for(&got, 2).await;
    assert!(
        matches!(&r[1], GatewayResult::Placed { outcomes, .. } if outcomes.len() == 2 && outcomes.iter().all(|o| matches!(o, PlaceOutcome::Ack { .. })))
    );
    assert_eq!(st.lock().open.len(), 3);
    tx.send(Command::Cancel { cmd_id: 3, symbol: 0, client_id: a, order_id: None }).unwrap();
    let r = wait_for(&got, 3).await;
    assert!(matches!(r[2], GatewayResult::Cancelled { http: 200, client_id, .. } if client_id == a));
    tx.send(Command::CancelAll { cmd_id: 4, symbol: 0, reason: "test".into() }).unwrap();
    let r = wait_for(&got, 4).await;
    assert!(matches!(r[3], GatewayResult::CancelAllDone { http: 200, .. }));
    assert!(st.lock().open.is_empty());
    let calls = st.lock().calls.clone();
    assert!(calls.iter().all(|c| c.verified));
    let seen: Vec<(&str, &str, &str)> =
        calls.iter().map(|c| (c.method.as_str(), c.path.as_str(), c.instruction.as_str())).collect();
    assert_eq!(
        seen,
        vec![
            ("POST", "/api/v1/order", "orderExecute"),
            ("POST", "/api/v1/orders", "orderExecute"),
            ("DELETE", "/api/v1/order", "orderCancel"),
            ("DELETE", "/api/v1/orders", "orderCancelAll"),
        ]
    );
}

#[tokio::test]
async fn post_only_rejects_single_and_in_batch() {
    tls();
    let (base, st) = mock().await;
    st.lock().mode = Mode::RejectPostOnly;
    let (tx, got) = gateway(rest(&base, SEED).await);
    tx.send(Command::Place { cmd_id: 1, orders: vec![order(11, Side::Bid, "142.31")] }).unwrap();
    let r = wait_for(&got, 1).await;
    assert!(matches!(&r[0], GatewayResult::PlaceFailed { http: 400, code, .. } if code == "INVALID_ORDER"));
    tx.send(Command::Place {
        cmd_id: 2,
        orders: vec![order(12, Side::Bid, "142.31"), order(13, Side::Ask, "142.45")],
    })
    .unwrap();
    let r = wait_for(&got, 2).await;
    let GatewayResult::Placed { outcomes, .. } = &r[1] else { panic!("{:?}", r[1]) };
    assert!(matches!(&outcomes[0], PlaceOutcome::Rejected { client_id: 12, .. }));
    assert!(matches!(&outcomes[1], PlaceOutcome::Ack { client_id: 13, .. }));
}

#[tokio::test]
async fn rate_limit_backs_off_and_blocks_strategy_but_not_cancels() {
    tls();
    let (base, st) = mock().await;
    st.lock().mode = Mode::RateLimit;
    let (tx, got) = gateway(rest(&base, SEED).await);
    tx.send(Command::Place { cmd_id: 1, orders: vec![order(21, Side::Bid, "142.31")] }).unwrap();
    let r = wait_for(&got, 2).await;
    assert!(
        r.iter().any(|x| matches!(x, GatewayResult::RateLimited { backoff_ms, .. } if *backoff_ms >= 1000))
    );
    assert!(r.iter().any(|x| matches!(x, GatewayResult::PlaceFailed { http: 429, .. })));
    // During the back-off the next place never reaches the venue.
    let before = st.lock().calls.len();
    tx.send(Command::Place { cmd_id: 2, orders: vec![order(22, Side::Bid, "142.30")] }).unwrap();
    let r = wait_for(&got, 3).await;
    assert!(matches!(&r[2], GatewayResult::PlaceFailed { code, .. } if code == "LOCAL_BUDGET"));
    assert_eq!(st.lock().calls.len(), before);
    // A cancel-all still goes out.
    tx.send(Command::CancelAll { cmd_id: 3, symbol: 0, reason: "safety".into() }).unwrap();
    let r = wait_for(&got, 4).await;
    assert!(matches!(r[3], GatewayResult::CancelAllDone { .. }));
}

#[tokio::test]
async fn a_slow_venue_is_a_timeout_not_a_failure() {
    tls();
    let (base, st) = mock().await;
    st.lock().mode = Mode::Slow;
    let (tx, got) = gateway(rest(&base, SEED).await);
    tx.send(Command::Place { cmd_id: 1, orders: vec![order(31, Side::Bid, "142.31")] }).unwrap();
    let r = wait_for(&got, 1).await;
    assert!(matches!(&r[0], GatewayResult::PlaceTimeout { client_ids, .. } if client_ids == &vec![31]));
}

#[tokio::test]
async fn cancel_of_a_missing_order_is_a_cancel_failure() {
    tls();
    let (base, _st) = mock().await;
    let r = rest(&base, SEED).await;
    let resp = r.cancel("SOL_USDC", &CancelId::Order("999".into())).await.unwrap();
    assert_eq!(resp.status, 400);
    let (tx, got) = gateway(r);
    tx.send(Command::Cancel { cmd_id: 1, symbol: 0, client_id: 5, order_id: Some("999".into()) }).unwrap();
    let res = wait_for(&got, 1).await;
    assert!(
        matches!(&res[0], GatewayResult::CancelFailed { http: 400, code, .. } if code == "RESOURCE_NOT_FOUND")
    );
}

/// Closed loop: a live engine's commands go through the real gateway to the
/// mock, and the results come back into the engine.
#[tokio::test]
async fn live_engine_round_trip_through_the_mock() {
    use common::*;
    use pk_bpx::engine::orders::OrderState;
    use pk_bpx::types::{AssetBalance, ControlMsg, FeedId, FeedStateKind, ReconcileSnapshot, Stamp};
    tls();
    let (base, st) = mock().await;
    let d = tmp("mock-live");
    let mut cfg = config(&d, &[]);
    cfg.mode = pk_venue_core::VenueMode::Live;
    let mut e = engine(cfg, &d);
    let mut m = Market::new(5);
    m.run(10_000);
    feed_out(&mut e, &m.take());
    let bal = BTreeMap::from([
        ("USDC".to_owned(), AssetBalance { available: 1000.0, locked: 0.0 }),
        ("SOL".to_owned(), AssetBalance { available: 5.0, locked: 0.0 }),
    ]);
    let t = Stamp::from_ns(m.t * 1_000_000);
    e.handle(Event::Control { msg: ControlMsg::StartBalances { balances: bal.clone() }, recv: t });
    e.handle(Event::Control { msg: ControlMsg::LiveReady, recv: t });
    e.handle(Event::FeedState {
        feed: FeedId::BpxPrivate,
        state: FeedStateKind::Subscribed,
        book: None,
        recv: t,
    });
    e.handle(Event::Reconcile {
        snap: ReconcileSnapshot { balances: Some(bal), open_orders: Some(vec![]), fills: None },
        recv: t,
    });
    m.run(300);
    let (_, cmds, _) = feed_out(&mut e, &m.take());
    let placed: Vec<u32> = cmds
        .iter()
        .filter_map(|c| {
            if let Command::Place { orders, .. } = c {
                Some(orders.iter().map(|o| o.client_id))
            } else {
                None
            }
        })
        .flatten()
        .collect();
    assert!(!placed.is_empty());
    let (tx, got) = gateway(rest(&base, SEED).await);
    let n = cmds.len();
    for c in cmds {
        tx.send(c).unwrap();
    }
    let results = wait_for(&got, n).await;
    for r in results {
        e.handle(Event::Gateway { result: r, recv: t });
    }
    for id in &placed {
        assert_eq!(e.orders.get(*id).map(|o| o.state), Some(OrderState::Open), "client {id}");
    }
    assert_eq!(st.lock().open.len(), placed.len());
    assert!(st.lock().calls.iter().all(|c| c.verified));
}

// §18.2 #10: open orders on our symbols without our lane tags refuse a live start.
#[tokio::test]
async fn foreign_open_orders_refuse_a_live_start() {
    tls();
    let (base, st) = mock().await;
    st.lock().open = vec![
        json!({"id": "1", "clientId": (1u32 << 28) | 5, "symbol": "SOL_USDC", "side": "Bid", "price": "100", "quantity": "1", "executedQuantity": "0"}),
        json!({"id": "2", "clientId": 42, "symbol": "SOL_USDC", "side": "Ask", "price": "200", "quantity": "1", "executedQuantity": "0"}),
        json!({"id": "3", "symbol": "ETH_USDC", "side": "Ask", "price": "3000", "quantity": "1", "executedQuantity": "0"}),
        json!({"id": "4", "clientId": 7, "symbol": "DOGE_USDC", "side": "Bid", "price": "0.1", "quantity": "10", "executedQuantity": "0"}),
    ];
    let open = rest(&base, SEED).await.open_orders(None).await.unwrap();
    assert_eq!(open.len(), 4);
    let d = common::tmp("foreign");
    let cfg = pk_bpx::config::Config::for_tests(&d);
    // Ours (lane-tagged) and other symbols do not count; untagged ones on our symbols do.
    assert_eq!(pk_bpx::app::foreign_orders(&cfg, &open), 2);
}
