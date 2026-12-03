// Ported from crates/pk-hip4/src/config.rs @ 3fb590e (load, from_map, flag, 0600 refusal, fingerprint).
//! Configuration: `.env.<profile>` (mode 0600) plus the process environment.
//!
//! Nothing changes at runtime except through a restart. Secrets (`BPX_API_SECRET`)
//! are held as [`SecretString`] and never enter the fingerprint, a log or a status.

use std::collections::{BTreeMap, HashMap};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use pk_svc::alerts::NotifyConfig;
use pk_venue_core::{RiskLimits, VenueMode};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// One Backpack market and its Binance references (`config/bpx-symbols.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolCfg {
    /// Backpack symbol, e.g. `SOL_USDC`.
    pub bpx: String,
    /// Base asset, e.g. `SOL`.
    pub asset: String,
    /// Binance primary book in USDT, e.g. `SOLUSDT`.
    pub binance: String,
    /// Binance direct USDC book, the cross-check, e.g. `SOLUSDC`.
    pub binance_check: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SymbolMap {
    /// The USDT-per-USDC book, `USDCUSDT`.
    pub conversion: String,
    pub symbols: Vec<SymbolCfg>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RawDepth {
    Full,
    L1,
    Off,
}

/// Per-asset inventory settings.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AssetCfg {
    /// Target base inventory `q0`; `None` = the balance found at start.
    pub target_base: Option<f64>,
    pub max_inv_usd: f64,
    /// Base never offered on asks.
    pub base_reserve: f64,
    /// Shadow starting base, in USD at the first fair.
    pub sim_base_usd: f64,
}

/// Every strategy parameter. Serialised (sorted) into the config fingerprint.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Params {
    // reference / model
    pub binance_perp: bool,
    pub fair_micro: bool,
    pub xcheck_bps: f64,
    pub xcheck_widen_bps: f64,
    pub basis_halflife_s: f64,
    pub basis_weight: f64,
    pub basis_warmup_s: u64,
    pub basis_max_spread_bps: f64,
    pub pause_bps: f64,
    pub pause_ms: i64,
    pub ref_max_age_ms: i64,
    pub book_max_age_ms: i64,
    pub max_divergence_bps: f64,
    pub l1_mismatch_ms: i64,
    // maker
    pub fee_maker_bps: Option<f64>,
    pub fee_taker_bps: Option<f64>,
    pub min_half_spread_bps: f64,
    pub edge_min_bps: f64,
    pub hold_s: f64,
    pub k_vol: f64,
    pub skew_bps: Option<f64>,
    pub levels: usize,
    pub level_gap_bps: f64,
    pub quote_usd: f64,
    pub requote_ticks: i64,
    pub requote_bps: f64,
    pub refresh_ms: i64,
    pub min_requote_ms: i64,
    pub join_touch: bool,
    pub join_bps: f64,
    pub place_on_202: bool,
    // taker
    pub taker_buffer_bps: f64,
    pub taker_z: f64,
    pub taker_max_usd: f64,
    pub taker_lead_ms: i64,
    // inventory and risk
    pub assets: BTreeMap<String, AssetCfg>,
    pub max_gross_inv_usd: f64,
    pub usdc_reserve: f64,
    pub hard_inv_ratio: f64,
    pub unwind_slip_bps: f64,
    pub unwind_chunk_usd: f64,
    pub unwind_every_ms: i64,
    pub max_dd_usd: f64,
    pub max_fills_per_min: u32,
    pub adverse_halt_bps: f64,
    pub reconcile_halt_usd: f64,
    pub priv_ws_grace_ms: i64,
    pub max_429_per_min: u32,
    pub reserved_weight: f64,
    // shadow
    pub paper_rtt_ms: f64,
    pub sim_cancel_ahead: f64,
    pub sim_usdc: f64,
}

