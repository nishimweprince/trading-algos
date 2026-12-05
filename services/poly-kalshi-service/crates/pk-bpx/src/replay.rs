//! `pk-bpx replay`: the tape through the same decoders and engine, with the
//! shadow venue, and a deterministic state hash (SHA-256 over the ordered
//! journal records; engine records carry engine time only).
//!
//! The tape is written by the engine thread in the order it consumed events
//! (ticks and control messages included), so a replay sees the run's exact
//! sequence. Private-stream lines (`y`) are skipped: a replay is a shadow run.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use pk_venue_core::VenueMode;
use serde_json::{Value, json};

use crate::config::Config;
use crate::engine::{Engine, EngineInit};
use crate::feeds::{BookTable, decode_tape_line};
use crate::journal::{HashSink, Sink};
use crate::types::Stamp;

#[derive(clap::Args, Debug)]
pub struct ReplayArgs {
    #[arg(long)]
    pub tape: PathBuf,
    /// `YYYYMMDD[_HH]`, inclusive.
    #[arg(long)]
    pub from: Option<String>,
    #[arg(long)]
    pub to: Option<String>,
    /// Override the shadow round trip (ms).
    #[arg(long)]
    pub rtt_ms: Option<f64>,
    /// Write the replayed journal here (JSONL).
    #[arg(long)]
    pub journal_out: Option<PathBuf>,
}

pub struct ReplayResult {
    pub hash: String,
    pub records: u64,
    pub lines: u64,
    pub events: u64,
    pub status: Value,
    pub journal: Vec<(String, Value)>,
}

/// Replay tape files through a fresh shadow engine.
pub fn replay_files(cfg: &Config, files: Vec<PathBuf>, keep: bool) -> anyhow::Result<ReplayResult> {
    replay_files_to(cfg, files, keep, None)
}

/// As `replay_files`, streaming the journal to `out` (JSONL) when given.
pub fn replay_files_to(
    cfg: &Config,
    files: Vec<PathBuf>,
    keep: bool,
    out: Option<&Path>,
) -> anyhow::Result<ReplayResult> {
    let mut cfg = cfg.clone();
    cfg.mode = VenueMode::Shadow;
    cfg.taker_live = false;
    let scratch =
        std::env::temp_dir().join(format!("pk-bpx-replay-{}-{}", std::process::id(), rand_suffix()));
    std::fs::create_dir_all(&scratch)?;
    let cfg = Arc::new(cfg);
    let table = BookTable::from_config(&cfg);
    let mut engine = Engine::new(EngineInit {
        cfg: cfg.clone(),
        client_counter: 0,
        ledger: None,
        risk_path: scratch.join("risk.json"),
        series: None,
    })?;
    let mut sink = match out {
        Some(p) => HashSink::writing(p)?,
        None if keep => HashSink::keeping(),
        None => HashSink::default(),
    };
    let (mut lines, mut events) = (0u64, 0u64);
    for line in pk_tape::reader::read_lines(files) {
        lines += 1;
        if line.venue == 'y' {
            continue;
        }
        let recv = Stamp::from_ns(line.recv_ns);
        for ev in decode_tape_line(&table, line.venue, &line.text, recv) {
            events += 1;
            engine.handle(ev);
            for (k, v) in engine.take_out().journal {
                sink.record(&k, v)?;
            }
        }
    }
    sink.flush()?;
    let _ = std::fs::remove_dir_all(&scratch);
    Ok(ReplayResult {
        hash: sink.hex(),
        records: sink.records,
        lines,
        events,
        status: engine.status(),
        journal: sink.keep.unwrap_or_default(),
    })
}

fn rand_suffix() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::Relaxed)
}

pub fn run(cfg: &Config, args: ReplayArgs) -> anyhow::Result<()> {
    let mut cfg = cfg.clone();
    if let Some(r) = args.rtt_ms {
        cfg.params.paper_rtt_ms = r;
        cfg.fingerprint = cfg.compute_fingerprint();
    }
    let files = pk_tape::reader::iter_files(&args.tape, args.from.as_deref(), args.to.as_deref());
    anyhow::ensure!(!files.is_empty(), "no tape files under {}", args.tape.display());
    let r = replay_files_to(&cfg, files.clone(), false, args.journal_out.as_deref())?;
    let s = &r.status;
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "state_hash": r.hash,
            "records": r.records,
            "tape_lines": r.lines,
            "events": r.events,
            "files": files.len(),
            "config_hash": cfg.fingerprint,
            "pnl_at_fair": s["ledger"]["pnl_at_fair"],
            "viability": s["viability"],
            "taker": s["taker"],
            "shadow": s["shadow"],
            "counters": s["counters"],
            "leadlag": s["assets"].as_array().map(|a| a.iter().map(|x| json!({"symbol": x["symbol"], "panel": x["leadlag"]})).collect::<Vec<_>>()),
            "books": s["assets"].as_array().map(|a| a.iter().map(|x| json!({"symbol": x["symbol"], "state": x["book"]["state"], "gaps": x["book"]["gaps"], "resyncs": x["book"]["resyncs"]})).collect::<Vec<_>>()),
        }))?
    );
    Ok(())
}

pub fn write_journal(path: &Path, journal: &[(String, Value)]) -> anyhow::Result<()> {
    use std::io::Write;
    let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
    for (k, v) in journal {
        let mut v = v.clone();
        v["type"] = k.clone().into();
        serde_json::to_writer(&mut f, &v)?;
        f.write_all(b"\n")?;
    }
    Ok(())
}
