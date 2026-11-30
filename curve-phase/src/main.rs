mod market;

use anyhow::{Context, Result, ensure};
use clap::{Parser, ValueEnum};
use market::{Book, SOL, Window};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{BufRead, BufReader, BufWriter, Write},
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, PartialEq, ValueEnum)]
enum Mode {
    A,
    AProxy,
    B,
    BProgress,
}

#[derive(Parser)]
#[command(about = "Deterministic Pump.fun event replay over a normalized archive")]
struct Args {
    #[arg(long)]
    events: PathBuf,
    #[arg(long)]
    output: PathBuf,
    #[arg(long, value_enum)]
    mode: Mode,
    /// Write point-in-time features for eligible B signals.
    #[arg(long)]
    signal_output: Option<PathBuf>,
    /// Replay B only for mint IDs in this newline-separated allowlist.
    #[arg(long)]
    signal_allowlist: Option<PathBuf>,
    /// UTC Unix seconds. Earlier events warm state and train the A proxy.
    #[arg(long)]
    start: u64,
    /// Exclusive UTC Unix seconds. Later events can settle existing positions.
    #[arg(long)]
    stop_entries: u64,
    #[arg(long, default_value_t = 2)]
    latency_slots: u64,
    #[arg(long, default_value_t = 100_000)]
    network_fee: u64,
    #[arg(long, default_value_t = 85_005_360_000)]
    graduation: u64,
    #[arg(long, default_value_t = 20.0)]
    equity_sol: f64,
    #[arg(long, default_value_t = 0.25)]
    max_bundle_score: f64,
    /// Optional 120-second breadth gate for the exploratory B comparison.
    #[arg(long, default_value_t = 0)]
    b_min_buyers: usize,
    #[arg(long, default_value_t = 0.55)]
    a_min_probability: f64,
    /// Export the A proxy's holdout scores and forward labels for diagnostics.
    #[arg(long)]
    a_scores: Option<PathBuf>,
    #[arg(long, default_value_t = 300)]
    boost_seconds: u64,
}

#[derive(Clone, Copy)]
struct Enrichment {
    fresh: f64,
    top10: f64,
    bundle: f64,
    creator_sold: f64,
    probability: f64,
    exit_pressure: bool,
}

#[derive(Clone, Copy)]
struct Event {
    ts: u64,
    slot: u64,
    idx: u32,
    seq: u32,
    mint: u32,
    wallet: u32,
    creator: u32,
    side: i64,
    sol: u64,
    qty: u64,
    book: Book,
    supply: u64,
    migrated: u64,
    launched: u64,
    enrichment: Option<Enrichment>,
}

fn read_events(path: &Path, mut apply: impl FnMut(Event) -> Result<()>) -> Result<()> {
    let mut last = (0, 0, 0, 0);
    let mut input = BufReader::new(File::open(path)?);
    let mut line = String::new();
    while input.read_line(&mut line)? > 0 {
        let mut values = line.trim_end().split('\t');
        macro_rules! next {
            () => {
                values.next().context("missing event column")?.parse()?
            };
        }
        let e = Event {
            ts: next!(),
            slot: next!(),
            idx: next!(),
            seq: next!(),
            mint: next!(),
            wallet: next!(),
            creator: next!(),
            side: next!(),
            sol: next!(),
            qty: next!(),
            book: Book {
                quote: next!(),
                base: next!(),
                real_quote: next!(),
                real_base: next!(),
                pool: next!(),
            },
            supply: next!(),
            migrated: next!(),
            launched: next!(),
            enrichment: if let Some(fresh) = values.next() {
                let extra = Enrichment {
                    fresh: fresh.parse()?,
                    top10: next!(),
                    bundle: next!(),
                    creator_sold: next!(),
                    probability: next!(),
                    exit_pressure: next!(),
                };
                ensure!(
                    [
                        extra.fresh,
                        extra.top10,
                        extra.bundle,
                        extra.creator_sold,
                        extra.probability
                    ]
                    .into_iter()
                    .all(|value| (0.0..=1.0).contains(&value)),
                    "enriched fractions or score outside 0–1"
                );
                Some(extra)
            } else {
                None
            },
        };
        let key = (e.slot, e.idx, e.seq, e.mint);
        ensure!(
            key > last && values.next().is_none(),
            "invalid event ordering or width at {key:?}"
        );
        ensure!(
            e.book.quote > 0
                && e.book.base > 0
                && e.supply > 0
                && (-1..=1).contains(&e.side)
                && e.sol <= i64::MAX as u64,
            "invalid event values at {key:?}"
        );
        last = key;
        apply(e)?;
        line.clear();
    }
    Ok(())
}

