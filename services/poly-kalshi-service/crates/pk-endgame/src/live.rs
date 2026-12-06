//! The live order path: FAK buys at the limit through the trader's own
//! `LiveExec` (signed by Polymarket's SDK, on a warm HTTP/2 connection), and
//! redemption of settled winners (relayer for a deposit wallet, on-chain for
//! an EOA). Reached only from `PK_EG_MODE=live` with `PK_EG_LIVE_CONFIRM=yes`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use pk_exec::presign::PresignCache;
use pk_exec::{
    ClobExec, CtfRedeemer, DirectSigner, FastReply, FastSender, LiveExec, LiveLimits, OrderSigner, OrderSpec, RawReply, RelayerConfig, SdkSigner, Side,
    Tif, Top,
    WalletConfig, WalletRedeemer, WarmConfig, WarmHttp,
};
use parking_lot::Mutex;
use rust_decimal::Decimal;
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};
use std::collections::HashMap;

use crate::config::Config;
use crate::engine::LiveResult;

pub enum Redeemer {
    Wallet(WalletRedeemer),
    Eoa(CtfRedeemer),
}

pub struct Exec {
    pub live: LiveExec<SdkSigner>,
    pub clob: Arc<ClobExec<SdkSigner>>,
    pub signature_type: u8,
    redeemer: Redeemer,
}

fn dec(x: f64, dp: u32) -> Decimal {
    Decimal::from_f64(x).unwrap_or_default().round_dp(dp)
}

impl Exec {
    pub async fn connect(cfg: &Config) -> anyhow::Result<Self> {
        let key = cfg.private_key.clone().unwrap_or_default();
        let wallet = WalletConfig {
            clob_url: cfg.clob_url.clone(),
            private_key: key.clone(),
            funder: cfg.funder.clone(),
            signature_type: cfg.signature_type,
        };
        let signer = Arc::new(SdkSigner::connect(&wallet).await?);
        tracing::info!(address = %signer.address(), "endgame order path authenticated");
        let http = WarmHttp::connect(WarmConfig::new(wallet.clob_url.parse()?)).await?;
        http.spawn_maintenance();
        let clob = Arc::new(ClobExec::new(http, signer, PresignCache::new(Duration::from_secs(10), 64)));
        let limits = LiveLimits {
            max_entry_px: dec((cfg.max_px + cfg.limit_offset).min(0.999), 3),
            max_notional: dec(cfg.max_open_cost_usd, 2),
            ..LiveLimits::default()
        };
        let live = LiveExec::new(clob.clone(), limits);
        let rpc = cfg.polygon_rpc_url.clone().unwrap_or_default();
        let collateral = cfg.redeem_collateral.as_deref();
        let redeemer = match (cfg.signature_type == 3, &cfg.funder) {
            (true, Some(funder)) => {
                let relayer = RelayerConfig {
                    url: cfg.relayer_url.clone(),
                    api_key: cfg.relayer_api_key.clone().unwrap_or_default(),
                    api_key_address: cfg.relayer_api_key_address.clone(),
                };
                Redeemer::Wallet(WalletRedeemer::new(relayer, &key, funder, collateral)?.with_rpc(&rpc).await?)
            }
            (true, None) => anyhow::bail!("a deposit wallet needs POLY_FUNDER"),
            (false, _) => Redeemer::Eoa(CtfRedeemer::connect(&rpc, &key, collateral).await?),
        };
        Ok(Self { live, clob, signature_type: cfg.signature_type, redeemer })
    }

    /// A FAK buy of `shares` at up to `limit`. The REST touch gives the tick
    /// and minimum size (the tick narrows to 0.001 near the edges).
    pub async fn enter(&self, token: &str, limit: f64, shares: f64) -> LiveResult {
        let t0 = Instant::now();
        let top = match self.clob.top(token).await {
            Ok(t) => t,
            Err(e) => return LiveResult { error: Some(format!("top: {e:#}")), ..Default::default() },
        };
        let ex = self.live.enter(token, dec(limit, 3), dec(shares, 2), &top, t0).await;
        LiveResult {
            shares: ex.shares,
            usd: ex.usd,
            order_id: ex.order_id,
            error: ex.error.or(ex.refused),
            ack_us: ex.decision_to_ack_us,
            ..Default::default()
        }
    }

