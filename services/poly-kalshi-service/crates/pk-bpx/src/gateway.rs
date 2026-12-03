//! The live order gateway: engine [`Command`]s → signed REST → result events.
//!
//! Each command runs as its own task so a slow order never delays a cancel.
//! The wall-clock [`Budget`] here is the real one (the engine keeps a
//! deterministic copy for its own pacing): strategy calls stop at the
//! reserve and during a 429 back-off, cancels never do.

use std::collections::BTreeMap;
use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::Value;
use tokio::sync::mpsc;

use crate::bpx::budget::{Budget, Class};
use crate::bpx::rest::{BpxRest, CallError, RestResp, order_params};
use crate::bpx::sign::{CancelId, Params};
use crate::bpx::types::parse_error;
use crate::net::ws::Sink;
use crate::types::{Command, Envelope, Event, GatewayResult, PlaceOutcome, Stamp, SymbolId, jstr, ju64};

pub struct Gateway {
    pub rest: Arc<BpxRest>,
    pub budget: Arc<Mutex<Budget>>,
    pub symbols: Vec<String>,
    pub sink: Sink,
}

fn emit(sink: &Sink, result: GatewayResult) {
    sink(Envelope::from(Event::Gateway { result, recv: Stamp::now() }));
}

/// Parse a place response (one object, or an array for a batch) into outcomes.
pub fn place_outcomes(client_ids: &[u32], resp: &RestResp) -> Vec<PlaceOutcome> {
    let v: Value = serde_json::from_str(&resp.body).unwrap_or(Value::Null);
    let items: Vec<Value> = match v {
        Value::Array(a) => a,
        x => vec![x],
    };
    client_ids
        .iter()
        .enumerate()
        .map(|(i, cid)| {
            let item = items.get(i).cloned().unwrap_or(Value::Null);
            // Prefer the clientId echoed back if present.
            let cid = item.get("clientId").and_then(ju64).and_then(|c| u32::try_from(c).ok()).unwrap_or(*cid);
            match item.get("id").and_then(jstr) {
                Some(order_id) => PlaceOutcome::Ack {
                    client_id: cid,
                    order_id,
                    status: item.get("status").and_then(jstr).unwrap_or_else(|| "New".into()),
                },
                None => {
                    let (code, message) = parse_error(&item.to_string());
                    PlaceOutcome::Rejected { client_id: cid, code, message }
                }
            }
        })
        .collect()
}

impl Gateway {
    pub fn spawn(self, mut rx: mpsc::UnboundedReceiver<Command>) {
        let me = Arc::new(self);
        tokio::spawn(async move {
            while let Some(cmd) = rx.recv().await {
                let me = me.clone();
                tokio::spawn(async move { me.execute(cmd).await });
            }
        });
    }

    fn symbol(&self, s: SymbolId) -> &str {
        &self.symbols[s]
    }

    fn rate_limited(&self, cmd_id: u64, endpoint: &str) {
        let (backoff_ms, _) = self.budget.lock().on_429(crate::bpx::rest::now_ms());
        emit(&self.sink, GatewayResult::RateLimited { cmd_id, endpoint: endpoint.into(), backoff_ms });
    }

