//! Backpack request signing (Ed25519).
//!
//! The signing string is `instruction=<name>&<k=v sorted by key>&timestamp=<ts>&window=<w>`.
//! A batch joins one `instruction=orderExecute&<sorted params>` per order with
//! `&`, then appends `&timestamp=..&window=..` once.
//!
//! Every value is built once as a [`Param`] and both the signing string and
//! the JSON body / query string are rendered from it, so the two can never
//! differ byte for byte. `None` fields are simply never pushed.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::{Signer, SigningKey};
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Map, Value};

/// A request parameter value: strings for decimals and ids, integers for
/// `clientId`, booleans for flags.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Param {
    Str(String),
    Int(u64),
    Bool(bool),
}

impl Param {
    /// The text that goes into the signing string (and the query string).
    pub fn sign_repr(&self) -> String {
        match self {
            Param::Str(s) => s.clone(),
            Param::Int(n) => n.to_string(),
            Param::Bool(b) => if *b { "true" } else { "false" }.to_owned(),
        }
    }

    pub fn json(&self) -> Value {
        match self {
            Param::Str(s) => Value::String(s.clone()),
            Param::Int(n) => Value::from(*n),
            Param::Bool(b) => Value::Bool(*b),
        }
    }
}

pub type Params = Vec<(&'static str, Param)>;

pub fn s(v: impl Into<String>) -> Param {
    Param::Str(v.into())
}

/// The JSON object for one request or one batch element.
pub fn params_json(params: &Params) -> Value {
    let mut m = Map::new();
    for (k, v) in params {
        m.insert((*k).to_owned(), v.json());
    }
    Value::Object(m)
}

/// `k=v&k=v` in key order, for GET/DELETE query strings.
pub fn query_string(params: &Params) -> String {
    let mut sorted: Vec<_> = params.iter().collect();
    sorted.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    sorted.iter().map(|(k, v)| format!("{k}={}", url_encode(&v.sign_repr()))).collect::<Vec<_>>().join("&")
}

fn url_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

pub struct BpxSigner {
    key: SigningKey,
    verifying_b64: String,
}

impl std::fmt::Debug for BpxSigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BpxSigner").field("verifying_key", &self.verifying_b64).finish_non_exhaustive()
    }
}

impl BpxSigner {
    /// `secret_b64` is the base64 32-byte Ed25519 seed.
    pub fn from_seed_b64(secret_b64: &SecretString) -> anyhow::Result<Self> {
        let raw = B64
            .decode(secret_b64.expose_secret().trim())
            .map_err(|_| anyhow::anyhow!("BPX_API_SECRET is not valid base64"))?;
        let seed: [u8; 32] = raw
            .as_slice()
            .try_into()
            .map_err(|_| anyhow::anyhow!("BPX_API_SECRET must decode to 32 bytes, got {}", raw.len()))?;
        Ok(Self::from_seed(seed))
    }

    pub fn from_seed(seed: [u8; 32]) -> Self {
        let key = SigningKey::from_bytes(&seed);
        let verifying_b64 = B64.encode(key.verifying_key().to_bytes());
        Self { key, verifying_b64 }
    }

    pub fn verifying_key_b64(&self) -> &str {
        &self.verifying_b64
    }

    /// Check that the configured public key (`BPX_API_KEY`) is this secret's.
    pub fn matches(&self, api_key_b64: &str) -> bool {
        self.verifying_b64 == api_key_b64.trim()
    }

    fn sorted_pairs(params: &Params) -> String {
        let mut sorted: Vec<_> = params.iter().collect();
        sorted.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
        sorted.iter().map(|(k, v)| format!("&{k}={}", v.sign_repr())).collect()
    }

    /// `instruction=<instr>&<sorted params>&timestamp=<ts>&window=<w>`.
    pub fn signing_string(instr: &str, params: &Params, ts: i64, window: u64) -> String {
        format!("instruction={instr}{}&timestamp={ts}&window={window}", Self::sorted_pairs(params))
    }

    /// For `POST /api/v1/orders`.
    pub fn batch_signing_string(orders: &[Params], ts: i64, window: u64) -> String {
        let body: Vec<String> =
            orders.iter().map(|o| format!("instruction=orderExecute{}", Self::sorted_pairs(o))).collect();
        format!("{}&timestamp={ts}&window={window}", body.join("&"))
    }

    pub fn sign(&self, msg: &str) -> String {
        B64.encode(self.key.sign(msg.as_bytes()).to_bytes())
    }

