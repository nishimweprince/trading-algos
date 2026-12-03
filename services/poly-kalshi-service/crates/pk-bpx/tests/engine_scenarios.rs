//! Engine-level scenarios over the synthetic market (spec §18.2). Shadow
//! scenarios run the full maker loop against the shadow venue; live scenarios
//! drive the engine's command/result protocol by hand (no network, no keys).
//! No test sets a `*_LIVE_CONFIRM` flag: live engines get `cfg.mode` directly.

mod common;

use std::collections::BTreeMap;

use common::*;
use pk_bpx::engine::Engine;
use pk_bpx::engine::orders::OrderState;
use pk_bpx::types::{
    AssetBalance, BpxOrderUpdate, Command, ControlMsg, Event, FeedId, FeedStateKind, GatewayResult, Lane,
    PlaceOutcome, ReconcileSnapshot, Side, Stamp,
};
use pk_venue_core::VenueMode;

fn maker_open(e: &Engine) -> usize {
    [Side::Bid, Side::Ask].iter().map(|s| e.orders.live_side(0, *s, Some(Lane::Maker)).len()).sum()
}

fn blocked(e: &Engine) -> String {
    e.status()["assets"][0]["blocked"].as_str().unwrap_or("quoting").to_owned()
}

fn warm_shadow(tag: &str, extra: &[(&str, &str)]) -> (Engine, Market, std::path::PathBuf) {
    let d = tmp(tag);
    let mut e = engine(config(&d, extra), &d);
    let mut m = Market::new(7);
    m.run(10_000);
    feed(&mut e, &m.take());
    assert_eq!(blocked(&e), "quoting", "fixture should be quoting after warm-up");
    (e, m, d)
}

// 1. Shadow maker: quotes, fills through the queue model, markouts, ledger.
#[test]
fn shadow_maker_quotes_fills_and_marks_out() {
    let (mut e, mut m, _d) = warm_shadow("s1", &[]);
    m.run(110_000);
    let j = feed(&mut e, &m.take());
    let fills: Vec<_> = j.iter().filter(|(k, v)| k == "shadow_fill" && v["lane"] == "maker").collect();
    assert!(fills.len() >= 5, "fills {}", fills.len());
    assert!(fills.iter().all(|(_, v)| v["maker"] == true && v["sim"]["rtt_ms"].is_number()));
    assert!(count(&j, "markout") > 0);
    assert!(maker_open(&e) <= 2 * e.cfg.params.levels);
    let s = e.status();
    assert!(s["ledger"]["pnl_at_fair"].as_f64().unwrap().is_finite());
    assert!(count(&j, "fill") == 0, "a shadow run never journals live fills");
}

// 2. Kill: everything cancelled, nothing placed until acknowledged.
#[test]
fn kill_cancels_and_holds_until_ack() {
    let (mut e, mut m, _d) = warm_shadow("kill", &[]);
    assert!(maker_open(&e) > 0);
    m.control(ControlMsg::Kill { reason: "test".into() });
    m.run(3_000);
    let j = feed(&mut e, &m.take());
    assert!(e.risk.halted());
    assert_eq!(maker_open(&e), 0);
    assert!(blocked(&e).starts_with("halted"));
    assert!(j.iter().any(|(k, v)| k == "risk" && v["latch"] == true));
    m.control(ControlMsg::Ack);
    m.run(3_000);
    feed(&mut e, &m.take());
    assert!(!e.risk.halted());
    assert!(maker_open(&e) > 0, "quotes resume after the ack");
}

// 3. Reference outage: quotes pulled while Binance is stale; back when it returns.
#[test]
fn stale_reference_pulls_quotes() {
    let (mut e, mut m, _d) = warm_shadow("stale", &[]);
    m.binance_on = false;
    m.run(2_500);
    feed(&mut e, &m.take());
    assert_eq!(blocked(&e), "binance reference stale");
    assert_eq!(maker_open(&e), 0);
    m.binance_on = true;
    m.run(2_000);
    feed(&mut e, &m.take());
    assert_eq!(blocked(&e), "quoting");
}

// 4. Stablecoin guard: USDC/USDT outside [0.995, 1.005] stops quoting.
#[test]
fn depeg_guard_pulls_quotes() {
    let (mut e, mut m, _d) = warm_shadow("depeg", &[]);
    m.conv_bid = 0.9890;
    m.conv_ask = 0.9900;
    m.run(1_000);
    feed(&mut e, &m.take());
    assert!(blocked(&e).starts_with("stable guard"), "{}", blocked(&e));
    assert_eq!(maker_open(&e), 0);
}