#[derive(Clone)]
pub struct Config {
    pub profile_file: Option<PathBuf>,
    pub enabled: bool,
    pub mode: VenueMode,
    pub maker: bool,
    pub taker: bool,
    /// The taker lane may send real orders (live mode and its own confirm).
    pub taker_live: bool,
    pub port: u16,
    /// The local API key (`X-API-Key`) for this service's own routes.
    pub api_key: String,
    pub state_dir: PathBuf,
    pub record_dir: PathBuf,
    pub raw_depth: RawDepth,
    pub record: bool,
    pub kill_file: PathBuf,
    pub events_log: Option<PathBuf>,
    pub log_level: String,
    // Backpack
    pub bpx_api_url: String,
    pub bpx_ws_url: String,
    /// A cheap, uncached public route for keep-warm GETs (`[VERIFY]` in M1).
    pub bpx_warm_path: String,
    pub bpx_key: Option<String>,
    pub bpx_secret: Option<SecretString>,
    pub order_window_ms: u64,
    pub allow_foreign_orders: bool,
    /// The private balance stream name, if one is verified (`[VERIFY]`); REST
    /// reconcile covers balances either way.
    pub balance_stream: Option<String>,
    pub watchdog_stale_ms: i64,
    // Binance
    pub binance_ws_url: String,
    pub binance_rest_url: String,
    pub map: SymbolMap,
    pub params: Params,
    pub risk: RiskLimits,
    pub notify: NotifyConfig,
    pub fingerprint: String,
}

pub fn parse_flag(k: &str, v: Option<&str>, d: bool) -> anyhow::Result<bool> {
    match v.map(str::trim) {
        None | Some("") => Ok(d),
        Some(x) if ["yes", "true", "1", "on"].contains(&x.to_ascii_lowercase().as_str()) => Ok(true),
        Some(x) if ["no", "false", "0", "off"].contains(&x.to_ascii_lowercase().as_str()) => Ok(false),
        Some(x) => anyhow::bail!("{k} must be yes/no, got {x:?}"),
    }
}

/// Read the profile env file, refusing anything but mode 0600.
pub fn read_env(profile: Option<&str>) -> anyhow::Result<(PathBuf, HashMap<String, String>)> {
    let file = pk_svc::config::resolve_env_file(profile)
        .ok_or_else(|| anyhow::anyhow!("profile env file .env.{} was not found", profile.unwrap_or("")))?;
    let mode = std::fs::metadata(&file)?.permissions().mode() & 0o777;
    anyhow::ensure!(mode == 0o600, "{} must have mode 0600 (currently {mode:04o})", file.display());
    let mut vars: HashMap<String, String> = dotenvy::from_path_iter(&file)?.filter_map(Result::ok).collect();
    vars.extend(std::env::vars());
    Ok((file, vars))
}

impl Config {
    pub fn load(profile: Option<&str>) -> anyhow::Result<Self> {
        let (file, vars) = read_env(profile)?;
        let base = file.parent().unwrap_or(Path::new(".")).to_path_buf();
        let mut cfg = Self::from_map(vars, &base)?;
        cfg.profile_file = Some(file);
        Ok(cfg)
    }

