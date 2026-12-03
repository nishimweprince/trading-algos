//! Backpack wire formats, parsed leniently: numbers may arrive as strings or
//! numbers, enum casing is not trusted (`[VERIFY]` in M6), and an unknown
//! value is kept as text for the journal rather than guessed.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::types::{
    AssetBalance, BpxOrderUpdate, FillRec, Level, OpenOrder, Side, ji64, jnum, jstr, ju64, levels,
};

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MarketInfo {
    pub symbol: String,
    pub base: String,
    pub quote: String,
    pub market_type: String,
    pub state: String,
    pub tick: String,
    pub step: String,
    pub min_qty: Option<String>,
    pub max_qty: Option<String>,
    pub min_price: Option<String>,
    pub max_price: Option<String>,
    pub max_multiplier: Option<f64>,
    pub min_multiplier: Option<f64>,
}

pub fn parse_markets(v: &Value) -> anyhow::Result<Vec<MarketInfo>> {
    let arr = v.as_array().ok_or_else(|| anyhow::anyhow!("markets: not an array"))?;
    let mut out = Vec::new();
    for m in arr {
        let g = |k: &str| m.get(k).and_then(jstr);
        let price = m.pointer("/filters/price");
        let qty = m.pointer("/filters/quantity");
        let pf = |k: &str| price.and_then(|p| p.get(k)).and_then(jstr);
        let qf = |k: &str| qty.and_then(|p| p.get(k)).and_then(jstr);
        let (Some(symbol), Some(tick), Some(step)) = (g("symbol"), pf("tickSize"), qf("stepSize")) else {
            continue;
        };
        out.push(MarketInfo {
            symbol,
            base: g("baseSymbol").unwrap_or_default(),
            quote: g("quoteSymbol").unwrap_or_default(),
            market_type: g("marketType").unwrap_or_default(),
            state: g("orderBookState").unwrap_or_default(),
            tick,
            step,
            min_qty: qf("minQuantity"),
            max_qty: qf("maxQuantity"),
            min_price: pf("minPrice"),
            max_price: pf("maxPrice"),
            max_multiplier: price.and_then(|p| p.get("maxMultiplier")).and_then(jnum),
            min_multiplier: price.and_then(|p| p.get("minMultiplier")).and_then(jnum),
        });
    }
    Ok(out)
}

#[derive(Clone, Debug, PartialEq)]
pub struct DepthSnapshot {
    pub last_update_id: u64,
    pub bids: Vec<Level>,
    pub asks: Vec<Level>,
}

pub fn parse_depth(v: &Value) -> anyhow::Result<DepthSnapshot> {
    let last_update_id =
        v.get("lastUpdateId").and_then(ju64).ok_or_else(|| anyhow::anyhow!("depth: no lastUpdateId"))?;
    Ok(DepthSnapshot { last_update_id, bids: levels(v.get("bids")), asks: levels(v.get("asks")) })
}

/// `{"SOL": {"available": "1.2", "locked": "0", "staked": "0"}, ...}`
pub fn parse_balances(v: &Value) -> anyhow::Result<BTreeMap<String, AssetBalance>> {
    let obj = v.as_object().ok_or_else(|| anyhow::anyhow!("capital: not an object"))?;
    Ok(obj
        .iter()
        .map(|(asset, b)| {
            (
                asset.clone(),
                AssetBalance {
                    available: b.get("available").and_then(jnum).unwrap_or(0.0),
                    locked: b.get("locked").and_then(jnum).unwrap_or(0.0),
                },
            )
        })
        .collect())
}

fn client_id(v: Option<&Value>) -> Option<u32> {
    v.and_then(ju64).and_then(|x| u32::try_from(x).ok())
}

