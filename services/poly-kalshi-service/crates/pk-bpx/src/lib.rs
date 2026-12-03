//! pk-bpx: a Backpack spot maker referenced to Binance spot.
//!
//! An isolated venue process (spec `pk-bpx-spot-spec.md` v1.0). Shadow by
//! default; live only behind explicit confirm flags set by hand on the host.
//! Nothing in `pk-trader`, `pk-engine` or `pk-core` depends on this crate.

pub mod api;
pub mod app;
pub mod bpx;
pub mod cli;
pub mod config;
pub mod engine;
pub mod feeds;
pub mod gateway;
pub mod journal;
pub mod model;
pub mod net;
pub mod replay;
pub mod report;
pub mod types;
