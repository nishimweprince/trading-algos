//! Kalshi order entry for the live Kalshi-lead hedge (trade API v2, "events"
//! orders): immediate-or-cancel limit orders quoted on the YES leg. `bid`
//! buys YES; `ask` sells YES, which is buying NO at 1 − price. Counts and
//! prices are fixed-point strings. The response reports what filled:
//! `fill_count`, `average_fill_price` (YES price) and `average_fee_paid`
//! (per contract).

use std::time::{Duration, Instant};

use pk_feeds::KalshiSigner;
use serde_json::{Value, json};

pub struct KalshiTrader {
    http: reqwest::Client,
    base: String,
    /// The URL path of `base` (signed together with each request's path).
    base_path: String,
    signer: KalshiSigner,
}

/// What an IOC order got.
#[derive(Clone, Debug, Default)]
pub struct KFill {
    /// Contracts filled.
    pub got: f64,
    /// Volume-weighted YES price of the fills.
    pub yes_avg: Option<f64>,
    /// Total fee paid (all contracts).
    pub fee: f64,
    pub order_id: Option<String>,
    pub ack_us: u64,
    /// Kalshi's error code, or a transport error.
    pub error: Option<String>,
}

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::String(s) => s.parse().ok(),
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

/// The error code of a Kalshi error body: `error.code`, else a top-level `code`.
pub fn error_code(v: &Value) -> Option<String> {
    v.pointer("/error/code").or_else(|| v.get("code")).and_then(Value::as_str).map(str::to_owned)
}

/// Reads a create-order response into a fill.
pub fn parse_fill(v: &Value) -> KFill {
    let got = v.get("fill_count").and_then(num).unwrap_or(0.0);
    let yes_avg = v.get("average_fill_price").and_then(num).filter(|_| got > 0.0);
    let fee = v.get("average_fee_paid").and_then(num).map_or(0.0, |f| f * got);
    KFill { got, yes_avg, fee, order_id: v.get("order_id").and_then(Value::as_str).map(str::to_owned), ..Default::default() }
}

impl KalshiTrader {
    pub fn new(base: &str, key_id: &str, pem: &str) -> anyhow::Result<Self> {
        let base = base.trim_end_matches('/').to_owned();
        let base_path = reqwest::Url::parse(&base)?.path().trim_end_matches('/').to_owned();
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .pool_idle_timeout(Duration::from_secs(90))
            .tcp_nodelay(true)
            .build()?;
        Ok(Self { http, base, base_path, signer: KalshiSigner::from_pem(key_id, pem)? })
    }

    fn signed(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let mut rb = self.http.request(method.clone(), format!("{}{path}", self.base));
        for (k, v) in self.signer.headers(method.as_str(), &format!("{}{path}", self.base_path), None) {
            rb = rb.header(k, v);
        }
        rb
    }

    /// Available balance in dollars.
    pub async fn balance(&self) -> anyhow::Result<f64> {
        let r = self.signed(reqwest::Method::GET, "/portfolio/balance").send().await?;
        let status = r.status();
        let v: Value = r.json().await?;
        anyhow::ensure!(status.is_success(), "balance {status}: {v}");
        v.get("balance_dollars")
            .and_then(num)
            .or_else(|| v.get("balance").and_then(num).map(|c| c / 100.0))
            .ok_or_else(|| anyhow::anyhow!("balance: no balance in {v}"))
    }

    /// An immediate-or-cancel limit order: `bid` buys YES at up to
    /// `yes_price`; `!bid` sells YES (buys NO) at down to `yes_price`.
    pub async fn ioc(&self, ticker: &str, bid: bool, yes_price: f64, count: f64, client_id: &str) -> KFill {
        let body = json!({
            "ticker": ticker,
            "client_order_id": client_id,
            "side": if bid { "bid" } else { "ask" },
            "count": format!("{:.2}", (count * 100.0 + 1e-9).floor() / 100.0),
            "price": format!("{:.4}", yes_price),
            "time_in_force": "immediate_or_cancel",
            "self_trade_prevention_type": "taker_at_cross",
        });
        let t0 = Instant::now();
        let res = self.signed(reqwest::Method::POST, "/portfolio/events/orders").json(&body).send().await;
        let ack_us = t0.elapsed().as_micros() as u64;
        let r = match res {
            Ok(r) => r,
            Err(e) => return KFill { ack_us, error: Some(format!("transport: {e}")), ..Default::default() },
        };
        let status = r.status();
        let v: Value = r.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            let code = error_code(&v).unwrap_or_else(|| status.as_u16().to_string());
            return KFill { ack_us, error: Some(format!("{code}: {v}")), ..Default::default() };
        }
        KFill { ack_us, ..parse_fill(&v) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_fills_fees_and_errors() {
        let f = parse_fill(&json!({"order_id": "o1", "fill_count": "3.00", "remaining_count": "2.00",
                                    "average_fill_price": "0.4200", "average_fee_paid": "0.0200", "ts_ms": 1}));
        assert_eq!((f.got, f.yes_avg, f.order_id.as_deref()), (3.0, Some(0.42), Some("o1")));
        assert!((f.fee - 0.06).abs() < 1e-12);
        let none = parse_fill(&json!({"order_id": "o2", "fill_count": "0.00", "remaining_count": "5.00", "ts_ms": 1}));
        assert_eq!((none.got, none.yes_avg, none.fee), (0.0, None, 0.0));
        assert_eq!(error_code(&json!({"error": {"code": "insufficient_balance", "message": "x"}})).as_deref(), Some("insufficient_balance"));
        assert_eq!(error_code(&json!({"code": "bad_request"})).as_deref(), Some("bad_request"));
    }
}