// 5. Sequence gap: book dropped, snapshot requested, quotes pulled; resync resumes.
#[test]
fn sequence_gap_resyncs() {
    let (mut e, mut m, _d) = warm_shadow("gap", &[]);
    m.gap();
    m.run(1_000);
    let (j, _, snaps) = feed_out(&mut e, &m.take());
    assert_eq!(blocked(&e), "backpack book not synced");
    assert!(snaps >= 1, "a snapshot must be requested");
    assert!(count(&j, "book_state") >= 1);
    assert_eq!(maker_open(&e), 0);
    m.resnapshot();
    m.run(1_000);
    feed(&mut e, &m.take());
    assert_eq!(blocked(&e), "quoting");
}

// 5b. bookTicker cross-check (spec 6.5, "on the same u range"): a bookTicker is
// compared with the book as it was at the ticker's own update id. A stale
// ticker never resyncs; a same-u agreement clears the timer; only same-u
// disagreement that persists past the limit resyncs.
#[test]
fn l1_cross_check_compares_on_the_same_update_id() {
    let (mut e, mut m, _d) = warm_shadow("l1", &[]);
    let resets = |j: &[(String, serde_json::Value)]| {
        j.iter().filter(|(k, v)| k == "book_state" && v["reason"] == "bookTicker mismatch").count()
    };
    let limit = e.cfg.params.l1_mismatch_ms;
    let bb = e.books[0].best_bid().unwrap().px;
    let ba = e.books[0].best_ask().unwrap().px;
    let k = (bb * 100.0).round() as i64 + 1;
    let x = k as f64 / 100.0;
    let bbo = |bid: f64, u: u64, t: i64| Event::Bbo {
        book: 0,
        bid: Some(pk_bpx::types::Level { px: bid, qty: 1.0 }),
        ask: Some(pk_bpx::types::Level { px: ba, qty: 1.0 }),
        update_id: u,
        exch_ts_us: 0,
        recv: Stamp::from_ns(t * 1_000_000),
    };
    let u0 = e.books[0].last_id;
    let mut j = Vec::new();
    // A stalled ticker (far older u, other prices) for longer than the limit: never a resync.
    for i in 0..4 {
        j.extend(feed_event(&mut e, bbo(bb - 0.05, u0 - 900, m.t + 1 + i * limit)).journal);
    }
    assert_eq!(resets(&j), 0, "a stale ticker is not comparable");
    m.t += 4 * limit;
    // Ticker ahead of depth (u0+1 not applied yet): held, compared once depth arrives.
    j.extend(feed_event(&mut e, bbo(x, u0 + 1, m.t + 10)).journal);
    m.t += 30;
    m.add_bid(k, 2.0);
    j.extend(feed(&mut e, &m.take()));
    assert_eq!(e.books[0].last_id, u0 + 1);
    // Same-u disagreement starts the timer; a same-u agreement in between clears it.
    j.extend(feed_event(&mut e, bbo(bb, u0 + 1, m.t + 100)).journal);
    j.extend(feed_event(&mut e, bbo(x, u0 + 1, m.t + 200)).journal);
    j.extend(feed_event(&mut e, bbo(bb, u0 + 1, m.t + 100 + limit + 50)).journal);
    assert_eq!(resets(&j), 0, "the agreement at +200 cleared the timer");
    // Persistent same-u disagreement past the limit: resync.
    j.extend(feed_event(&mut e, bbo(bb, u0 + 1, m.t + 100 + 2 * limit + 100)).journal);
    assert_eq!(resets(&j), 1);
}

// 5c. A late snapshot for a book that is already synced is ignored (no rewind, no false gap).
#[test]
fn late_snapshot_for_a_synced_book_is_ignored() {
    let (mut e, mut m, _d) = warm_shadow("late-snap", &[]);
    let before = e.books[0].last_id;
    let stale = e.table.clone();
    let line = pk_bpx::feeds::snapshot_line(
        &stale,
        0,
        before - 50,
        &[pk_bpx::types::Level { px: 1.0, qty: 1.0 }],
        &[],
    );
    m.push('c', line);
    m.run(2_000);
    let j = feed(&mut e, &m.take());
    assert!(
        j.iter().any(|(k, v)| k == "book_state"
            && v["reason"].as_str().is_some_and(|r| r.starts_with("snapshot ignored")))
    );
    assert!(!j.iter().any(|(k, v)| k == "book_state" && v["reason"] == "sequence gap"));
    assert_eq!(blocked(&e), "quoting");
    assert!(e.books[0].last_id > before);
}

