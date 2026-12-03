//! The sizing and Kalshi-hedge study (epoch 4): every decision of every
//! strategy (the traded endgame rule, each shadow rule, the Kalshi-lead rule)
//! is also sized by the nine rules of the pk-pmus sizing study and, per rule,
//! hedged on Kalshi's book twice: as it stood at the decision (a hedge sent
//! with the Polymarket order) and as it stands at the fill (a hedge sent once
//! the fill is known). Counterfactual only: it never changes a strategy's own
//! fill, P&L, open cost or halt.
//!
//! At the fill each rule's size walks the Polymarket book then, up to the
//! strategy's limit, so larger sizes pay their real slippage.
//!
//! | Journal record | |
//! |---|---|
//! | `st_fill` | the decision's Kalshi hedge book, each rule's Polymarket fill, both hedges |
//! | `st_settle` | each rule's P&L unhedged, hedged at the decision and hedged at the fill |

use pk_core::hedge::{Hedge, RULES, SizeCaps, SizeInput, capped, hedge_walk, lock_at, target};

use super::*;

/// A rule's Polymarket fill.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct Alt {
    pub target: f64,
    pub shares: f64,
    pub usd: f64,
    pub fee: f64,
}

/// One decision's study position, until Polymarket resolves its window.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StudyPos {
    pub strat: String,
    pub ref_id: u64,
    pub asset: String,
    pub open: i64,
    pub up: bool,
    pub q: f64,
    /// All-in cost per share at the decision (ask + fee).
    pub c: f64,
    pub epoch: String,
    pub sizes: BTreeMap<String, Alt>,
    pub hedge_dec: BTreeMap<String, Hedge>,
    pub hedge_fill: BTreeMap<String, Hedge>,
}

/// A decision waiting for its paper fill.
#[derive(Clone, Debug)]
pub(super) struct StudyOrder {
    pub strat: &'static str,
    pub ref_id: u64,
    pub asset: usize,
    pub open: i64,
    pub up: bool,
    pub token: String,
    pub limit: f64,
    pub q: f64,
    pub q_cons: f64,
    pub c: f64,
    pub flat: f64,
    pub fill_at_ns: i64,
    /// Kalshi's hedge side at the decision: (levels cheapest first, book age ms).
    pub k_dec: Option<(Vec<(f64, f64)>, i64)>,
}

/// A buy of `shares` at up to `limit`: (shares, pUSD, fee), as [`walk`].
fn buy(book: Option<&Book>, limit: f64, shares: f64, rate: f64, exponent: f64) -> (f64, f64, f64) {
    match book {
        Some(b) if shares > 1e-9 => walk(b, limit, shares, rate, exponent),
        _ => (0.0, 0.0, 0.0),
    }
}

impl KBook {
    /// What hedging a Polymarket position costs here, cheapest first: an Up
    /// position is hedged by buying No (taking Yes bids at 1 − bid), a Down
    /// position by buying Yes (taking No bids at 1 − bid).
    pub(super) fn hedge_levels(&self, pm_up: bool) -> Vec<(f64, f64)> {
        let side = if pm_up { &self.yes } else { &self.no };
        side.iter()
            .rev()
            .map(|(k, q)| (pk_core::num::key_px(px_key(1.0) - *k), *q))
            .filter(|l| l.1 > 0.0)
            .collect()
    }
}

impl Engine {
    pub(super) fn size_caps(&self) -> SizeCaps {
        self.cfg.study.caps
    }

