//! Journal sinks. Live: `pk_venue_core::service::Journal` (daily JSONL, secret
//! redaction, `t_ms` stamp) plus a second redaction pass for Backpack's own
//! names. Replay: an in-memory hasher over the ordered records, which is the
//! run's state hash.

use serde_json::Value;
use sha2::{Digest, Sha256};

/// Keys whose values never reach a journal line (case, `-` and `_` ignored),
/// beyond the ones pk-venue-core already redacts.
const EXTRA: [&str; 6] = ["secret", "bpxapisecret", "xsignature", "seed", "verifyingkey", "password"];

pub fn redact(v: &mut Value) {
    match v {
        Value::Object(m) => {
            for (k, x) in m.iter_mut() {
                let key = k.to_ascii_lowercase().replace(['-', '_'], "");
                if EXTRA.iter().any(|e| key.contains(e))
                    || key == "signature"
                    || key == "xapikey"
                    || key == "apikey"
                {
                    *x = Value::String("[redacted]".into());
                } else {
                    redact(x);
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(redact),
        _ => {}
    }
}

pub trait Sink {
    fn record(&mut self, kind: &str, v: Value) -> anyhow::Result<()>;
}

pub struct FileSink(pub pk_venue_core::service::Journal);

impl Sink for FileSink {
    fn record(&mut self, kind: &str, mut v: Value) -> anyhow::Result<()> {
        redact(&mut v);
        self.0.record(kind, v)
    }
}

/// The replay sink: SHA-256 over `kind` + the record (no wall-clock fields;
/// engine records carry engine time `ts` only).
#[derive(Default)]
pub struct HashSink {
    hasher: Sha256,
    pub records: u64,
    pub keep: Option<Vec<(String, Value)>>,
    /// Streams records as JSONL (`type` added) instead of keeping them: a
    /// replayed day is hundreds of MB and does not fit in memory as `Value`s.
    out: Option<std::io::BufWriter<std::fs::File>>,
}

impl HashSink {
    pub fn keeping() -> Self {
        Self { keep: Some(Vec::new()), ..Default::default() }
    }

    pub fn writing(path: &std::path::Path) -> anyhow::Result<Self> {
        let f = std::fs::File::create(path)?;
        Ok(Self { out: Some(std::io::BufWriter::with_capacity(1 << 20, f)), ..Default::default() })
    }

    pub fn flush(&mut self) -> anyhow::Result<()> {
        if let Some(o) = &mut self.out {
            std::io::Write::flush(o)?;
        }
        Ok(())
    }

    pub fn hex(&self) -> String {
        format!("{:x}", self.hasher.clone().finalize())
    }
}

impl Sink for HashSink {
    fn record(&mut self, kind: &str, mut v: Value) -> anyhow::Result<()> {
        redact(&mut v);
        self.hasher.update(kind.as_bytes());
        self.hasher.update(b"\x1f");
        self.hasher.update(v.to_string().as_bytes());
        self.hasher.update(b"\n");
        self.records += 1;
        if let Some(o) = &mut self.out {
            let mut w = v.clone();
            w["type"] = kind.into();
            serde_json::to_writer(&mut *o, &w)?;
            std::io::Write::write_all(o, b"\n")?;
        }
        if let Some(k) = &mut self.keep {
            k.push((kind.to_owned(), v));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Random nested JSON with secret-looking keys never leaks their values.
    #[test]
    fn redaction_fuzz() {
        let names =
            ["X-Signature", "x_api_key", "BPX_API_SECRET", "signature", "apiKey", "nested_secret_seed", "ok"];
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..500 {
            let mut v = json!({});
            let mut cur = &mut v;
            for depth in 0..(next() % 5) {
                let k = names[(next() % names.len() as u64) as usize];
                if k == "ok" {
                    cur[format!("lvl{depth}")] = json!({});
                    cur = &mut cur[format!("lvl{depth}")];
                } else {
                    cur[k] = json!("TOPSECRETVALUE");
                    cur[format!("arr{depth}")] = json!([{k: "TOPSECRETVALUE"}]);
                }
            }
            redact(&mut v);
            assert!(!v.to_string().contains("TOPSECRETVALUE"), "{v}");
        }
    }

    #[test]
    fn hash_is_order_sensitive() {
        let mut a = HashSink::default();
        let mut b = HashSink::default();
        a.record("x", json!({"a": 1})).unwrap();
        a.record("y", json!({"a": 2})).unwrap();
        b.record("y", json!({"a": 2})).unwrap();
        b.record("x", json!({"a": 1})).unwrap();
        assert_ne!(a.hex(), b.hex());
    }
}
