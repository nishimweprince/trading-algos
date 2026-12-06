//! The spot-lead shadow rule (`sl`, paper only): react to the spot move
//! before Kalshi has repriced.
//!
//! Kalshi's and Polymarket's market makers both reprice off spot; the
//! Kalshi-lead rule waits for Kalshi's update to cross to Dublin, by when
//! Polymarket's stale ask is often gone (most live kg entries miss). This rule
//! keeps Kalshi's last mid as the level and moves it by the model's change in
//! the up-probability for the spot move since that Kalshi update (the
//! digital's delta): over a short move from a level the market set, the model
//! only has to get the sensitivity right, not the level (which the endgame
//! rule's model did not).
//!
//! On every spot frame, from `after_open_s` to `before_close_s`: the Kalshi
//! book's spot anchor (the venue mids when it last changed, ≤
//! `sl_max_ref_age_ms` old), the move on one venue (Binance, the fastest, when
//! fresh then and now, else Coinbase; now ≤ `sl_max_spot_age_ms` old),
//! `shift` = p(s_ref·e^move) − p(s_ref) from the model; with |shift| ≥
//! `sl_min_shift`, fair = Kalshi mid + shift, and the side whose ask is
//! `min_edge`..=`max_edge` under fair after the fee is bought on paper, once
//! per coin-window, `PK_EG_KG_SHARES` flat, a limit as the kg rule's. Its
//! fills, exits (1/2/5/10 s) and settlement go through the kg paper path as
//! variant `sl` (`sl_fill`, `sl_no_fill`, `sl_exit`, `sl_settle`); its exits
//! also journal Kalshi's mid and the side's ask then, so how fast each venue
//! followed the move can be read. Never live, never in the open-cost cap.

use super::*;
use crate::model::fair_from;

/// The variant name of the spot-lead shadow's (paper) orders and positions.
pub(in crate::engine) const SPOT_LEAD: &str = "sl";
/// The variant name of the live spot-lead orders and positions
/// (`PK_EG_SL_LIVE=yes`): journaled as `sl_*` with `mode`/`live` set.
pub(in crate::engine) const SL_LIVE: &str = "slL";

