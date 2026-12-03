//! The API on `127.0.0.1:8058`, published through the Cloudflare Tunnel.
//!
//! The page (`/`), `/health/*` and every `GET /v1/bpx/*` read are public: the
//! service runs shadow and the reads carry no secrets (the config fingerprint
//! excludes them). The controls (`POST /v1/bpx/kill`, `/kill/ack`,
//! `/flatten`) still need `X-API-Key`, so a visitor cannot halt the soak.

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
    let controls = Router::new()
        .route("/v1/bpx/kill", post(kill))
        .route("/v1/bpx/kill/ack", post(ack))
        .route("/v1/bpx/flatten", post(flatten))
        .route_layer(axum::middleware::from_fn_with_state(ApiKey(Arc::new(api_key)), require_key));
    Router::new()
        .route("/health/live", get(|| async { Json(json!({"live": true})) }))
        .route("/health/ready", get(ready))
        .route("/", get(|| async { Html(PAGE) }))
        .route("/v1/bpx/status", get(status))
        .route("/v1/bpx/series", get(series))
        .route("/v1/bpx/recent", get(recent))
        .route("/v1/bpx/leadlag", get(leadlag))
        .route("/v1/bpx/markouts", get(markouts))
        .merge(controls)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reads_are_public_and_controls_need_the_key() {
        let dir = std::env::temp_dir().join(format!("pk-bpx-api-{}", std::process::id()));
        let state = Arc::new(ApiState {
            published: RwLock::new(Published { status: json!({"mode": "shadow"}), ..Default::default() }),
            series: Arc::new(RwLock::new(Series::new(10))),
            ready: AtomicBool::new(true),
            sink: Arc::new(|_| true),
            kill_file: dir.join("kill"),
            extra: RwLock::new(json!({})),
        });
        let app = router(state, "k".repeat(32));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let c = reqwest::Client::new();

        let page = c.get(format!("{base}/")).send().await.unwrap();
        assert_eq!(page.status(), 200);
        assert!(page.text().await.unwrap().contains("Backpack spot maker"));
        assert_eq!(c.get(format!("{base}/bpx")).send().await.unwrap().status(), 404);
        for p in ["status", "recent", "leadlag", "markouts", "series?since=0"] {
            assert_eq!(c.get(format!("{base}/v1/bpx/{p}")).send().await.unwrap().status(), 200, "{p}");
        }
        for p in ["kill", "kill/ack", "flatten"] {
            assert_eq!(c.post(format!("{base}/v1/bpx/{p}")).send().await.unwrap().status(), 401, "{p}");
        }
        let ok = c
            .post(format!("{base}/v1/bpx/flatten"))
            .header("X-API-Key", "k".repeat(32))
            .send()
            .await
            .unwrap();
        assert_eq!(ok.status(), 200);
        assert!(!dir.join("kill").exists());
    }
}
