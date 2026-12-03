//! Replay determinism: the fixture is written through the real tape recorder,
//! replayed twice with the same config (same state hash) and once at another
//! shadow RTT (a different hash: the latency model is in the hash).

mod common;

use common::*;
use pk_bpx::replay::replay_files;

fn write_tape(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut m = Market::new(42);
    m.run(90_000);
    let lines = m.take();
    let mut r = pk_tape::writer::Recorder::start(root, "test", 0, lines.len() + 16).unwrap();
    for (v, text, ns) in &lines {
        r.write(*v, *ns, text);
    }
    r.stop();
    pk_tape::reader::iter_files(root, None, None)
}

#[test]
fn same_tape_same_hash_other_rtt_other_hash() {
    let d = tmp("replay");
    let files = write_tape(&d.join("tape"));
    assert!(!files.is_empty());
    let cfg = config(&d, &[]);
    let a = replay_files(&cfg, files.clone(), false).unwrap();
    let b = replay_files(&cfg, files.clone(), false).unwrap();
    assert!(a.records > 100, "records {}", a.records);
    assert!(a.status["shadow"].is_object());
    assert_eq!(a.hash, b.hash);
    assert_eq!(a.records, b.records);
    let slow = config(&d, &[("PK_BPX_PAPER_RTT_MS", "80")]);
    let c = replay_files(&slow, files, false).unwrap();
    assert_ne!(a.hash, c.hash, "the shadow RTT must change the outcome");
}

#[test]
fn replay_matches_the_direct_run() {
    // The engine fed directly and via tape files produce the same journal.
    let d = tmp("replay-direct");
    let files = write_tape(&d.join("tape"));
    let cfg = config(&d, &[]);
    let r = replay_files(&cfg, files, true).unwrap();
    let mut m = Market::new(42);
    m.run(90_000);
    let mut e = engine(config(&d, &[]), &d);
    let direct = feed(&mut e, &m.take());
    assert_eq!(r.journal.len(), direct.len());
    assert_eq!(serde_json::to_string(&r.journal).unwrap(), serde_json::to_string(&direct).unwrap());
}