    pub fn from_map(v: HashMap<String, String>, base: &Path) -> anyhow::Result<Self> {
        let get = |k: &str| v.get(k).map(|x| x.trim().to_owned()).filter(|x| !x.is_empty());
        let flag = |k: &str, d: bool| parse_flag(k, get(k).as_deref(), d);
        let num = |k: &str, d: f64| -> anyhow::Result<f64> {
            get(k).map_or(Ok(d), |x| x.parse().map_err(|_| anyhow::anyhow!("{k} is not numeric")))
        };
        let opt_num = |k: &str| -> anyhow::Result<Option<f64>> {
            get(k).map(|x| x.parse().map_err(|_| anyhow::anyhow!("{k} is not numeric"))).transpose()
        };
        let int = |k: &str, d: i64| -> anyhow::Result<i64> {
            get(k).map_or(Ok(d), |x| x.parse().map_err(|_| anyhow::anyhow!("{k} is not an integer")))
        };
        let path = |k: &str, d: &str| {
            let x = PathBuf::from(get(k).unwrap_or_else(|| d.into()));
            if x.is_absolute() { x } else { base.join(x) }
        };

        let mode = VenueMode::parse(get("PK_BPX_MODE").as_deref().unwrap_or("shadow"))?;
        let maker = flag("PK_BPX_MAKER_ENABLED", true)?;
        let taker = flag("PK_BPX_TAKER_ENABLED", true)?;
        let live_confirm = get("PK_BPX_LIVE_CONFIRM").as_deref() == Some("yes");
        let maker_confirm = get("PK_BPX_MAKER_LIVE_CONFIRM").as_deref() == Some("yes");
        let taker_confirm = get("PK_BPX_TAKER_LIVE_CONFIRM").as_deref() == Some("yes");
        let bpx_key = get("BPX_API_KEY");
        let bpx_secret = get("BPX_API_SECRET").map(SecretString::from);
        if mode == VenueMode::Live {
            anyhow::ensure!(live_confirm, "live refused: PK_BPX_LIVE_CONFIRM=yes is required");
            anyhow::ensure!(
                !maker || maker_confirm,
                "live maker refused: PK_BPX_MAKER_LIVE_CONFIRM=yes is required"
            );
            anyhow::ensure!(
                bpx_key.is_some() && bpx_secret.is_some(),
                "live requires BPX_API_KEY and BPX_API_SECRET"
            );
        }

        let map_path = path("PK_BPX_SYMBOL_MAP", "config/bpx-symbols.json");
        let map: SymbolMap = serde_json::from_slice(
            &std::fs::read(&map_path).map_err(|e| anyhow::anyhow!("{}: {e}", map_path.display()))?,
        )?;
        let wanted: Vec<String> = get("PK_BPX_SYMBOLS")
            .unwrap_or_else(|| "SOL_USDC,BTC_USDC,ETH_USDC".into())
            .split(',')
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
        let mut symbols = Vec::new();
        for w in &wanted {
            let s = map
                .symbols
                .iter()
                .find(|s| &s.bpx == w)
                .ok_or_else(|| anyhow::anyhow!("{w} is not in {}", map_path.display()))?;
            anyhow::ensure!(
                s.bpx.ends_with("_USDC"),
                "{w}: only USDC-quoted spot markets are eligible in v1"
            );
            symbols.push(s.clone());
        }
        anyhow::ensure!(!symbols.is_empty(), "PK_BPX_SYMBOLS is empty");
        let map = SymbolMap { conversion: map.conversion, symbols };

        let mut assets = BTreeMap::new();
        for s in &map.symbols {
            let a = &s.asset;
            assets.insert(
                a.clone(),
                AssetCfg {
                    target_base: opt_num(&format!("PK_BPX_TARGET_BASE_{a}"))?,
                    max_inv_usd: num(&format!("PK_BPX_MAX_INV_USD_{a}"), 2000.0)?,
                    base_reserve: num(&format!("PK_BPX_BASE_RESERVE_{a}"), 0.0)?,
                    sim_base_usd: num(&format!("PK_BPX_SIM_BASE_USD_{a}"), 2000.0)?,
                },
            );
        }

        let min_half = num("PK_BPX_MIN_HALF_SPREAD_BPS", 3.0)?;
        let params = Params {
            binance_perp: flag("PK_BPX_BINANCE_PERP", false)?,
            fair_micro: flag("PK_BPX_FAIR_MICRO", true)?,
            xcheck_bps: num("PK_BPX_XCHECK_BPS", 15.0)?,
            xcheck_widen_bps: num("PK_BPX_XCHECK_WIDEN_BPS", 5.0)?,
            basis_halflife_s: num("PK_BPX_BASIS_HALFLIFE_S", 120.0)?,
            basis_weight: num("PK_BPX_BASIS_WEIGHT", 1.0)?,
            basis_warmup_s: int("PK_BPX_BASIS_WARMUP_S", 300)?.max(0) as u64,
            basis_max_spread_bps: num("PK_BPX_BASIS_MAX_SPREAD_BPS", 20.0)?,
            pause_bps: num("PK_BPX_PAUSE_BPS", 5.0)?,
            pause_ms: int("PK_BPX_PAUSE_MS", 1500)?,
            ref_max_age_ms: int("PK_BPX_REF_MAX_AGE_MS", 1000)?,
            book_max_age_ms: int("PK_BPX_BOOK_MAX_AGE_MS", 3000)?,
            max_divergence_bps: num("PK_BPX_MAX_DIVERGENCE_BPS", 50.0)?,
            l1_mismatch_ms: int("PK_BPX_L1_MISMATCH_MS", 500)?,
            fee_maker_bps: opt_num("PK_BPX_FEE_MAKER_BPS")?,
            fee_taker_bps: opt_num("PK_BPX_FEE_TAKER_BPS")?,
            min_half_spread_bps: min_half,
            edge_min_bps: num("PK_BPX_EDGE_MIN_BPS", 1.0)?,
            hold_s: num("PK_BPX_HOLD_S", 10.0)?,
            k_vol: num("PK_BPX_K_VOL", 1.0)?,
            skew_bps: opt_num("PK_BPX_SKEW_BPS")?,
            levels: int("PK_BPX_LEVELS", 1)?.clamp(1, 3) as usize,
            level_gap_bps: num("PK_BPX_LEVEL_GAP_BPS", 5.0)?,
            quote_usd: num("PK_BPX_QUOTE_USD", 250.0)?,
            requote_ticks: int("PK_BPX_REQUOTE_TICKS", 2)?,
            requote_bps: num("PK_BPX_REQUOTE_BPS", 1.5)?,
            refresh_ms: int("PK_BPX_REFRESH_MS", 30_000)?,
            min_requote_ms: int("PK_BPX_MIN_REQUOTE_MS", 100)?,
            join_touch: flag("PK_BPX_JOIN_TOUCH", false)?,
            join_bps: num("PK_BPX_JOIN_BPS", 1.0)?,
            place_on_202: flag("PK_BPX_PLACE_ON_202", false)?,
            taker_buffer_bps: num("PK_BPX_TAKER_BUFFER_BPS", 2.0)?,
            taker_z: num("PK_BPX_TAKER_Z", 2.0)?,
            taker_max_usd: num("PK_BPX_TAKER_MAX_USD", 250.0)?,
            taker_lead_ms: int("PK_BPX_TAKER_LEAD_MS", 300)?,
            assets,
            max_gross_inv_usd: num("PK_BPX_MAX_GROSS_INV_USD", 5000.0)?,
            usdc_reserve: num("PK_BPX_USDC_RESERVE", 50.0)?,
            hard_inv_ratio: num("PK_BPX_HARD_INV_RATIO", 1.5)?,
            unwind_slip_bps: num("PK_BPX_UNWIND_SLIP_BPS", 20.0)?,
            unwind_chunk_usd: num("PK_BPX_UNWIND_CHUNK_USD", 500.0)?,
            unwind_every_ms: int("PK_BPX_UNWIND_EVERY_MS", 500)?,
            max_dd_usd: num("PK_BPX_MAX_DD_USD", 200.0)?,
            max_fills_per_min: int("PK_BPX_MAX_FILLS_PER_MIN", 30)?.max(1) as u32,
            adverse_halt_bps: num("PK_BPX_ADVERSE_HALT_BPS", -30.0)?,
            reconcile_halt_usd: num("PK_BPX_RECONCILE_HALT_USD", 50.0)?,
            priv_ws_grace_ms: int("PK_BPX_PRIV_WS_GRACE_MS", 2000)?,
            max_429_per_min: int("PK_BPX_MAX_429_PER_MIN", 3)?.max(1) as u32,
            reserved_weight: num("PK_BPX_RESERVED_WEIGHT", 200.0)?,
            paper_rtt_ms: num("PK_BPX_PAPER_RTT_MS", 10.0)?,
            sim_cancel_ahead: num("PK_BPX_SIM_CANCEL_AHEAD", 0.5)?.clamp(0.0, 1.0),
            sim_usdc: num("PK_BPX_SIM_USDC", 5000.0)?,
        };
        anyhow::ensure!(params.quote_usd > 0.0, "PK_BPX_QUOTE_USD must be positive");
        anyhow::ensure!(params.min_half_spread_bps >= 0.0, "PK_BPX_MIN_HALF_SPREAD_BPS must be >= 0");

        let risk = RiskLimits {
            order_usd: num("PK_BPX_ORDER_USD", 500.0)?,
            max_open_usd: num("PK_BPX_MAX_OPEN_USD", 4000.0)?,
            daily_loss_usd: num("PK_BPX_DAILY_LOSS_USD", 100.0)?,
            max_markets: int("PK_BPX_MAX_MARKETS", 3)?.max(0) as usize,
            max_orders: int("PK_BPX_MAX_ORDERS", 12)?.max(0) as usize,
            max_rejections: int("PK_BPX_MAX_REJECTIONS", 5)?.max(0) as u64,
        }
        .validate()?;
        anyhow::ensure!(
            map.symbols.len() <= risk.max_markets,
            "{} symbols configured but PK_BPX_MAX_MARKETS={}",
            map.symbols.len(),
            risk.max_markets
        );

        let api_key = get("PK_BPX_API_KEY").or_else(|| get("API_KEY")).unwrap_or_default();
        anyhow::ensure!(api_key.len() >= 16, "PK_BPX_API_KEY (or API_KEY) must be at least 16 characters");

        let raw_depth = match get("PK_BPX_RAW_DEPTH").as_deref().unwrap_or("full") {
            "full" => RawDepth::Full,
            "l1" => RawDepth::L1,
            "off" => RawDepth::Off,
            x => anyhow::bail!("PK_BPX_RAW_DEPTH must be full, l1 or off, got {x:?}"),
        };

        let notify = NotifyConfig {
            enabled: flag("NOTIFICATIONS_ENABLED", false)?,
            url: get("NOTIFICATION_SERVICE_URL").unwrap_or_else(|| "http://127.0.0.1:3010".into()),
            api_key: get("NOTIFICATION_API_KEY"),
            channels: get("NOTIFICATION_CHANNELS")
                .unwrap_or_else(|| "TELEGRAM".into())
                .split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect(),
            source: "pk-bpx".into(),
            timeout: Duration::from_secs(10),
        };

        let mut cfg = Self {
            profile_file: None,
            enabled: flag("PK_BPX_ENABLED", true)?,
            mode,
            maker,
            taker,
            taker_live: mode == VenueMode::Live && taker && taker_confirm,
            port: int("PK_BPX_PORT", 8058)? as u16,
            api_key,
            state_dir: path("PK_BPX_STATE_DIR", "data/state-bpx"),
            record_dir: path("PK_BPX_RECORD_DIR", "data/tape-bpx"),
            raw_depth,
            record: flag("PK_BPX_RECORD", true)?,
            kill_file: path("PK_BPX_KILL_FILE", "data/KILL.bpx"),
            events_log: get("PK_BPX_EVENTS_LOG").map(|_| path("PK_BPX_EVENTS_LOG", "logs/pk-bpx.jsonl")),
            log_level: get("LOG_LEVEL").unwrap_or_else(|| "info".into()),
            bpx_api_url: get("BPX_API_URL").unwrap_or_else(|| "https://api.backpack.exchange".into()),
            bpx_ws_url: get("BPX_WS_URL").unwrap_or_else(|| "wss://ws.backpack.exchange".into()),
            bpx_warm_path: get("PK_BPX_WARM_PATH").unwrap_or_else(|| "/api/v1/status".into()),
            bpx_key,
            bpx_secret,
            order_window_ms: int("PK_BPX_ORDER_WINDOW_MS", 1000)?.clamp(1, 600_000) as u64,
            allow_foreign_orders: flag("PK_BPX_ALLOW_FOREIGN_ORDERS", false)?,
            balance_stream: get("PK_BPX_BALANCE_STREAM"),
            watchdog_stale_ms: int("PK_BPX_WATCHDOG_STALE_MS", 3000)?,
            binance_ws_url: get("PK_BPX_BINANCE_WS_URL")
                .unwrap_or_else(|| "wss://stream.binance.com:9443/stream".into()),
            binance_rest_url: get("PK_BPX_BINANCE_REST_URL")
                .unwrap_or_else(|| "https://api.binance.com".into()),
            map,
            params,
            risk,
            notify,
            fingerprint: String::new(),
        };
        cfg.fingerprint = cfg.compute_fingerprint();
        Ok(cfg)
    }