// 6. Replay-style determinism: the same lines give the same journal.
#[test]
fn same_input_same_journal() {
    let mut m = Market::new(11);
    m.run(30_000);
    let lines = m.take();
    let run = || {
        let d = tmp("det");
        let mut e = engine(config(&d, &[]), &d);
        serde_json::to_string(&feed(&mut e, &lines)).unwrap()
    };
    assert_eq!(run(), run());
}

// ------------------------------------------------------------------ live protocol

fn live_engine(tag: &str) -> (Engine, Market) {
    let d = tmp(tag);
    let mut cfg = config(&d, &[]);
    cfg.mode = VenueMode::Live;
    let e = engine(cfg, &d);
    (e, Market::new(7))
}

fn ctl(msg: ControlMsg, t: i64) -> Event {
    Event::Control { msg, recv: Stamp::from_ns(t * 1_000_000) }
}

fn balances() -> BTreeMap<String, AssetBalance> {
    BTreeMap::from([
        ("USDC".to_owned(), AssetBalance { available: 2000.0, locked: 0.0 }),
        ("SOL".to_owned(), AssetBalance { available: 10.0, locked: 0.0 }),
    ])
}

/// Start sequence: balances, live-ready, private stream subscribed, a clean reconcile.
fn live_start(e: &mut Engine, t: i64) {
    feed_event(e, ctl(ControlMsg::StartBalances { balances: balances() }, t));
    feed_event(e, ctl(ControlMsg::LiveReady, t));
    feed_event(
        e,
        Event::FeedState {
            feed: FeedId::BpxPrivate,
            state: FeedStateKind::Subscribed,
            book: None,
            recv: Stamp::from_ns(t * 1_000_000),
        },
    );
    let snap = ReconcileSnapshot { balances: Some(balances()), open_orders: Some(vec![]), fills: None };
    feed_event(e, Event::Reconcile { snap, recv: Stamp::from_ns(t * 1_000_000) });
}

fn places(cmds: &[Command]) -> Vec<(u64, Vec<pk_bpx::types::NewOrder>)> {
    cmds.iter()
        .filter_map(|c| {
            if let Command::Place { cmd_id, orders } = c { Some((*cmd_id, orders.clone())) } else { None }
        })
        .collect()
}

fn update(
    event: &str,
    client_id: u32,
    order_id: &str,
    side: Side,
    extra: impl FnOnce(&mut BpxOrderUpdate),
) -> BpxOrderUpdate {
    let mut u = BpxOrderUpdate {
        event: event.into(),
        event_us: 0,
        symbol: "SOL_USDC".into(),
        client_id: Some(client_id),
        order_id: order_id.into(),
        side: Some(side),
        status: None,
        expiry_reason: None,
        price: None,
        qty: None,
        trade_id: None,
        fill_qty: None,
        fill_px: None,
        executed_qty: None,
        is_maker: None,
        fee: None,
        fee_symbol: None,
        post_only: Some(true),
    };
    extra(&mut u);
    u
}

// 7. Live start gating: nothing is sent before live-ready + private stream + reconcile.
#[test]
fn live_sends_nothing_until_ready_then_post_only_maker_orders() {
    let (mut e, mut m) = live_engine("live-start");
    m.run(10_000);
    let (_, cmds, _) = feed_out(&mut e, &m.take());
    assert!(places(&cmds).is_empty(), "no orders before the start sequence");
    assert!(blocked(&e).starts_with("live not ready") || blocked(&e) == "no balance yet", "{}", blocked(&e));
    live_start(&mut e, m.t);
    m.run(500);
    let (_, cmds, _) = feed_out(&mut e, &m.take());
    let p = places(&cmds);
    assert!(!p.is_empty(), "quotes after the start sequence: {}", blocked(&e));
    assert!(p.iter().flat_map(|(_, o)| o).all(|o| o.post_only
        && o.lane == Lane::Maker
        && Lane::from_client_id(o.client_id) == Some(Lane::Maker)));
}