pub fn parse_open_orders(v: &Value) -> anyhow::Result<Vec<OpenOrder>> {
    let arr = v.as_array().ok_or_else(|| anyhow::anyhow!("orders: not an array"))?;
    Ok(arr
        .iter()
        .filter_map(|o| {
            Some(OpenOrder {
                symbol: o.get("symbol").and_then(jstr)?,
                order_id: o.get("id").and_then(jstr)?,
                client_id: client_id(o.get("clientId")),
                side: o.get("side").and_then(Value::as_str).and_then(Side::parse),
                price: o.get("price").and_then(jnum).unwrap_or(0.0),
                qty: o.get("quantity").and_then(jnum).unwrap_or(0.0),
                executed_qty: o.get("executedQuantity").and_then(jnum).unwrap_or(0.0),
            })
        })
        .collect())
}

/// `/wapi/v1/history/fills`: timestamps are ISO strings or ms numbers.
pub fn parse_fills(v: &Value) -> anyhow::Result<Vec<FillRec>> {
    let arr = v.as_array().ok_or_else(|| anyhow::anyhow!("fills: not an array"))?;
    Ok(arr
        .iter()
        .filter_map(|f| {
            let ts_ms = match f.get("timestamp") {
                Some(Value::String(s)) => chrono::DateTime::parse_from_rfc3339(s)
                    .map(|t| t.timestamp_millis())
                    .or_else(|_| {
                        chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f")
                            .map(|t| t.and_utc().timestamp_millis())
                    })
                    .ok()
                    .or_else(|| s.parse().ok()),
                Some(x) => ji64(x),
                None => None,
            }
            .unwrap_or(0);
            Some(FillRec {
                symbol: f.get("symbol").and_then(jstr)?,
                order_id: f.get("orderId").and_then(jstr)?,
                client_id: client_id(f.get("clientId")),
                trade_id: f.get("tradeId").and_then(ju64)?,
                side: f.get("side").and_then(Value::as_str).and_then(Side::parse)?,
                px: f.get("price").and_then(jnum)?,
                qty: f.get("quantity").and_then(jnum)?,
                fee: f.get("fee").and_then(jnum).unwrap_or(0.0),
                fee_symbol: f.get("feeSymbol").and_then(jstr).unwrap_or_default(),
                is_maker: f.get("isMaker").and_then(Value::as_bool).unwrap_or(false),
                ts_ms,
            })
        })
        .collect())
}

/// The `data` of an `account.orderUpdate` frame.
pub fn parse_order_update(d: &Value) -> Option<BpxOrderUpdate> {
    let f = |k: &str| d.get(k);
    Some(BpxOrderUpdate {
        event: f("e").and_then(jstr)?,
        event_us: f("E").and_then(ji64).unwrap_or(0),
        symbol: f("s").and_then(jstr)?,
        client_id: client_id(f("c")),
        order_id: f("i").and_then(jstr)?,
        side: f("S").and_then(Value::as_str).and_then(Side::parse),
        status: f("X").and_then(jstr),
        expiry_reason: f("R").and_then(jstr),
        price: f("p").and_then(jnum),
        qty: f("q").and_then(jnum),
        trade_id: f("t").and_then(ju64),
        fill_qty: f("l").and_then(jnum),
        fill_px: f("L").and_then(jnum),
        executed_qty: f("z").and_then(jnum),
        is_maker: f("m").and_then(Value::as_bool),
        fee: f("n").and_then(jnum),
        fee_symbol: f("N").and_then(jstr),
        post_only: f("y").and_then(Value::as_bool),
    })
}

/// A REST error body: `{"code": "...", "message": "..."}`, or plain text.
pub fn parse_error(body: &str) -> (String, String) {
    match serde_json::from_str::<Value>(body) {
        Ok(v) => (
            v.get("code").and_then(jstr).unwrap_or_else(|| "UNKNOWN".into()),
            v.get("message").and_then(jstr).unwrap_or_default().chars().take(200).collect(),
        ),
        Err(_) => ("UNKNOWN".into(), body.chars().take(200).collect()),
    }
}