    /// SHA-256 over the sorted non-secret settings: mode, lanes, URLs, symbols,
    /// parameters and limits. Keys and the local API key are excluded.
    pub fn compute_fingerprint(&self) -> String {
        let public = serde_json::json!({
            "mode": self.mode.as_str(),
            "maker": self.maker,
            "taker": self.taker,
            "taker_live": self.taker_live,
            "bpx_api_url": self.bpx_api_url,
            "bpx_ws_url": self.bpx_ws_url,
            "binance_ws_url": self.binance_ws_url,
            "order_window_ms": self.order_window_ms,
            "map": self.map,
            "params": self.params,
            "risk": self.risk,
        });
        let sorted = sort_value(&public);
        let digest = Sha256::digest(sorted.to_string().as_bytes());
        digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
    }

    pub fn has_keys(&self) -> bool {
        self.bpx_key.is_some() && self.bpx_secret.is_some()
    }

    /// Every distinct asset, in symbol order.
    pub fn assets(&self) -> Vec<String> {
        self.map.symbols.iter().map(|s| s.asset.clone()).collect()
    }

    pub fn asset_cfg(&self, asset: &str) -> AssetCfg {
        self.params.assets.get(asset).cloned().unwrap_or_default()
    }

    /// A shadow configuration for tests and replay fixtures.
    pub fn for_tests(dir: &Path) -> Self {
        Self::for_tests_with(dir, None, &[])
    }