    pub async fn redeem(&self, condition_id: &str) -> anyhow::Result<String> {
        let r = match &self.redeemer {
            Redeemer::Wallet(r) => pk_exec::Redeem::redeem(r, condition_id).await?,
            Redeemer::Eoa(r) => pk_exec::Redeem::redeem(r, condition_id).await?,
        };
        Ok(r.tx_hash)
    }

    pub async fn cash(&self) -> anyhow::Result<f64> {
        Ok(self.clob.balance(self.signature_type).await?.to_f64().unwrap_or(0.0))
    }
}

/// The simulated order path (`PK_EG_EXEC=sim`): the real wallet signs every
/// decision's order (never sent), and post-only probes that cannot fill
/// measure the round trip to the venue on a warm connection. Nothing here
/// can buy: there is no `LiveExec`, and every probe goes through
/// [`pk_exec::probe::probe_spec`]'s never-marketable guard.
pub struct SimExec {
    pub clob: Arc<ClobExec<SdkSigner>>,
    pub probe: pk_exec::Probe<SdkSigner>,
    pub signature_type: u8,
}

impl SimExec {
    pub async fn connect(cfg: &Config) -> anyhow::Result<Self> {
        let wallet = WalletConfig {
            clob_url: cfg.clob_url.clone(),
            private_key: cfg.private_key.clone().unwrap_or_default(),
            funder: cfg.funder.clone(),
            signature_type: cfg.signature_type,
        };
        let signer = Arc::new(SdkSigner::connect(&wallet).await?);
        tracing::info!(address = %signer.address(), "endgame sim: order path authenticated (probes only)");
        let http = WarmHttp::connect(WarmConfig::new(wallet.clob_url.parse()?)).await?;
        http.spawn_maintenance();
        let clob = Arc::new(ClobExec::new(http, signer, PresignCache::new(Duration::from_secs(10), 64)));
        let limits = pk_exec::ProbeLimits {
            back_ticks: cfg.probe_back_ticks,
            max_notional: dec(cfg.probe_max_usd, 2),
            max_open: 1,
        };
        let probe = pk_exec::Probe::new(clob.clone(), limits);
        Ok(Self { clob, probe, signature_type: cfg.signature_type })
    }

    /// Signs (never sends) the FAK buy a live entry would send: the time it took, µs.
    pub async fn sign_only(&self, token: &str, limit: f64, shares: f64) -> anyhow::Result<u64> {
        use pk_exec::OrderSigner;
        let spec = pk_exec::OrderSpec {
            token: token.to_owned(),
            side: pk_exec::Side::Buy,
            price: dec(limit, 3),
            size: dec(shares, 2),
            tif: pk_exec::Tif::Fak,
            post_only: false,
        };
        let t0 = Instant::now();
        let signed = self.clob.signer.sign(&spec).await?;
        drop(signed);
        Ok(t0.elapsed().as_micros() as u64)
    }

    /// One probe on `token`: post (post-only, far under the bid), then cancel.
    pub async fn probe_once(&self, token: &str) -> anyhow::Result<pk_exec::probe::ProbeOutcome> {
        let top = self.clob.top(token).await?;
        Ok(self.probe.run_once(token, &top, Instant::now(), pk_exec::Trigger::Cadence).await)
    }

    pub async fn cash(&self) -> anyhow::Result<f64> {
        Ok(self.clob.balance(self.signature_type).await?.to_f64().unwrap_or(0.0))
    }
}

/// The live Kalshi-lead path (`PK_EG_KG_LIVE=yes`): FAK buys on Polymarket
/// (each order capped at `PK_EG_KG_TRADE_USD` by `LiveExec` too), then either
/// IOC hedges on Kalshi (epoch 6) or FAK sells into the bids (the live exit,
/// epoch 7). No redeemer: Polymarket redeems settled winners itself.
pub struct KgExec {
    pub live: LiveExec<DirectSigner>,
    pub clob: Arc<ClobExec<DirectSigner>>,
    pub signature_type: u8,
    /// `PK_EG_KG_SIGNER=direct`: warm tokens for the direct signer.
    direct: bool,
    /// Only when hedging (`PK_EG_KG_HEDGE=yes`).
    pub kalshi: Option<crate::kalshi_trade::KalshiTrader>,
    /// Each token's tick and minimum order size, read once (at discovery) so
    /// an entry need not look at the book over REST before it sends.
    meta: Mutex<HashMap<String, (Decimal, Decimal)>>,
    /// `PK_EG_KG_SEND=fast`: entries on warm HTTP/1.1 connections, and the
    /// entries waiting for their reply (by tag).
    fast: Option<Arc<FastSender>>,
    waiting: Arc<Mutex<HashMap<u64, tokio::sync::oneshot::Sender<FastReply>>>>,
    next_tag: std::sync::atomic::AtomicU64,
}

