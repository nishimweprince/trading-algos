// Ported from crates/pk-feeds/src/ws.rs @ 3fb590e (reconnect loop with doubling back-off,
// shared counters, silence watchdog, recycle, drain-fast rule), made generic over a Protocol.
//! One WebSocket feed task per [`Protocol`].
//!
//! The task only reads the socket, stamps the arrival, decodes the frame into
//! events and hands them on with the raw text (the engine writes the tape when
//! it consumes them, so tape order is engine order). No strategy work here.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use crate::types::{Envelope, Event, FeedId, FeedStateKind, Stamp};

/// What a frame decoded to.
#[derive(Default)]
pub struct Decoded {
    pub events: Vec<Event>,
    /// The tape char for this frame, if it is recorded.
    pub tape: Option<char>,
    /// A venue error that ends the session (refused subscription, auth).
    pub fatal: Option<String>,
}

pub trait Protocol: Send + 'static {
    fn name(&self) -> &'static str;
    fn feed(&self) -> FeedId;
    fn url(&self) -> String;
    /// Messages to send right after connecting (signed fresh each time).
    fn subscribe(&mut self) -> Vec<String>;
    fn decode(&mut self, text: &str, recv: Stamp) -> Decoded;
    /// Reconnect after this long with no data.
    fn silence(&self) -> Duration {
        Duration::from_secs(60)
    }
    /// Reconnect proactively after this long (Binance: 23 h of the 24 h cap).
    fn max_lifetime(&self) -> Option<Duration> {
        None
    }
}

/// Where envelopes go. Returns false when the engine queue is full.
pub type Sink = Arc<dyn Fn(Envelope) -> bool + Send + Sync>;

#[derive(Default)]
pub struct Shared {
    pub connected: AtomicBool,
    pub connects: AtomicU64,
    pub messages: AtomicU64,
    pub errors: AtomicU64,
    pub overflow: AtomicU64,
    pub last_error: Mutex<Option<String>>,
    pub last_msg_ms: AtomicU64,
    recycle: Notify,
}

#[derive(Clone)]
pub struct FeedHandle {
    pub name: &'static str,
    pub shared: Arc<Shared>,
}

impl FeedHandle {
    pub fn recycle(&self) {
        self.shared.recycle.notify_one();
    }

    pub fn connected(&self) -> bool {
        self.shared.connected.load(Ordering::Relaxed)
    }

    pub fn stats(&self) -> Value {
        let s = &self.shared;
        json!({
            "connected": self.connected(),
            "connects": s.connects.load(Ordering::Relaxed),
            "messages": s.messages.load(Ordering::Relaxed),
            "errors": s.errors.load(Ordering::Relaxed),
            "overflow": s.overflow.load(Ordering::Relaxed),
            "last_error": s.last_error.lock().clone(),
            "last_msg_ms": s.last_msg_ms.load(Ordering::Relaxed),
        })
    }
}

pub fn spawn<P: Protocol>(proto: P, sink: Sink) -> FeedHandle {
    let shared = Arc::new(Shared::default());
    let handle = FeedHandle { name: proto.name(), shared: shared.clone() };
    tokio::spawn(run(proto, sink, shared));
    handle
}

fn feed_state(feed: FeedId, state: FeedStateKind) -> Envelope {
    Envelope::from(Event::FeedState { feed, state, book: None, recv: Stamp::now() })
        .with_raw('c', json!({"type": "feed", "feed": feed, "state": state}).to_string())
}

impl Envelope {
    pub fn with_raw(mut self, venue: char, text: String) -> Self {
        self.raw = Some((venue, Arc::from(text)));
        self
    }
}

async fn run<P: Protocol>(mut proto: P, sink: Sink, shared: Arc<Shared>) {
    let mut backoff = Duration::from_secs(1);
    loop {
        let connects = shared.connects.load(Ordering::Relaxed);
        if let Err(e) = session(&mut proto, &sink, &shared).await {
            tracing::warn!(feed = proto.name(), error = %e, "feed_error");
            shared.errors.fetch_add(1, Ordering::Relaxed);
            *shared.last_error.lock() = Some(e.chars().take(200).collect());
        }
        shared.connected.store(false, Ordering::Relaxed);
        sink(feed_state(proto.feed(), FeedStateKind::Disconnected));
        if shared.connects.load(Ordering::Relaxed) != connects {
            backoff = Duration::from_secs(1);
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(30));
    }
}

async fn session<P: Protocol>(proto: &mut P, sink: &Sink, shared: &Shared) -> Result<(), String> {
    let request = proto.url().into_client_request().map_err(|e| format!("request: {e}"))?;
    let mut config = WebSocketConfig::default();
    config.max_message_size = Some(16 << 20);
    config.max_frame_size = Some(16 << 20);
    let (mut ws, _) = tokio_tungstenite::connect_async_with_config(request, Some(config), true)
        .await
        .map_err(|e| format!("connect: {e}"))?;
    shared.connects.fetch_add(1, Ordering::Relaxed);
    shared.connected.store(true, Ordering::Relaxed);
    sink(feed_state(proto.feed(), FeedStateKind::Connected));
    for m in proto.subscribe() {
        ws.send(Message::text(m)).await.map_err(|e| format!("subscribe: {e}"))?;
    }
    sink(feed_state(proto.feed(), FeedStateKind::Subscribed));
    tracing::info!(feed = proto.name(), "feed_connected");

    let started = tokio::time::Instant::now();
    let lifetime = proto.max_lifetime();
    let silence = proto.silence();
    let mut ping = tokio::time::interval_at(
        tokio::time::Instant::now() + Duration::from_secs(20),
        Duration::from_secs(20),
    );
    let mut watchdog = tokio::time::interval(Duration::from_secs(1));
    let mut last_data = tokio::time::Instant::now();
    loop {
        tokio::select! {
            biased;
            msg = ws.next() => {
                let Some(msg) = msg else { return Err("closed".into()) };
                let msg = msg.map_err(|e| format!("read: {e}"))?;
                let recv = Stamp::now();
                let text = match msg {
                    Message::Text(t) => t.as_str().to_owned(),
                    Message::Binary(b) => String::from_utf8_lossy(&b).into_owned(),
                    Message::Close(frame) => {
                        let why = frame.map(|f| format!("{} {}", u16::from(f.code), f.reason)).unwrap_or_default();
                        return Err(format!("close: {why}"));
                    }
                    _ => { last_data = tokio::time::Instant::now(); continue; }
                };
                last_data = tokio::time::Instant::now();
                shared.messages.fetch_add(1, Ordering::Relaxed);
                shared.last_msg_ms.store(recv.wall_ms.max(0) as u64, Ordering::Relaxed);
                let decoded = proto.decode(&text, recv);
                if let Some(f) = decoded.fatal {
                    return Err(f);
                }
                let mut raw = decoded.tape.map(|c| (c, Arc::<str>::from(text.as_str())));
                for event in decoded.events {
                    // The raw line rides on the first event only: taped once.
                    if !sink(Envelope { event, raw: raw.take() }) {
                        shared.overflow.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            _ = shared.recycle.notified() => {
                let _ = ws.close(None).await;
                return Ok(());
            }
            _ = watchdog.tick() => {
                if last_data.elapsed() > silence {
                    return Err(format!("silent {:.0}s", last_data.elapsed().as_secs_f64()));
                }
                if lifetime.is_some_and(|l| started.elapsed() > l) {
                    let _ = ws.close(None).await;
                    return Ok(());
                }
            }
            _ = ping.tick() => {
                ws.send(Message::Ping(Default::default())).await.map_err(|e| format!("ping: {e}"))?;
            }
        }
    }
}
