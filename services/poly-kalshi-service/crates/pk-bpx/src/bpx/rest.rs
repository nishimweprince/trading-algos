//! Typed Backpack REST over one warm HTTP/2 connection.
//!
//! GET parameters go in the query string, POST/DELETE parameters in a JSON
//! body; both are rendered from the same [`Params`] that was signed.
//! A timed-out order is *unknown*, never failed: the caller decides.

use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::Method;
use serde_json::Value;

use super::sign::{BpxSigner, CancelId, Param, Params, cancel_params, params_json, query_string, s};
use super::types::{self, DepthSnapshot, MarketInfo};
use crate::net::warm::{WarmConfig, WarmHttp};
use crate::types::{AssetBalance, FillRec, NewOrder, OpenOrder};

pub const ORDER_TIMEOUT: Duration = Duration::from_millis(1_500);
pub const OTHER_TIMEOUT: Duration = Duration::from_millis(5_000);
pub const DEFAULT_WINDOW: u64 = 5_000;

#[derive(Clone, Debug)]
pub struct RestResp {
    pub status: u16,
    pub body: String,
    pub latency_us: u64,
    /// CDN/cache headers worth keeping: age, cf-cache-status, x-cache, cf-ray, server, via.
    pub cache_headers: Vec<(String, String)>,
}

impl RestResp {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn json(&self) -> anyhow::Result<Value> {
        if self.body.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&self.body).map_err(|e| anyhow::anyhow!("bad JSON ({}): {e}", self.status))
    }

    /// The parsed body if 2xx, else an error carrying code + message (never the request).
    pub fn ok_json(&self) -> anyhow::Result<Value> {
        if !self.ok() {
            let (code, message) = types::parse_error(&self.body);
            anyhow::bail!("HTTP {} {code}: {message}", self.status);
        }
        self.json()
    }
}

#[derive(Debug)]
pub enum CallError {
    Timeout,
    Transport(String),
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CallError::Timeout => write!(f, "timeout"),
            CallError::Transport(e) => write!(f, "transport: {e}"),
        }
    }
}

impl std::error::Error for CallError {}

pub const CACHE_HEADERS: [&str; 7] =
    ["age", "cf-cache-status", "x-cache", "cf-ray", "server", "via", "x-amz-cf-pop"];

pub struct BpxRest {
    pub http: Arc<WarmHttp>,
    signer: Option<Arc<BpxSigner>>,
    pub order_window_ms: u64,
}

pub fn now_ms() -> i64 {
    pk_venue_core::service::now_ms()
}

impl BpxRest {
    /// Connect and warm. `warm_path` must be a cheap, uncached public route.
    pub async fn connect(
        base: &str,
        warm_path: &str,
        signer: Option<Arc<BpxSigner>>,
        order_window_ms: u64,
    ) -> anyhow::Result<Self> {
        let mut cfg = WarmConfig::new(url::Url::parse(base)?);
        cfg.warm_path = warm_path.into();
        cfg.timeout = OTHER_TIMEOUT;
        let http = WarmHttp::connect(cfg).await?;
        Ok(Self { http, signer, order_window_ms })
    }

    pub fn from_http(http: Arc<WarmHttp>, signer: Option<Arc<BpxSigner>>, order_window_ms: u64) -> Self {
        Self { http, signer, order_window_ms }
    }

