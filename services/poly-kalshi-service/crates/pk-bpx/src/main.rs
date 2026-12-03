//! pk-bpx: Backpack spot maker (shadow by default). See RUNBOOK.md.

use clap::{Parser, Subcommand};
use pk_bpx::config::Config;
use pk_bpx::{app, cli, replay, report};

#[derive(Parser)]
#[command(name = "pk-bpx", version)]
struct Args {
    /// Reads `.env.<profile>` (must be mode 0600). The host profile is `bpx`.
    #[arg(long, default_value = "bpx")]
    profile: String,
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// The service (default).
    Run,
    /// Read-only account and venue checks; never places or withdraws.
    Preflight,
    /// Latency and CDN probe to Backpack and Binance (G0).
    Netprobe(cli::NetprobeArgs),
    /// Far-from-touch post-only orders to measure ack/cancel latency (real orders).
    ProbeOrders(cli::ProbeArgs),
    /// Cancel every open order on each configured symbol.
    CancelAll {
        #[arg(long)]
        confirm: bool,
    },
    /// Trade inventory back to target with capped-slippage IOC orders.
    Flatten(cli::FlattenArgs),
    /// Replay a tape through the shadow engine; prints the state hash.
    Replay(replay::ReplayArgs),
    /// Daily results, fee-tier viability and gates from the journal.
    Report(report::ReportArgs),
}

fn main() -> anyhow::Result<()> {
    pk_svc::tls::install_default_provider();
    let args = Args::parse();
    let cmd = args.command.unwrap_or(Cmd::Run);
    if let Cmd::Report(a) = cmd {
        return report::run(a);
    }
    let cfg = Config::load(Some(&args.profile))?;
    let _guard =
        pk_svc::logging::init(&cfg.log_level, cfg.events_log.as_deref().filter(|_| matches!(cmd, Cmd::Run)));
    if let Cmd::Replay(a) = cmd {
        return replay::run(&cfg, a);
    }
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    rt.block_on(async move {
        match cmd {
            Cmd::Run => app::run(cfg).await,
            Cmd::Preflight => cli::preflight(&cfg).await,
            Cmd::Netprobe(a) => cli::netprobe(&cfg, a).await,
            Cmd::ProbeOrders(a) => cli::probe_orders(&cfg, a).await,
            Cmd::CancelAll { confirm } => cli::cancel_all(&cfg, confirm).await,
            Cmd::Flatten(a) => cli::flatten(&cfg, a).await,
            Cmd::Replay(_) | Cmd::Report(_) => unreachable!(),
        }
    })
}