/// FastSender connections for live entries (one entry at a time per connection).
const FAST_CONNS: usize = 2;
/// Longest wait for a fast entry's reply before it is given up as an error.
const FAST_REPLY_WAIT: Duration = Duration::from_secs(10);

/// Between two tries of a live exit's sell.
const EXIT_RETRY_GAP: Duration = Duration::from_millis(500);

impl KgExec {
    pub async fn connect(cfg: &Config) -> anyhow::Result<Self> {
        let wallet = WalletConfig {
            clob_url: cfg.clob_url.clone(),
            private_key: cfg.private_key.clone().unwrap_or_default(),
            funder: cfg.funder.clone(),
            signature_type: cfg.signature_type,
        };
        let signer = Arc::new(DirectSigner::new(SdkSigner::connect(&wallet).await?));
        tracing::warn!(address = %signer.address(), direct = cfg.kg.direct_sign, "kg LIVE: Polymarket order path authenticated");
        let http = WarmHttp::connect(WarmConfig::new(wallet.clob_url.parse()?)).await?;
        http.spawn_maintenance();
        let clob = Arc::new(ClobExec::new(http, signer, PresignCache::new(Duration::from_secs(10), 64)));
        let limits = LiveLimits {
            max_entry_px: dec((cfg.kg.max_px + 0.02).min(0.99), 3),
            max_notional: dec(cfg.kg.trade_usd, 2),
            ..LiveLimits::default()
        };
        let live = LiveExec::new(clob.clone(), limits);
        let kalshi = if cfg.kg.hedge {
            let key_id = cfg.kg.trade_key_id.clone().unwrap_or_default();
            let path = cfg.kg.trade_key_path.clone().unwrap_or_default();
            let pem =
                std::fs::read_to_string(&path).map_err(|e| anyhow::anyhow!("Kalshi trade key {}: {e}", path.display()))?;
            Some(crate::kalshi_trade::KalshiTrader::new(&cfg.kalshi_rest_url, &key_id, &pem)?)
        } else {
            None
        };
        let waiting: Arc<Mutex<HashMap<u64, tokio::sync::oneshot::Sender<FastReply>>>> = Arc::default();
        let fast = if cfg.kg.fast_send {
            let w = waiting.clone();
            let on_reply: pk_exec::fast::OnReply = Arc::new(move |r: FastReply| {
                if let Some(tx) = w.lock().remove(&r.tag) {
                    let _ = tx.send(r);
                }
            });
            let s = FastSender::start(&wallet.clob_url, FAST_CONNS, on_reply)?;
            tracing::warn!(conns = FAST_CONNS, "kg LIVE: entries on the fast sender (HTTP/1.1)");
            Some(s)
        } else {
            None
        };
        Ok(Self {
            live,
            clob,
            signature_type: cfg.signature_type,
            direct: cfg.kg.direct_sign,
            kalshi,
            meta: Mutex::new(HashMap::new()),
            fast,
            waiting,
            next_tag: std::sync::atomic::AtomicU64::new(1),
        })
    }

    /// Reads and keeps `token`'s tick and minimum size (one REST look), then
    /// signs one throwaway order (never sent) so the SDK's own per-token
    /// lookups are cached before a real order needs them: cold, the first
    /// signature of a token took 78–98 ms (epoch 7, 2026-12-06); warm, ~2 ms.
    /// Returns the throwaway signature's time. With the direct signer the
    /// warm-up is its own: the SDK's throwaway against its parity check; a
    /// token that fails it stays on the SDK (warmed all the same).
    pub async fn warm(&self, token: &str) -> anyhow::Result<Duration> {
        let top = self.clob.top(token).await?;
        self.meta.lock().insert(token.to_owned(), (top.tick, top.min_size));
        if self.direct {
            let t0 = Instant::now();
            match self.clob.signer.warm(token, top.min_size).await {
                Ok(()) => return Ok(t0.elapsed()),
                Err(e) => tracing::error!(token, error = %format!("{e:#}"), "kg_direct_sign_refused"),
            }
        }
        let spec = OrderSpec {
            token: token.to_owned(),
            side: Side::Buy,
            price: top.tick,
            size: top.min_size.max(Decimal::ONE),
            tif: Tif::Fak,
            post_only: false,
        };
        let t0 = Instant::now();
        self.clob.signer.sdk_sign(&spec).await?;
        Ok(t0.elapsed())
    }

