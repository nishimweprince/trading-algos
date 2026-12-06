//! Live check of the fast sender's connections against the real CLOB (only
//! its own `GET /time` keepalives are sent): `cargo test -p pk-exec --test
//! fast_live -- --ignored --nocapture`.

use std::sync::Arc;
use std::time::Duration;

use pk_exec::FastSender;

#[test]
#[ignore = "talks to clob.polymarket.com"]
fn connections_stay_up_through_keepalives() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let s = FastSender::start("https://clob.polymarket.com", 2, Arc::new(|_| {})).unwrap();
    for i in 0..12 {
        std::thread::sleep(Duration::from_secs(5));
        let st = s.stats();
        eprintln!("{:>3}s up {} busy {} reconnects {} errors {} last {:?}", (i + 1) * 5, st.up, st.busy, st.reconnects, st.errors, st.last_error);
    }
    let st = s.stats();
    s.stop();
    assert_eq!(st.errors, 0, "{:?}", st.last_error);
}
