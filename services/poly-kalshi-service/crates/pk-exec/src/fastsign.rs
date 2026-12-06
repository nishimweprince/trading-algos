//! A synchronous order signer for the hot path.
//!
//! [`SdkSigner`] builds every order through the SDK's async builder (Decimal
//! checks, cached lookups behind awaits, its own allocations): about 2 ms a
//! signature when warm. [`DirectSigner`] does the same work in plain code:
//! the SDK's amount arithmetic, its `OrderV2` EIP-712 struct hash, one
//! keccak with the token's domain separator kept from warm-up, a synchronous
//! secp256k1 signature (and the deposit wallet's EIP-1271 wrap), and the
//! SDK's own `SignedOrder` serializer for the body.
//!
//! Each token must pass a parity check before it is signed here:
//! [`DirectSigner::warm`] has the SDK build and sign a throwaway order, signs
//! the same order (same salt and timestamp) itself, and keeps the token only
//! if the two bodies are byte-identical (ECDSA here is deterministic, RFC
//! 6979). A token that is not warm, or failed the check, is signed by the SDK.

use std::collections::HashMap;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use alloy::primitives::{Address, B256, U256, keccak256};
use alloy::signers::SignerSync as _;
use alloy::signers::local::PrivateKeySigner;
use alloy::sol_types::{Eip712Domain, SolStruct as _, SolValue as _};
use parking_lot::Mutex;
use polymarket_client_sdk_v2::auth::ApiKey;
use polymarket_client_sdk_v2::clob::types::{OrderPayload, OrderSignature, OrderType, OrderV2, SignedOrder};
use polymarket_client_sdk_v2::{POLYGON, contract_config};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive as _;

use crate::auth::L2Creds;
use crate::signing::{OrderSigner, OrderSpec, SdkSigner, Side, SignedBody, Tif};

/// The SDK's (private) EIP-712 type strings, for the deposit wallet's wrap.
const ORDER_TYPE_STRING: &str = concat!(
    "Order(uint256 salt,address maker,address signer,uint256 tokenId,",
    "uint256 makerAmount,uint256 takerAmount,uint8 side,uint8 signatureType,",
    "uint256 timestamp,bytes32 metadata,bytes32 builder)"
);
const SOLADY_TYPE_STRING: &str = concat!(
    "TypedDataSign(Order contents,string name,string version,uint256 chainId,",
    "address verifyingContract,bytes32 salt)",
    "Order(uint256 salt,address maker,address signer,uint256 tokenId,",
    "uint256 makerAmount,uint256 takerAmount,uint8 side,uint8 signatureType,",
    "uint256 timestamp,bytes32 metadata,bytes32 builder)"
);
/// `SignatureType::Poly1271`, the deposit wallet.
const POLY_1271: u8 = 3;
/// The SDK's lot size (size decimals) and USDC decimals.
const LOT_SIZE_SCALE: u32 = 2;
const USDC_DECIMALS: u32 = 6;
/// `Number.MAX_SAFE_INTEGER`: the CLOB reads the salt as a JSON number.
const SALT_MASK: u64 = (1 << 53) - 1;

/// What a token's orders share, fixed at warm-up.
#[derive(Clone, Debug)]
pub struct TokenCtx {
    token_id: U256,
    v3: bool,
    tick: Decimal,
    maker: Address,
    signer: Address,
    sig_type: u8,
    owner: ApiKey,
    /// The exchange domain's separator (V2 or V3, neg-risk or not).
    domain_sep: B256,
}

