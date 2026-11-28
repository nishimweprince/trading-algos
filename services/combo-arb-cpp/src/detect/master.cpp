#include "cmb/detect/master.hpp"

#include <algorithm>
#include <cmath>
#include <limits>

#include "cmb/detect/lp.hpp"

namespace cmb::detect {

using rel::kFree;

double worst_payoff(const rel::WorldSet& worlds, const std::vector<double>& buy, const std::vector<double>& sell) {
  double worst = std::numeric_limits<double>::infinity();
  const int n = worlds.members();
  for (std::size_t w = 0; w < worlds.size(); ++w) {
    double v = 0;
    for (int i = 0; i < n; ++i) {
      const auto ii = static_cast<std::size_t>(i);
      const double z = worlds.at(w, i);
      v += (z == kFree ? 0.0 : z) * buy[ii] - (z == kFree ? 1.0 : z) * sell[ii];
    }
    worst = std::min(worst, v);
  }
  return worlds.empty() ? 0.0 : worst;
}

namespace {

int count_legs(const std::vector<double>& buy, const std::vector<double>& sell, double eps) {
  int legs = 0;
  for (std::size_t i = 0; i < buy.size(); ++i) legs += (buy[i] > eps || sell[i] > eps) ? 1 : 0;
  return legs;
}

Portfolio run(const rel::WorldSet& worlds, const Prices& p, int max_legs, const MasterOptions& o) {
  const int n = worlds.members();
  LpModel m;
  std::vector<int> u(static_cast<std::size_t>(n)), v(static_cast<std::size_t>(n));
  for (int i = 0; i < n; ++i) {
    const auto ii = static_cast<std::size_t>(i);
    u[ii] = m.add_col(p.ask[ii] ? -*p.ask[ii] : 0.0, 0.0, p.ask[ii] ? 1.0 : 0.0);
    v[ii] = m.add_col(p.bid[ii] ? *p.bid[ii] : 0.0, 0.0, p.bid[ii] ? 1.0 : 0.0);
  }
  const int eta = m.add_col(1.0, -kInfinity, kInfinity);
  for (std::size_t w = 0; w < worlds.size(); ++w) {
    std::vector<std::pair<int, double>> row;
    for (int i = 0; i < n; ++i) {
      const double z = worlds.at(w, i);
      row.emplace_back(u[static_cast<std::size_t>(i)], z == kFree ? 0.0 : z);
      row.emplace_back(v[static_cast<std::size_t>(i)], z == kFree ? -1.0 : -z);
    }
    row.emplace_back(eta, -1.0);
    m.add_row(row, 0.0, kInfinity);  // payoff in world w ≥ η
  }
  if (max_legs > 0) {
    std::vector<std::pair<int, double>> cap;
    for (int i = 0; i < n; ++i) {
      const int x = m.add_col(0.0, 0.0, 1.0, true);
      m.add_row({{u[static_cast<std::size_t>(i)], 1.0}, {v[static_cast<std::size_t>(i)], 1.0}, {x, -1.0}}, -kInfinity,
                0.0);
      cap.emplace_back(x, 1.0);
    }
    m.add_row(cap, -kInfinity, static_cast<double>(max_legs));
  }
  const LpResult r = solve(m, max_legs > 0 ? o.milp_time_s : 0.0);
  Portfolio out;
  out.buy.assign(static_cast<std::size_t>(n), 0.0);
  out.sell.assign(static_cast<std::size_t>(n), 0.0);
  out.milp = max_legs > 0;
  out.timed_out = r.status == LpStatus::time_limit;
  if (r.x.empty()) return out;
  for (int i = 0; i < n; ++i) {
    const auto ii = static_cast<std::size_t>(i);
    out.buy[ii] = std::clamp(r.x[static_cast<std::size_t>(u[ii])], 0.0, 1.0);
    out.sell[ii] = std::clamp(r.x[static_cast<std::size_t>(v[ii])], 0.0, 1.0);
    // Never both sides of one contract: net them (it only loses the spread).
    const double net = out.buy[ii] - out.sell[ii];
    out.buy[ii] = std::max(0.0, net);
    out.sell[ii] = std::max(0.0, -net);
    if (out.buy[ii] < o.eps) out.buy[ii] = 0;
    if (out.sell[ii] < o.eps) out.sell[ii] = 0;
  }
  // Profit re-evaluated from the solution itself, not trusted from the solver.
  double cash = 0;
  for (int i = 0; i < n; ++i) {
    const auto ii = static_cast<std::size_t>(i);
    if (out.buy[ii] > 0) cash -= *p.ask[ii] * out.buy[ii];
    if (out.sell[ii] > 0) cash += *p.bid[ii] * out.sell[ii];
  }
  out.profit = worst_payoff(worlds, out.buy, out.sell) + cash;
  out.legs = count_legs(out.buy, out.sell, o.eps);
  return out;
}

}  // namespace

Portfolio solve_master(const rel::WorldSet& worlds, const Prices& prices, const MasterOptions& o) {
  Portfolio lp = run(worlds, prices, 0, o);
  if (o.max_legs <= 0 || lp.legs <= o.max_legs || lp.profit <= o.eps) return lp;
  // Heuristic first: the LP restricted to its max_legs heaviest legs. Any
  // positive result is a valid capped arbitrage (a lower bound on the MILP).
  {
    std::vector<std::pair<double, std::size_t>> weight;
    for (std::size_t i = 0; i < lp.buy.size(); ++i)
      if (lp.buy[i] + lp.sell[i] > 0) weight.emplace_back(lp.buy[i] + lp.sell[i], i);
    std::sort(weight.begin(), weight.end(), [](const auto& a, const auto& b) {
      return a.first != b.first ? a.first > b.first : a.second < b.second;
    });
    Prices restricted{std::vector<std::optional<double>>(prices.ask.size()),
                      std::vector<std::optional<double>>(prices.bid.size())};
    for (std::size_t k = 0; k < weight.size() && k < static_cast<std::size_t>(o.max_legs); ++k) {
      const std::size_t i = weight[k].second;
      if (lp.buy[i] > 0) restricted.ask[i] = prices.ask[i];
      if (lp.sell[i] > 0) restricted.bid[i] = prices.bid[i];
    }
    Portfolio h = run(worlds, restricted, 0, o);
    if (h.profit > o.eps && h.legs <= o.max_legs) {
      h.milp = true;  // capped, by the heuristic
      return h;
    }
  }
  Portfolio capped = run(worlds, prices, o.max_legs, o);
  if (capped.legs > o.max_legs) capped = Portfolio{std::vector<double>(lp.buy.size(), 0.0),
                                                   std::vector<double>(lp.sell.size(), 0.0), 0, 0, true, true};
  return capped;
}

Portfolio solve_basket(const Prices& p, bool exhaustive) {
  const std::size_t n = p.ask.size();
  Portfolio sell{std::vector<double>(n, 0.0), std::vector<double>(n, 0.0)};
  double sum_bid = 0;
  int quoted = 0;
  for (std::size_t i = 0; i < n; ++i)
    if (p.bid[i]) {
      sum_bid += *p.bid[i];
      sell.sell[i] = 1;
      ++quoted;
    }
  sell.profit = quoted > 0 ? sum_bid - 1.0 : 0.0;
  sell.legs = quoted;
  Portfolio buy{std::vector<double>(n, 0.0), std::vector<double>(n, 0.0)};
  if (exhaustive) {
    double sum_ask = 0;
    bool all = true;
    for (std::size_t i = 0; i < n; ++i) {
      all = all && p.ask[i].has_value();
      if (p.ask[i]) sum_ask += *p.ask[i];
      buy.buy[i] = 1;
    }
    buy.profit = all ? 1.0 - sum_ask : 0.0;
    buy.legs = all ? static_cast<int>(n) : 0;
  }
  Portfolio best = buy.profit > sell.profit ? buy : sell;
  if (best.profit <= 0) {
    best.buy.assign(n, 0.0);
    best.sell.assign(n, 0.0);
    best.legs = 0;
  }
  return best;
}

bool coherent_price_exists(const rel::WorldSet& worlds, const Prices& p) {
  // Find λ ∈ Δ(worlds) with bid_i ≤ Σ λ_w z_wi ≤ ask_i. kFree is the worst
  // case for the side: a free coordinate may take any value, so we let it be
  // chosen per world (expanded).
  const rel::WorldSet w = worlds.has_free() ? worlds.expand_free() : worlds;
  if (w.empty()) return false;
  LpModel m;
  std::vector<int> lam;
  for (std::size_t k = 0; k < w.size(); ++k) lam.push_back(m.add_col(0.0, 0.0, 1.0));
  std::vector<std::pair<int, double>> sum;
  for (const int l : lam) sum.emplace_back(l, 1.0);
  m.add_row(sum, 1.0, 1.0);
  for (int i = 0; i < w.members(); ++i) {
    const auto ii = static_cast<std::size_t>(i);
    std::vector<std::pair<int, double>> row;
    for (std::size_t k = 0; k < w.size(); ++k) row.emplace_back(lam[k], w.at(k, i));
    m.add_row(row, p.bid[ii] ? *p.bid[ii] : -kInfinity, p.ask[ii] ? *p.ask[ii] : kInfinity);
  }
  return solve(m).status == LpStatus::optimal;
}

double l1_distance(const rel::WorldSet& worlds, const std::vector<double>& p) {
  const rel::WorldSet w = worlds.has_free() ? worlds.expand_free() : worlds;
  if (w.empty()) return 0;
  LpModel m;
  std::vector<int> lam, t;
  for (std::size_t k = 0; k < w.size(); ++k) lam.push_back(m.add_col(0.0, 0.0, 1.0));
  for (std::size_t i = 0; i < p.size(); ++i) t.push_back(m.add_col(-1.0, 0.0, kInfinity));  // minimize Σ t
  std::vector<std::pair<int, double>> sum;
  for (const int l : lam) sum.emplace_back(l, 1.0);
  m.add_row(sum, 1.0, 1.0);
  for (int i = 0; i < w.members(); ++i) {
    const auto ii = static_cast<std::size_t>(i);
    // t_i ≥ p_i − μ_i and t_i ≥ μ_i − p_i
    std::vector<std::pair<int, double>> a{{t[ii], 1.0}}, b{{t[ii], 1.0}};
    for (std::size_t k = 0; k < w.size(); ++k) {
      a.emplace_back(lam[k], w.at(k, i));
      b.emplace_back(lam[k], -w.at(k, i));
    }
    m.add_row(a, p[ii], kInfinity);
    m.add_row(b, -p[ii], kInfinity);
  }
  const LpResult r = solve(m);
  return r.status == LpStatus::optimal ? -r.objective : 0.0;
}

}  // namespace cmb::detect