impl Engine {
    /// Evaluates the spot-lead shadow rule on asset `i`'s live window (after a spot frame).
    pub fn evaluate_sl(&mut self, i: usize, t_ns: i64) {
        let kg = &self.cfg.kg;
        if !kg.on || !kg.sl_on || self.killed {
            return;
        }
        let now_s = t_ns / NS;
        let open = now_s - now_s.rem_euclid(WINDOW_S);
        let Some(w) = self.windows.get(&(i, open)) else { return };
        let since_open = t_ns as f64 / NS as f64 - open as f64;
        let left = (open + WINDOW_S) as f64 - t_ns as f64 / NS as f64;
        if since_open < kg.after_open_s as f64 || left <= kg.before_close_s as f64 {
            return;
        }
        if kg.sl_assets.as_ref().is_some_and(|a| !a.iter().any(|x| x.eq_ignore_ascii_case(&w.asset))) {
            return;
        }
        let (up_tok, dn_tok, fee_rate, fee_exp) = (w.up_token.clone(), w.down_token.clone(), w.fee_rate, w.fee_exponent);
        let ticker = w.kalshi_ticker.clone();
        let gate = |e: &mut Self, why: &'static str| e.wstate.entry((i, open)).or_default().sl_gate = Some(why);
        if self.wstate.get(&(i, open)).is_some_and(|s| s.sl_entered) {
            return gate(self, "entries_done");
        }
        let Some(kq) = self.kalshi_quote(i, open, t_ns) else { return gate(self, "no_kalshi") };
        if kq.ask - kq.bid > kg.kalshi_max_spread + 1e-9 {
            return gate(self, "kalshi_spread");
        }
        if kq.age_ms > kg.sl_max_ref_age_ms {
            return gate(self, "kalshi_ref_old");
        }
        let Some(anchor) = ticker.as_ref().and_then(|t| self.kbooks.get(t)).map(|b| (b.spot_at, b.spot_model_at)) else {
            return gate(self, "no_kalshi");
        };
        let (at, s_ref) = anchor;
        // One venue for the move: the first of PK_EG_SL_VENUES fresh at the anchor and now.
        let fresh_now = |j: usize| {
            let s = &self.spot[i][j];
            s.last_ns > 0 && t_ns - s.last_ns <= kg.sl_max_spot_age_ms * 1_000_000
        };
        // Every venue's move since the anchor (journaled: which venue moved first).
        let moves: serde_json::Map<String, Value> = (0..NV)
            .filter(|&j| at[j] > 0.0 && fresh_now(j))
            .map(|j| {
                let s = &self.spot[i][j];
                (SPOT_VENUES[j].to_owned(), json!({"bp": r4((s.mid / at[j]).ln() * 1e4), "age_ms": (t_ns - s.last_ns) / 1_000_000}))
            })
            .collect();
        let Some(j) = kg.sl_venues.iter().copied().find(|&j| at[j] > 0.0 && fresh_now(j)) else {
            return gate(self, "no_spot_ref");
        };
        if !(s_ref > 0.0) {
            return gate(self, "no_spot_ref");
        }
        let (px_ref, px_now) = (at[j], self.spot[i][j].mid);
        let spot_age_ms = (t_ns - self.spot[i][j].last_ns) / 1_000_000;
        let m = (px_now / px_ref).ln();
        let (k, sigma, mult) = match self.model(i, open, t_ns) {
            Ok((_, k, sigma, mult)) => (k, sigma, mult),
            Err(g) => return gate(self, g),
        };
        let close = open + WINDOW_S;
        let series = &self.series[i];
        let p = |s: f64| fair_from(series, k, close, sigma * mult, self.cfg.sd_floor, Some(s)).map(|f| f.p_up);
        let (Some(p0), Some(p1)) = (p(s_ref), p(s_ref * m.exp())) else { return gate(self, "no_fair") };
        let shift = p1 - p0;
        if shift.abs() < kg.sl_min_shift {
            return gate(self, "small_move");
        }
        let fair_up = (kq.mid + shift).clamp(0.01, 0.99);
        // Per side: (up, fair, ask, fee, edge, Kalshi-only edge).
        let mut sides: Vec<(bool, f64, f64, f64, f64, f64)> = Vec::new();
        let mut stale = false;
        for (up, tok) in [(true, &up_tok), (false, &dn_tok)] {
            let Some(b) = self.books.get(tok) else { continue };
            if b.snapshot_ns.is_none() {
                continue;
            }
            if b.last_update_ns.is_none_or(|u| t_ns - u > self.cfg.max_book_age_ms * 1_000_000) {
                stale = true;
                continue;
            }
            let Some(ask) = b.best_ask() else { continue };
            if !(kg.min_px..=kg.max_px).contains(&ask) {
                continue;
            }
            let fair = if up { fair_up } else { 1.0 - fair_up };
            let k_fair = if up { kq.mid } else { 1.0 - kq.mid };
            let fee = taker_fee(ask, 1.0, fee_rate, fee_exp);
            sides.push((up, fair, ask, fee, fair - ask - fee, k_fair - ask - fee));
        }
        if sides.is_empty() {
            return gate(self, if stale { "stale_book" } else { "price_range" });
        }
        {
            let top = sides.iter().map(|x| x.4).fold(f64::NEG_INFINITY, f64::max);
            let ws = self.wstate.entry((i, open)).or_default();
            ws.sl_best_edge = Some(ws.sl_best_edge.map_or(top, |e: f64| e.max(top)));
        }
        let (min_edge, max_edge) = (kg.min_edge, kg.max_edge);
        let Some((up, fair, ask, fee, edge, kg_edge_now)) = sides
            .iter()
            .filter(|x| x.4 >= min_edge - 1e-12 && x.4 <= max_edge + 1e-12)
            .copied()
            .max_by(|a, b| a.4.total_cmp(&b.4))
        else {
            let over = sides.iter().any(|x| x.4 > max_edge);
            return gate(self, if over { "edge_too_big" } else { "edge" });
        };
        let tick = tick_for(ask);
        let limit = floor_to((ask + self.cfg.limit_offset).min(fair - fee - kg.min_net_edge), tick).max(ask);
        let shares = kg.shares;
        let token = if up { up_tok } else { dn_tok };
        let bid = self.books.get(&token).and_then(Book::best_bid);
        let fill_delay_ns = self.fill_delay_ns();
        {
            let ws = self.wstate.entry((i, open)).or_default();
            ws.sl_entered = true;
            ws.sl_gate = Some("fired");
        }
        self.p.next_kg_id += 1;
        let id = self.p.next_kg_id;
        self.dirty = true;
        let asset = self.cfg.assets.get(i).cloned().unwrap_or_default();
        // Live: its own caps and halt, $ sized, never hedged; the paper twin below either way.
        let mut live = json!({"sent": false});
        if kg.live && kg.sl_live {
            let why = if self.sl_halted(t_ns) {
                Some("sl_halted")
            } else {
                let n = floor2(kg.sl_trade_usd / limit);
                if n < 5.0 - 1e-9 {
                    Some("size_min")
                } else if self.sl_open_cost() + limit * n > kg.sl_max_open_cost_usd + 1e-9 {
                    Some("max_open_cost")
                } else {
                    live = json!({"sent": true, "shares": n});
                    None
                }
            };
            if let Some(w) = why {
                live = json!({"sent": false, "why": w});
            }
        }
        if let Some(n) = live["shares"].as_f64() {
            let order = KgOrder {
                id,
                asset: i,
                open,
                up,
                token: token.clone(),
                limit,
                shares: n,
                edge,
                decision_ns: t_ns,
                fill_at_ns: t_ns + fill_delay_ns,
                variant: SL_LIVE,
            };
            self.kg_send(order, asset.clone(), ask);
        }
        self.record(
            t_ns,
            "sl_decision",
            json!({"id": id, "asset": asset, "open": open, "side": if up { "up" } else { "down" }, "left": r4(left),
                   "trigger": "spot", "venue": SPOT_VENUES[j], "px_ref": px_ref, "px_now": px_now,
                   "move_bp": r4(m * 1e4), "ref_age_ms": kq.age_ms, "spot_age_ms": spot_age_ms,
                   "k_bid": r4(kq.bid), "k_ask": r4(kq.ask), "k_mid": r4(kq.mid), "p0": r6(p0), "p1": r6(p1),
                   "shift": r6(shift), "fair": r6(fair), "ask": ask, "bid": bid, "fee": r6(fee), "edge": r6(edge),
                   "kg_edge_now": r6(kg_edge_now), "limit": r4(limit), "shares": shares, "sigma": sigma,
                   "moves": moves, "live": live, "epoch": self.cfg.epoch, "variant": SPOT_LEAD}),
        );
        self.kg_pending.push(KgOrder {
            id,
            asset: i,
            open,
            up,
            token,
            limit,
            shares,
            edge,
            decision_ns: t_ns,
            fill_at_ns: t_ns + fill_delay_ns,
            variant: SPOT_LEAD,
        });
    }
}