/// The order a spec stands for, at a given salt and timestamp. Pure.
pub fn order_for(ctx: &TokenCtx, spec: &OrderSpec, salt: u64, timestamp_ms: u64) -> anyhow::Result<OrderV2> {
    let (price, size, tick) = (spec.price, spec.size, ctx.tick);
    anyhow::ensure!(!price.is_sign_negative(), "negative price {price}");
    anyhow::ensure!(price.scale() <= tick.scale(), "price {price} finer than the tick {tick}");
    anyhow::ensure!(price >= tick && price <= Decimal::ONE - tick, "price {price} outside the tick range {tick}");
    anyhow::ensure!((price % tick).is_zero(), "price {price} off the tick {tick}");
    anyhow::ensure!(size.scale() <= LOT_SIZE_SCALE, "size {size} has more than {LOT_SIZE_SCALE} decimals");
    anyhow::ensure!(!size.is_zero() && !size.is_sign_negative(), "size {size}");
    let notional = (size * price).trunc_with_scale(tick.scale() + LOT_SIZE_SCALE);
    let (maker_amount, taker_amount) = match spec.side {
        Side::Buy => (notional, size),
        Side::Sell => (size, notional),
    };
    let mut o = OrderV2::default();
    o.salt = U256::from(salt & SALT_MASK);
    o.maker = ctx.maker;
    o.signer = ctx.signer;
    o.tokenId = ctx.token_id;
    o.makerAmount = U256::from(fixed(maker_amount)?);
    o.takerAmount = U256::from(fixed(taker_amount)?);
    o.side = match spec.side {
        Side::Buy => 0,
        Side::Sell => 1,
    };
    o.signatureType = ctx.sig_type;
    o.timestamp = U256::from(timestamp_ms);
    Ok(o)
}

/// The SDK's `to_fixed_u128`: 6-decimal base units.
fn fixed(d: Decimal) -> anyhow::Result<u128> {
    d.normalize()
        .trunc_with_scale(USDC_DECIMALS)
        .mantissa()
        .to_u128()
        .ok_or_else(|| anyhow::anyhow!("amount {d} out of range"))
}

/// The CLOB body for `order`, signed with `key`. Pure (but for the signature's own work).
pub fn sign_order(
    ctx: &TokenCtx,
    key: &PrivateKeySigner,
    order: OrderV2,
    order_type: OrderType,
    post_only: Option<bool>,
) -> anyhow::Result<Vec<u8>> {
    let contents = order.eip712_hash_struct();
    let signature = if ctx.sig_type == POLY_1271 {
        let typed = keccak256(
            (
                keccak256(SOLADY_TYPE_STRING.as_bytes()),
                contents,
                keccak256(b"DepositWallet"),
                keccak256(b"1"),
                U256::from(POLYGON),
                order.signer,
                B256::ZERO,
            )
                .abi_encode(),
        );
        let inner = key.sign_hash_sync(&digest(ctx.domain_sep, typed))?;
        let mut s = String::with_capacity(2 + 130 + 128 + ORDER_TYPE_STRING.len() * 2 + 4);
        s.push_str(&inner.to_string());
        s.push_str(&alloy::hex::encode(ctx.domain_sep));
        s.push_str(&alloy::hex::encode(contents));
        s.push_str(&alloy::hex::encode(ORDER_TYPE_STRING.as_bytes()));
        s.push_str(&alloy::hex::encode((ORDER_TYPE_STRING.len() as u16).to_be_bytes()));
        OrderSignature::Wrapped(s)
    } else {
        OrderSignature::Ecdsa(key.sign_hash_sync(&digest(ctx.domain_sep, contents))?)
    };
    let payload = if ctx.v3 { OrderPayload::new_v3(order, U256::ZERO) } else { OrderPayload::new(order, U256::ZERO) };
    let signed = SignedOrder::builder()
        .payload(payload)
        .signature(signature)
        .order_type(order_type)
        .owner(ctx.owner)
        .maybe_post_only(post_only)
        .build();
    Ok(serde_json::to_vec(&signed)?)
}

/// EIP-712: keccak(0x1901 ‖ domain separator ‖ struct hash).
fn digest(domain_sep: B256, struct_hash: B256) -> B256 {
    let mut input = [0_u8; 66];
    input[0] = 0x19;
    input[1] = 0x01;
    input[2..34].copy_from_slice(domain_sep.as_slice());
    input[34..66].copy_from_slice(struct_hash.as_slice());
    keccak256(input)
}

