#include "cmb/exec/paper_sim.hpp"

#include <algorithm>
#include <cmath>
#include <limits>

#include "cmb/common/clock.hpp"
#include "cmb/detect/master.hpp"
#include "cmb/model/fees.hpp"

namespace cmb::exec {

using detect::Dir;
using model::Side;

const char* fill_model_name(FillModel m) noexcept {
  switch (m) {
    case FillModel::instant: return "instant";
    case FillModel::delayed: return "delayed";
    case FillModel::delayed50: return "delayed50";
  }
  return "?";
}

PaperConfig load_paper_config(const Config& c) {
  PaperConfig p;
  p.lnet_p_ns = c.integer("CMB_LNET_P_US", p.lnet_p_ns / 1000) * 1000;
  p.lnet_k_ns = c.integer("CMB_LNET_K_US", p.lnet_k_ns / 1000) * 1000;
  p.hold_p_ns = c.integer("CMB_HOLD_P_MS", p.hold_p_ns / kNsPerMs) * kNsPerMs;
  p.hold_k_ns = c.integer("CMB_HOLD_K_MS", p.hold_k_ns / kNsPerMs) * kNsPerMs;
  for (int l = 0; l < rel::kLayers; ++l) {
    const std::string L(rel::layer_name(static_cast<rel::Layer>(l)));
    auto& pol = p.policy[l];
    pol.retry_slippage_ticks = static_cast<int>(c.integer("CMB_RETRY_TICKS_" + L, pol.retry_slippage_ticks));
    pol.hold_ok = c.flag("CMB_HOLD_OK_" + L, pol.hold_ok);
    pol.unwind_max_loss = c.num("CMB_UNWIND_MAX_LOSS_" + L, pol.unwind_max_loss);
    pol.residual_hold_usd = c.num("CMB_RESIDUAL_HOLD_USD", pol.residual_hold_usd);
  }
  return p;
}

PaperSim::PaperSim(FillModel model, PaperConfig config, const detect::Detector& detector, model::Ledger* ledger,
                   io::Journal* journal, risk::Risk* risk)
    : model_(model), cfg_(std::move(config)), detector_(detector), ledger_(ledger), journal_(journal), risk_(risk) {}

std::size_t PaperSim::open_portfolios() const noexcept {
  return static_cast<std::size_t>(
      std::count_if(portfolios_.begin(), portfolios_.end(), [](const Portfolio& p) { return !p.settled; }));
}

std::int64_t PaperSim::next_due() const noexcept {
  std::int64_t t = std::numeric_limits<std::int64_t>::max();
  if (!queue_.empty()) t = queue_.begin()->first.first;
  for (const auto& [ticket, r] : remote_) t = std::min(t, r.second);
  for (const auto& c : tape_pending_) t = std::min(t, c.tm + cfg_.tape_after_ns);
  return t;
}

bool PaperSim::busy(const std::string& window_id) const noexcept {
  return std::any_of(portfolios_.begin(), portfolios_.end(),
                     [&](const Portfolio& p) { return p.set.window_id == window_id && p.stage != Stage::done; });
}

std::int64_t PaperSim::hold_ns(const model::Contract& c) const noexcept {
  if (c.id.venue == model::Venue::K) return cfg_.hold_k_ns;
  return c.seconds_delay > 0 ? static_cast<std::int64_t>(c.seconds_delay * 1e9) : cfg_.hold_p_ns;
}
std::int64_t PaperSim::lnet_ns(const model::Contract& c) const noexcept {
  return c.id.venue == model::Venue::K ? cfg_.lnet_k_ns : cfg_.lnet_p_ns;
}

void PaperSim::journal(io::Record& r, const Portfolio& p) {
  if (!journal_) return;
  r.tags(rel::layer_name(p.set.layer), "paper", fill_model_name(model_), p.set.window_id, p.set.portfolio_id);
}

void PaperSim::submit(const LegSet& set, const rel::WorldSet& worlds,
                      const std::vector<const model::Contract*>& members, std::int64_t now_ns) {
  Portfolio p;
  p.set = set;
  p.worlds = worlds;
  p.members = members;
  p.pos.assign(members.size(), 0.0);
  p.venue = set.legs.empty() ? model::Venue::P : set.legs.front().id.venue;
  for (const auto& l : set.legs) {
    const auto& c = *members[static_cast<std::size_t>(l.member)];
    p.legs.push_back({l.member, l.dir, l.qty, 0.0, 0.0, l.limit_px, c.tick});
  }
  const std::size_t index = portfolios_.size();
  for (const auto* c : members) by_contract_[c->id].push_back(index);
  auto& st = stats_[static_cast<int>(set.layer)];
  ++st.portfolios;
  st.guaranteed += set.guaranteed;
  portfolios_.push_back(std::move(p));
  auto& pf = portfolios_.back();
  for (std::size_t i = 0; i < pf.legs.size(); ++i) {
    const auto& c = *members[static_cast<std::size_t>(pf.legs[i].member)];
    Order o;
    o.portfolio = index;
    o.leg = static_cast<int>(i);
    o.kind = Kind::entry;
    o.dir = pf.legs[i].dir;
    o.qty = pf.legs[i].target;
    o.limit = pf.legs[i].limit;
    o.t0 = now_ns;
    o.ta = model_ == FillModel::instant ? now_ns : now_ns + lnet_ns(c);
    o.tm = model_ == FillModel::instant ? now_ns : o.ta + hold_ns(c);
    if (journal_) {
      io::Record r(now_ns, "exec_submit");
      journal(r, pf);
      r.str("id", c.id.str()).str("dir", o.dir == Dir::buy ? "buy" : "sell").num("qty", o.qty).num("limit", o.limit).integer(
          "match_at", o.tm);
      journal_->write(r, now_ns);
    }
    ++pf.outstanding;
    schedule(o);
  }
  if (model_ == FillModel::instant) advance(now_ns + 1);  // fill now, at the book of t0
}

void PaperSim::schedule(Order o) {
  const auto& p = portfolios_[o.portfolio];
  const auto& c = *p.members[static_cast<std::size_t>(p.legs[static_cast<std::size_t>(o.leg)].member)];
  if (remote_send_ && model_ == FillModel::delayed && c.id.venue != remote_local_) {
    // Sent when decided; the other host adds its own hold and book.
    RemoteLeg r;
    r.ticket = ++ticket_seq_;
    r.portfolio_id = p.set.portfolio_id;
    r.id = c.id;
    r.dir = o.dir;
    r.qty = o.qty;
    r.limit = o.limit;
    r.sent_ns = o.t0;
    r.valid_until_ns = o.t0 + 2 * kNsPerSec;
    remote_.emplace(r.ticket, std::make_pair(o, o.t0 + kRemoteTimeoutNs));
    remote_send_(r);
    return;
  }
  queue_.emplace(std::make_pair(o.tm, seq_++), o);
}

void PaperSim::on_remote_result(std::uint64_t ticket, double filled, double notional, double fees, std::int64_t t_ns) {
  const auto it = remote_.find(ticket);
  if (it == remote_.end()) return;  // late, after the timeout
  Order o = it->second.first;
  remote_.erase(it);
  o.tm = t_ns;
  apply_fill(o, filled, notional, fees, t_ns);
}

void PaperSim::advance(std::int64_t t_ns) {
  // Remote legs with no answer by their deadline count as unfilled.
  for (auto it = remote_.begin(); it != remote_.end();) {
    if (it->second.second >= t_ns) {
      ++it;
      continue;
    }
    Order o = it->second.first;
    const std::int64_t at = it->second.second;
    it = remote_.erase(it);
    o.tm = at;
    apply_fill(o, 0, 0, 0, at);
  }
  while (!queue_.empty() && queue_.begin()->first.first < t_ns) {
    const Order o = queue_.begin()->second;
    queue_.erase(queue_.begin());
    match(o);
  }
  // Trade-tape checks whose window has passed (§8.4 calibration).
  for (auto it = tape_pending_.begin(); it != tape_pending_.end();) {
    if (it->tm + cfg_.tape_after_ns >= t_ns) {
      ++it;
      continue;
    }
    bool supported = false, direction = false;
    for (const auto& tr : tape_[it->id]) {
      if (tr.t >= it->ta && tr.t <= it->tm + cfg_.tape_after_ns)
        supported = supported || (it->dir == Dir::buy ? tr.px <= it->px + 1e-9 : tr.px >= it->px - 1e-9);
      if (tr.t >= it->t0 && tr.t <= it->tm) direction = direction || (tr.taker_buy == (it->dir == Dir::buy));
    }
    auto& st = stats_[static_cast<int>(it->layer)];
    if (!supported) ++st.suspect_fills;
    if (direction) ++st.direction_seen;
    it = tape_pending_.erase(it);
  }
}

void PaperSim::match(const Order& o) {
  auto& p = portfolios_[o.portfolio];
  auto& leg = p.legs[static_cast<std::size_t>(o.leg)];
  const auto& c = *p.members[static_cast<std::size_t>(leg.member)];
  const std::string token = detect::ledger_token(c);
  const Side side = o.dir == Dir::buy ? Side::ask : Side::bid;
  double left = o.qty, filled = 0, notional = 0, fees = 0;
  if (const auto* book = detector_.find_book(c.id); book && book->has_snapshot()) {
    for (const auto& lvl : book->levels(side)) {
      if (left <= 0) break;
      const double px = lvl.px();
      if (o.dir == Dir::buy ? px > o.limit + 1e-9 : px < o.limit - 1e-9) break;
      double avail = ledger_ ? ledger_->available(token, side, lvl.key, lvl.size) : lvl.size;
      if (model_ == FillModel::delayed50) avail *= 0.5;
      const double q = std::floor(std::min(left, avail) + 1e-9);
      if (q <= 0) continue;
      if (ledger_) ledger_->consume(token, side, lvl.key, q, lvl.size);
      notional += px * q;
      fees += c.id.venue == model::Venue::K ? model::kalshi_order_fee(c.kalshi_fee_mult, q, px)
                                            : model::poly_fee_per_share(c.fee_rate, px, c.fee_exponent) * q;
      filled += q;
      left -= q;
    }
  }
  apply_fill(o, filled, notional, fees, o.tm);
}

void PaperSim::apply_fill(const Order& o, double filled, double notional, double fees, std::int64_t at_ns) {
  auto& p = portfolios_[o.portfolio];
  auto& leg = p.legs[static_cast<std::size_t>(o.leg)];
  const auto& c = *p.members[static_cast<std::size_t>(leg.member)];
  const double cash = o.dir == Dir::buy ? -(notional + fees) : (notional - fees);
  p.cash += cash;
  p.pos[static_cast<std::size_t>(leg.member)] += o.dir == Dir::buy ? filled : -filled;
  if (o.kind != Kind::unwind) {
    leg.filled += filled;
    leg.cash += cash;
  }
  auto& st = stats_[static_cast<int>(p.set.layer)];
  if (filled > 0 && model_ == FillModel::delayed) {
    ++st.fills;
    tape_pending_.push_back({c.id, p.set.layer, o.dir, o.limit, o.t0, o.ta, o.tm});
  }
  if (journal_) {
    io::Record r(o.tm, o.kind == Kind::unwind ? "unwind_fill" : "exec_fill");
    journal(r, p);
    r.str("id", c.id.str())
        .str("kind", o.kind == Kind::entry ? "entry" : o.kind == Kind::retry ? "retry" : "unwind")
        .str("dir", o.dir == Dir::buy ? "buy" : "sell")
        .num("want", o.qty)
        .num("filled", filled)
        .num("avg", filled > 0 ? notional / filled : 0)
        .num("fees", fees)
        .num("cash", cash);
    journal_->write(r, o.tm);
  }
  if (--p.outstanding == 0) after_stage(o.portfolio, at_ns);
}

namespace {
double fee_cb(const void* ctx, int leg, double px, double qty) {
  const auto* members = static_cast<const std::pair<const std::vector<LegState>*,
                                                    const std::vector<const model::Contract*>*>*>(ctx);
  const auto& c = *(*members->second)[static_cast<std::size_t>((*members->first)[static_cast<std::size_t>(leg)].member)];
  return model::fee_per_unit(c, px, qty);
}
}  // namespace

void PaperSim::after_stage(std::size_t pi, std::int64_t now_ns) {
  auto& p = portfolios_[pi];
  const auto& pol = cfg_.policy[static_cast<int>(p.set.layer)];
  auto& st = stats_[static_cast<int>(p.set.layer)];
  const Split s = split(p.legs);
  auto next_t0 = [&](const model::Contract& c) { return now_ns + lnet_ns(c); };  // we learn of the fill
  auto complete = [&] {
    if (s.hedged >= 1.0 - 1e-9)
      ++st.full;
    else
      ++st.partial;  // evenly short: hedged, just smaller
    p.stage = Stage::done;
    try_settle(pi, now_ns);
  };
  if (p.stage == Stage::entry) {
    if (s.hedged >= 1.0 - 1e-9) return complete();
    // Anything unfilled (broken or evenly short) gets one retry.
    p.stage = Stage::retry;
    const std::pair<const std::vector<LegState>*, const std::vector<const model::Contract*>*> ctx{&p.legs, &p.members};
    for (const auto& r : retry_orders(p.worlds, p.legs, pol, &fee_cb, &ctx)) {
      const auto& c = *p.members[static_cast<std::size_t>(p.legs[static_cast<std::size_t>(r.leg)].member)];
      Order o;
      o.portfolio = pi;
      o.leg = r.leg;
      o.kind = Kind::retry;
      o.dir = p.legs[static_cast<std::size_t>(r.leg)].dir;
      o.qty = r.qty;
      o.limit = r.limit;
      o.t0 = next_t0(c);
      o.ta = model_ == FillModel::instant ? o.t0 : o.t0 + lnet_ns(c);
      o.tm = model_ == FillModel::instant ? o.t0 : o.ta + hold_ns(c);
      ++p.outstanding;
      schedule(o);
    }
    if (p.outstanding > 0) return;
  }
  if (p.stage == Stage::retry) {
    if (!s.broken()) return complete();
    p.broken = true;
    ++st.broken;
    const double worst = residual_worst(p.worlds, p.legs, s);
    const ResidualAction a = decide_residual(worst, pol);
    if (journal_) {
      io::Record r(now_ns, "leg_broken");
      journal(r, p);
      r.num("hedged", s.hedged).num("residual_worst", worst).str("action", a == ResidualAction::hold ? "hold" : "unwind");
      journal_->write(r, now_ns);
    }
    if (a == ResidualAction::hold) {
      ++st.held;
      p.residual_flagged = std::max(0.0, -worst);
      if (risk_) risk_->on_residual(p.residual_flagged);
      p.stage = Stage::done;
      try_settle(pi, now_ns);
      return;
    }
    p.stage = Stage::unwind;
    ++st.unwound;
    p.residual_flagged = std::max(0.0, -worst);  // until the unwind says otherwise
    for (const auto& u : unwind_orders(p.legs, s, pol)) {
      const auto& c = *p.members[static_cast<std::size_t>(p.legs[static_cast<std::size_t>(u.leg)].member)];
      Order o;
      o.portfolio = pi;
      o.leg = u.leg;
      o.kind = Kind::unwind;
      o.dir = u.dir;
      o.qty = u.qty;
      o.limit = u.limit;
      o.t0 = next_t0(c);
      o.ta = model_ == FillModel::instant ? o.t0 : o.t0 + lnet_ns(c);
      o.tm = model_ == FillModel::instant ? o.t0 : o.ta + hold_ns(c);
      ++p.outstanding;
      schedule(o);
    }
    if (p.outstanding > 0) return;
  }
  if (p.stage == Stage::unwind) {
    // What is left after the unwind is held and flagged.
    std::vector<double> buy(p.pos.size()), sell(p.pos.size());
    for (std::size_t i = 0; i < p.pos.size(); ++i) {
      buy[i] = std::max(0.0, p.pos[i]);
      sell[i] = std::max(0.0, -p.pos[i]);
    }
    const double worst_now = detect::worst_payoff(p.worlds, buy, sell) + p.cash;
    const double loss = std::max(0.0, -worst_now);
    st.unwind_loss += loss;
    if (risk_ && loss > pol.unwind_max_loss + 1e-9) risk_->on_bad_unwind(now_ns);
    p.residual_flagged = loss;
    if (risk_ && loss > 0) risk_->on_residual(loss);
    if (journal_) {
      io::Record r(now_ns, "unwind_done");
      journal(r, p);
      r.num("worst_after", worst_now);
      journal_->write(r, now_ns);
    }
    p.stage = Stage::done;
    try_settle(pi, now_ns);
  }
}

void PaperSim::on_resolve(const model::ContractId& id, double value, std::int64_t t_ns) {
  const auto it = by_contract_.find(id);
  if (it == by_contract_.end()) return;
  for (const std::size_t pi : it->second) {
    auto& p = portfolios_[pi];
    for (std::size_t m = 0; m < p.members.size(); ++m)
      if (p.members[m]->id == id) p.resolved[static_cast<int>(m)] = value;
    try_settle(pi, t_ns);
  }
}

void PaperSim::try_settle(std::size_t pi, std::int64_t now_ns) {
  auto& p = portfolios_[pi];
  if (p.settled || p.stage != Stage::done || p.outstanding > 0) return;
  double payoff = 0;
  for (std::size_t m = 0; m < p.pos.size(); ++m) {
    if (std::abs(p.pos[m]) < 1e-9) continue;
    const auto it = p.resolved.find(static_cast<int>(m));
    if (it == p.resolved.end()) return;  // still waiting
    payoff += p.pos[m] * it->second;
  }
  p.settled = true;
  const double pnl = p.cash + payoff;
  std::vector<double> buy(p.pos.size()), sell(p.pos.size());
  for (std::size_t i = 0; i < p.pos.size(); ++i) {
    buy[i] = std::max(0.0, p.pos[i]);
    sell[i] = std::max(0.0, -p.pos[i]);
  }
  // The realized payoff can't be below the worst case over Φ unless a relation
  // was wrong (G4, §6.8).
  const double worst = detect::worst_payoff(p.worlds, buy, sell) + p.cash;
  const bool tripwire = pnl < worst - 1e-6;
  auto& st = stats_[static_cast<int>(p.set.layer)];
  ++st.settled;
  st.pnl += pnl;
  st.settled_pnl.push_back(pnl);
  if (tripwire) ++st.tripwires;
  if (risk_) {
    risk_->on_release(p.set.layer, p.venue, p.set.capital, p.set.lock_days);
    if (p.residual_flagged > 0) risk_->on_residual(-p.residual_flagged);
    risk_->on_realized(p.set.layer, p.venue, pnl, now_ns);
    if (tripwire) risk_->on_tripwire(p.set.portfolio_id);
  }
  if (journal_) {
    io::Record r(now_ns, "settle");
    journal(r, p);
    r.num("pnl", pnl).num("worst_case", worst).num("guaranteed", p.set.guaranteed).boolean("broken", p.broken).boolean(
        "tripwire", tripwire);
    journal_->write(r, now_ns);
  }
}

void PaperSim::finish(std::int64_t t_ns) { advance(t_ns); }

}  // namespace cmb::exec