/// Find every key mentioning a fee in the account response (`[VERIFY]` which
/// one carries the spot tier), with its value.
pub fn fee_fields(v: &Value) -> BTreeMap<String, Value> {
    v.as_object()
        .map(|o| {
            o.iter()
                .filter(|(k, _)| {
                    k.to_ascii_lowercase().contains("fee") || k.to_ascii_lowercase().contains("tier")
                })
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        })
        .unwrap_or_default()
}

/// Spot maker/taker fees in bps from the account response, if the fields
/// exist. Backpack reports fee rates as basis points or fractions
/// (`[VERIFY]`): a value below 0.01 is treated as a fraction.
pub fn account_spot_fees_bps(v: &Value) -> Option<(f64, f64)> {
    let pick = |names: &[&str]| names.iter().find_map(|n| v.get(*n).and_then(jnum));
    let maker = pick(&["spotMakerFee", "makerFee", "spotMakerFeeBps"])?;
    let taker = pick(&["spotTakerFee", "takerFee", "spotTakerFeeBps"])?;
    let to_bps = |x: f64| if x.abs() < 0.01 { x * 1e4 } else { x };
    Some((to_bps(maker), to_bps(taker)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn markets_parse_filters() {
        let v = json!([{
            "symbol": "SOL_USDC", "baseSymbol": "SOL", "quoteSymbol": "USDC", "marketType": "SPOT",
            "orderBookState": "Open",
            "filters": {"price": {"tickSize": "0.01", "minPrice": "0.01", "maxMultiplier": "1.25", "minMultiplier": "0.75"},
                        "quantity": {"stepSize": "0.01", "minQuantity": "0.01"}}
        }, {"symbol": "broken"}]);
        let m = parse_markets(&v).unwrap();
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].tick, "0.01");
        assert_eq!(m[0].max_multiplier, Some(1.25));
    }

    #[test]
    fn order_update_parses_appendix_b() {
        let d = json!({"e":"orderFill","E":1764763200223456_i64,"s":"SOL_USDC","c":268435457,"S":"Bid","o":"LIMIT","f":"GTC","q":"1.75","p":"142.31","X":"Filled","i":"11233","t":991,"l":"1.75","L":"142.31","z":"1.75","Z":"249.04","m":true,"n":"0.0014","N":"SOL","T":1764763200223000_i64,"O":"USER","y":true});
        let u = parse_order_update(&d).unwrap();
        assert_eq!(u.client_id, Some(268_435_457));
        assert_eq!(u.order_id, "11233");
        assert_eq!(u.side, Some(Side::Bid));
        assert_eq!(u.fill_qty, Some(1.75));
        assert_eq!(u.fee_symbol.as_deref(), Some("SOL"));
        assert_eq!(u.trade_id, Some(991));
    }

    #[test]
    fn depth_accepts_string_ids() {
        let v = json!({"lastUpdateId": "1002", "bids": [["142.30", "12.5"]], "asks": [["142.46", "3"]]});
        let d = parse_depth(&v).unwrap();
        assert_eq!(d.last_update_id, 1002);
        assert_eq!(d.bids[0].qty, 12.5);
    }

    #[test]
    fn fills_parse_iso_timestamps() {
        let v = json!([{"symbol":"SOL_USDC","orderId":"1","clientId":5,"tradeId":7,"side":"Bid","price":"10","quantity":"2","fee":"0.01","feeSymbol":"USDC","isMaker":true,"timestamp":"2026-12-03T10:00:00.123"}]);
        let f = parse_fills(&v).unwrap();
        assert_eq!(f[0].ts_ms % 1000, 123);
        assert!(f[0].is_maker);
    }

    #[test]
    fn fees_from_account_when_present() {
        assert_eq!(
            account_spot_fees_bps(&json!({"spotMakerFee": "0.0008", "spotTakerFee": "0.001"})),
            Some((8.0, 10.0))
        );
        assert_eq!(account_spot_fees_bps(&json!({"other": 1})), None);
    }
}