    /// The live exit: FAK sells of `shares` `ticks` under the best bid, never
    /// under `floor`, until all are sold or `retry_ms` has passed. A sell
    /// refused because the bought shares are not credited yet is retried at
    /// the wallet's balance; a bid under the floor or a partial fill is
    /// retried as it stands. Ends by reading what the wallet still holds.
    pub async fn sell(&self, token: &str, shares: f64, ticks: u32, floor: f64, retry_ms: i64) -> LiveResult {
        let t0 = Instant::now();
        let deadline = t0 + Duration::from_millis(retry_ms.max(0) as u64);
        let floor_d = Some(dec(floor, 3));
        let mut out = LiveResult::default();
        let mut want = shares;
        loop {
            out.tries += 1;
            let mut wait_credit = false;
            match self.clob.top(token).await {
                Err(e) => {
                    out.note = Some(format!("top: {e:#}"));
                }
                Ok(top) if dec(want, 2) < top.min_size => {
                    // A remainder under the venue's minimum cannot be sold: held.
                    out.note = Some(format!("{want:.2} under the minimum size {}", top.min_size));
                    break;
                }
                Ok(top) => {
                    let ex = self.live.exit_ticks(token, dec(want, 2), &top, ticks, floor_d, t0).await;
                    if out.order_id.is_none() || ex.order_id.is_some() {
                        out.order_id = ex.order_id.clone().or(out.order_id.take());
                    }
                    out.ack_us = out.ack_us.or(ex.decision_to_ack_us);
                    if ex.shares > 0.0 {
                        out.shares += ex.shares;
                        out.usd += ex.usd;
                        want -= ex.shares;
                        out.error = None;
                        out.note = None;
                    } else if ex.balance_reject {
                        // Not credited yet, or fewer shares than the ledger (a fee taken in shares).
                        wait_credit = true;
                        out.note = Some(format!("balance: {}", ex.error.clone().unwrap_or_default()));
                    } else if let Some(r) = ex.refused {
                        out.note = Some(r);
                    } else if let Some(e) = ex.error.filter(|e| !fak_unmatched(e)) {
                        out.error = Some(e);
                        break;
                    } else {
                        // Nothing at or above the price: the bids moved; tried again as they stand.
                        out.note = Some("no match".into());
                    }
                }
            }
            if want < 0.01 || Instant::now() + EXIT_RETRY_GAP > deadline {
                break;
            }
            tokio::time::sleep(EXIT_RETRY_GAP).await;
            if wait_credit
                && let Ok(held) = self.clob.token_balance(token, self.signature_type).await
            {
                let held = held.to_f64().unwrap_or(0.0);
                if held > 0.0 && held < want {
                    want = (held * 100.0).floor() / 100.0;
                }
            }
        }
        out.held_after = self.clob.token_balance(token, self.signature_type).await.ok().and_then(|h| h.to_f64());
        if out.shares > 0.0 {
            out.note = None;
        }
        out
    }

    /// A FAK buy of `shares` at up to `limit` (as [`Exec::enter`]), priced
    /// from `ask`, the engine's book at the decision, with the token's kept
    /// tick and minimum size; a token not yet warmed looks at the book over
    /// REST first (and is kept). A FAK the venue kills for want of a match is
    /// a miss (a note), not an error.
    pub async fn enter(&self, token: &str, limit: f64, shares: f64, ask: f64) -> LiveResult {
        let t0 = Instant::now();
        let start_ns = crate::now_ns();
        let kept = self.meta.lock().get(token).copied();
        let direct = self.clob.signer.is_warm(token);
        let (top, fast) = match kept {
            Some((tick, min_size)) => (Top { best_bid: None, best_ask: Some(dec(ask, 3)), tick, min_size }, true),
            None => match self.clob.top(token).await {
                Ok(t) => {
                    self.meta.lock().insert(token.to_owned(), (t.tick, t.min_size));
                    (t, false)
                }
                Err(e) => {
                    return LiveResult { error: Some(format!("top: {e:#}")), start_ns: Some(start_ns), ..Default::default() };
                }
            },
        };
        let fast_ex = match &self.fast {
            Some(sender) => self.enter_fast(sender, token, dec(limit, 3), dec(shares, 2), &top, t0).await,
            None => None,
        };
        let wire = if fast_ex.is_some() { "fast" } else { "h2" };
        let (ex, fast_sign_us) = match fast_ex {
            Some((ex, sign_us)) => (ex, Some(sign_us)),
            None => (self.live.enter(token, dec(limit, 3), dec(shares, 2), &top, t0).await, None),
        };
        let rec = ex.records.last();
        let (write_us, sign_us) = (rec.map(|r| r.decision_to_write_us), fast_sign_us.or(rec.map(|r| r.sign_us)));
        let (error, note) = match ex.error.or(ex.refused) {
            Some(e) if fak_unmatched(&e) => (None, Some("no match".to_owned())),
            e => (e, None),
        };
        LiveResult {
            shares: ex.shares,
            usd: ex.usd,
            order_id: ex.order_id,
            error,
            note,
            ack_us: ex.decision_to_ack_us,
            start_ns: Some(start_ns),
            write_us: write_us.filter(|&w| w > 0),
            sign_us,
            fast,
            direct: Some(direct),
            wire: Some(wire),
            ..Default::default()
        }
    }

