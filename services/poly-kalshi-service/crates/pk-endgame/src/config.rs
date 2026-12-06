//! Settings, from an env file (`--env FILE`) with the process environment
//! winning. Every strategy knob is `PK_EG_*`; wallet and endpoint names are
//! the ones the other services already use.

use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Decide, fill on paper against the live book after the latency, settle.
    Paper,
    /// Real FAK orders. Needs `PK_EG_LIVE_CONFIRM=yes`.
    Live,
}

/// How paper orders are filled and timed (paper mode only).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exec {
    /// Fill `paper_latency_ms` after the decision (no wallet needed).
    Paper,
    /// Realistic simulation: every decision's order is signed with the real
    /// wallet (never sent); post-only probes that cannot fill measure the
    /// order path; paper fills land at decision + sign + round trip + the
    /// venue's taker hold. Needs the wallet settings.
    Sim,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub mode: Mode,
    pub exec: Exec,
    /// `PK_EG_HOT_CORE`: run the Kalshi feed, the frame applier and the live
    /// entries on one thread pinned to this core (unset: no hot thread).
    /// Needs a spare core: 4+ vCPUs.
    pub hot_core: Option<usize>,
    /// `PK_EG_HOT_SPIN=yes`: that thread never sleeps (one busy core, no wake-up delay).
    pub hot_spin: bool,
    /// Sim: Polymarket's hold on taker orders (not measurable by post-only probes).
    pub taker_hold_ms: i64,
    /// Sim: seconds between order-path probes (0 = no probes).
    pub probe_every_s: u64,
    /// Sim: a probe order's most notional (it never fills; it is cancelled at once).
    pub probe_max_usd: f64,
    /// Sim: how far under the best bid a probe rests, in ticks.
    pub probe_back_ticks: u32,
    /// Geoblock countries whose flag is known to be the website's only (the API trades).
    pub geo_allow: Vec<String>,
    pub assets: Vec<String>,
    // --- the rule ---
    /// First second (before the close) an entry may fire.
    pub entry_from_s: i64,
    /// Last second (before the close) an entry may fire.
    pub entry_until_s: i64,
    /// Model edge after the fee: P(side) − ask − fee(ask) must reach this.
    pub min_edge: f64,
    /// Above this model edge the disagreement is taken for model error: no entry.
    pub max_edge: f64,
    /// The limit leaves at least this much edge at P(side) after the fee.
    pub min_net_edge: f64,
    /// The limit is the ask plus this, capped by `min_net_edge`.
    pub limit_offset: f64,
    pub min_px: f64,
    pub max_px: f64,
    /// Seconds of 1 s Chainlink returns behind σ.
    pub sigma_window_s: i64,
    /// Fewest returns before σ counts.
    pub sigma_min_n: usize,
    /// A floor on the model's sd (log units): our TWAP against Polymarket's.
    pub sd_floor: f64,
    /// The model's sd is multiplied by this while more than `sd_mult_from_s` remain.
    pub sd_mult_early: f64,
    pub sd_mult_from_s: i64,
    /// Fewest Chainlink seconds in the opening average for the window to count.
    pub min_open_ticks: usize,
    /// The newest Chainlink tick may be at most this old (wall clock).
    pub max_tick_age_ms: i64,
    /// Entries per window and asset (each side at most once).
    pub max_entries_per_window: usize,
    pub shares: f64,
    /// The rule set's name; results are read per epoch (PREREG.md).
    pub epoch: String,
    // --- Kalshi (read-only market data) ---
    /// Kalshi's mid for the same side must clear the ask and fee by this.
    pub kalshi_filter: bool,
    pub kalshi_min_margin: f64,
    pub kalshi_max_age_ms: i64,
    pub kalshi_max_spread: f64,
    /// The Kalshi-lead rule (`kg`, the Polymarket US pattern), beside the endgame rule.
    pub kg: KgConfig,
    /// The sizing and Kalshi-hedge study beside every strategy (epoch 4).
    pub study: StudyConfig,
    /// Paper positions of the endgame and shadow rules are hedged on Kalshi at
    /// the fill, and their P&L includes the Kalshi leg (epoch 4). Paper only.
    pub hedge: bool,
    pub kalshi_key_id: Option<String>,
    pub kalshi_key_path: Option<PathBuf>,
    pub kalshi_ws_url: String,
    // --- spot: the model's price since epoch 4 (Coinbase, Binance fallback) ---
    pub spot: bool,
    pub coinbase_ws_url: String,
    pub binance_ws_url: String,
    /// Kraken v2 public ticker (`KRAKEN_WS_URL`), a third spot venue (`PK_EG_KRAKEN`, default on).
    pub kraken_ws_url: String,
    pub kraken: bool,
    pub kalshi_rest_url: String,
    // --- paper ---
    /// Decision → the book the paper order fills against.
    pub paper_latency_ms: i64,
    // --- risk ---
    pub max_open_cost_usd: f64,
    pub daily_loss_usd: f64,
    /// A daily-loss breach stops entries. Always in live; in paper it is
    /// journaled only (`PK_EG_ENFORCE_HALT=yes` to stop), so the sample continues.
    pub enforce_halt: bool,
    /// No decisions when the Polymarket socket has been silent this long…
    pub max_poly_silence_ms: i64,
    /// …or when the side's book has not changed for this long.
    pub max_book_age_ms: i64,
    // --- recording ---
    /// Per-second grid lines from this many seconds before the close.
    pub grid_from_s: i64,
    // --- paths and endpoints ---
    pub state_dir: PathBuf,
    pub kill_file: PathBuf,
    // --- the monitoring page ---
    /// Where the page listens (`PK_EG_UI_ADDR`, `off` for none).
    pub ui_addr: Option<std::net::SocketAddr>,
    /// HTTP Basic password for the page; required off loopback.
    pub ui_token: Option<String>,
    /// A name for this host on the page.
    pub host_tag: String,
    pub gamma_url: String,
    pub poly_ws_url: String,
    pub clob_url: String,
    // --- wallet (live only) ---
    pub private_key: Option<String>,
    pub funder: Option<String>,
    pub signature_type: u8,
    pub relayer_url: String,
    pub relayer_api_key: Option<String>,
    pub relayer_api_key_address: Option<String>,
    pub polygon_rpc_url: Option<String>,
    pub redeem_collateral: Option<String>,
}

pub const SUPPORTED: [&str; 8] = ["BTC", "ETH", "SOL", "XRP", "BNB", "DOGE", "HYPE", "ZEC"];

struct Env(HashMap<String, String>);

impl Env {
    fn get(&self, k: &str) -> Option<String> {
        self.0.get(k).map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
    }
    fn or(&self, k: &str, d: &str) -> String {
        self.get(k).unwrap_or_else(|| d.to_owned())
    }
    fn num(&self, k: &str, d: f64) -> anyhow::Result<f64> {
        match self.get(k) {
            None => Ok(d),
            Some(v) => v.parse().map_err(|_| anyhow::anyhow!("{k}={v} is not a number")),
        }
    }
    fn int(&self, k: &str, d: i64) -> anyhow::Result<i64> {
        match self.get(k) {
            None => Ok(d),
            Some(v) => v.parse().map_err(|_| anyhow::anyhow!("{k}={v} is not an integer")),
        }
    }
}