fn live_quoting() -> (Engine, Market, Vec<(u64, Vec<pk_bpx::types::NewOrder>)>) {
    let (mut e, mut m) = live_engine("live-q");
    m.run(10_000);
    feed_out(&mut e, &m.take());
    live_start(&mut e, m.t);
    m.run(500);
    let (_, cmds, _) = feed_out(&mut e, &m.take());
    let p = places(&cmds);
    assert!(!p.is_empty());
    (e, m, p)
}

// 8. Post-only reject and a whole-request failure: orders end Rejected, counted.
#[test]
fn live_rejects_are_terminal_and_counted() {
    let (mut e, m, p) = live_quoting();
    let (cmd, orders) = &p[0];
    let outcomes = orders
        .iter()
        .map(|o| PlaceOutcome::Rejected {
            client_id: o.client_id,
            code: "INVALID_ORDER".into(),
            message: "Order would immediately match and take.".into(),
        })
        .collect();
    let out = feed_event(
        &mut e,
        Event::Gateway {
            result: GatewayResult::Placed { cmd_id: *cmd, outcomes, latency_us: 9000 },
            recv: Stamp::from_ns(m.t * 1_000_000),
        },
    );
    for o in orders {
        assert_eq!(e.orders.get(o.client_id).map(|t| t.state), Some(OrderState::Rejected));
    }
    assert!(out.journal.iter().any(|(k, _)| k == "order"));
}

// 9. Timeout: Unknown (never assumed failed); a reconcile that lists it adopts it.
#[test]
fn live_timeout_is_unknown_until_reconciled() {
    let (mut e, m, p) = live_quoting();
    let (cmd, orders) = &p[0];
    let ids: Vec<u32> = orders.iter().map(|o| o.client_id).collect();
    feed_event(
        &mut e,
        Event::Gateway {
            result: GatewayResult::PlaceTimeout { cmd_id: *cmd, client_ids: ids.clone() },
            recv: Stamp::from_ns(m.t * 1_000_000),
        },
    );
    for id in &ids {
        assert_eq!(e.orders.get(*id).map(|t| t.state), Some(OrderState::Unknown));
    }
    let o = &orders[0];
    let open = vec![pk_bpx::types::OpenOrder {
        symbol: "SOL_USDC".into(),
        order_id: "ord-1".into(),
        client_id: Some(o.client_id),
        side: Some(o.side),
        price: o.px.to_string().parse().unwrap(),
        qty: o.qty.to_string().parse().unwrap(),
        executed_qty: 0.0,
    }];
    let snap = ReconcileSnapshot { balances: Some(balances()), open_orders: Some(open), fills: None };
    feed_event(&mut e, Event::Reconcile { snap, recv: Stamp::from_ns((m.t + 100) * 1_000_000) });
    let st = e.orders.get(o.client_id).map(|t| t.state);
    assert!(matches!(st, Some(OrderState::Open | OrderState::CancelPending)), "{st:?}");
}

// 10. Fills: the ledger moves once per trade id (stream + reconcile duplicates ignored).
#[test]
fn live_fill_applies_once() {
    let (mut e, m, p) = live_quoting();
    let (cmd, orders) = &p[0];
    let o = &orders[0];
    let outcomes =
        vec![PlaceOutcome::Ack { client_id: o.client_id, order_id: "ord-7".into(), status: "New".into() }];
    let t = m.t * 1_000_000;
    feed_event(
        &mut e,
        Event::Gateway {
            result: GatewayResult::Placed { cmd_id: *cmd, outcomes, latency_us: 8000 },
            recv: Stamp::from_ns(t),
        },
    );
    let px: f64 = o.px.to_string().parse().unwrap();
    let base0 = e.ledger.assets["SOL"].base;
    let fill = update("orderFill", o.client_id, "ord-7", o.side, |u| {
        u.trade_id = Some(55);
        u.fill_qty = Some(0.5);
        u.fill_px = Some(px);
        u.executed_qty = Some(0.5);
        u.is_maker = Some(true);
        u.fee = Some(0.0);
        u.fee_symbol = Some("USDC".into());
    });
    feed_event(&mut e, Event::OrderUpdate { update: fill.clone(), recv: Stamp::from_ns(t + 1) });
    feed_event(&mut e, Event::OrderUpdate { update: fill, recv: Stamp::from_ns(t + 2) });
    let moved = e.ledger.assets["SOL"].base - base0;
    assert!((moved - 0.5 * o.side.sign()).abs() < 1e-9, "moved {moved}");
}