    /// The paper Kalshi hedge of a fill (epoch 4, in the P&L): `shares` bought
    /// for `pm_total` all-in, hedged on Kalshi's opposite side as it stands now,
    /// level by level while each share locks at least the minimum. Off with `PK_EG_HEDGE=no`.
    pub(super) fn paper_hedge(&self, i: usize, open: i64, up: bool, shares: f64, pm_total: f64, t_ns: i64) -> (Option<Hedge>, Value) {
        if !self.cfg.hedge || shares <= 1e-9 {
            return (None, Value::Null);
        }
        let Some((lv, age)) = self.hedge_book(i, open, up, t_ns) else {
            return (None, json!({"got": 0.0, "why": "no_kalshi_book"}));
        };
        let c = pm_total / shares;
        let (rate, min) = (self.cfg.study.kalshi_fee_rate, self.cfg.study.hedge_min_lock);
        let h = hedge_walk(&lv, shares, c, rate, min);
        let lock = if h.got > 1e-9 { r4(1.0 - c - (h.usd + h.fee) / h.got) } else { Value::Null };
        let mut v = self.hedge_json(&lv, age, c);
        if let Some(m) = v.as_object_mut() {
            m.insert("got".into(), r4(h.got));
            m.insert("usd".into(), r4(h.usd));
            m.insert("fee".into(), r4(h.fee));
            m.insert("lock".into(), lock);
            m.remove("levels");
        }
        (Some(h), v)
    }

    /// Kalshi's hedge side for a window, if its feed and book are alive.
    pub(super) fn hedge_book(&self, i: usize, open: i64, pm_up: bool, t_ns: i64) -> Option<(Vec<(f64, f64)>, i64)> {
        let w = self.windows.get(&(i, open))?;
        if t_ns - self.k_last_frame_ns > self.cfg.kalshi_max_age_ms * 1_000_000 {
            return None;
        }
        let b = self.kbooks.get(w.kalshi_ticker.as_ref()?)?;
        b.snapshot.then(|| (b.hedge_levels(pm_up), (t_ns - b.last_ns) / 1_000_000))
    }

    /// The hedge side of a Kalshi book for a position costing `pm_cost` a share:
    /// top levels, total depth, and the depth that locks at least the minimum.
    fn hedge_json(&self, levels: &[(f64, f64)], age_ms: i64, pm_cost: f64) -> Value {
        let (rate, min) = (self.cfg.study.kalshi_fee_rate, self.cfg.study.hedge_min_lock);
        let lockable: f64 =
            levels.iter().filter(|(p, _)| lock_at(pm_cost, *p, rate) >= min - 1e-12).map(|l| l.1).sum();
        json!({"age_ms": age_ms, "best": levels.first().map(|l| r4(l.0)),
               "lock_best": levels.first().map(|(p, _)| r4(lock_at(pm_cost, *p, rate))),
               "depth": r4(levels.iter().map(|l| l.1).sum()), "depth_lock": r4(lockable),
               "levels": levels.iter().take(8).map(|(p, q)| json!([r4(*p), r4(*q)])).collect::<Vec<_>>()})
    }

    /// Kalshi's near side for a buy at all-in `c`: Up is worth at least the
    /// Yes bid, Down at least 1 − the Yes ask; the gap halves every `half_ms` of book age.
    pub(super) fn cons_q(&self, i: usize, open: i64, up: bool, c: f64, t_ns: i64) -> f64 {
        match self.kalshi_quote(i, open, t_ns) {
            Some(k) => {
                let near = if up { k.bid } else { 1.0 - k.ask };
                c + (near - c) * 0.5f64.powf(k.age_ms.max(0) as f64 / self.cfg.study.cons_age_half_ms)
            }
            None => f64::NAN,
        }
    }