    pub async fn execute(&self, cmd: Command) {
        let now = crate::bpx::rest::now_ms();
        match cmd {
            Command::Place { cmd_id, orders } => {
                let ids: Vec<u32> = orders.iter().map(|o| o.client_id).collect();
                if !self.budget.lock().try_spend(Class::Strategy, 1.0, now) {
                    emit(
                        &self.sink,
                        GatewayResult::PlaceFailed {
                            cmd_id,
                            client_ids: ids,
                            http: 0,
                            code: "LOCAL_BUDGET".into(),
                            message: "request budget reserve or 429 back-off".into(),
                        },
                    );
                    return;
                }
                let params: Vec<Params> =
                    orders.iter().map(|o| order_params(o, self.symbol(o.symbol))).collect();
                let r = if params.len() == 1 {
                    self.rest.place(&params[0]).await
                } else {
                    self.rest.place_batch(&params).await
                };
                match r {
                    Ok(resp) if resp.ok() => emit(
                        &self.sink,
                        GatewayResult::Placed {
                            cmd_id,
                            outcomes: place_outcomes(&ids, &resp),
                            latency_us: resp.latency_us,
                        },
                    ),
                    Ok(resp) => {
                        if resp.status == 429 {
                            self.rate_limited(cmd_id, "orderExecute");
                        }
                        let (code, message) = parse_error(&resp.body);
                        emit(
                            &self.sink,
                            GatewayResult::PlaceFailed {
                                cmd_id,
                                client_ids: ids,
                                http: resp.status,
                                code,
                                message,
                            },
                        );
                    }
                    // A timeout or a broken connection: the order may exist. Unknown, not failed.
                    Err(CallError::Timeout | CallError::Transport(_)) => {
                        emit(&self.sink, GatewayResult::PlaceTimeout { cmd_id, client_ids: ids })
                    }
                }
            }
            Command::Cancel { cmd_id, symbol, client_id, order_id } => {
                self.budget.lock().try_spend(Class::Safety, 1.0, now);
                let id = match order_id {
                    Some(o) => CancelId::Order(o),
                    None => CancelId::Client(client_id),
                };
                match self.rest.cancel(self.symbol(symbol), &id).await {
                    Ok(resp) if resp.status == 200 || resp.status == 202 => emit(
                        &self.sink,
                        GatewayResult::Cancelled {
                            cmd_id,
                            client_id,
                            http: resp.status,
                            latency_us: resp.latency_us,
                        },
                    ),
                    Ok(resp) => {
                        if resp.status == 429 {
                            self.rate_limited(cmd_id, "orderCancel");
                        }
                        let (code, message) = parse_error(&resp.body);
                        emit(
                            &self.sink,
                            GatewayResult::CancelFailed {
                                cmd_id,
                                client_id,
                                http: resp.status,
                                code,
                                message,
                            },
                        );
                    }
                    Err(e) => emit(
                        &self.sink,
                        GatewayResult::CancelFailed {
                            cmd_id,
                            client_id,
                            http: 0,
                            code: "TRANSPORT".into(),
                            message: e.to_string(),
                        },
                    ),
                }
            }
            Command::CancelAll { cmd_id, symbol, .. } => {
                self.budget.lock().try_spend(Class::Safety, 1.0, now);
                // One retry: a cancel-all is a safety action.
                for attempt in 0..2 {
                    match self.rest.cancel_all(Some(self.symbol(symbol))).await {
                        Ok(resp) if resp.ok() => {
                            emit(
                                &self.sink,
                                GatewayResult::CancelAllDone { cmd_id, symbol, http: resp.status },
                            );
                            return;
                        }
                        Ok(resp) => {
                            if resp.status == 429 {
                                self.rate_limited(cmd_id, "orderCancelAll");
                            }
                            if attempt == 1 {
                                let (_, message) = parse_error(&resp.body);
                                emit(
                                    &self.sink,
                                    GatewayResult::CancelAllFailed {
                                        cmd_id,
                                        symbol,
                                        http: resp.status,
                                        message,
                                    },
                                );
                            }
                        }
                        Err(e) if attempt == 1 => emit(
                            &self.sink,
                            GatewayResult::CancelAllFailed {
                                cmd_id,
                                symbol,
                                http: 0,
                                message: e.to_string(),
                            },
                        ),
                        Err(_) => {}
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                }
            }
        }
    }
}

/// Count of 429s in a budget, for the status page.
pub fn budget_status(b: &Mutex<Budget>) -> BTreeMap<&'static str, f64> {
    let now = crate::bpx::rest::now_ms();
    let mut b = b.lock();
    BTreeMap::from([
        ("headroom", b.headroom(now)),
        ("total_429", b.total_429 as f64),
        ("denied", b.denied as f64),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resp(body: &str) -> RestResp {
        RestResp { status: 200, body: body.into(), latency_us: 1, cache_headers: vec![] }
    }

    #[test]
    fn batch_outcomes_map_per_order() {
        let r = resp(
            r#"[{"id":"11","clientId":5,"status":"New"},{"code":"INVALID_ORDER","message":"Price out of bounds"}]"#,
        );
        let o = place_outcomes(&[5, 6], &r);
        assert!(matches!(&o[0], PlaceOutcome::Ack { client_id: 5, order_id, .. } if order_id == "11"));
        assert!(
            matches!(&o[1], PlaceOutcome::Rejected { client_id: 6, code, .. } if code == "INVALID_ORDER")
        );
        let single = place_outcomes(&[7], &resp(r#"{"id":"12","status":"New"}"#));
        assert!(matches!(&single[0], PlaceOutcome::Ack { client_id: 7, .. }));
    }
}