    pub fn headers(&self, sig_b64: &str, ts: i64, window: u64) -> [(&'static str, String); 4] {
        [
            ("X-API-Key", self.verifying_b64.clone()),
            ("X-Signature", sig_b64.to_owned()),
            ("X-Timestamp", ts.to_string()),
            ("X-Window", window.to_string()),
        ]
    }

    /// Sign one request; returns the four auth headers.
    pub fn sign_request(
        &self,
        instr: &str,
        params: &Params,
        ts: i64,
        window: u64,
    ) -> [(&'static str, String); 4] {
        let sig = self.sign(&Self::signing_string(instr, params, ts, window));
        self.headers(&sig, ts, window)
    }

    /// The private WebSocket subscribe signature array:
    /// `[verifying key, signature, ts, window]` over `instruction=subscribe&timestamp=..&window=..`.
    pub fn ws_signature(&self, ts: i64, window: u64) -> [String; 4] {
        let sig = self.sign(&format!("instruction=subscribe&timestamp={ts}&window={window}"));
        [self.verifying_b64.clone(), sig, ts.to_string(), window.to_string()]
    }
}

/// Cancel by exactly one id. Sending both breaks verification on the venue,
/// so the type makes it impossible.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CancelId {
    Order(String),
    Client(u32),
}

pub fn cancel_params(symbol: &str, id: &CancelId) -> Params {
    let mut p: Params = vec![("symbol", s(symbol))];
    match id {
        CancelId::Order(o) => p.push(("orderId", s(o.clone()))),
        CancelId::Client(c) => p.push(("clientId", Param::Int(u64::from(*c)))),
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fixed test seed: never a real key.
    pub const TEST_SEED: [u8; 32] = [7u8; 32];

    fn order(client: u64, price: &str, side: &str) -> Params {
        vec![
            ("symbol", s("SOL_USDC")),
            ("side", s(side)),
            ("orderType", s("Limit")),
            ("price", s(price)),
            ("quantity", s("1.75")),
            ("clientId", Param::Int(client)),
            ("timeInForce", s("GTC")),
            ("postOnly", Param::Bool(true)),
            ("selfTradePrevention", s("RejectTaker")),
        ]
    }

    #[test]
    fn appendix_a_single_order() {
        let got = BpxSigner::signing_string(
            "orderExecute",
            &order(268_435_457, "142.31", "Bid"),
            1_764_763_200_000,
            1000,
        );
        assert_eq!(
            got,
            "instruction=orderExecute&clientId=268435457&orderType=Limit&postOnly=true&price=142.31&quantity=1.75&selfTradePrevention=RejectTaker&side=Bid&symbol=SOL_USDC&timeInForce=GTC&timestamp=1764763200000&window=1000"
        );
    }

    #[test]
    fn appendix_a_cancel_and_cancel_all() {
        let p = cancel_params("SOL_USDC", &CancelId::Order("28".into()));
        assert_eq!(
            BpxSigner::signing_string("orderCancel", &p, 1_764_763_200_000, 5000),
            "instruction=orderCancel&orderId=28&symbol=SOL_USDC&timestamp=1764763200000&window=5000"
        );
        let p: Params = vec![("symbol", s("SOL_USDC"))];
        assert_eq!(
            BpxSigner::signing_string("orderCancelAll", &p, 1_764_763_200_000, 5000),
            "instruction=orderCancelAll&symbol=SOL_USDC&timestamp=1764763200000&window=5000"
        );
    }

    #[test]
    fn appendix_a_batch_of_two() {
        let got = BpxSigner::batch_signing_string(
            &[order(268_435_458, "142.31", "Bid"), order(268_435_459, "142.45", "Ask")],
            1_764_763_200_000,
            1000,
        );
        assert_eq!(
            got,
            "instruction=orderExecute&clientId=268435458&orderType=Limit&postOnly=true&price=142.31&quantity=1.75&selfTradePrevention=RejectTaker&side=Bid&symbol=SOL_USDC&timeInForce=GTC&instruction=orderExecute&clientId=268435459&orderType=Limit&postOnly=true&price=142.45&quantity=1.75&selfTradePrevention=RejectTaker&side=Ask&symbol=SOL_USDC&timeInForce=GTC&timestamp=1764763200000&window=1000"
        );
    }

    #[test]
    fn ws_subscribe_string_and_signature_verify() {
        let signer = BpxSigner::from_seed(TEST_SEED);
        let [vk, sig, ts, w] = signer.ws_signature(1_764_763_200_000, 5000);
        assert_eq!((ts.as_str(), w.as_str()), ("1764763200000", "5000"));
        let vk_bytes: [u8; 32] = B64.decode(vk).unwrap().try_into().unwrap();
        let sig_bytes: [u8; 64] = B64.decode(sig).unwrap().try_into().unwrap();
        let verifying = ed25519_dalek::VerifyingKey::from_bytes(&vk_bytes).unwrap();
        verifying
            .verify_strict(
                b"instruction=subscribe&timestamp=1764763200000&window=5000",
                &ed25519_dalek::Signature::from_bytes(&sig_bytes),
            )
            .unwrap();
    }

    #[test]
    fn body_and_signing_string_come_from_one_value() {
        let p = order(268_435_457, "142.31", "Bid");
        let body = params_json(&p);
        assert_eq!(body["price"], "142.31");
        assert_eq!(body["clientId"], 268_435_457);
        assert_eq!(body["postOnly"], true);
        assert!(body.get("autoBorrow").is_none(), "absent fields stay absent");
    }

    #[test]
    fn seed_parsing_rejects_wrong_lengths() {
        assert!(BpxSigner::from_seed_b64(&SecretString::from("AAAA")).is_err());
        assert!(BpxSigner::from_seed_b64(&SecretString::from("not base64!")).is_err());
        let ok = SecretString::from(B64.encode(TEST_SEED));
        let signer = BpxSigner::from_seed_b64(&ok).unwrap();
        assert!(signer.matches(signer.verifying_key_b64()));
        assert!(!format!("{signer:?}").contains(&B64.encode(TEST_SEED)));
    }

    #[test]
    fn query_string_is_sorted_and_encoded() {
        let p: Params = vec![("symbol", s("SOL_USDC")), ("marketType", s("SPOT"))];
        assert_eq!(query_string(&p), "marketType=SPOT&symbol=SOL_USDC");
    }
}
