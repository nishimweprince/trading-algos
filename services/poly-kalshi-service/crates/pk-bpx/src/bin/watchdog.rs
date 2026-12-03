//! pk-bpx-watchdog: an external dead-man for the live service.
//!
//! Every 250 ms it reads the engine heartbeat's mtime. When `live.flag`
//! exists and the heartbeat is older than `PK_BPX_WATCHDOG_STALE_MS`, it:
//! creates the kill file (so a recovering engine stays halted), sends one
//! alert, and cancels all orders on every configured symbol, retrying every
//! second until the venue reports none open. It never places an order.
//! It re-arms only after the heartbeat is fresh again (a restarted engine).

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use clap::Parser;
use pk_bpx::app::signer;
use pk_bpx::bpx::rest::BpxRest;
use pk_bpx::config::Config;
use pk_svc::alerts::Notifier;
use pk_venue_core::atomic_write;
use serde_json::json;

#[derive(Parser)]
#[command(name = "pk-bpx-watchdog")]
struct Args {
    #[arg(long, default_value = "bpx")]
    profile: String,
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Idle,
    Healthy,
    Fire,
}

/// `hb_age_ms` is None when the heartbeat file is missing; `flag_age_ms` is
/// the live flag's age (a fresh flag with no heartbeat yet is a starting engine).
fn decide(flag_age_ms: Option<i64>, hb_age_ms: Option<i64>, stale_ms: i64) -> Verdict {
    let Some(flag_age) = flag_age_ms else { return Verdict::Idle };
    match hb_age_ms {
        Some(a) if a <= stale_ms => Verdict::Healthy,
        Some(_) => Verdict::Fire,
        None if flag_age > stale_ms => Verdict::Fire,
        None => Verdict::Healthy,
    }
}

fn age_ms(p: &Path) -> Option<i64> {
    let m = std::fs::metadata(p).ok()?.modified().ok()?;
    Some(SystemTime::now().duration_since(m).map(|d| d.as_millis() as i64).unwrap_or(0))
}

async fn cancel_until_clear(cfg: &Config, rest: &BpxRest) -> (u32, usize) {
    let mut rounds = 0u32;
    loop {
        rounds += 1;
        for s in &cfg.map.symbols {
            if let Err(e) = rest.cancel_all(Some(&s.bpx)).await {
                tracing::warn!(symbol = %s.bpx, error = %e, "watchdog_cancel_failed");
            }
        }
        match rest.open_orders(None).await {
            Ok(v) => {
                let ours = v.iter().filter(|o| cfg.map.symbols.iter().any(|s| s.bpx == o.symbol)).count();
                if ours == 0 {
                    return (rounds, 0);
                }
                tracing::warn!(open = ours, round = rounds, "watchdog_orders_still_open");
                if rounds >= 600 {
                    return (rounds, ours);
                }
            }
            Err(e) => {
                tracing::warn!(error = %pk_venue_core::service::public_error(&e), "watchdog_open_orders_failed")
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    pk_svc::tls::install_default_provider();
    let args = Args::parse();
    let cfg = Config::load(Some(&args.profile))?;
    let _guard = pk_svc::logging::init(&cfg.log_level, None);
    let notifier = Notifier::new(cfg.notify.clone());
    let flag = cfg.state_dir.join("live.flag");
    let heartbeat = cfg.state_dir.join("heartbeat");
    let stale = cfg.watchdog_stale_ms;
    // Keys are optional at start: in shadow there is nothing to cancel.
    let mut rest: Option<Arc<BpxRest>> = None;
    let mut fired = false;
    tracing::info!(stale_ms = stale, "watchdog_started");
    let mut t = tokio::time::interval(Duration::from_millis(250));
    loop {
        t.tick().await;
        match decide(age_ms(&flag), age_ms(&heartbeat), stale) {
            Verdict::Idle => fired = false,
            Verdict::Healthy => {
                if fired {
                    tracing::info!("watchdog_rearmed");
                }
                fired = false;
            }
            Verdict::Fire if fired => {}
            Verdict::Fire => {
                fired = true;
                let hb = age_ms(&heartbeat);
                let _ = atomic_write(&cfg.kill_file, b"watchdog: engine heartbeat stale\n");
                tracing::error!(heartbeat_age_ms = ?hb, "watchdog_fired");
                let n = notifier.clone();
                let msg = vec![format!(
                    "heartbeat age {hb:?} ms > {stale} ms; kill file set; cancelling all orders"
                )];
                tokio::spawn(async move { n.send("pk-bpx watchdog fired", &msg, None).await });
                if rest.is_none() {
                    match signer(&cfg) {
                        Ok(Some(s)) => match BpxRest::connect(
                            &cfg.bpx_api_url,
                            &cfg.bpx_warm_path,
                            Some(s),
                            cfg.order_window_ms,
                        )
                        .await
                        {
                            Ok(r) => rest = Some(Arc::new(r)),
                            Err(e) => {
                                tracing::error!(error = %pk_venue_core::service::public_error(&e), "watchdog_rest_failed")
                            }
                        },
                        Ok(None) => tracing::error!("watchdog_no_keys"),
                        Err(e) => {
                            tracing::error!(error = %pk_venue_core::service::public_error(&e), "watchdog_signer_failed")
                        }
                    }
                }
                let (rounds, left) = match &rest {
                    Some(r) => cancel_until_clear(&cfg, r).await,
                    None => (0, usize::MAX),
                };
                let rec = json!({"at_ms": pk_venue_core::service::now_ms(), "heartbeat_age_ms": hb, "rounds": rounds,
                                 "open_left": if left == usize::MAX { None } else { Some(left) }});
                let _ = atomic_write(&cfg.state_dir.join("watchdog_fired.json"), rec.to_string().as_bytes());
                tracing::error!(rounds, open_left = left, "watchdog_cancel_done");
                if left != 0 {
                    let n = notifier.clone();
                    tokio::spawn(async move {
                        n.send(
                            "pk-bpx watchdog: orders may still be open",
                            &["check the account by hand".to_owned()],
                            None,
                        )
                        .await
                    });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdicts() {
        assert_eq!(decide(None, Some(99_999), 3000), Verdict::Idle);
        assert_eq!(decide(Some(10), Some(500), 3000), Verdict::Healthy);
        assert_eq!(decide(Some(10), Some(3001), 3000), Verdict::Fire);
        assert_eq!(decide(Some(100), None, 3000), Verdict::Healthy);
        assert_eq!(decide(Some(5000), None, 3000), Verdict::Fire);
    }
}