    /// A shadow test config with an optional symbol map and extra variables.
    pub fn for_tests_with(dir: &Path, map: Option<&str>, extra: &[(&str, &str)]) -> Self {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let map_path = dir.join(format!("bpx-symbols-{n}.json"));
        pk_venue_core::atomic_write(&map_path, map.unwrap_or(DEFAULT_SYMBOL_MAP).as_bytes())
            .expect("write symbol map");
        let mut vars = HashMap::from([
            ("PK_BPX_API_KEY".to_owned(), "0123456789abcdef".to_owned()),
            ("PK_BPX_SYMBOL_MAP".to_owned(), map_path.display().to_string()),
            ("PK_BPX_STATE_DIR".to_owned(), dir.join("state").display().to_string()),
            ("PK_BPX_RECORD_DIR".to_owned(), dir.join("tape").display().to_string()),
            ("PK_BPX_KILL_FILE".to_owned(), dir.join("KILL.bpx").display().to_string()),
        ]);
        for (k, v) in extra {
            vars.insert((*k).to_owned(), (*v).to_owned());
        }
        Self::from_map(vars, dir).expect("test config")
    }
}

fn sort_value(v: &serde_json::Value) -> serde_json::Value {
    match v {
        serde_json::Value::Object(m) => {
            let sorted: BTreeMap<_, _> = m.iter().map(|(k, v)| (k.clone(), sort_value(v))).collect();
            serde_json::to_value(sorted).unwrap_or_default()
        }
        serde_json::Value::Array(a) => serde_json::Value::Array(a.iter().map(sort_value).collect()),
        x => x.clone(),
    }
}

