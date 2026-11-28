#include "cmb/exec/leg_policy.hpp"

#include <algorithm>
#include <cmath>

#include "cmb/detect/master.hpp"

namespace cmb::exec {

bool Split::broken() const noexcept {
  return std::any_of(residual.begin(), residual.end(), [](double r) { return r > 1e-9; });
}

Split split(const std::vector<LegState>& legs) {
  Split s;
  s.hedged = legs.empty() ? 0.0 : 1.0;
  for (const auto& l : legs) s.hedged = std::min(s.hedged, l.target > 0 ? l.filled / l.target : 0.0);
  s.hedged = std::clamp(s.hedged, 0.0, 1.0);
  for (const auto& l : legs) s.residual.push_back(std::max(0.0, l.filled - s.hedged * l.target));
  return s;
}

std::vector<double> positions(int members, const std::vector<LegState>& legs, const std::vector<double>& qty) {
  std::vector<double> pos(static_cast<std::size_t>(members), 0.0);
  for (std::size_t i = 0; i < legs.size(); ++i)
    pos[static_cast<std::size_t>(legs[i].member)] += legs[i].dir == detect::Dir::buy ? qty[i] : -qty[i];
  return pos;
}

namespace {
double worst_of(const rel::WorldSet& w, const std::vector<double>& pos) {
  std::vector<double> buy(pos.size()), sell(pos.size());
  for (std::size_t i = 0; i < pos.size(); ++i) {
    buy[i] = std::max(0.0, pos[i]);
    sell[i] = std::max(0.0, -pos[i]);
  }
  return detect::worst_payoff(w, buy, sell);
}
}  // namespace

double residual_worst(const rel::WorldSet& worlds, const std::vector<LegState>& legs, const Split& s) {
  double cash = 0;
  for (std::size_t i = 0; i < legs.size(); ++i)
    if (legs[i].filled > 0) cash += legs[i].cash * (s.residual[i] / legs[i].filled);
  return worst_of(worlds, positions(worlds.members(), legs, s.residual)) + cash;
}

std::vector<RetryOrder> retry_orders(const rel::WorldSet& worlds, const std::vector<LegState>& legs,
                                     const LegPolicyConfig& cfg,
                                     double (*fee)(const void* ctx, int leg, double px, double qty), const void* ctx) {
  std::vector<double> target(legs.size());
  for (std::size_t i = 0; i < legs.size(); ++i) target[i] = legs[i].target;
  const double payoff = worst_of(worlds, positions(worlds.members(), legs, target));
  double cash_done = 0;
  for (const auto& l : legs) cash_done += l.cash;
  for (int k = cfg.retry_slippage_ticks; k >= 0; --k) {
    std::vector<RetryOrder> out;
    double cash = cash_done;
    for (std::size_t i = 0; i < legs.size(); ++i) {
      const auto& l = legs[i];
      const double rem = std::floor(l.target - l.filled + 1e-9);
      if (rem <= 0) continue;
      const double step = static_cast<double>(k) * l.tick;
      const double px = std::clamp(l.dir == detect::Dir::buy ? l.limit + step : l.limit - step, l.tick, 1.0 - l.tick);
      const double f = fee ? fee(ctx, static_cast<int>(i), px, rem) : 0.0;
      cash += l.dir == detect::Dir::buy ? -(px + f) * rem : (px - f) * rem;
      out.push_back({static_cast<int>(i), rem, px});
    }
    if (out.empty()) return out;
    if (payoff + cash >= -1e-9) return out;
  }
  return {};
}

ResidualAction decide_residual(double worst_value, const LegPolicyConfig& cfg) {
  if (worst_value >= -1e-9) return ResidualAction::hold;  // can't lose: keep it
  if (cfg.hold_ok && -worst_value < cfg.residual_hold_usd) return ResidualAction::hold;
  return ResidualAction::unwind;
}

std::vector<UnwindOrder> unwind_orders(const std::vector<LegState>& legs, const Split& s, const LegPolicyConfig& cfg) {
  std::vector<UnwindOrder> out;
  double cost = 0;
  for (std::size_t i = 0; i < legs.size(); ++i) cost += s.residual[i];
  if (cost <= 0) return out;
  for (std::size_t i = 0; i < legs.size(); ++i) {
    const double r = std::floor(s.residual[i] + 1e-9);
    if (r <= 0) continue;
    const auto& l = legs[i];
    const double avg = l.filled > 0 ? std::abs(l.cash) / l.filled : l.limit;
    const double allow = cfg.unwind_max_loss * (s.residual[i] / cost) / r;  // per unit
    UnwindOrder u;
    u.leg = static_cast<int>(i);
    u.qty = r;
    if (l.dir == detect::Dir::buy) {
      u.dir = detect::Dir::sell;
      u.limit = std::max(l.tick, std::floor((avg - allow) / l.tick + 1e-9) * l.tick);
    } else {
      u.dir = detect::Dir::buy;
      u.limit = std::min(1.0 - l.tick, std::ceil((avg + allow) / l.tick - 1e-9) * l.tick);
    }
    out.push_back(u);
  }
  return out;
}

}  // namespace cmb::exec