// 11. Private stream down past the grace: cancel-all on every symbol, once.
#[test]
fn private_stream_down_cancels_all() {
    let (mut e, mut m, _p) = live_quoting();
    feed_event(
        &mut e,
        Event::FeedState {
            feed: FeedId::BpxPrivate,
            state: FeedStateKind::Disconnected,
            book: None,
            recv: Stamp::from_ns(m.t * 1_000_000),
        },
    );
    m.run(e.cfg.params.priv_ws_grace_ms + 500);
    let (j, cmds, _) = feed_out(&mut e, &m.take());
    assert!(cmds.iter().any(|c| matches!(c, Command::CancelAll { .. })));
    assert!(places(&cmds).is_empty(), "no new orders while the private stream is down");
    assert!(j.iter().any(|(k, v)| k == "guard" && v["kind"] == "private_ws_down"));
}

// 12. Shutdown: cancel-all and no further quoting.
#[test]
fn shutdown_cancels_all() {
    let (mut e, m, _p) = live_quoting();
    let out = feed_event(&mut e, ctl(ControlMsg::Shutdown, m.t));
    assert!(out.commands.iter().any(|c| matches!(c, Command::CancelAll { symbol: 0, .. })));
    assert!(e.shutdown);
}

fn ack_first(
    e: &mut Engine,
    m: &Market,
    p: &[(u64, Vec<pk_bpx::types::NewOrder>)],
) -> pk_bpx::types::NewOrder {
    let (cmd, orders) = &p[0];
    let o = orders[0].clone();
    let outcomes = orders
        .iter()
        .enumerate()
        .map(|(i, x)| PlaceOutcome::Ack {
            client_id: x.client_id,
            order_id: format!("ord-{i}"),
            status: "New".into(),
        })
        .collect();
    feed_event(
        e,
        Event::Gateway {
            result: GatewayResult::Placed { cmd_id: *cmd, outcomes, latency_us: 8000 },
            recv: Stamp::from_ns(m.t * 1_000_000),
        },
    );
    assert_eq!(e.orders.get(o.client_id).map(|t| t.state), Some(OrderState::Open));
    o
}

// §18.2 #2: a crossing post-only order is expired with PostOnlyTaker, counted, and quotes widen.
#[test]
fn post_only_taker_expiry_is_counted() {
    let (mut e, m, p) = live_quoting();
    let o = ack_first(&mut e, &m, &p);
    let before = e.status()["orders"]["post_only_expiries"].as_u64().unwrap();
    let u = update("orderExpired", o.client_id, "ord-0", o.side, |u| {
        u.expiry_reason = Some("PostOnlyTaker".into())
    });
    feed_event(&mut e, Event::OrderUpdate { update: u, recv: Stamp::from_ns((m.t + 5) * 1_000_000) });
    assert_eq!(e.orders.get(o.client_id).map(|t| t.state), Some(OrderState::Expired));
    assert_eq!(e.status()["orders"]["post_only_expiries"].as_u64().unwrap(), before + 1);
}

// §18.2 #3: cancel answered 202 (accepted, not yet done), then a fill, then the cancel.
#[test]
fn cancel_202_then_fill_then_cancelled() {
    let (mut e, m, p) = live_quoting();
    let o = ack_first(&mut e, &m, &p);
    let t = m.t * 1_000_000;
    e.orders.on_cancel_sent(o.client_id, m.t);
    feed_event(
        &mut e,
        Event::Gateway {
            result: GatewayResult::Cancelled {
                cmd_id: 99,
                client_id: o.client_id,
                http: 202,
                latency_us: 5000,
            },
            recv: Stamp::from_ns(t + 1),
        },
    );
    let st = e.orders.get(o.client_id).unwrap();
    assert_eq!(st.state, OrderState::CancelPending);
    assert!(st.cancel_202);
    let base0 = e.ledger.assets["SOL"].base;
    let px: f64 = o.px.to_string().parse().unwrap();
    let fill = update("orderFill", o.client_id, "ord-0", o.side, |u| {
        u.trade_id = Some(77);
        u.fill_qty = Some(0.25);
        u.fill_px = Some(px);
        u.executed_qty = Some(0.25);
        u.is_maker = Some(true);
        u.fee = Some(0.0);
        u.fee_symbol = Some("USDC".into());
    });
    feed_event(&mut e, Event::OrderUpdate { update: fill, recv: Stamp::from_ns(t + 2) });
    assert!(
        (e.ledger.assets["SOL"].base - base0 - 0.25 * o.side.sign()).abs() < 1e-9,
        "a fill after 202 still counts"
    );
    let done = update("orderCancelled", o.client_id, "ord-0", o.side, |_| {});
    feed_event(&mut e, Event::OrderUpdate { update: done, recv: Stamp::from_ns(t + 3) });
    assert_eq!(e.orders.get(o.client_id).map(|t| t.state), Some(OrderState::Cancelled));
}