    pub fn signer(&self) -> Option<&Arc<BpxSigner>> {
        self.signer.as_ref()
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        headers: &[(&'static str, String)],
        body: Option<Vec<u8>>,
        timeout: Duration,
    ) -> Result<RestResp, CallError> {
        let t0 = Instant::now();
        let fut = async {
            let resp = self.http.send(method, path, headers, body).await.map_err(|e| {
                // The error type only: reqwest messages can carry the URL.
                CallError::Transport(if e.is_connect() {
                    "connect".into()
                } else if e.is_timeout() {
                    "timeout".into()
                } else {
                    "send".into()
                })
            })?;
            let status = resp.status().as_u16();
            let cache_headers = CACHE_HEADERS
                .iter()
                .filter_map(|h| {
                    resp.headers()
                        .get(*h)
                        .and_then(|v| v.to_str().ok())
                        .map(|v| ((*h).to_owned(), v.to_owned()))
                })
                .collect();
            let body = resp.text().await.map_err(|_| CallError::Transport("body".into()))?;
            Ok(RestResp { status, body, latency_us: t0.elapsed().as_micros() as u64, cache_headers })
        };
        match tokio::time::timeout(timeout, fut).await {
            Ok(r) => r,
            Err(_) => Err(CallError::Timeout),
        }
    }

    pub async fn get_public(&self, path_and_query: &str) -> Result<RestResp, CallError> {
        self.call(Method::GET, path_and_query, &[], None, OTHER_TIMEOUT).await
    }

    /// A signed request. GET: params in the query; otherwise a JSON object body.
    pub async fn signed(
        &self,
        method: Method,
        path: &str,
        instr: &str,
        params: &Params,
        window: u64,
        timeout: Duration,
    ) -> Result<RestResp, CallError> {
        let signer =
            self.signer.as_ref().ok_or_else(|| CallError::Transport("no API key configured".into()))?;
        let ts = now_ms();
        let headers = signer.sign_request(instr, params, ts, window);
        if method == Method::GET {
            let q = query_string(params);
            let p = if q.is_empty() { path.to_owned() } else { format!("{path}?{q}") };
            self.call(method, &p, &headers, None, timeout).await
        } else {
            let body = if params.is_empty() {
                None
            } else {
                Some(serde_json::to_vec(&params_json(params)).unwrap_or_default())
            };
            self.call(method, path, &headers, body, timeout).await
        }
    }

    // ---- public ----

    pub async fn markets(&self) -> anyhow::Result<Vec<MarketInfo>> {
        let r = self.get_public("/api/v1/markets").await?;
        types::parse_markets(&r.ok_json()?)
    }

    pub async fn depth(&self, symbol: &str) -> anyhow::Result<(DepthSnapshot, String)> {
        let r = self.get_public(&format!("/api/v1/depth?symbol={symbol}")).await?;
        let v = r.ok_json()?;
        Ok((types::parse_depth(&v)?, r.body))
    }

    // ---- signed reads ----

    pub async fn account(&self) -> anyhow::Result<Value> {
        self.signed(Method::GET, "/api/v1/account", "accountQuery", &vec![], DEFAULT_WINDOW, OTHER_TIMEOUT)
            .await?
            .ok_json()
    }

    pub async fn balances(&self) -> anyhow::Result<std::collections::BTreeMap<String, AssetBalance>> {
        let v = self
            .signed(Method::GET, "/api/v1/capital", "balanceQuery", &vec![], DEFAULT_WINDOW, OTHER_TIMEOUT)
            .await?
            .ok_json()?;
        types::parse_balances(&v)
    }

    pub async fn open_orders(&self, symbol: Option<&str>) -> anyhow::Result<Vec<OpenOrder>> {
        let mut p: Params = vec![("marketType", s("SPOT"))];
        if let Some(sym) = symbol {
            p.push(("symbol", s(sym)));
        }
        let v = self
            .signed(Method::GET, "/api/v1/orders", "orderQueryAll", &p, DEFAULT_WINDOW, OTHER_TIMEOUT)
            .await?
            .ok_json()?;
        types::parse_open_orders(&v)
    }

    pub async fn fills(&self, from_ms: Option<i64>, limit: u32) -> anyhow::Result<Vec<FillRec>> {
        let mut p: Params = vec![("limit", Param::Int(u64::from(limit))), ("marketType", s("SPOT"))];
        if let Some(f) = from_ms {
            p.push(("from", Param::Int(f.max(0) as u64)));
        }
        let v = self
            .signed(
                Method::GET,
                "/wapi/v1/history/fills",
                "fillHistoryQueryAll",
                &p,
                DEFAULT_WINDOW,
                OTHER_TIMEOUT,
            )
            .await?
            .ok_json()?;
        types::parse_fills(&v)
    }

    // ---- orders ----

    pub async fn place(&self, params: &Params) -> Result<RestResp, CallError> {
        self.signed(
            Method::POST,
            "/api/v1/order",
            "orderExecute",
            params,
            self.order_window_ms,
            ORDER_TIMEOUT,
        )
        .await
    }

    /// `POST /api/v1/orders`: a JSON array, signed as a batch.
    pub async fn place_batch(&self, orders: &[Params]) -> Result<RestResp, CallError> {
        let signer =
            self.signer.as_ref().ok_or_else(|| CallError::Transport("no API key configured".into()))?;
        let ts = now_ms();
        let w = self.order_window_ms;
        let sig = signer.sign(&BpxSigner::batch_signing_string(orders, ts, w));
        let headers = signer.headers(&sig, ts, w);
        let body: Vec<Value> = orders.iter().map(params_json).collect();
        self.call(
            Method::POST,
            "/api/v1/orders",
            &headers,
            Some(serde_json::to_vec(&body).unwrap_or_default()),
            ORDER_TIMEOUT,
        )
        .await
    }

    pub async fn cancel(&self, symbol: &str, id: &CancelId) -> Result<RestResp, CallError> {
        self.signed(
            Method::DELETE,
            "/api/v1/order",
            "orderCancel",
            &cancel_params(symbol, id),
            DEFAULT_WINDOW,
            ORDER_TIMEOUT,
        )
        .await
    }

    pub async fn cancel_all(&self, symbol: Option<&str>) -> Result<RestResp, CallError> {
        let mut p: Params = vec![];
        if let Some(sym) = symbol {
            p.push(("symbol", s(sym)));
        }
        self.signed(Method::DELETE, "/api/v1/orders", "orderCancelAll", &p, DEFAULT_WINDOW, ORDER_TIMEOUT)
            .await
    }
}

/// The signed parameters of one new order (all prices and sizes on the grid).
pub fn order_params(o: &NewOrder, symbol: &str) -> Params {
    vec![
        ("symbol", s(symbol)),
        ("side", s(o.side.as_str())),
        ("orderType", s("Limit")),
        ("price", s(o.px.to_string())),
        ("quantity", s(o.qty.to_string())),
        ("clientId", Param::Int(u64::from(o.client_id))),
        ("timeInForce", s(o.tif.as_str())),
        ("postOnly", Param::Bool(o.post_only)),
        ("selfTradePrevention", s("RejectTaker")),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Lane, Side, Tif};
    use rust_decimal::Decimal;
    use std::str::FromStr;

    #[test]
    fn order_params_use_grid_strings() {
        let o = NewOrder {
            client_id: 268_435_457,
            symbol: 0,
            side: Side::Bid,
            px: Decimal::from_str("142.31").unwrap(),
            qty: Decimal::from_str("1.75").unwrap(),
            post_only: true,
            tif: Tif::Gtc,
            lane: Lane::Maker,
        };
        let p = order_params(&o, "SOL_USDC");
        assert_eq!(
            BpxSigner::signing_string("orderExecute", &p, 1_764_763_200_000, 1000),
            "instruction=orderExecute&clientId=268435457&orderType=Limit&postOnly=true&price=142.31&quantity=1.75&selfTradePrevention=RejectTaker&side=Bid&symbol=SOL_USDC&timeInForce=GTC&timestamp=1764763200000&window=1000"
        );
    }
}
