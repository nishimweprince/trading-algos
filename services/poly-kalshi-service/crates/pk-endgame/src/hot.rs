//! The hot thread (`PK_EG_HOT_CORE`): a current-thread tokio runtime on its
//! own OS thread, pinned to one core. The Kalshi feed and the frame applier
//! run on it, so a Kalshi frame is read, applied, judged by the Kalshi-lead
//! rule and its entry written (`PK_EG_KG_SEND=fast`: on this thread) without
//! sharing a core with the Polymarket and spot feeds, the HTTP client, the
//! writer or the page. As pk-trader's `hot.rs`.
//!
//! With `PK_EG_HOT_SPIN=yes` the runtime never parks: a task yields on every
//! turn and the driver is polled on every tick (`event_interval(1)`), so a
//! frame is seen without the kernel's wake-up (tens of µs), for one busy core.

use std::time::Duration;

pub struct HotThread {
    pub handle: tokio::runtime::Handle,
}

impl HotThread {
    pub fn start(core: usize, spin: bool) -> anyhow::Result<Self> {
        let ids = core_affinity::get_core_ids().unwrap_or_default();
        anyhow::ensure!(
            ids.len() >= 3,
            "PK_EG_HOT_CORE needs at least 3 cores (this host has {}): pinning one starves the rest",
            ids.len()
        );
        anyhow::ensure!(ids.iter().any(|c| c.id == core), "PK_EG_HOT_CORE={core}: no such core");
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new().name("eg-hot".into()).spawn(move || {
            let pinned = ids.into_iter().find(|i| i.id == core).is_some_and(core_affinity::set_for_current);
            let rt = match tokio::runtime::Builder::new_current_thread().enable_all().event_interval(1).build() {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = tx.send(Err(anyhow::anyhow!("hot runtime: {e}")));
                    return;
                }
            };
            let _ = tx.send(Ok((rt.handle().clone(), pinned)));
            rt.block_on(async move {
                if spin {
                    loop {
                        tokio::task::yield_now().await;
                    }
                } else {
                    std::future::pending::<()>().await;
                }
            });
        })?;
        let (handle, pinned) = rx.recv_timeout(Duration::from_secs(5))??;
        anyhow::ensure!(pinned, "PK_EG_HOT_CORE={core}: could not pin the hot thread");
        tracing::warn!(core, spin, "eg_hot_thread_started");
        Ok(Self { handle })
    }
}
