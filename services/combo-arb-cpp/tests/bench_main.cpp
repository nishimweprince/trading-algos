// cmb-bench: per-block evaluation latency (PLAN §13 M4: p99 < 2 ms per block).
// Random quotes on representative blocks: an L1 group of 12, an L2 match with
// moneyline + totals + exact scores + BTTS (24 markets), and an L3-style chain
// of 8 implications. Run on the release build.
#include <algorithm>
#include <cstdio>
#include <random>

#include "cmb/common/clock.hpp"
#include "cmb/detect/master.hpp"
#include "cmb/rel/l2_sports.hpp"

using namespace cmb;

namespace {
model::Contract sport(const std::string& key, const std::string& type, const std::string& q, double line = 0,
                      bool has_line = false, std::vector<std::string> outcomes = {"Yes", "No"}) {
  model::Contract c;
  c.id = {model::Venue::P, key};
  c.sports_type = type;
  c.question = q;
  c.line = line;
  c.has_line = has_line;
  c.outcomes = std::move(outcomes);
  c.event_id = "E";
  c.event_title = "Home vs. Away";
  return c;
}

void bench(const char* name, const rel::WorldSet& w, bool basket, int iters, int max_legs = 5) {
  std::mt19937 rng(7);
  std::uniform_real_distribution<double> u(0.0, 1.0);
  const auto n = static_cast<std::size_t>(w.members());
  std::vector<std::int64_t> ns;
  int arbs = 0, milps = 0, timeouts = 0;
  detect::MasterOptions o;
  o.max_legs = max_legs;
  for (int k = 0; k < iters; ++k) {
    detect::Prices p{std::vector<std::optional<double>>(n), std::vector<std::optional<double>>(n)};
    for (std::size_t i = 0; i < n; ++i) {
      const double mid = 0.02 + 0.96 * u(rng), half = 0.005 + 0.03 * u(rng);
      p.bid[i] = mid - half;
      p.ask[i] = mid + half;
    }
    const std::int64_t t0 = mono_ns();
    const auto r = basket ? detect::solve_basket(p, true) : detect::solve_master(w, p, o);
    ns.push_back(mono_ns() - t0);
    arbs += r.profit > 1e-6 ? 1 : 0;
    milps += r.milp ? 1 : 0;
    timeouts += r.timed_out ? 1 : 0;
  }
  std::sort(ns.begin(), ns.end());
  auto pct = [&](double q) { return static_cast<double>(ns[static_cast<std::size_t>(q * static_cast<double>(ns.size() - 1))]) / 1000.0; };
  std::printf("%-30s members=%2zu worlds=%4zu p50=%7.1f us p99=%7.1f us max=%7.1f us arb=%4d milp=%4d timeout=%4d /%d\n",
              name, n, w.size(), pct(0.5), pct(0.99), static_cast<double>(ns.back()) / 1000.0, arbs, milps, timeouts,
              iters);
}
}  // namespace

int main() {
  // L1 group of 12 (closed form) and the same group through the LP.
  rel::WorldSet g(12);
  for (int i = 0; i < 12; ++i) {
    std::vector<double> z(12, 0.0);
    z[static_cast<std::size_t>(i)] = 1;
    g.add(z);
  }
  bench("L1 group (closed form)", g, true, 20000);
  bench("L1 group (LP, basket exempt)", g, false, 2000, 0);

  std::vector<model::Contract> cs = {sport("mh", "moneyline", "Will Home win?"),
                                     sport("md", "moneyline", "Will Home vs. Away end in a draw?"),
                                     sport("ma", "moneyline", "Will Away win?"),
                                     sport("bt", "both_teams_to_score", "Both teams to score?")};
  for (double l : {0.5, 1.5, 2.5, 3.5, 4.5}) cs.push_back(sport("o" + std::to_string(l), "totals", "O/U", l, true, {"Over", "Under"}));
  for (int h = 0; h <= 3; ++h)
    for (int a = 0; a <= 3; ++a)
      if (cs.size() < 24)
        cs.push_back(sport("x" + std::to_string(h) + std::to_string(a), "soccer_exact_score",
                           "Exact Score: Home " + std::to_string(h) + " - " + std::to_string(a) + " Away?"));
  const auto blocks = rel::build_l2(cs);
  bench("L2 match, LP only", blocks.at(0).worlds, false, 2000, 0);
  bench("L2 match, 5-leg cap", blocks.at(0).worlds, false, 2000);

  std::vector<rel::Row> rows;
  for (int i = 0; i + 1 < 8; ++i) rows.push_back({{{i, 1.0}, {i + 1, -1.0}}, 0.0});
  rel::WorldSet chain;
  rel::enumerate_rows(8, rows, chain);
  bench("L3 chain of 8, LP only", chain, false, 2000, 0);
  bench("L3 chain of 8, 5-leg cap", chain, false, 2000);
  return 0;
}