    /// A live entry on the fast sender: the spec as [`LiveExec::enter`]
    /// makes it, signed, the whole request built, written on this thread on
    /// an idle warm connection; its reply then goes through the same
    /// acknowledgement and result code as the HTTP/2 path. `None` (nothing
    /// sent) when no connection is idle or the order cannot be built: the
    /// caller sends it the usual way. Returns the result and the signing µs.
    async fn enter_fast(
        &self,
        sender: &FastSender,
        token: &str,
        limit: Decimal,
        shares: Decimal,
        top: &Top,
        t0: Instant,
    ) -> Option<(pk_exec::Executed, u64)> {
        let spec = pk_exec::live::entry_spec(token, limit, shares, top, &self.live.limits).ok()?;
        let signer = &self.clob.signer;
        let t_sign = Instant::now();
        let signed = match signer.sign_now(&spec) {
            Some(r) => r.ok()?,
            None => signer.sdk_sign(&spec).await.ok()?,
        };
        let sign_us = t_sign.elapsed().as_micros() as u64;
        let unix_s = pk_exec::clob::wall_ns() / 1_000_000_000;
        let request = pk_exec::fast::post_order_request(sender.host(), signer.creds(), &signed.body, unix_s);
        let tag = self.next_tag.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.waiting.lock().insert(tag, tx);
        let t_ns = pk_exec::clob::wall_ns();
        let t_written = match sender.send(tag, &request) {
            Ok(t) => t,
            Err(e) => {
                self.waiting.lock().remove(&tag);
                tracing::warn!(error = %e, "kg_fast_send_fallback");
                return None;
            }
        };
        let reply = match tokio::time::timeout(FAST_REPLY_WAIT, rx).await {
            Ok(Ok(r)) => r,
            _ => {
                self.waiting.lock().remove(&tag);
                FastReply {
                    tag,
                    t_written,
                    t_reply: Instant::now(),
                    status: 0,
                    body: Vec::new(),
                    error: Some("no reply".into()),
                }
            }
        };
        let us = |d: Duration| d.as_micros() as u64;
        let raw = RawReply { status: reply.status, body: reply.body, error: reply.error };
        let times = (us(t_written - t0), us(reply.t_reply.saturating_duration_since(t0)), us(reply.t_reply.saturating_duration_since(t_written)));
        let (ack, timing) = self.clob.raw_post(&spec, t_ns, &raw, times);
        Some((self.live.finish_post(&spec, ack, timing).await, sign_us))
    }

    pub async fn cash(&self) -> anyhow::Result<f64> {
        Ok(self.clob.balance(self.signature_type).await?.to_f64().unwrap_or(0.0))
    }
}

/// Polymarket's answer to a FAK with nothing to match at its price: the
/// order was killed unfilled. A miss, not a venue error.
pub fn fak_unmatched(e: &str) -> bool {
    e.contains("no orders found to match")
}

#[cfg(test)]
mod tests {
    use super::fak_unmatched;

    #[test]
    fn a_killed_fak_is_a_miss_not_an_error() {
        let e = r#"{"error":"no orders found to match with FAK order. FAK orders are partially filled or killed if no match is found.","orderID":"0x84"}"#;
        assert!(fak_unmatched(e));
        assert!(!fak_unmatched("not enough balance / allowance"));
        assert!(!fak_unmatched("HTTP 503"));
    }
}