fn expand(p: &str) -> PathBuf {
    match (p.strip_prefix("~/"), std::env::var("HOME")) {
        (Some(rest), Ok(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(p),
    }
}

/// The study (`engine::study`): the nine pk-pmus sizing rules and a Kalshi
/// hedge per rule, priced at the decision and at the fill. Counterfactual only.
#[derive(Clone, Debug)]
pub struct StudyConfig {
    pub on: bool,
    pub caps: pk_core::hedge::SizeCaps,
    /// Kalshi's taker fee rate: rate · C · p(1 − p), rounded up to the cent.
    pub kalshi_fee_rate: f64,
    /// A Kalshi level is taken only while each share still locks at least this.
    pub hedge_min_lock: f64,
    /// `kelly_c`: the gap to Kalshi's near side halves every this many ms of book age.
    pub cons_age_half_ms: f64,
    /// `kelly_cal`: pseudo-positions shrinking β toward `kelly_shrink`.
    pub cal_prior_n: f64,
}

/// The Kalshi-lead rule: buy the Polymarket side `min_edge`..=`max_edge`
/// cheaper than Kalshi's mid for the same window after the fee, from
/// `after_open_s` after the open to `before_close_s` before the close, and sell
/// it into the bids `exit_ms` after the fill (paper). Holding to settlement
/// and exits at `probe_ms` are journaled beside it.
#[derive(Clone, Debug)]
pub struct KgConfig {
    pub on: bool,
    pub min_edge: f64,
    pub max_edge: f64,
    pub min_net_edge: f64,
    pub min_px: f64,
    pub max_px: f64,
    pub after_open_s: i64,
    pub before_close_s: i64,
    pub kalshi_max_spread: f64,
    pub shares: f64,
    /// The traded size: one of `pk_core::hedge::RULES` (`flat` = `shares`).
    pub size: String,
    pub exit_ms: i64,
    pub probe_ms: Vec<i64>,
    pub max_open_cost_usd: f64,
    /// Live (`PK_EG_KG_LIVE=yes` + `PK_EG_KG_LIVE_CONFIRM=yes`): real FAK buys
    /// on Polymarket, each fill hedged on Kalshi (IOC) and held to settlement.
    /// Everything else (the endgame rule, the study, the shadow) stays paper.
    pub live: bool,
    /// Live: the most one trade may cost, Polymarket and Kalshi legs together.
    pub trade_usd: f64,
    /// Live: kg entries stop for the UTC day once its settled P&L is this far down.
    pub day_loss_usd: f64,
    /// Live: the Kalshi key that trades (the feed keeps `KALSHI_API_KEY_ID`).
    pub trade_key_id: Option<String>,
    pub trade_key_path: Option<PathBuf>,
    /// Live: hedge each fill on Kalshi (`PK_EG_KG_HEDGE`, epoch 6). Off with
    /// the live exit: a sold Polymarket leg would leave the hedge naked.
    pub hedge: bool,
    /// Live (`PK_EG_KG_LIVE_EXIT=yes`, epoch 7): sell each fill into the bids
    /// `exit_ms` after it with a real FAK, `exit_ticks` under the best bid and
    /// never under the entry price less `exit_max_loss`; retried for
    /// `exit_retry_ms` while the shares are not yet credited or the bid is
    /// under the floor; what stays unsold is held to settlement.
    pub live_exit: bool,
    pub exit_ticks: u32,
    pub exit_max_loss: f64,
    pub exit_retry_ms: i64,
    /// The coins the rule trades (`PK_EG_KG_ASSETS`; none = every feed coin).
    pub assets: Option<Vec<String>>,
    /// `PK_EG_KG_SIGNER=direct`: sign live orders with pk-exec's
    /// `DirectSigner` (~0.1 ms) for tokens that pass its parity check at
    /// warm-up; `sdk` (the default): the SDK's builder (~2 ms warm).
    pub direct_sign: bool,
    /// The spot-lead shadow (paper only; `PK_EG_SL`, on with the kg rule):
    /// Kalshi's mid moved by the model's delta for the spot move since that
    /// Kalshi update. Fires when |that shift| ≥ `sl_min_shift`, the Kalshi
    /// anchor is ≤ `sl_max_ref_age_ms` old and the spot quote ≤
    /// `sl_max_spot_age_ms`; coins `sl_assets` (none = every feed coin).
    pub sl_on: bool,
    pub sl_min_shift: f64,
    pub sl_max_ref_age_ms: i64,
    pub sl_max_spot_age_ms: i64,
    pub sl_assets: Option<Vec<String>>,
    /// The order of spot venues the move is measured on (`PK_EG_SL_VENUES`,
    /// default `bn,kr,cb`): the first fresh at the anchor and now.
    pub sl_venues: Vec<usize>,
    /// Live (`PK_EG_SL_LIVE=yes`, needs `PK_EG_KG_LIVE=yes`, never hedged):
    /// real FAK entries through the kg order path, sold at `exit_ms` like the
    /// kg rule's, with caps of their own: `sl_trade_usd` a trade,
    /// `sl_max_open_cost_usd` open, a −`sl_day_loss_usd` day.
    pub sl_live: bool,
    pub sl_trade_usd: f64,
    pub sl_max_open_cost_usd: f64,
    pub sl_day_loss_usd: f64,
    /// `PK_EG_KG_SEND=fast`: live entries go out on pk-exec's `FastSender`
    /// (warm HTTP/1.1 connections, the request built in full and written on
    /// the calling thread); `h2` (the default): the shared HTTP/2 client.
    pub fast_send: bool,
}

impl Config {
    /// The env file (if any), then the process environment on top.
    pub fn load(env_file: Option<&std::path::Path>) -> anyhow::Result<Self> {
        let mut vars = HashMap::new();
        if let Some(p) = env_file {
            for item in dotenvy::from_path_iter(p)? {
                let (k, v) = item?;
                vars.insert(k, v);
            }
        }
        vars.extend(std::env::vars());
        Self::from_vars(vars)
    }

    pub fn from_vars(vars: HashMap<String, String>) -> anyhow::Result<Self> {
        let e = Env(vars);
        let mode = match e.or("PK_EG_MODE", "paper").to_lowercase().as_str() {
            "paper" => Mode::Paper,
            "live" => Mode::Live,
            other => anyhow::bail!("PK_EG_MODE={other} is not paper or live"),
        };
        let exec = match e.or("PK_EG_EXEC", "paper").to_lowercase().as_str() {
            "paper" => Exec::Paper,
            "sim" => Exec::Sim,
            other => anyhow::bail!("PK_EG_EXEC={other} is not paper or sim"),
        };
        let assets: Vec<String> = e
            .or("PK_EG_ASSETS", "BTC,ETH,SOL,XRP,BNB,DOGE,HYPE")
            .split(',')
            .map(|a| a.trim().to_uppercase())
            .filter(|a| !a.is_empty())
            .collect();
        anyhow::ensure!(!assets.is_empty(), "PK_EG_ASSETS is empty");
        let bad: Vec<&String> = assets.iter().filter(|a| !SUPPORTED.contains(&a.as_str())).collect();
        anyhow::ensure!(bad.is_empty(), "PK_EG_ASSETS has unsupported assets: {bad:?}");
        let state_dir = expand(&e.or("PK_EG_STATE_DIR", "data/state/endgame"));
        let kill_file = e.get("PK_EG_KILL_FILE").map(|p| expand(&p)).unwrap_or_else(|| state_dir.join("KILL"));
        let c = Config {
            mode,
            exec,
            taker_hold_ms: e.int("PK_EG_TAKER_HOLD_MS", 200)?,
            probe_every_s: e.int("PK_EG_PROBE_EVERY_S", 15)?.max(0) as u64,
            probe_max_usd: e.num("PK_EG_PROBE_MAX_USD", 1.0)?,
            probe_back_ticks: e.int("PK_EG_PROBE_BACK_TICKS", 30)?.max(0) as u32,
            geo_allow: e
                .or("PK_EG_GEO_ALLOW", "IE")
                .split(',')
                .map(|a| a.trim().to_uppercase())
                .filter(|a| !a.is_empty())
                .collect(),
            assets,
            entry_from_s: e.int("PK_EG_ENTRY_FROM_S", 60)?,
            entry_until_s: e.int("PK_EG_ENTRY_UNTIL_S", 2)?,
            min_edge: e.num("PK_EG_MIN_EDGE", 0.04)?,
            max_edge: e.num("PK_EG_MAX_EDGE", 0.12)?,
            min_net_edge: e.num("PK_EG_MIN_NET_EDGE", 0.02)?,
            limit_offset: e.num("PK_EG_LIMIT_OFFSET", 0.01)?,
            min_px: e.num("PK_EG_MIN_PX", 0.05)?,
            max_px: e.num("PK_EG_MAX_PX", 0.70)?,
            sigma_window_s: e.int("PK_EG_SIGMA_WINDOW_S", 300)?,
            sigma_min_n: e.int("PK_EG_SIGMA_MIN_N", 120)? as usize,
            sd_floor: e.num("PK_EG_SD_FLOOR", 0.00005)?,
            sd_mult_early: e.num("PK_EG_SD_MULT_EARLY", 1.5)?,
            sd_mult_from_s: e.int("PK_EG_SD_MULT_FROM_S", 30)?,
            min_open_ticks: e.int("PK_EG_MIN_OPEN_TICKS", 45)? as usize,
            max_tick_age_ms: e.int("PK_EG_MAX_TICK_AGE_MS", 3_000)?,
            max_entries_per_window: e.int("PK_EG_MAX_ENTRIES_PER_WINDOW", 1)? as usize,
            shares: e.num("PK_EG_SHARES", 10.0)?,
            epoch: e.or("PK_EG_EPOCH", "4"),
            kalshi_filter: match e.or("PK_EG_KALSHI_FILTER", "yes").to_lowercase().as_str() {
                "yes" | "true" | "1" | "on" => true,
                "no" | "false" | "0" | "off" => false,
                v => anyhow::bail!("PK_EG_KALSHI_FILTER={v} is not yes or no"),
            },
            kalshi_min_margin: e.num("PK_EG_KALSHI_MIN_MARGIN", 0.0)?,
            kalshi_max_age_ms: e.int("PK_EG_KALSHI_MAX_AGE_MS", 3_000)?,
            kalshi_max_spread: e.num("PK_EG_KALSHI_MAX_SPREAD", 0.05)?,
            kg: KgConfig {
                on: !matches!(e.or("PK_EG_KG", "yes").to_lowercase().as_str(), "no" | "false" | "0" | "off"),
                min_edge: e.num("PK_EG_KG_MIN_EDGE", 0.05)?,
                max_edge: e.num("PK_EG_KG_MAX_EDGE", 0.15)?,
                min_net_edge: e.num("PK_EG_KG_MIN_NET_EDGE", 0.01)?,
                min_px: e.num("PK_EG_KG_MIN_PX", 0.05)?,
                max_px: e.num("PK_EG_KG_MAX_PX", 0.95)?,
                after_open_s: e.int("PK_EG_KG_AFTER_OPEN_S", 60)?,
                before_close_s: e.int("PK_EG_KG_BEFORE_CLOSE_S", 60)?,
                kalshi_max_spread: e.num("PK_EG_KG_KALSHI_MAX_SPREAD", 0.03)?,
                shares: e.num("PK_EG_KG_SHARES", 10.0)?,
                size: e.or("PK_EG_KG_SIZE", "flat").to_lowercase(),
                exit_ms: e.int("PK_EG_KG_EXIT_MS", 2_000)?,
                probe_ms: {
                    let raw = e.or("PK_EG_KG_PROBE_MS", "1000,5000,10000");
                    let mut v = Vec::new();
                    for x in raw.split(',').map(str::trim).filter(|x| !x.is_empty() && *x != "off") {
                        let d: i64 = x.parse().map_err(|_| anyhow::anyhow!("PK_EG_KG_PROBE_MS={raw}: {x} is not ms"))?;
                        anyhow::ensure!(d > 0, "PK_EG_KG_PROBE_MS={raw}: delays must be positive");
                        v.push(d);
                    }
                    v
                },
                max_open_cost_usd: e.num("PK_EG_KG_MAX_OPEN_COST_USD", 50.0)?,
                live: matches!(e.or("PK_EG_KG_LIVE", "no").to_lowercase().as_str(), "yes" | "true" | "1" | "on"),
                trade_usd: e.num("PK_EG_KG_TRADE_USD", 5.0)?,
                day_loss_usd: e.num("PK_EG_KG_DAY_LOSS_USD", 10.0)?,
                trade_key_id: e.get("KALSHI_TRADE_KEY_ID"),
                trade_key_path: e.get("KALSHI_TRADE_KEY_PATH").map(|p| expand(&p)),
                hedge: !matches!(e.or("PK_EG_KG_HEDGE", "yes").to_lowercase().as_str(), "no" | "false" | "0" | "off"),
                live_exit: matches!(e.or("PK_EG_KG_LIVE_EXIT", "no").to_lowercase().as_str(), "yes" | "true" | "1" | "on"),
                exit_ticks: e.int("PK_EG_KG_EXIT_TICKS", 3)? as u32,
                exit_max_loss: e.num("PK_EG_KG_EXIT_MAX_LOSS", 0.10)?,
                exit_retry_ms: e.int("PK_EG_KG_EXIT_RETRY_MS", 10_000)?,
                direct_sign: match e.or("PK_EG_KG_SIGNER", "sdk").to_lowercase().as_str() {
                    "direct" => true,
                    "sdk" => false,
                    other => anyhow::bail!("PK_EG_KG_SIGNER={other}: sdk or direct"),
                },
                fast_send: match e.or("PK_EG_KG_SEND", "h2").to_lowercase().as_str() {
                    "fast" => true,
                    "h2" => false,
                    other => anyhow::bail!("PK_EG_KG_SEND={other}: h2 or fast"),
                },
                assets: e
                    .get("PK_EG_KG_ASSETS")
                    .map(|v| v.split(',').map(|a| a.trim().to_uppercase()).filter(|a| !a.is_empty()).collect::<Vec<_>>())
                    .filter(|v| !v.is_empty()),
                sl_on: !matches!(e.or("PK_EG_SL", "yes").to_lowercase().as_str(), "no" | "false" | "0" | "off"),
                sl_min_shift: e.num("PK_EG_SL_MIN_SHIFT", 0.02)?,
                sl_max_ref_age_ms: e.int("PK_EG_SL_MAX_REF_AGE_MS", 5_000)?,
                sl_max_spot_age_ms: e.int("PK_EG_SL_MAX_SPOT_AGE_MS", 1_000)?,
                sl_venues: {
                    let raw = e.or("PK_EG_SL_VENUES", "bn,kr,cb");
                    let mut v = Vec::new();
                    for name in raw.split(',').map(|x| x.trim().to_lowercase()).filter(|x| !x.is_empty()) {
                        let j = crate::engine::SPOT_VENUES
                            .iter()
                            .position(|x| *x == name)
                            .ok_or_else(|| anyhow::anyhow!("PK_EG_SL_VENUES: {name} is not cb, bn or kr"))?;
                        if !v.contains(&j) {
                            v.push(j);
                        }
                    }
                    v
                },
                sl_live: matches!(e.or("PK_EG_SL_LIVE", "no").to_lowercase().as_str(), "yes" | "true" | "1" | "on"),
                sl_trade_usd: e.num("PK_EG_SL_TRADE_USD", 5.0)?,
                sl_max_open_cost_usd: e.num("PK_EG_SL_MAX_OPEN_COST_USD", 25.0)?,
                sl_day_loss_usd: e.num("PK_EG_SL_DAY_LOSS_USD", 10.0)?,
                sl_assets: e
                    .get("PK_EG_SL_ASSETS")
                    .map(|v| v.split(',').map(|a| a.trim().to_uppercase()).filter(|a| !a.is_empty()).collect::<Vec<_>>())
                    .filter(|v| !v.is_empty()),
            },
            study: StudyConfig {
                on: !matches!(e.or("PK_EG_STUDY", "yes").to_lowercase().as_str(), "no" | "false" | "0" | "off"),
                caps: pk_core::hedge::SizeCaps {
                    bankroll_usd: e.num("PK_EG_BANKROLL_USD", 1_000.0)?,
                    kelly_shrink: e.num("PK_EG_KELLY_SHRINK", 0.5)?,
                    stake_usd: e.num("PK_EG_STAKE_USD", 5.0)?,
                    trade_risk_frac: e.num("PK_EG_TRADE_RISK_FRAC", 0.02)?,
                    window_risk_frac: e.num("PK_EG_WINDOW_RISK_FRAC", 0.05)?,
                    kelly_trade_usd: e.num("PK_EG_KELLY_TRADE_USD", 50.0)?,
                    kelly_window_usd: e.num("PK_EG_KELLY_WINDOW_USD", 100.0)?,
                },
                kalshi_fee_rate: e.num("PK_EG_KALSHI_FEE", 0.07)?,
                hedge_min_lock: e.num("PK_EG_HEDGE_MIN_LOCK", 0.01)?,
                cons_age_half_ms: e.num("PK_EG_CONS_AGE_HALF_MS", 10_000.0)?,
                cal_prior_n: e.num("PK_EG_CAL_PRIOR_N", 20.0)?,
            },
            hedge: !matches!(e.or("PK_EG_HEDGE", "yes").to_lowercase().as_str(), "no" | "false" | "0" | "off"),
            kalshi_key_id: e.get("KALSHI_API_KEY_ID"),
            kalshi_key_path: e.get("KALSHI_PRIVATE_KEY_PATH").map(|p| expand(&p)),
            kalshi_ws_url: e.or("KALSHI_WS_URL", "wss://api.elections.kalshi.com/trade-api/ws/v2"),
            spot: !matches!(e.or("PK_EG_SPOT", "yes").to_lowercase().as_str(), "no" | "false" | "0" | "off"),
            coinbase_ws_url: e.or("COINBASE_WS_URL", "wss://ws-feed.exchange.coinbase.com"),
            binance_ws_url: e.or("BINANCE_WS_URL", "wss://stream.binance.com:9443/ws"),
            kraken_ws_url: e.or("KRAKEN_WS_URL", "wss://ws.kraken.com/v2"),
            kraken: !matches!(e.or("PK_EG_KRAKEN", "yes").to_lowercase().as_str(), "no" | "false" | "0" | "off"),
            kalshi_rest_url: e.or("KALSHI_REST_URL", "https://api.elections.kalshi.com/trade-api/v2"),
            paper_latency_ms: e.int("PK_EG_PAPER_LATENCY_MS", 250)?,
            max_open_cost_usd: e.num("PK_EG_MAX_OPEN_COST_USD", 50.0)?,
            daily_loss_usd: e.num("PK_EG_DAILY_LOSS_USD", 15.0)?,
            enforce_halt: match e.get("PK_EG_ENFORCE_HALT").map(|v| v.to_lowercase()) {
                None => mode == Mode::Live,
                Some(v) if matches!(v.as_str(), "yes" | "true" | "1" | "on") => true,
                Some(v) if matches!(v.as_str(), "no" | "false" | "0" | "off") => false,
                Some(v) => anyhow::bail!("PK_EG_ENFORCE_HALT={v} is not yes or no"),
            },
            max_poly_silence_ms: e.int("PK_EG_MAX_POLY_SILENCE_MS", 2_000)?,
            hot_core: match e.get("PK_EG_HOT_CORE") {
                Some(v) if !v.trim().is_empty() => Some(v.trim().parse().map_err(|_| anyhow::anyhow!("PK_EG_HOT_CORE={v}: a core number"))?),
                _ => None,
            },
            hot_spin: matches!(e.or("PK_EG_HOT_SPIN", "no").to_lowercase().as_str(), "yes" | "true" | "1" | "on"),
            max_book_age_ms: e.int("PK_EG_MAX_BOOK_AGE_MS", 10_000)?,
            grid_from_s: e.int("PK_EG_GRID_FROM_S", 90)?,
            state_dir,
            kill_file,
            ui_addr: match e.or("PK_EG_UI_ADDR", "127.0.0.1:8095").as_str() {
                "off" | "none" => None,
                a => Some(a.parse().map_err(|_| anyhow::anyhow!("PK_EG_UI_ADDR={a} is not host:port"))?),
            },
            ui_token: e.get("PK_EG_UI_TOKEN"),
            host_tag: e.or("PK_EG_HOST_TAG", ""),
            gamma_url: e.or("POLY_GAMMA_URL", "https://gamma-api.polymarket.com"),
            poly_ws_url: e.or("POLY_WS_URL", "wss://ws-subscriptions-clob.polymarket.com/ws/market"),

            clob_url: e.or("POLY_CLOB_URL", "https://clob.polymarket.com"),
            private_key: e.get("POLY_PRIVATE_KEY").or_else(|| {
                e.get("POLY_PRIVATE_KEY_FILE")
                    .and_then(|p| std::fs::read_to_string(expand(&p)).ok())
                    .map(|s| s.trim().to_owned())
            }),
            funder: e.get("POLY_FUNDER"),
            signature_type: e.int("POLY_SIGNATURE_TYPE", 3)? as u8,
            relayer_url: e.or("POLY_RELAYER_URL", "https://relayer-v2.polymarket.com"),
            relayer_api_key: e.get("POLY_RELAYER_API_KEY"),
            relayer_api_key_address: e.get("POLY_RELAYER_API_KEY_ADDRESS"),
            polygon_rpc_url: e.get("POLYGON_RPC_URL"),
            redeem_collateral: e.get("POLY_REDEEM_COLLATERAL"),
        };
        anyhow::ensure!(
            c.entry_from_s > c.entry_until_s && c.entry_until_s >= 0 && c.entry_from_s <= 600,
            "PK_EG_ENTRY_FROM_S must be above PK_EG_ENTRY_UNTIL_S (≥ 0), at most 600"
        );
        anyhow::ensure!(c.min_edge > 0.0 && c.min_net_edge >= 0.0, "edges must be positive");
        anyhow::ensure!(c.max_edge > c.min_edge, "PK_EG_MAX_EDGE must be above PK_EG_MIN_EDGE");
        if c.kg.on {
            anyhow::ensure!(c.kalshi_key_id.is_some() && c.kalshi_key_path.is_some(), "PK_EG_KG=yes needs a Kalshi key (or set it to no)");
            anyhow::ensure!(0.0 < c.kg.sl_min_shift && c.kg.sl_min_shift <= 0.5, "PK_EG_SL_MIN_SHIFT must be in (0, 0.5]");
            anyhow::ensure!(!c.kg.sl_venues.is_empty(), "PK_EG_SL_VENUES names no venue");
            if c.kg.sl_live {
                anyhow::ensure!(c.kg.live && c.kg.sl_on, "PK_EG_SL_LIVE=yes needs PK_EG_KG_LIVE=yes and PK_EG_SL on");
                anyhow::ensure!(!c.kg.hedge, "PK_EG_SL_LIVE=yes is unhedged: needs PK_EG_KG_HEDGE=no");
                anyhow::ensure!(
                    c.kg.sl_trade_usd > 0.0 && c.kg.sl_max_open_cost_usd >= c.kg.sl_trade_usd && c.kg.sl_day_loss_usd > 0.0,
                    "need 0 < PK_EG_SL_TRADE_USD ≤ PK_EG_SL_MAX_OPEN_COST_USD and PK_EG_SL_DAY_LOSS_USD > 0"
                );
            }
            anyhow::ensure!(
                (1..=60_000).contains(&c.kg.sl_max_ref_age_ms) && (1..=60_000).contains(&c.kg.sl_max_spot_age_ms),
                "PK_EG_SL_MAX_REF_AGE_MS and PK_EG_SL_MAX_SPOT_AGE_MS must be in 1..=60000"
            );
            anyhow::ensure!(0.0 < c.kg.min_edge && c.kg.min_edge < c.kg.max_edge, "need 0 < PK_EG_KG_MIN_EDGE < PK_EG_KG_MAX_EDGE");
            anyhow::ensure!(0.0 < c.kg.min_px && c.kg.min_px < c.kg.max_px && c.kg.max_px < 1.0, "need 0 < KG_MIN_PX < KG_MAX_PX < 1");
            anyhow::ensure!(c.kg.exit_ms > 0 && c.kg.shares >= 5.0, "PK_EG_KG_EXIT_MS > 0 and PK_EG_KG_SHARES ≥ 5");
            anyhow::ensure!(!c.kg.live_exit || c.kg.live, "PK_EG_KG_LIVE_EXIT=yes needs PK_EG_KG_LIVE=yes");
            if c.kg.live {
                anyhow::ensure!(
                    e.get("PK_EG_KG_LIVE_CONFIRM").as_deref() == Some("yes"),
                    "PK_EG_KG_LIVE=yes needs PK_EG_KG_LIVE_CONFIRM=yes"
                );
                anyhow::ensure!(c.mode == Mode::Paper, "PK_EG_KG_LIVE trades kg alone: keep PK_EG_MODE=paper");
                anyhow::ensure!(c.private_key.is_some(), "PK_EG_KG_LIVE needs POLY_PRIVATE_KEY");
                anyhow::ensure!(c.signature_type <= 3, "POLY_SIGNATURE_TYPE must be 0..=3");
                anyhow::ensure!(c.signature_type == 0 || c.funder.is_some(), "POLY_SIGNATURE_TYPE={} needs POLY_FUNDER", c.signature_type);
                anyhow::ensure!(
                    !c.kg.hedge || (c.kg.trade_key_id.is_some() && c.kg.trade_key_path.is_some()),
                    "PK_EG_KG_LIVE hedges on Kalshi: set KALSHI_TRADE_KEY_ID and KALSHI_TRADE_KEY_PATH (or PK_EG_KG_HEDGE=no)"
                );
                anyhow::ensure!(
                    !(c.kg.live_exit && c.kg.hedge),
                    "PK_EG_KG_LIVE_EXIT sells the Polymarket leg: set PK_EG_KG_HEDGE=no (a hedge would be left naked)"
                );
                anyhow::ensure!(c.kg.exit_ticks <= 10, "PK_EG_KG_EXIT_TICKS must be at most 10");
                anyhow::ensure!(
                    c.kg.exit_max_loss > 0.0 && c.kg.exit_max_loss <= 0.5,
                    "PK_EG_KG_EXIT_MAX_LOSS must be in (0, 0.5]"
                );
                anyhow::ensure!(
                    (0..=60_000).contains(&c.kg.exit_retry_ms),
                    "PK_EG_KG_EXIT_RETRY_MS must be in [0, 60000]"
                );
                anyhow::ensure!(c.kg.trade_usd >= 1.0 && c.kg.trade_usd <= 50.0, "PK_EG_KG_TRADE_USD must be in [1, 50]");
                anyhow::ensure!(c.kg.day_loss_usd > 0.0, "PK_EG_KG_DAY_LOSS_USD must be positive");
                anyhow::ensure!(
                    c.kg.max_open_cost_usd >= c.kg.trade_usd && c.kg.max_open_cost_usd <= 200.0,
                    "PK_EG_KG_MAX_OPEN_COST_USD must be in [PK_EG_KG_TRADE_USD, 200]"
                );
            }
            anyhow::ensure!(
                pk_core::hedge::RULES.contains(&c.kg.size.as_str()),
                "PK_EG_KG_SIZE={} is not one of {:?}",
                c.kg.size,
                pk_core::hedge::RULES
            );
            anyhow::ensure!(c.kg.size == "flat" || c.study.on, "PK_EG_KG_SIZE={} needs PK_EG_STUDY=yes (its calibration)", c.kg.size);
            anyhow::ensure!(c.kg.after_open_s >= 0 && c.kg.before_close_s >= 0 && c.kg.after_open_s + c.kg.before_close_s < 900,
                            "PK_EG_KG_AFTER_OPEN_S + PK_EG_KG_BEFORE_CLOSE_S must leave part of the window");
        }
        {
            let s = &c.study;
            anyhow::ensure!((0.0..1.0).contains(&s.kalshi_fee_rate), "PK_EG_KALSHI_FEE must be in [0, 1)");
            anyhow::ensure!(s.hedge_min_lock >= 0.0 && s.cons_age_half_ms > 0.0 && s.cal_prior_n >= 0.0, "study knobs must be positive");
            let k = &s.caps;
            anyhow::ensure!(k.bankroll_usd > 0.0 && k.stake_usd > 0.0, "PK_EG_BANKROLL_USD and PK_EG_STAKE_USD must be positive");
            anyhow::ensure!((0.0..=1.0).contains(&k.kelly_shrink), "PK_EG_KELLY_SHRINK must be in [0, 1]");
            anyhow::ensure!(k.trade_risk_frac > 0.0 && k.window_risk_frac >= k.trade_risk_frac, "need 0 < TRADE_RISK_FRAC ≤ WINDOW_RISK_FRAC");
            anyhow::ensure!(k.kelly_trade_usd > 0.0 && k.kelly_window_usd >= k.kelly_trade_usd, "need 0 < KELLY_TRADE_USD ≤ KELLY_WINDOW_USD");
        }
        anyhow::ensure!(c.spot, "PK_EG_SPOT=no leaves the model without a price (spot is its feed since epoch 4)");
        if c.hedge {
            anyhow::ensure!(
                c.kalshi_key_id.is_some() && c.kalshi_key_path.is_some(),
                "PK_EG_HEDGE=yes needs Kalshi's book: set KALSHI_API_KEY_ID and KALSHI_PRIVATE_KEY_PATH (or PK_EG_HEDGE=no)"
            );
            anyhow::ensure!(c.mode == Mode::Paper, "PK_EG_HEDGE=yes is paper only: there is no Kalshi order path (set PK_EG_HEDGE=no for live)");
        }
        anyhow::ensure!(c.sd_mult_early > 0.0 && c.sd_mult_from_s >= 0, "PK_EG_SD_MULT_* must be positive");
        anyhow::ensure!(
            !c.kalshi_filter || (c.kalshi_key_id.is_some() && c.kalshi_key_path.is_some()),
            "PK_EG_KALSHI_FILTER=yes needs KALSHI_API_KEY_ID and KALSHI_PRIVATE_KEY_PATH (or set it to no)"
        );
        anyhow::ensure!(0.0 < c.min_px && c.min_px < c.max_px && c.max_px < 1.0, "need 0 < MIN_PX < MAX_PX < 1");
        anyhow::ensure!(c.shares >= 5.0, "PK_EG_SHARES must be at least 5 (the venue minimum)");
        anyhow::ensure!(c.max_open_cost_usd > 0.0 && c.daily_loss_usd > 0.0, "risk limits must be positive");
        anyhow::ensure!(c.mode == Mode::Paper || c.enforce_halt, "live always enforces the daily loss halt");
        anyhow::ensure!(
            c.max_poly_silence_ms > 0 && c.max_book_age_ms > 0,
            "PK_EG_MAX_POLY_SILENCE_MS and PK_EG_MAX_BOOK_AGE_MS must be positive"
        );
        anyhow::ensure!(c.sigma_min_n >= 30, "PK_EG_SIGMA_MIN_N must be at least 30");
        if let Some(t) = &c.ui_token {
            anyhow::ensure!(t.len() >= 16, "PK_EG_UI_TOKEN must be at least 16 characters");
        }
        if let Some(a) = c.ui_addr {
            anyhow::ensure!(a.ip().is_loopback() || c.ui_token.is_some(), "PK_EG_UI_ADDR={a} is not loopback: set PK_EG_UI_TOKEN");
        }
        if c.exec == Exec::Sim {
            anyhow::ensure!(c.mode == Mode::Paper, "PK_EG_EXEC=sim is a paper mode (PK_EG_MODE=paper)");
            anyhow::ensure!(c.private_key.is_some(), "PK_EG_EXEC=sim signs with the wallet: set POLY_PRIVATE_KEY (or POLY_PRIVATE_KEY_FILE)");
            anyhow::ensure!(c.signature_type <= 3, "POLY_SIGNATURE_TYPE must be 0..=3");
            anyhow::ensure!(c.signature_type == 0 || c.funder.is_some(), "POLY_SIGNATURE_TYPE={} needs POLY_FUNDER", c.signature_type);
            anyhow::ensure!((0..=1_000).contains(&c.taker_hold_ms), "PK_EG_TAKER_HOLD_MS must be 0..=1000");
            anyhow::ensure!(c.probe_max_usd > 0.0 && c.probe_max_usd <= 3.0, "PK_EG_PROBE_MAX_USD must be in (0, 3]");
            anyhow::ensure!(c.probe_back_ticks >= 10, "PK_EG_PROBE_BACK_TICKS must be at least 10 (a probe must never fill)");
            anyhow::ensure!(c.probe_every_s == 0 || c.probe_every_s >= 5, "PK_EG_PROBE_EVERY_S must be 0 or at least 5");
        }
        if c.mode == Mode::Live {
            anyhow::ensure!(
                e.get("PK_EG_LIVE_CONFIRM").as_deref() == Some("yes"),
                "PK_EG_MODE=live needs PK_EG_LIVE_CONFIRM=yes"
            );
            anyhow::ensure!(c.private_key.is_some(), "live needs POLY_PRIVATE_KEY (or POLY_PRIVATE_KEY_FILE)");
            anyhow::ensure!(c.signature_type <= 3, "POLY_SIGNATURE_TYPE must be 0..=3");
            if c.signature_type == 3 {
                anyhow::ensure!(c.funder.is_some(), "a deposit wallet (type 3) needs POLY_FUNDER");
                anyhow::ensure!(c.relayer_api_key.is_some(), "a deposit wallet needs POLY_RELAYER_API_KEY to redeem");
            } else {
                anyhow::ensure!(c.polygon_rpc_url.is_some(), "an EOA needs POLYGON_RPC_URL to redeem");
            }
        }
        Ok(c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Kalshi-lead rule off unless a test sets it (it needs a Kalshi key).
    fn vars(kv: &[(&str, &str)]) -> HashMap<String, String> {
        let mut v: HashMap<String, String> =
            HashMap::from([("PK_EG_KG".to_string(), "no".to_string()), ("PK_EG_HEDGE".to_string(), "no".to_string())]);
        v.extend(kv.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        v
    }

    #[test]
    fn kalshi_lead_rule_needs_a_key_and_reads_its_exits() {
        let key = [("KALSHI_API_KEY_ID", "kid"), ("KALSHI_PRIVATE_KEY_PATH", "/k.pem"), ("PK_EG_KG", "yes")];
        let c = Config::from_vars(vars(&key)).unwrap();
        assert!(c.kg.on);
        assert_eq!((c.kg.min_edge, c.kg.max_edge, c.kg.exit_ms), (0.05, 0.15, 2_000));
        assert_eq!(c.kg.probe_ms, [1_000, 5_000, 10_000]);
        assert!(Config::from_vars(vars(&[("PK_EG_KG", "yes"), ("PK_EG_KALSHI_FILTER", "no")])).is_err());
        let mut bad = key.to_vec();
        bad.push(("PK_EG_KG_MIN_EDGE", "0.2"));
        assert!(Config::from_vars(vars(&bad)).is_err());
    }

    #[test]
    fn the_spot_lead_shadow_is_on_with_kg_and_reads_its_gates() {
        let key = [("KALSHI_API_KEY_ID", "kid"), ("KALSHI_PRIVATE_KEY_PATH", "/k.pem"), ("PK_EG_KG", "yes")];
        let c = Config::from_vars(vars(&key)).unwrap();
        assert!(c.kg.sl_on);
        assert_eq!((c.kg.sl_min_shift, c.kg.sl_max_ref_age_ms, c.kg.sl_max_spot_age_ms), (0.02, 5_000, 1_000));
        assert_eq!(c.kg.sl_assets, None);
        let mut v = key.to_vec();
        v.extend([("PK_EG_SL", "no"), ("PK_EG_SL_ASSETS", "btc, eth"), ("PK_EG_SL_MIN_SHIFT", "0.03")]);
        let c = Config::from_vars(vars(&v)).unwrap();
        assert!(!c.kg.sl_on);
        assert_eq!(c.kg.sl_assets.as_deref(), Some(&["BTC".to_owned(), "ETH".to_owned()][..]));
        assert_eq!(c.kg.sl_min_shift, 0.03);
        for bad in [("PK_EG_SL_MIN_SHIFT", "0"), ("PK_EG_SL_MIN_SHIFT", "0.6"), ("PK_EG_SL_MAX_REF_AGE_MS", "0")] {
            let mut v = key.to_vec();
            v.push(bad);
            assert!(Config::from_vars(vars(&v)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_live_spot_lead_needs_kg_live_unhedged_and_reads_its_caps() {
        let live = [("KALSHI_API_KEY_ID", "kid"), ("KALSHI_PRIVATE_KEY_PATH", "/k.pem"), ("PK_EG_KG", "yes"),
                    ("PK_EG_KG_LIVE", "yes"), ("PK_EG_KG_LIVE_CONFIRM", "yes"), ("POLY_PRIVATE_KEY", "0xabc"),
                    ("POLY_FUNDER", "0xdef"), ("POLY_SIGNATURE_TYPE", "3"), ("PK_EG_KG_HEDGE", "no"),
                    ("PK_EG_KG_LIVE_EXIT", "yes")];
        let c = Config::from_vars(vars(&live)).unwrap();
        assert!(!c.kg.sl_live, "off by default");
        assert_eq!(c.kg.sl_venues, [1, 2, 0], "bn, kr, cb");
        assert!(c.kraken && c.kraken_ws_url.contains("kraken"));
        let mut v = live.to_vec();
        v.extend([("PK_EG_SL_LIVE", "yes"), ("PK_EG_SL_TRADE_USD", "4"), ("PK_EG_SL_MAX_OPEN_COST_USD", "12"),
                  ("PK_EG_SL_DAY_LOSS_USD", "6"), ("PK_EG_SL_VENUES", "kr, cb")]);
        let c = Config::from_vars(vars(&v)).unwrap();
        assert!(c.kg.sl_live);
        assert_eq!((c.kg.sl_trade_usd, c.kg.sl_max_open_cost_usd, c.kg.sl_day_loss_usd), (4.0, 12.0, 6.0));
        assert_eq!(c.kg.sl_venues, [2, 0]);
        // Needs kg live; refused hedged; caps must make sense; venues must exist.
        let key = [("KALSHI_API_KEY_ID", "kid"), ("KALSHI_PRIVATE_KEY_PATH", "/k.pem"), ("PK_EG_KG", "yes"), ("PK_EG_SL_LIVE", "yes")];
        assert!(Config::from_vars(vars(&key)).is_err());
        for bad in [("PK_EG_KG_HEDGE", "yes"), ("PK_EG_SL_MAX_OPEN_COST_USD", "1"), ("PK_EG_SL_VENUES", "ftx")] {
            let mut v = live.to_vec();
            v.push(("PK_EG_SL_LIVE", "yes"));
            v.retain(|(k, _)| *k != bad.0);
            v.push(bad);
            if bad.0 == "PK_EG_KG_HEDGE" {
                v.extend([("KALSHI_TRADE_KEY_ID", "tk"), ("KALSHI_TRADE_KEY_PATH", "/t.pem")]);
            }
            assert!(Config::from_vars(vars(&v)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn paper_by_default() {
        assert!(Config::from_vars(vars(&[])).is_err()); // the Kalshi filter needs a key
        let c = Config::from_vars(vars(&[("PK_EG_KALSHI_FILTER", "no")])).unwrap();
        assert_eq!(c.mode, Mode::Paper);
        assert_eq!((c.max_px, c.max_edge, c.min_open_ticks, c.sd_mult_early), (0.70, 0.12, 45, 1.5));
        assert_eq!(c.assets.len(), 7);
        assert_eq!(c.entry_from_s, 60);
        assert!(c.study.on);
        assert_eq!((c.study.kalshi_fee_rate, c.study.hedge_min_lock), (0.07, 0.01));
        assert_eq!((c.study.caps.kelly_trade_usd, c.study.caps.kelly_window_usd, c.study.caps.bankroll_usd), (50.0, 100.0, 1_000.0));
        assert!(Config::from_vars(vars(&[("PK_EG_KALSHI_FILTER", "no"), ("PK_EG_SPOT", "no")])).is_err());
    }

    #[test]
    fn the_hedge_needs_kalshi_and_stays_paper() {
        let key = [("KALSHI_API_KEY_ID", "kid"), ("KALSHI_PRIVATE_KEY_PATH", "/k.pem"), ("PK_EG_HEDGE", "yes")];
        assert!(Config::from_vars(vars(&key)).unwrap().hedge);
        assert!(Config::from_vars(vars(&[("PK_EG_HEDGE", "yes"), ("PK_EG_KALSHI_FILTER", "no")])).is_err());
        let mut live = key.to_vec();
        live.extend([("PK_EG_MODE", "live"), ("PK_EG_LIVE_CONFIRM", "yes"), ("POLY_PRIVATE_KEY", "0xabc"),
                     ("POLY_FUNDER", "0xdef"), ("POLY_RELAYER_API_KEY", "k")]);
        let e = Config::from_vars(vars(&live)).unwrap_err();
        assert!(e.to_string().contains("paper only"), "{e}");
    }

    #[test]
    fn live_needs_the_confirm_and_a_key() {
        assert!(Config::from_vars(vars(&[("PK_EG_MODE", "live"), ("PK_EG_KALSHI_FILTER", "no")])).is_err());
        let e = Config::from_vars(vars(&[("PK_EG_MODE", "live"), ("PK_EG_LIVE_CONFIRM", "yes"), ("PK_EG_KALSHI_FILTER", "no")])).unwrap_err();
        assert!(e.to_string().contains("POLY_PRIVATE_KEY"));
        let ok = Config::from_vars(vars(&[
            ("PK_EG_MODE", "live"),
            ("PK_EG_LIVE_CONFIRM", "yes"),
            ("POLY_PRIVATE_KEY", "0xabc"),
            ("POLY_FUNDER", "0xdef"),
            ("POLY_RELAYER_API_KEY", "k"),
            ("KALSHI_API_KEY_ID", "kid"),
            ("KALSHI_PRIVATE_KEY_PATH", "/k.pem"),
        ]));
        assert!(ok.is_ok());
    }

    #[test]
    fn sim_needs_the_wallet_and_stays_paper() {
        let off = ("PK_EG_KALSHI_FILTER", "no");
        assert_eq!(Config::from_vars(vars(&[off])).unwrap().exec, Exec::Paper);
        let e = Config::from_vars(vars(&[off, ("PK_EG_EXEC", "sim")])).unwrap_err();
        assert!(e.to_string().contains("POLY_PRIVATE_KEY"), "{e}");
        let wallet = [off, ("PK_EG_EXEC", "sim"), ("POLY_PRIVATE_KEY", "0xabc"), ("POLY_FUNDER", "0xdef")];
        let c = Config::from_vars(vars(&wallet)).unwrap();
        assert_eq!((c.exec, c.taker_hold_ms, c.probe_back_ticks, c.geo_allow.clone()), (Exec::Sim, 200, 30, vec!["IE".to_string()]));
        let mut few = wallet.to_vec();
        few.push(("PK_EG_PROBE_BACK_TICKS", "3"));
        assert!(Config::from_vars(vars(&few)).is_err());
        let mut live = wallet.to_vec();
        live.extend([("PK_EG_MODE", "live"), ("PK_EG_LIVE_CONFIRM", "yes"), ("POLY_RELAYER_API_KEY", "k")]);
        assert!(Config::from_vars(vars(&live)).unwrap_err().to_string().contains("paper mode"));
    }

    #[test]
    fn kg_size_is_a_study_rule() {
        let key = [("KALSHI_API_KEY_ID", "kid"), ("KALSHI_PRIVATE_KEY_PATH", "/k.pem"), ("PK_EG_KG", "yes")];
        assert_eq!(Config::from_vars(vars(&key)).unwrap().kg.size, "flat");
        let mut kc = key.to_vec();
        kc.push(("PK_EG_KG_SIZE", "KELLY_C"));
        assert_eq!(Config::from_vars(vars(&kc)).unwrap().kg.size, "kelly_c");
        let mut bad = key.to_vec();
        bad.push(("PK_EG_KG_SIZE", "kelly_x"));
        assert!(Config::from_vars(vars(&bad)).is_err());
    }

    #[test]
    fn kg_live_needs_its_confirm_the_wallet_and_a_kalshi_trade_key() {
        let base = [("KALSHI_API_KEY_ID", "kid"), ("KALSHI_PRIVATE_KEY_PATH", "/k.pem"), ("PK_EG_KG", "yes"), ("PK_EG_KG_LIVE", "yes")];
        assert!(Config::from_vars(vars(&base)).unwrap_err().to_string().contains("PK_EG_KG_LIVE_CONFIRM"));
        let mut v = base.to_vec();
        v.push(("PK_EG_KG_LIVE_CONFIRM", "yes"));
        assert!(Config::from_vars(vars(&v)).unwrap_err().to_string().contains("POLY_PRIVATE_KEY"));
        v.extend([("POLY_PRIVATE_KEY", "0xabc"), ("POLY_FUNDER", "0xdef"), ("POLY_SIGNATURE_TYPE", "3")]);
        assert!(Config::from_vars(vars(&v)).unwrap_err().to_string().contains("KALSHI_TRADE_KEY_ID"));
        v.extend([("KALSHI_TRADE_KEY_ID", "tk"), ("KALSHI_TRADE_KEY_PATH", "/t.pem"), ("PK_EG_KG_MAX_OPEN_COST_USD", "25")]);
        let c = Config::from_vars(vars(&v)).unwrap();
        assert!(c.kg.live && c.mode == Mode::Paper);
        assert_eq!((c.kg.trade_usd, c.kg.day_loss_usd, c.kg.max_open_cost_usd), (5.0, 10.0, 25.0));
        let mut big = v.clone();
        big.push(("PK_EG_KG_TRADE_USD", "100"));
        assert!(Config::from_vars(vars(&big)).is_err());
        assert!(!Config::from_vars(vars(&base[..3])).unwrap().kg.live);
    }

    #[test]
    fn kg_live_exit_is_unhedged_and_needs_no_kalshi_trade_key() {
        let base = vec![("KALSHI_API_KEY_ID", "kid"), ("KALSHI_PRIVATE_KEY_PATH", "/k.pem"), ("PK_EG_KG", "yes"),
                        ("PK_EG_KG_LIVE", "yes"), ("PK_EG_KG_LIVE_CONFIRM", "yes"), ("POLY_PRIVATE_KEY", "0xabc"),
                        ("POLY_FUNDER", "0xdef"), ("POLY_SIGNATURE_TYPE", "3"), ("PK_EG_KG_MAX_OPEN_COST_USD", "25"),
                        ("PK_EG_KG_LIVE_EXIT", "yes")];
        // The default hedge is on: it would be left naked, and wants a Kalshi trade key.
        assert!(Config::from_vars(vars(&base)).is_err());
        let mut v = base.clone();
        v.extend([("KALSHI_TRADE_KEY_ID", "tk"), ("KALSHI_TRADE_KEY_PATH", "/t.pem")]);
        assert!(Config::from_vars(vars(&v)).unwrap_err().to_string().contains("PK_EG_KG_HEDGE=no"));
        let mut v = base.clone();
        v.extend([("PK_EG_KG_HEDGE", "no"), ("PK_EG_KG_ASSETS", "btc, ETH,,sol")]);
        let c = Config::from_vars(vars(&v)).unwrap();
        assert!(c.kg.live_exit && !c.kg.hedge);
        assert_eq!((c.kg.exit_ticks, c.kg.exit_max_loss, c.kg.exit_retry_ms), (3, 0.10, 10_000));
        assert_eq!(c.kg.assets.as_deref(), Some(&["BTC".to_string(), "ETH".into(), "SOL".into()][..]));
        let mut bad = v.clone();
        bad.push(("PK_EG_KG_EXIT_MAX_LOSS", "0"));
        assert!(Config::from_vars(vars(&bad)).is_err());
        // The live exit without live entries is refused.
        let paper = [("KALSHI_API_KEY_ID", "kid"), ("KALSHI_PRIVATE_KEY_PATH", "/k.pem"), ("PK_EG_KG", "yes"),
                     ("PK_EG_KG_LIVE_EXIT", "yes")];
        assert!(Config::from_vars(vars(&paper)).unwrap_err().to_string().contains("PK_EG_KG_LIVE=yes"));
    }

    #[test]
    fn rejects_bad_windows() {
        let off = ("PK_EG_KALSHI_FILTER", "no");
        assert!(Config::from_vars(vars(&[off, ("PK_EG_ENTRY_FROM_S", "2"), ("PK_EG_ENTRY_UNTIL_S", "5")])).is_err());
        assert!(Config::from_vars(vars(&[off, ("PK_EG_ASSETS", "BTC,FOO")])).is_err());
        assert!(Config::from_vars(vars(&[off, ("PK_EG_MAX_EDGE", "0.03")])).is_err());
    }
}