pub const DEFAULT_SYMBOL_MAP: &str = include_str!("../../../config/bpx-symbols.json");

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("pk-bpx-config-{name}-{}", std::process::id()))
    }

    #[test]
    fn shadow_defaults_are_safe() {
        let c = Config::for_tests(&dir("defaults"));
        assert_eq!(c.mode, VenueMode::Shadow);
        assert!(c.maker && c.taker && !c.taker_live);
        assert_eq!(c.map.symbols.len(), 3);
        assert_eq!(c.port, 8058);
        assert_eq!(c.order_window_ms, 1000);
        assert_eq!(c.params.levels, 1);
    }

    #[test]
    fn live_is_refused_without_confirmations() {
        let d = dir("live");
        let base = Config::for_tests(&d);
        std::fs::write(d.join("bpx-symbols-map.json"), DEFAULT_SYMBOL_MAP).unwrap();
        let mut vars = HashMap::from([
            ("PK_BPX_API_KEY".to_owned(), "0123456789abcdef".to_owned()),
            ("PK_BPX_SYMBOL_MAP".to_owned(), d.join("bpx-symbols-map.json").display().to_string()),
            ("PK_BPX_MODE".to_owned(), "live".to_owned()),
        ]);
        // Refusals only: no test ever sets a *_LIVE_CONFIRM flag to yes.
        assert!(Config::from_map(vars.clone(), &d).is_err(), "live without any confirm");
        vars.insert("PK_BPX_LIVE_CONFIRM".into(), "no".into());
        vars.insert("PK_BPX_MAKER_LIVE_CONFIRM".into(), "no".into());
        vars.insert("BPX_API_KEY".into(), "vk".into());
        vars.insert("BPX_API_SECRET".into(), "secret-one".into());
        assert!(Config::from_map(vars.clone(), &d).is_err(), "confirm=no is refused even with keys");
        vars.insert("PK_BPX_MODE".into(), "shadow".into());
        let one = Config::from_map(vars.clone(), &d).unwrap();
        assert!(!one.taker_live && one.has_keys());
        vars.insert("BPX_API_SECRET".into(), "secret-two".into());
        let two = Config::from_map(vars, &d).unwrap();
        assert_eq!(one.fingerprint, two.fingerprint, "secret must not enter the fingerprint");
        assert_eq!(one.fingerprint, base.fingerprint, "keys alone never change the fingerprint");
    }

    #[test]
    fn the_example_env_parses_as_shadow_with_no_confirm() {
        const EXAMPLE: &str = include_str!("../../../.env.example.bpx");
        let d = dir("example");
        std::fs::create_dir_all(&d).unwrap();
        let map = d.join("bpx-symbols-map.json");
        std::fs::write(&map, DEFAULT_SYMBOL_MAP).unwrap();
        let mut vars: HashMap<String, String> = EXAMPLE
            .lines()
            .filter(|l| !l.trim_start().starts_with('#'))
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
            .collect();
        for (k, v) in &vars {
            assert!(!(k.ends_with("_LIVE_CONFIRM") && v == "yes"), "{k}=yes in the example");
        }
        vars.insert("PK_BPX_SYMBOL_MAP".into(), map.display().to_string());
        let c = Config::from_map(vars, &d).unwrap();
        assert_eq!(c.mode, VenueMode::Shadow);
        assert!(!c.has_keys() && !c.taker_live);
        assert_eq!(c.assets().len(), 3);
        // The combined-stream endpoint; without `/stream` Binance answers 400.
        assert!(c.binance_ws_url.ends_with("/stream"), "{}", c.binance_ws_url);
        assert_eq!(c.bpx_ws_url, "wss://ws.backpack.exchange");
    }

    #[test]
    fn unknown_symbol_and_bad_flags_are_refused() {
        let d = dir("bad");
        let _ = Config::for_tests(&d);
        std::fs::write(d.join("bpx-symbols-map.json"), DEFAULT_SYMBOL_MAP).unwrap();
        let mut vars = HashMap::from([
            ("PK_BPX_API_KEY".to_owned(), "0123456789abcdef".to_owned()),
            ("PK_BPX_SYMBOL_MAP".to_owned(), d.join("bpx-symbols-map.json").display().to_string()),
            ("PK_BPX_SYMBOLS".to_owned(), "DOGE_USDC".to_owned()),
        ]);
        assert!(Config::from_map(vars.clone(), &d).is_err());
        vars.insert("PK_BPX_SYMBOLS".into(), "SOL_USDC".into());
        vars.insert("PK_BPX_JOIN_TOUCH".into(), "maybe".into());
        assert!(Config::from_map(vars, &d).is_err());
    }
}
