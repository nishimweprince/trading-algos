//! The loopback API (`127.0.0.1:8058`, `X-API-Key` except `/health/*`).
//! Reached through an SSH port-forward only.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use parking_lot::RwLock;
use pk_svc::api::{ApiKey, require_key};
use pk_venue_core::Series;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::net::ws::Sink;
use crate::types::{ControlMsg, Envelope, Event, Stamp};

pub const PAGE: &str = include_str!("page.html");

#[derive(Default)]
pub struct Published {
    pub status: Value,
    pub recent: Value,
    pub leadlag: Value,
    pub markouts: Value,
}

pub struct ApiState {
    pub published: RwLock<Published>,
    pub series: Arc<RwLock<Series>>,
    pub ready: AtomicBool,
    pub sink: Sink,
    pub kill_file: std::path::PathBuf,
    pub extra: RwLock<Value>,
}

pub fn control(sink: &Sink, msg: ControlMsg) -> bool {
    let raw = crate::feeds::control_line(&msg);
    sink(Envelope::from(Event::Control { msg, recv: Stamp::now() }).with_raw('c', raw))
}

pub fn router(state: Arc<ApiState>, api_key: String) -> Router {
    let private = Router::new()
        .route("/v1/bpx/status", get(status))
        .route("/v1/bpx/series", get(series))
        .route("/v1/bpx/recent", get(recent))
        .route("/v1/bpx/leadlag", get(leadlag))
        .route("/v1/bpx/markouts", get(markouts))
        .route("/v1/bpx/kill", post(kill))
        .route("/v1/bpx/kill/ack", post(ack))
        .route("/v1/bpx/flatten", post(flatten))
        .route_layer(axum::middleware::from_fn_with_state(ApiKey(Arc::new(api_key)), require_key));
    Router::new()
        .route("/health/live", get(|| async { Json(json!({"live": true})) }))
        .route("/health/ready", get(ready))
        // The page itself carries no data; it asks for the key and sends it on each call.
        .route("/bpx", get(|| async { Html(PAGE) }))
        .merge(private)
        .with_state(state)
}

async fn ready(State(s): State<Arc<ApiState>>) -> Response {
    if s.ready.load(Ordering::Relaxed) {
        Json(json!({"ready": true})).into_response()
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, Json(json!({"ready": false}))).into_response()
    }
}

async fn status(State(s): State<Arc<ApiState>>) -> Json<Value> {
    let mut v = s.published.read().status.clone();
    if let Some(o) = v.as_object_mut() {
        o.insert("process".into(), s.extra.read().clone());
    }
    Json(v)
}

#[derive(Deserialize)]
struct Since {
    since: Option<i64>,
}

async fn series(State(s): State<Arc<ApiState>>, Query(q): Query<Since>) -> Json<Value> {
    Json(s.series.read().since(q.since.unwrap_or(0)))
}

async fn recent(State(s): State<Arc<ApiState>>) -> Json<Value> {
    Json(s.published.read().recent.clone())
}

async fn leadlag(State(s): State<Arc<ApiState>>) -> Json<Value> {
    Json(s.published.read().leadlag.clone())
}

async fn markouts(State(s): State<Arc<ApiState>>) -> Json<Value> {
    Json(s.published.read().markouts.clone())
}

async fn kill(State(s): State<Arc<ApiState>>) -> Json<Value> {
    let _ = std::fs::write(&s.kill_file, b"http kill\n");
    let sent = control(&s.sink, ControlMsg::Kill { reason: "http".into() });
    Json(json!({"killed": true, "queued": sent}))
}

async fn ack(State(s): State<Arc<ApiState>>) -> Json<Value> {
    let _ = std::fs::remove_file(&s.kill_file);
    let sent = control(&s.sink, ControlMsg::Ack);
    Json(
        json!({"acknowledged": true, "queued": sent, "note": "latches whose cause persists re-latch on the next check"}),
    )
}

async fn flatten(State(s): State<Arc<ApiState>>) -> Json<Value> {
    let sent = control(&s.sink, ControlMsg::Flatten);
    Json(json!({"flatten": true, "queued": sent}))
}