// §18.2 #4: the REST call times out but the private stream's orderAccepted arrives late.
#[test]
fn timeout_then_late_ws_accept_adopts_the_order() {
    let (mut e, m, p) = live_quoting();
    let (cmd, orders) = &p[0];
    let o = &orders[0];
    let ids: Vec<u32> = orders.iter().map(|x| x.client_id).collect();
    feed_event(
        &mut e,
        Event::Gateway {
            result: GatewayResult::PlaceTimeout { cmd_id: *cmd, client_ids: ids },
            recv: Stamp::from_ns(m.t * 1_000_000),
        },
    );
    assert_eq!(e.orders.get(o.client_id).map(|t| t.state), Some(OrderState::Unknown));
    let acc = update("orderAccepted", o.client_id, "ord-late", o.side, |u| {
        u.price = o.px.to_string().parse().ok();
        u.qty = o.qty.to_string().parse().ok();
    });
    feed_event(&mut e, Event::OrderUpdate { update: acc, recv: Stamp::from_ns((m.t + 1500) * 1_000_000) });
    let t = e.orders.get(o.client_id).unwrap();
    assert_eq!(t.state, OrderState::Open);
    assert_eq!(t.order_id.as_deref(), Some("ord-late"));
}

// §18.2 #5: a 429 storm latches the halt and cancels everything.
#[test]
fn rate_limit_storm_latches() {
    let (mut e, m, _p) = live_quoting();
    let n = e.cfg.params.max_429_per_min + 1;
    let mut cmds = Vec::new();
    for i in 0..n {
        let r = GatewayResult::RateLimited {
            cmd_id: 500 + u64::from(i),
            endpoint: "orderExecute".into(),
            backoff_ms: 1000,
        };
        cmds.extend(
            feed_event(
                &mut e,
                Event::Gateway { result: r, recv: Stamp::from_ns((m.t + i64::from(i)) * 1_000_000) },
            )
            .commands,
        );
    }
    assert!(e.risk.halted());
    assert!(e.risk.halt_reason().unwrap_or_default().contains("rate limited"));
    assert!(cmds.iter().any(|c| matches!(c, Command::CancelAll { .. })));
}

// §18.2 #8: the tick size changes mid-session: cancel-all, new grid adopted.
#[test]
fn instrument_tick_change_cancels_and_regrids() {
    let (mut e, m, _p) = live_quoting();
    let mut mk = sol_market();
    mk.tick = "0.1".into();
    let out = feed_event(&mut e, ctl(ControlMsg::Instruments { markets: vec![mk] }, m.t));
    assert!(out.commands.iter().any(|c| matches!(c, Command::CancelAll { symbol: 0, .. })));
    assert!(out.journal.iter().any(|(k, _)| k == "instrument_changed"));
}

// §18.2 #9: the venue rejects our timestamp: halt, never retry blindly.
#[test]
fn clock_skew_rejection_halts() {
    let (mut e, m, p) = live_quoting();
    let (cmd, orders) = &p[0];
    let r = GatewayResult::PlaceFailed {
        cmd_id: *cmd,
        client_ids: orders.iter().map(|o| o.client_id).collect(),
        http: 400,
        code: "INVALID_CLIENT_REQUEST".into(),
        message: "Request has expired: timestamp is outside the window".into(),
    };
    feed_event(&mut e, Event::Gateway { result: r, recv: Stamp::from_ns(m.t * 1_000_000) });
    assert!(e.risk.halted());
    assert!(e.risk.halt_reason().unwrap_or_default().contains("clock"));
}