struct State {
    flow: [Window; 3],
    balances: HashMap<u32, u64>,
    buyer_count: usize,
    creator_bought: u64,
    creator_sold: u64,
    max_reserve: u64,
    progress_at: u64,
    migrated: Option<u64>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            flow: [Window::new(10), Window::new(30), Window::new(120)],
            balances: HashMap::new(),
            buyer_count: 0,
            creator_bought: 0,
            creator_sold: 0,
            max_reserve: 0,
            progress_at: 0,
            migrated: None,
        }
    }
}

impl State {
    fn update(&mut self, e: Event, track_holders: bool) -> bool {
        let before = self.flow[1].breadth();
        for w in &mut self.flow {
            w.advance(e.ts);
            if e.side != 0 {
                w.push(e.ts, e.side * e.sol as i64, e.wallet);
            }
        }
        self.buyer_count = before;
        if e.book.pool {
            self.migrated
                .get_or_insert(if e.migrated == 0 { e.ts } else { e.migrated });
        } else if e.book.real_quote > self.max_reserve {
            self.max_reserve = e.book.real_quote;
            self.progress_at = e.ts;
        }
        if e.side == 0 {
            return false;
        }
        if e.wallet == e.creator && !e.book.pool {
            if e.side > 0 {
                self.creator_bought += e.qty;
            } else {
                self.creator_sold += e.qty;
            }
        }
        let creator_exit = e.side < 0 && e.wallet == e.creator;
        if !track_holders {
            return creator_exit;
        }
        let old = self.balances.get(&e.wallet).copied().unwrap_or(0);
        let whale_exit = e.side < 0
            && old > 0
            && u128::from(e.qty) * 10 > u128::from(old) * 3
            && self
                .balances
                .values()
                .filter(|&&qty| qty > old)
                .take(10)
                .count()
                < 10;
        let new = if e.side > 0 {
            old.saturating_add(e.qty)
        } else {
            old.saturating_sub(e.qty)
        };
        if new == 0 {
            self.balances.remove(&e.wallet);
        } else {
            self.balances.insert(e.wallet, new);
        }
        creator_exit || whale_exit
    }

    fn a_features(&self, progress: f64, supply: u64) -> Option<[f64; 5]> {
        let net = self.flow[1].net as f64 / SOL as f64;
        let accel = (self.flow[0].net as f64 - self.flow[2].net as f64 / 12.0) / SOL as f64;
        let buyers = self.flow[2].breadth();
        if !(0.35..=0.85).contains(&progress)
            || net <= 3.0
            || accel <= 0.0
            || buyers < 25
            || u128::from(self.creator_sold) * 10 > u128::from(self.creator_bought)
        {
            return None;
        }
        let mut amounts: Vec<_> = self.balances.values().copied().collect();
        amounts.sort_unstable_by(|a, b| b.cmp(a));
        let concentration = amounts.iter().take(10).map(|&n| n as f64).sum::<f64>() / supply as f64;
        (concentration < 0.35).then_some([
            progress,
            net.ln_1p(),
            accel.ln_1p(),
            (buyers as f64).ln(),
            concentration,
        ])
    }
}

struct Model {
    weights: [f64; 6],
    mean: [f64; 5],
    scale: [f64; 5],
}

impl Model {
    fn score(&self, x: [f64; 5]) -> f64 {
        let logit = self.weights[5]
            + (0..5)
                .map(|j| self.weights[j] * (x[j] - self.mean[j]) / self.scale[j])
                .sum::<f64>();
        1.0 / (1.0 + (-logit).exp())
    }
}