    /// A strategy decided: queue its study order (filled with the strategy's own paper delay).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn study_open(
        &mut self,
        strat: &'static str,
        ref_id: u64,
        i: usize,
        open: i64,
        up: bool,
        limit: f64,
        q: f64,
        c: f64,
        flat: f64,
        t_ns: i64,
    ) {
        if !self.cfg.study.on {
            return;
        }
        let Some(w) = self.windows.get(&(i, open)) else { return };
        let token = w.token(up).to_owned();
        let q_cons = self.cons_q(i, open, up, c, t_ns);
        let k_dec = self.hedge_book(i, open, up, t_ns);
        self.study_pending.push(StudyOrder {
            strat,
            ref_id,
            asset: i,
            open,
            up,
            token,
            limit,
            q,
            q_cons,
            c,
            flat,
            fill_at_ns: t_ns + self.fill_delay_ns(),
            k_dec,
        });
    }

    pub(super) fn study_tick(&mut self, t_ns: i64) {
        let (due, keep): (Vec<StudyOrder>, Vec<StudyOrder>) =
            self.study_pending.drain(..).partition(|o| o.fill_at_ns <= t_ns);
        self.study_pending = keep;
        for o in due {
            self.study_fill(o, t_ns);
        }
    }

    fn study_fill(&mut self, o: StudyOrder, t_ns: i64) {
        let Some(w) = self.windows.get(&(o.asset, o.open)).cloned() else { return };
        let caps = self.size_caps();
        let beta = self.p.study_cal.get(o.strat).copied().unwrap_or_default().beta(caps.kelly_shrink, self.cfg.study.cal_prior_n);
        let x = SizeInput { c: o.c, q: o.q, q_cons: o.q_cons, beta, flat: o.flat };
        let mut sizes = BTreeMap::new();
        for rule in RULES {
            let tgt = target(rule, &x, &caps);
            let used = self.study_used.get(&(o.strat, o.open, rule)).copied().unwrap_or(0.0);
            let want = capped(rule, tgt, o.c, used, &caps);
            let (shares, usd, fee) = buy(self.books.get(&o.token), o.limit, want, w.fee_rate, w.fee_exponent);
            *self.study_used.entry((o.strat, o.open, rule)).or_default() += usd + fee;
            sizes.insert(rule.to_owned(), Alt { target: tgt, shares, usd, fee });
        }
        let filled = sizes.values().any(|a| a.shares > 1e-9);
        let (rate, min) = (self.cfg.study.kalshi_fee_rate, self.cfg.study.hedge_min_lock);
        let k_fill = self.hedge_book(o.asset, o.open, o.up, t_ns);
        let hedges = |lv: &Option<(Vec<(f64, f64)>, i64)>| -> BTreeMap<String, Hedge> {
            let Some((lv, _)) = lv else { return BTreeMap::new() };
            sizes
                .iter()
                .filter(|(_, a)| a.shares > 1e-9)
                .map(|(k, a)| (k.clone(), hedge_walk(lv, a.shares, (a.usd + a.fee) / a.shares, rate, min)))
                .collect()
        };
        let hedge_dec = hedges(&o.k_dec);
        let hedge_fill = hedges(&k_fill);
        // The flat rule's cost per share (else the decision's) prices the book summaries.
        let pm_cost = sizes.get("flat").filter(|a| a.shares > 1e-9).map_or(o.c, |a| (a.usd + a.fee) / a.shares);
        let book_v = |b: &Option<(Vec<(f64, f64)>, i64)>| match b {
            Some((lv, age)) => self.hedge_json(lv, *age, pm_cost),
            None => Value::Null,
        };
        let lock = |a: &Alt, h: Option<&Hedge>| match h {
            Some(h) if h.got > 1e-9 => r4(1.0 - (a.usd + a.fee) / a.shares - (h.usd + h.fee) / h.got),
            _ => Value::Null,
        };
        let rules: serde_json::Map<String, Value> = sizes
            .iter()
            .map(|(k, a)| {
                let (hd, hf) = (hedge_dec.get(k), hedge_fill.get(k));
                (k.clone(), json!({"target": r4(a.target), "shares": r4(a.shares), "usd": r4(a.usd), "fee": r6(a.fee),
                                   "dec": hd.map(|h| json!({"got": r4(h.got), "usd": r4(h.usd), "fee": r4(h.fee)})), "dec_lock": lock(a, hd),
                                   "fill": hf.map(|h| json!({"got": r4(h.got), "usd": r4(h.usd), "fee": r4(h.fee)})), "fill_lock": lock(a, hf)}))
            })
            .collect();
        self.record(
            t_ns,
            "st_fill",
            json!({"strat": o.strat, "ref_id": o.ref_id, "asset": w.asset, "open": o.open, "side": if o.up { "up" } else { "down" },
                   "q": r6(o.q), "q_cons": r6(o.q_cons), "c": r6(o.c), "beta": r4(beta), "limit": r4(o.limit),
                   "filled": filled, "lat": self.lat_json(), "k_dec": book_v(&o.k_dec), "k_fill": book_v(&k_fill), "rules": rules,
                   "epoch": self.cfg.epoch}),
        );
        if filled {
            self.p.study.push(StudyPos {
                strat: o.strat.to_owned(),
                ref_id: o.ref_id,
                asset: w.asset.clone(),
                open: o.open,
                up: o.up,
                q: o.q,
                c: o.c,
                epoch: self.cfg.epoch.clone(),
                sizes,
                hedge_dec,
                hedge_fill,
            });
            self.dirty = true;
        }
    }

    /// Settles the window's study positions. The Kalshi leg pays when Kalshi
    /// resolves against the Polymarket side (Polymarket's result when Kalshi has none).
    pub(super) fn study_resolved(&mut self, asset: &str, open: i64, outcome: &str, kalshi: Option<&str>, t_ns: i64) {
        let (done, keep): (Vec<StudyPos>, Vec<StudyPos>) =
            std::mem::take(&mut self.p.study).into_iter().partition(|p| p.asset == asset && p.open == open);
        self.p.study = keep;
        for p in done {
            let won = (outcome == "yes") == p.up;
            let k_wins = match kalshi {
                Some(k) => (k == "yes") != p.up,
                None => !won,
            };
            self.p.study_cal.entry(p.strat.clone()).or_default().add(p.q - p.c, f64::from(u8::from(won)) - p.c);
            let leg = |h: Option<&Hedge>| h.map(|h| (if k_wins { h.got } else { 0.0 }) - h.usd - h.fee);
            let rules: serde_json::Map<String, Value> = p
                .sizes
                .iter()
                .filter(|(_, a)| a.shares > 1e-9)
                .map(|(k, a)| {
                    let cost = a.usd + a.fee;
                    let pnl = if won { a.shares } else { 0.0 } - cost;
                    let (kd, kf) = (leg(p.hedge_dec.get(k)), leg(p.hedge_fill.get(k)));
                    let side = |h: Option<&Hedge>, kp: Option<f64>| {
                        h.map(|h| json!({"got": r4(h.got), "k_cost": r4(h.usd + h.fee), "k_pnl": kp.map(r4), "pnl": r4(pnl + kp.unwrap_or(0.0))}))
                    };
                    (k.clone(), json!({"shares": r4(a.shares), "cost": r4(cost), "pnl": r4(pnl),
                                       "dec": side(p.hedge_dec.get(k), kd), "fill": side(p.hedge_fill.get(k), kf)}))
                })
                .collect();
            self.dirty = true;
            self.record(
                t_ns,
                "st_settle",
                json!({"strat": p.strat, "ref_id": p.ref_id, "asset": p.asset, "open": p.open, "side": if p.up { "up" } else { "down" },
                       "outcome": outcome, "kalshi_outcome": kalshi, "won": won, "q": r6(p.q), "c": r6(p.c),
                       "rules": rules, "epoch": p.epoch}),
            );
        }
        self.study_used.retain(|k, _| k.1 + WINDOW_S + RESOLVE_FOR_S >= open);
    }

    pub(super) fn study_prune(&mut self, now_s: i64) {
        let n = self.p.study.len();
        self.p.study.retain(|p| p.open + WINDOW_S + RESOLVE_FOR_S + 600 >= now_s);
        if self.p.study.len() != n {
            self.dirty = true;
        }
        self.study_used.retain(|k, _| k.1 + WINDOW_S + RESOLVE_FOR_S + 600 >= now_s);
    }
}