/// The exchange's EIP-712 domain separator, as the SDK's `sign` chooses it.
pub fn domain_separator(v3: bool, neg_risk: bool) -> anyhow::Result<B256> {
    let cfg = contract_config(POLYGON, if v3 { false } else { neg_risk })
        .ok_or_else(|| anyhow::anyhow!("no contract config for neg_risk={neg_risk}"))?;
    let exchange = if v3 { cfg.exchange_v3 } else { cfg.exchange_v2 }
        .ok_or_else(|| anyhow::anyhow!("no {} exchange", if v3 { "V3" } else { "V2" }))?;
    let domain = Eip712Domain::new(
        Some("Polymarket CTF Exchange".into()),
        Some(if v3 { "3" } else { "2" }.into()),
        Some(U256::from(POLYGON)),
        Some(exchange),
        None,
    );
    Ok(domain.hash_struct())
}

fn tif_type(t: Tif) -> OrderType {
    match t {
        Tif::Gtc => OrderType::GTC,
        Tif::Fak => OrderType::FAK,
    }
}

/// [`SdkSigner`] for warm-up and fallback, a direct signature for warm tokens.
pub struct DirectSigner {
    sdk: SdkSigner,
    tokens: Mutex<HashMap<String, Arc<TokenCtx>>>,
    salt: AtomicU64,
    /// Signed here / by the SDK fallback / tokens refused by the parity check.
    pub direct_n: AtomicU64,
    pub fallback_n: AtomicU64,
    pub parity_failures: AtomicU64,
}

impl DirectSigner {
    pub fn new(sdk: SdkSigner) -> Self {
        let seed = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1);
        Self {
            sdk,
            tokens: Mutex::new(HashMap::new()),
            salt: AtomicU64::new(seed),
            direct_n: AtomicU64::new(0),
            fallback_n: AtomicU64::new(0),
            parity_failures: AtomicU64::new(0),
        }
    }

    pub fn address(&self) -> String {
        self.sdk.address()
    }

    /// The SDK's own signature (warming its per-token lookups), uncounted.
    pub async fn sdk_sign(&self, spec: &OrderSpec) -> anyhow::Result<SignedBody> {
        self.sdk.sign(spec).await
    }

    pub fn is_warm(&self, token: &str) -> bool {
        self.tokens.lock().contains_key(token)
    }

    /// A fresh salt: unique per order (splitmix64 of a counter), under 2^53.
    fn next_salt(&self) -> u64 {
        let mut z = self.salt.fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) & SALT_MASK
    }

    /// Readies `token` for direct signing: the SDK's lookups, then the parity
    /// check (the SDK's signed throwaway against this signer's, byte for byte).
    /// Errors leave the token on the SDK path.
    pub async fn warm(&self, token: &str, min_size: Decimal) -> anyhow::Result<()> {
        if self.is_warm(token) {
            return Ok(());
        }
        let (client, key) = self.sdk.sdk();
        let sdk_tick = client.tick_size(U256::from_str(token)?).await?.minimum_tick_size.as_decimal();
        let spec = OrderSpec {
            token: token.to_owned(),
            side: Side::Buy,
            price: sdk_tick,
            size: min_size.max(Decimal::ONE).trunc_with_scale(LOT_SIZE_SCALE),
            tif: Tif::Fak,
            post_only: false,
        };
        let signable = self.sdk.signable(&spec).await?;
        let (order, v3) = match &signable.payload {
            OrderPayload::V3(p) => (p.order.clone(), true),
            OrderPayload::V2(p) => (p.order.clone(), false),
            _ => anyhow::bail!("{token}: a V1 order (not signed directly)"),
        };
        let neg_risk = if v3 { false } else { client.neg_risk(order.tokenId).await?.neg_risk };
        let order_type = signable.order_type.clone();
        let post_only = signable.post_only;
        let theirs = serde_json::to_vec(&client.sign(key, signable).await?)?;
        let owner: ApiKey = {
            let v: serde_json::Value = serde_json::from_slice(&theirs)?;
            ApiKey::parse_str(v["owner"].as_str().unwrap_or_default())?
        };
        let ctx = TokenCtx {
            token_id: order.tokenId,
            v3,
            tick: sdk_tick,
            maker: order.maker,
            signer: order.signer,
            sig_type: order.signatureType,
            owner,
            domain_sep: domain_separator(v3, neg_risk)?,
        };
        let ours = sign_order(&ctx, key, order, order_type, post_only)?;
        if ours != theirs {
            self.parity_failures.fetch_add(1, Ordering::Relaxed);
            anyhow::bail!(
                "{token}: direct signature differs from the SDK's (kept on the SDK)\n ours  {}\n theirs {}",
                String::from_utf8_lossy(&ours),
                String::from_utf8_lossy(&theirs)
            );
        }
        self.tokens.lock().insert(token.to_owned(), Arc::new(ctx));
        Ok(())
    }

    /// The direct signature for a warm token (None when not warm).
    pub fn sign_now(&self, spec: &OrderSpec) -> Option<anyhow::Result<SignedBody>> {
        let ctx = self.tokens.lock().get(&spec.token).cloned()?;
        let t0 = Instant::now();
        let ts = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        let r = order_for(&ctx, spec, self.next_salt(), ts)
            .and_then(|o| sign_order(&ctx, self.sdk.sdk().1, o, tif_type(spec.tif), Some(spec.post_only)));
        Some(r.map(|body| {
            self.direct_n.fetch_add(1, Ordering::Relaxed);
            SignedBody { spec: spec.clone(), body, signed_at: Instant::now(), sign_time: t0.elapsed() }
        }))
    }
}