fn fit(args: &Args) -> Result<Model> {
    let mut states = HashMap::<u32, State>::new();
    let mut candidates = HashMap::new();
    let mut reached = HashSet::new();
    let mut clock = 0;
    read_events(&args.events, |mut e| {
        clock = clock.max(e.ts);
        e.ts = clock;
        if e.ts >= args.start || e.book.pool {
            return Ok(());
        }
        let progress = e.book.real_quote as f64 / args.graduation as f64;
        if let Some(&(ts, _)) = candidates.get(&e.mint) {
            if progress >= 0.95 && e.ts <= ts + 600 {
                reached.insert(e.mint);
            }
        } else {
            let t = states.entry(e.mint).or_default();
            t.update(e, true);
            if e.ts.saturating_add(600) < args.start
                && standard_curve(e, args.graduation)
                && let Some(x) = t.a_features(progress, e.supply)
            {
                candidates.insert(e.mint, (e.ts, x));
            }
        }
        Ok(())
    })?;
    let mut rows: Vec<_> = candidates
        .into_iter()
        .map(|(mint, (_, x))| (mint, x, f64::from(reached.contains(&mint))))
        .collect();
    rows.sort_unstable_by_key(|r| r.0);
    let n = rows.len() as f64;
    let positives = rows.iter().map(|r| r.2).sum::<f64>();
    ensure!(
        positives > 0.0 && positives < n,
        "A proxy needs both classes in the training prefix"
    );
    eprintln!("A training rows={} positive={positives}", rows.len());
    let mean = std::array::from_fn(|j| rows.iter().map(|r| r.1[j]).sum::<f64>() / n);
    let scale = std::array::from_fn(|j| {
        (rows.iter().map(|r| (r.1[j] - mean[j]).powi(2)).sum::<f64>() / n)
            .sqrt()
            .max(1e-9)
    });
    let mut model = Model {
        weights: [0.0; 6],
        mean,
        scale,
    };
    for _ in 0..300 {
        let mut gradient = [0.0; 6];
        for (_, x, y) in &rows {
            let error = model.score(*x) - y;
            for j in 0..5 {
                gradient[j] += error * (x[j] - mean[j]) / scale[j];
            }
            gradient[5] += error;
        }
        for (j, (w, g)) in model.weights.iter_mut().zip(gradient).enumerate() {
            *w -= 0.2 * (g / n + if j < 5 { 0.02 * *w } else { 0.0 });
        }
    }
    Ok(model)
}

#[derive(Clone, Copy)]
struct Entry {
    slot: u64,
    ts: u64,
    quote: f64,
}
#[derive(Clone, Copy)]
struct Exit {
    slot: u64,
    fraction: u64,
    reason: &'static str,
    quote: Option<u64>,
}

struct Position {
    entry: Event,
    signal: Entry,
    cost: u64,
    initial: u64,
    remaining: u64,
    proceeds: u64,
    high_ratio: f64,
    high_ts: u64,
    high_reserve: u64,
    progress_ts: u64,
    ladder: u8,
    pending: Option<Exit>,
    fee_fills: u64,
    exit_slippage: i128,
    max_mark: u64,
}

fn decision(
    args: &Args,
    e: Event,
    state: &State,
    p: &mut Position,
    mark: u64,
    exit_pressure: bool,
) -> Option<(u64, &'static str)> {
    let ratio = mark as f64 / p.remaining as f64 * p.initial as f64 / p.cost as f64;
    if ratio > p.high_ratio {
        p.high_ratio = ratio;
        p.high_ts = e.ts;
    }
    if !e.book.pool && e.book.real_quote > p.high_reserve {
        p.high_reserve = e.book.real_quote;
        p.progress_ts = e.ts;
    }
    let boost = matches!(args.mode, Mode::B | Mode::BProgress);
    if boost
        && state
            .migrated
            .is_some_and(|ts| e.ts >= ts + args.boost_seconds)
    {
        return Some((10_000, "boost_expiry"));
    }
    if boost && !e.book.pool && e.ts - p.progress_ts >= 45 {
        return Some((10_000, "stall"));
    }
    if (!boost || e.book.pool) && p.ladder == 0 && ratio >= 1.25 {
        return Some((4_000, "tp25"));
    }
    if (!boost || e.book.pool) && p.ladder == 1 && ratio >= 1.50 {
        return Some((3_000, "tp50"));
    }
    if ratio <= p.high_ratio * 0.85 {
        return Some((10_000, "trail"));
    }
    if ratio <= 0.88 {
        return Some((10_000, "hard_stop"));
    }
    if state.flow[1].net < 0 && state.flow[1].breadth() < state.buyer_count {
        return Some((10_000, "flow_reversal"));
    }
    if exit_pressure {
        return Some((10_000, "creator_or_whale"));
    }
    if !boost && e.ts - p.high_ts.max(p.progress_ts) >= 180 {
        return Some((10_000, "time_stop"));
    }
    None
}

fn standard_curve(e: Event, graduation: u64) -> bool {
    let virtual_inventory = e.book.base.saturating_sub(e.book.real_base);
    if virtual_inventory == 0 || e.book.real_base == 0 {
        return false;
    }
    let remaining =
        u128::from(e.book.quote) * u128::from(e.book.real_base) / u128::from(virtual_inventory);
    let implied_end = u128::from(e.book.real_quote) + remaining;
    implied_end.abs_diff(u128::from(graduation)) <= 50_000_000
}

fn run(args: &Args) -> Result<()> {
    let model = (args.mode == Mode::AProxy).then(|| fit(args)).transpose()?;
    let allowed = args
        .signal_allowlist
        .as_ref()
        .map(|path| {
            BufReader::new(File::open(path)?)
                .lines()
                .map(|line| Ok(line?.parse::<u32>()?))
                .collect::<Result<HashSet<_>>>()
        })
        .transpose()?;
    let mut features = args
        .signal_output
        .as_ref()
        .map(|path| {
            File::options()
                .write(true)
                .create_new(true)
                .open(path)
                .map(BufWriter::new)
        })
        .transpose()?;
    if let Some(out) = &mut features {
        writeln!(
            out,
            "mint,signal_ts,progress,net10,net30,sell_share30,buyers120,age_s,peak_gap,peak_age_s,top10,creator_sold"
        )?;
    }
    let mut states = HashMap::<u32, State>::new();
    let mut pending = HashMap::<u32, Entry>::new();
    let mut positions = HashMap::<u32, Position>::new();
    let mut sampled = HashSet::new();
    let mut used = HashSet::new();
    let mut a_scores = HashMap::<u32, (u64, f64, bool)>::new();
    let mut marks = 0_u64;
    let mut cash = (args.equity_sol * SOL as f64) as u64;
    let mut equity_peak = cash;
    let mut max_dd = 0.0_f64;
    let mut exposure = 0;
    let mut signals = 0;
    let mut fills = 0;
    let mut rejected = 0;
    let mut utc_day = 0;
    let mut daily_baseline = cash;
    let mut locked = false;
    let mut clock = 0;
    let mut output = BufWriter::new(
        File::options()
            .write(true)
            .create_new(true)
            .open(&args.output)?,
    );
    writeln!(
        output,
        "mint,signal_ts,entry_ts,exit_ts,cost,proceeds,pnl,entry_drift_bps,exit_quote_delta_lamports,sell_fills,exit_venue,reason"
    )?;
    read_events(&args.events, |mut e| {
        clock = clock.max(e.ts);
        e.ts = clock;
        if !e.book.pool && e.book.real_quote >= args.graduation {
            e.book.real_base = 0;
        }
        if !e.book.pool
            && e.book.real_quote as f64 / args.graduation as f64 >= 0.95
            && let Some((timestamp, _, reached)) = a_scores.get_mut(&e.mint)
            && e.ts - *timestamp <= 600
        {
            *reached = true;
        }
        let state = states.entry(e.mint).or_default();
        if args.mode == Mode::A {
            ensure!(
                e.enrichment.is_some(),
                "strict A requires point-in-time enrichment and model scores"
            );
        }
        let inferred_exit = state.update(e, e.enrichment.is_none());
        let exit_pressure = e.enrichment.map_or(inferred_exit, |row| row.exit_pressure);
        let day = e.ts / 86_400;
        if day != utc_day {
            utc_day = day;
            daily_baseline = cash + marks;
            locked = false;
        }
        if let Some(signal) = pending.get(&e.mint).copied() {
            if e.slot.saturating_sub(signal.slot) >= args.latency_slots {
                pending.remove(&e.mint);
                let budget = (cash + marks) / 200;
                let budget = budget.min(200_000_000).min(2 * SOL - exposure).min(cash);
                let spot = e.book.quote as f64 / e.book.base as f64;
                if !e.book.pool
                    && e.ts - signal.ts <= 3
                    && spot <= signal.quote * 1.03
                    && positions.len() < 5
                    && !locked
                    && budget > args.network_fee
                    && let Some((paid, qty)) = e.book.buy(budget - args.network_fee, 150, e.supply)
                {
                    let cost = paid + args.network_fee;
                    let mark = e
                        .book
                        .sell(qty, e.supply)
                        .unwrap_or(0)
                        .saturating_sub(args.network_fee);
                    positions.insert(
                        e.mint,
                        Position {
                            entry: e,
                            signal,
                            cost,
                            initial: qty,
                            remaining: qty,
                            proceeds: 0,
                            high_ratio: 1.0,
                            high_ts: e.ts,
                            high_reserve: e.book.real_quote,
                            progress_ts: e.ts,
                            ladder: 0,
                            pending: None,
                            fee_fills: 0,
                            exit_slippage: 0,
                            max_mark: mark,
                        },
                    );
                    cash -= cost;
                    exposure += cost;
                    marks += mark;
                    fills += 1;
                } else {
                    rejected += 1;
                }
            }
        }
        if let Some(p) = positions.get_mut(&e.mint) {
            if let Some(exit) = p
                .pending
                .filter(|x| e.slot.saturating_sub(x.slot) >= args.latency_slots)
            {
                let qty = if exit.fraction == 10_000 {
                    p.remaining
                } else {
                    (u128::from(p.initial) * u128::from(exit.fraction) / 10_000) as u64
                };
                if (e.book.pool || e.book.real_base != 0)
                    && let Some(received) = e.book.sell(qty, e.supply)
                    && received.saturating_add(cash) >= args.network_fee
                {
                    let cash_in = received as i128 - i128::from(args.network_fee);
                    if let Some(quote) = exit.quote {
                        p.exit_slippage += i128::from(received) - i128::from(quote);
                    }
                    cash = (i128::from(cash) + cash_in) as u64;
                    p.proceeds += received;
                    p.fee_fills += 1;
                    p.remaining -= qty;
                    p.pending = None;
                    if exit.fraction != 10_000 {
                        p.ladder += 1;
                    }
                    if p.remaining == 0 {
                        let net =
                            i128::from(p.proceeds) - i128::from(p.fee_fills * args.network_fee);
                        let drift =
                            (p.entry.book.quote as f64 / p.entry.book.base as f64 / p.signal.quote
                                - 1.0)
                                * 10_000.0;
                        writeln!(
                            output,
                            "{},{},{},{},{},{},{},{:.4},{},{},{},{}",
                            e.mint,
                            p.signal.ts,
                            p.entry.ts,
                            e.ts,
                            p.cost,
                            net,
                            net - i128::from(p.cost),
                            drift,
                            p.exit_slippage,
                            p.fee_fills,
                            if e.book.pool { "pool" } else { "curve" },
                            exit.reason
                        )?;
                        exposure -= p.cost;
                        marks -= p.max_mark;
                        positions.remove(&e.mint);
                    }
                }
            }
        }
        if let Some(p) = positions.get_mut(&e.mint) {
            if e.book.pool || e.book.real_base != 0 {
                let mark = e
                    .book
                    .sell(p.remaining, e.supply)
                    .unwrap_or(0)
                    .saturating_sub(args.network_fee);
                marks = marks - p.max_mark + mark;
                p.max_mark = mark;
                if p.pending.is_none()
                    && let Some((fraction, reason)) =
                        decision(args, e, state, p, mark, exit_pressure)
                {
                    let qty = if fraction == 10_000 {
                        p.remaining
                    } else {
                        (u128::from(p.initial) * u128::from(fraction) / 10_000) as u64
                    };
                    p.pending = Some(Exit {
                        slot: e.slot,
                        fraction,
                        reason,
                        quote: e.book.sell(qty, e.supply),
                    });
                }
            }
        }
        let equity = cash + marks;
        equity_peak = equity_peak.max(equity);
        max_dd = max_dd.max(1.0 - equity as f64 / equity_peak as f64);
        locked |= daily_baseline.saturating_sub(equity) >= SOL;
        if e.ts >= args.start
            && e.ts < args.stop_entries
            && !e.book.pool
            && e.launched >= args.start
            && standard_curve(e, args.graduation)
            && !used.contains(&e.mint)
            && !locked
        {
            let progress = e.book.real_quote as f64 / args.graduation as f64;
            let net = state.flow[1].net as f64;
            let eligible = match args.mode {
                Mode::A => {
                    let row = e.enrichment.unwrap();
                    (0.35..=0.85).contains(&progress)
                        && net > 3.0 * SOL as f64
                        && state.flow[0].net as f64 > state.flow[2].net as f64 / 12.0
                        && state.flow[2].breadth() >= 25
                        && row.fresh < 0.60
                        && row.top10 < 0.35
                        && row.bundle < args.max_bundle_score
                        && row.creator_sold <= 0.10
                        && row.probability >= args.a_min_probability
                }
                Mode::AProxy => {
                    !sampled.contains(&e.mint)
                        && state.a_features(progress, e.supply).is_some_and(|x| {
                            sampled.insert(e.mint);
                            let score = model.as_ref().unwrap().score(x);
                            if args.a_scores.is_some() {
                                a_scores.insert(e.mint, (e.ts, score, false));
                            }
                            score >= args.a_min_probability
                        })
                }
                Mode::BProgress => progress >= 0.90,
                Mode::B => {
                    state.flow[2].breadth() >= args.b_min_buyers
                        && progress >= 0.90
                        && net > 0.0
                        && (args.graduation - e.book.real_quote) as f64 * 30.0 / net < 60.0
                }
            };
            if eligible {
                used.insert(e.mint);
                if let Some(out) = &mut features {
                    let mut balances: Vec<_> = state.balances.values().copied().collect();
                    balances.sort_unstable_by(|a, b| b.cmp(a));
                    let top10 =
                        balances.iter().take(10).map(|&n| n as f64).sum::<f64>() / e.supply as f64;
                    let sells = state.flow[1].sells() as f64;
                    let sell_share = sells / (net + 2.0 * sells).max(1.0);
                    let peak_gap = state.max_reserve.saturating_sub(e.book.real_quote) as f64
                        / args.graduation as f64;
                    let creator_sold =
                        (state.creator_sold as f64 / state.creator_bought.max(1) as f64).min(1.0);
                    writeln!(
                        out,
                        "{},{},{progress},{},{},{sell_share},{},{},{peak_gap},{},{top10},{creator_sold}",
                        e.mint,
                        e.ts,
                        state.flow[0].net as f64 / SOL as f64,
                        net / SOL as f64,
                        state.flow[2].breadth(),
                        e.ts.saturating_sub(e.launched),
                        e.ts.saturating_sub(state.progress_at)
                    )?;
                }
                if allowed
                    .as_ref()
                    .is_some_and(|mints| !mints.contains(&e.mint))
                {
                    return Ok(());
                }
                signals += 1;
                pending.insert(
                    e.mint,
                    Entry {
                        slot: e.slot,
                        ts: e.ts,
                        quote: e.book.quote as f64 / e.book.base as f64,
                    },
                );
            }
        }
        Ok(())
    })?;
    let mut open: Vec<_> = positions.iter().collect();
    open.sort_unstable_by_key(|(mint, _)| **mint);
    for (mint, p) in open {
        let net = i128::from(p.proceeds) - i128::from(p.fee_fills * args.network_fee);
        writeln!(
            output,
            "{mint},{},{},,{},{},,,{},{},,open",
            p.signal.ts, p.entry.ts, p.cost, net, p.exit_slippage, p.fee_fills
        )?;
    }
    output.flush()?;
    if let Some(path) = &args.a_scores {
        let mut out = BufWriter::new(File::options().write(true).create_new(true).open(path)?);
        writeln!(out, "mint,signal_ts,probability,reached_95_within_600s")?;
        let mut rows: Vec<_> = a_scores.into_iter().collect();
        rows.sort_unstable_by_key(|(mint, _)| *mint);
        for (mint, (ts, score, reached)) in rows {
            if ts.saturating_add(600) <= clock {
                writeln!(out, "{mint},{ts},{score},{}", u8::from(reached))?;
            }
        }
        out.flush()?;
    }
    if let Some(out) = &mut features {
        out.flush()?;
    }
    pending.retain(|_, signal| {
        let expired = clock.saturating_sub(signal.ts) > 3;
        rejected += usize::from(expired);
        !expired
    });
    println!(
        "mode={:?} slots={} signals={signals} fills={fills} rejected={rejected} pending={} open={}               cash_sol={:.9} mark_sol={:.9} drawdown_pct={:.5}",
        args.mode,
        args.latency_slots,
        pending.len(),
        positions.len(),
        cash as f64 / SOL as f64,
        marks as f64 / SOL as f64,
        100.0 * max_dd
    );
    Ok(())
}

fn main() -> Result<()> {
    let args = Args::parse();
    ensure!(
        args.start < args.stop_entries
            && args.latency_slots > 0
            && args.graduation > 0
            && args.equity_sol.is_finite()
            && args.equity_sol >= 0.001
            && args.equity_sol <= 1_000_000.0
            && args.network_fee < 200_000_000
            && args.boost_seconds > 0
            && args.boost_seconds <= 600
            && (0.0..=1.0).contains(&args.max_bundle_score)
            && (0.0..=1.0).contains(&args.a_min_probability),
        "invalid replay parameters"
    );
    ensure!(
        args.mode == Mode::B || (args.signal_output.is_none() && args.signal_allowlist.is_none()),
        "signal research options require --mode b"
    );
    ensure!(
        args.a_scores.is_none() || args.mode == Mode::AProxy,
        "--a-scores requires --mode a-proxy"
    );
    ensure!(!args.output.exists(), "choose a new output path");
    run(&args)
}