impl OrderSigner for DirectSigner {
    async fn sign(&self, spec: &OrderSpec) -> anyhow::Result<SignedBody> {
        if let Some(r) = self.sign_now(spec) {
            return r;
        }
        self.fallback_n.fetch_add(1, Ordering::Relaxed);
        self.sdk.sign(spec).await
    }

    fn creds(&self) -> &L2Creds {
        self.sdk.creds()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
    const TOKEN: &str = "71321045679252212594626385532706912750332728571942532289631379312455583992563";
    const API_KEY: &str = "0b0c7c6e-2b8f-4f4e-9d55-7c2f3b1a9e11";
    const FUNDER: Address = alloy::primitives::address!("0x59316c3d15C292D2c7a9EC206eCB6c6bAAdeAd3e");

    /// The golden vectors the SDK's own types produced (pk-exec/tests/clob_vectors.rs).
    fn vector(name: &str) -> String {
        let text = include_str!("testdata/clob_vectors.txt");
        text.lines().find_map(|l| l.strip_prefix(&format!("{name}="))).unwrap().to_owned()
    }

    fn ctx(maker: Address, signer: Address, sig_type: u8) -> TokenCtx {
        TokenCtx {
            token_id: U256::from_str(TOKEN).unwrap(),
            v3: false,
            tick: Decimal::new(1, 2),
            maker,
            signer,
            sig_type,
            owner: ApiKey::parse_str(API_KEY).unwrap(),
            domain_sep: domain_separator(false, false).unwrap(),
        }
    }

    fn spec(price: Decimal, size: Decimal, side: Side) -> OrderSpec {
        OrderSpec { token: TOKEN.into(), side, price, size, tif: Tif::Gtc, post_only: true }
    }

    #[test]
    fn the_v2_domain_matches_the_vectors() {
        assert_eq!(format!("{}", domain_separator(false, false).unwrap()), vector("domain_v2"));
    }

    #[test]
    fn eoa_and_deposit_wallet_bodies_match_the_sdk_vectors() {
        let key = PrivateKeySigner::from_str(KEY).unwrap();
        let eoa = key.address();
        // EOA: 5 shares at 0.47 (2.35 USDC for 5 shares).
        let c = ctx(eoa, eoa, 0);
        let o = order_for(&c, &spec(Decimal::new(47, 2), Decimal::new(5, 0), Side::Buy), 123_456_789, 1_761_500_000_123).unwrap();
        assert_eq!((o.makerAmount, o.takerAmount), (U256::from(2_350_000), U256::from(5_000_000)));
        let body = sign_order(&c, &key, o, OrderType::GTC, Some(true)).unwrap();
        assert_eq!(String::from_utf8(body).unwrap(), vector("eoa_body"));
        // Deposit wallet: 7 shares at 0.31, the EIP-1271 wrap.
        let c = ctx(FUNDER, FUNDER, POLY_1271);
        let o = order_for(&c, &spec(Decimal::new(31, 2), Decimal::new(7, 0), Side::Buy), 987_654_321, 1_761_500_000_123).unwrap();
        let body = sign_order(&c, &key, o, OrderType::GTC, Some(true)).unwrap();
        assert_eq!(String::from_utf8(body).unwrap(), vector("dw_body"));
    }

    #[test]
    fn amounts_follow_the_sdk_truncation() {
        let key = PrivateKeySigner::from_str(KEY).unwrap();
        let c = ctx(key.address(), key.address(), 0);
        // 9.25 shares at 0.54 = 4.995 USDC; sold: 9.25 shares for 4.995.
        let b = order_for(&c, &spec(Decimal::new(54, 2), Decimal::new(925, 2), Side::Buy), 1, 1).unwrap();
        assert_eq!((b.makerAmount, b.takerAmount, b.side), (U256::from(4_995_000), U256::from(9_250_000), 0));
        let s = order_for(&c, &spec(Decimal::new(54, 2), Decimal::new(925, 2), Side::Sell), 1, 1).unwrap();
        assert_eq!((s.makerAmount, s.takerAmount, s.side), (U256::from(9_250_000), U256::from(4_995_000), 1));
        // A 0.001 tick: 8.13 at 0.987 = 8.02431 (scale 3 + 2 = 5 decimals kept).
        let mut c3 = c.clone();
        c3.tick = Decimal::new(1, 3);
        let f = order_for(&c3, &spec(Decimal::new(987, 3), Decimal::new(813, 2), Side::Buy), 1, 1).unwrap();
        assert_eq!(f.makerAmount, U256::from(8_024_310));
        // Off-tick, out of range and over-precise orders are refused, as by the SDK.
        assert!(order_for(&c, &spec(Decimal::new(545, 3), Decimal::ONE, Side::Buy), 1, 1).is_err());
        assert!(order_for(&c, &spec(Decimal::new(100, 2), Decimal::ONE, Side::Buy), 1, 1).is_err());
        assert!(order_for(&c, &spec(Decimal::new(50, 2), Decimal::new(1001, 3), Side::Buy), 1, 1).is_err());
    }

    #[test]
    fn fak_bodies_say_fak_and_salts_stay_under_2_53() {
        let key = PrivateKeySigner::from_str(KEY).unwrap();
        let c = ctx(key.address(), key.address(), 0);
        let o = order_for(&c, &spec(Decimal::new(47, 2), Decimal::new(5, 0), Side::Buy), u64::MAX, 1).unwrap();
        assert!(o.salt <= U256::from(SALT_MASK));
        let body = String::from_utf8(sign_order(&c, &key, o, OrderType::FAK, Some(false)).unwrap()).unwrap();
        assert!(body.contains(r#""orderType":"FAK""#) && body.contains(r#""postOnly":false"#), "{body}");
    }

    #[test]
    fn a_direct_signature_takes_well_under_a_millisecond() {
        let key = PrivateKeySigner::from_str(KEY).unwrap();
        let c = ctx(FUNDER, FUNDER, POLY_1271);
        let s = spec(Decimal::new(54, 2), Decimal::new(925, 2), Side::Buy);
        let n = 200;
        let t0 = Instant::now();
        for i in 0..n {
            let o = order_for(&c, &s, i, 1).unwrap();
            std::hint::black_box(sign_order(&c, &key, o, OrderType::FAK, Some(false)).unwrap());
        }
        let per = t0.elapsed() / n as u32;
        eprintln!("direct sign (deposit wallet): {per:?} each");
        assert!(per.as_micros() < 1_000, "{per:?}");
    }
}
