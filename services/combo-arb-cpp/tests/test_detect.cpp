#include <algorithm>
#include <cmath>
#include <random>

#include "check.hpp"
#include "cmb/detect/detector.hpp"
#include "cmb/detect/master.hpp"
#include "cmb/detect/sizing.hpp"
#include "cmb/model/fees.hpp"
#include "cmb/rel/components.hpp"
#include "cmb/rel/l1_groups.hpp"
#include "cmb/rel/l2_sports.hpp"

using namespace cmb;
using namespace cmb::detect;
using namespace cmb::model;
using namespace cmb::rel;
using cmb::test::require;
using cmb::test::require_eq;
using cmb::test::require_near;

namespace {
Prices prices(std::vector<std::optional<double>> bid, std::vector<std::optional<double>> ask) {
  return {std::move(ask), std::move(bid)};
}
WorldSet worlds_of(int n, std::vector<std::vector<double>> ws) {
  WorldSet w(n);
  for (auto& x : ws) w.add(x);
  w.normalize();
  return w;
}
Contract sport(const std::string& key, const std::string& type, const std::string& q, double line = 0,
               bool has_line = false, std::vector<std::string> outcomes = {"Yes", "No"}) {
  Contract c;
  c.id = {Venue::P, key};
  c.sports_type = type;
  c.question = q;
  c.line = line;
  c.has_line = has_line;
  c.outcomes = std::move(outcomes);
  c.event_id = "E1";
  c.event_title = "NZ vs. Japan";
  c.min_size = 5;
  return c;
}
Relation mk(RelType t, std::vector<ContractId> m) {
  Relation r;
  r.layer = Layer::L3a;
  r.type = t;
  r.members = std::move(m);
  r.id = make_id(Layer::L3a, t, r.members);
  return r;
}
}  // namespace

// Paper Fig. 1(a) shape (exact 0–2 and Over 2.5 are exclusive): "sell both".
// Hand-computed prices; the paper's own quotes are pending (arXiv not reachable).
CMB_TEST(golden_exclusive_sell_both) {
  std::vector<Contract> cs = {sport("ex02", "soccer_exact_score", "Exact Score: NZ 0 - 2 Japan?"),
                              sport("o25", "totals", "O/U 2.5", 2.5, true, {"Over", "Under"})};
  const auto b = build_l2(cs).at(0);
  // members sorted by id: ex02, o25
  const auto p = solve_master(b.worlds, prices({0.15, 0.90}, {0.20, 0.95}));
  require_near(p.profit, 0.05, 1e-7, "1.05 − 1");
  require(p.sell[0] == 1 && p.sell[1] == 1 && p.buy[0] == 0 && p.buy[1] == 0, "sell both");
  require_near(l1_distance(b.worlds, {0.15, 0.90}), 0.05, 1e-7, "ℓ1 to the hull at bids");
}

// Fig. 1(b) shape: Over 3.5 ⇒ Over 2.5. bid(O3.5) > ask(O2.5): buy O2.5, sell O3.5.
CMB_TEST(golden_implication) {
  std::vector<Contract> cs = {sport("o25", "totals", "O/U 2.5", 2.5, true, {"Over", "Under"}),
                              sport("o35", "totals", "O/U 3.5", 3.5, true, {"Over", "Under"})};
  const auto b = build_l2(cs).at(0);
  const auto p = solve_master(b.worlds, prices({0.30, 0.40}, {0.35, 0.45}));
  require_near(p.profit, 0.05, 1e-7, "0.40 − 0.35");
  require(p.buy[0] == 1 && p.sell[1] == 1, "buy the implied, sell the implying");
  require(!coherent_price_exists(b.worlds, prices({0.30, 0.40}, {0.35, 0.45})), "Prop. 3 agrees");
  require(coherent_price_exists(b.worlds, prices({0.30, 0.20}, {0.35, 0.25})), "coherent book");
}

// Fig. A.1(a) shape: a 3-way partition bought below 1.
CMB_TEST(golden_partition_buy) {
  const auto w = worlds_of(3, {{1, 0, 0}, {0, 1, 0}, {0, 0, 1}});
  const auto pr = prices({0.25, 0.25, 0.30}, {0.30, 0.30, 0.35});
  require_near(solve_master(w, pr).profit, 0.05, 1e-7, "1 − 0.95");
  const auto basket = solve_basket(pr, true);
  require_near(basket.profit, 0.05, 1e-12, "closed form agrees");
  require_near(solve_basket(pr, false).profit, 0.0, 1e-12, "buy side needs exhaustiveness");
}

// Fig. A.1(b) shape: conjunction c = a ∧ b (BTTS-like); c overpriced versus a.
CMB_TEST(golden_conjunction) {
  WorldSet w;
  std::vector<Row> rows;
  compile(mk(RelType::conjunction, {{Venue::P, "c"}, {Venue::P, "a"}, {Venue::P, "b"}}), {0, 1, 2}, rows);
  enumerate_rows(3, rows, w);
  const auto p = solve_master(w, prices({0.50, 0.25, 0.60}, {0.55, 0.30, 0.65}));
  require_near(p.profit, 0.20, 1e-7, "sell c at 0.50, buy a at 0.30");
}

// App. A.5 shape: fee-adjusted basket sale (Polymarket r = 0.0625).
CMB_TEST(golden_fee_adjusted_basket) {
  Contract c;
  c.fee_rate = 0.0625;
  const double b1 = sell_proceeds(c, 0.50, 1), b2 = sell_proceeds(c, 0.55, 1);
  require_near(b1 + b2, 1.01890625, 1e-12, "fee-adjusted Σ b");
  require_near(solve_basket(prices({b1, b2}, {std::nullopt, std::nullopt}), false).profit, 0.01890625, 1e-12, "π");
}

CMB_TEST(void_world_removes_basket_arb) {
  // A 2-way partition sold at 1.04, but a cancellation world leaves both free:
  // the worst case is paying 1 on both shorts, so there is no guarantee.
  const auto plain = worlds_of(2, {{1, 0}, {0, 1}});
  const auto pr = prices({0.52, 0.52}, {0.60, 0.60});
  require(solve_master(plain, pr).profit > 0.039, "plain: 0.04");
  const auto voided = worlds_of(2, {{1, 0}, {0, 1}, {kFree, kFree}});
  require(solve_master(voided, pr).profit < 1e-9, "void world: none");
  const auto fifty = worlds_of(2, {{1, 0}, {0, 1}, {0.5, 0.5}});
  require_near(solve_master(fifty, pr).profit, 0.04, 1e-7, "50-50 void keeps it");
}

CMB_TEST(leg_cap_milp) {
  // 6-way partition (not a basket) bought at 0.96: needs all 6 legs.
  std::vector<std::vector<double>> ws;
  for (int i = 0; i < 6; ++i) {
    std::vector<double> w(6, 0.0);
    w[static_cast<std::size_t>(i)] = 1;
    ws.push_back(w);
  }
  const auto w = worlds_of(6, ws);
  Prices pr{std::vector<std::optional<double>>(6, 0.16), std::vector<std::optional<double>>(6, 0.10)};
  MasterOptions o;
  o.max_legs = 0;
  require_near(solve_master(w, pr, o).profit, 0.04, 1e-7, "uncapped");
  o.max_legs = 5;
  o.milp_time_s = 1.0;
  const auto capped = solve_master(w, pr, o);
  require(capped.milp && capped.legs <= 5, "MILP respected the cap");
  require(capped.profit < 1e-7, "five legs can't guarantee");
}

CMB_TEST(sizing_l1_sell_basket_caps) {
  std::vector<Contract> cs(2);
  cs[0].id = {Venue::P, "a"};
  cs[1].id = {Venue::P, "b"};
  for (auto& c : cs) {
    c.min_size = 5;
    c.end_unix = 86400 * 8;
  }
  Book ba, bb;
  ba.begin_snapshot(1, 1);
  bb.begin_snapshot(1, 1);
  ba.set(Side::bid, px_key(0.55), 100, 1, 1);
  ba.set(Side::ask, px_key(0.60), 100, 1, 1);
  bb.set(Side::bid, px_key(0.50), 100, 1, 1);
  bb.set(Side::ask, px_key(0.55), 100, 1, 1);
  const auto w = worlds_of(2, {{1, 0}, {0, 1}, {0, 0}});
  const auto dir = solve_basket(prices({0.55, 0.50}, {0.60, 0.55}), false);
  Ledger ledger;
  SizingInput in{&w, {&cs[0], &cs[1]}, {&ba, &bb}, &ledger, &dir, 86400};
  const Sized s = size_portfolio(in, Caps{});
  require_eq(s.legs.size(), std::size_t{2}, "two legs");
  // leg 2: (1 − 0.50)·q ≤ $5 → q = 10, and the basket is equal-sized.
  require_near(s.legs[0].qty, 10, 1e-9, "q1");
  require_near(s.legs[1].qty, 10, 1e-9, "q2");
  require_near(s.profit, 0.5, 1e-9, "10 × 0.05");
  require_near(s.capital, 9.5, 1e-9, "4.5 + 5");
  require_near(s.lock_days, 7, 1e-9, "lock to the latest end");
  // Consumed depth is not offered again.
  ledger.consume(s.legs[0].token, Side::bid, px_key(0.55), 95, 100);
  const Sized after = size_portfolio(in, Caps{});
  require_near(after.legs.at(0).qty, 5, 1e-9, "only 5 left at 0.55");
}

CMB_TEST(sizing_rejects_below_min_size) {
  std::vector<Contract> cs(2);
  cs[0].id = {Venue::P, "a"};
  cs[1].id = {Venue::P, "b"};
  for (auto& c : cs) c.min_size = 5;
  Book ba, bb;
  ba.begin_snapshot(1, 1);
  bb.begin_snapshot(1, 1);
  ba.set(Side::bid, px_key(0.55), 3, 1, 1);  // only 3 shares
  bb.set(Side::bid, px_key(0.50), 100, 1, 1);
  const auto w = worlds_of(2, {{1, 0}, {0, 1}, {0, 0}});
  const auto dir = solve_basket(prices({0.55, 0.50}, {std::nullopt, std::nullopt}), false);
  SizingInput in{&w, {&cs[0], &cs[1]}, {&ba, &bb}, nullptr, &dir, 0};
  const Sized s = size_portfolio(in, Caps{});
  require(s.empty(), "3 < min size: nothing left to size");
}

CMB_TEST(detector_windows_and_act) {
  std::vector<Contract> cs = {sport("ex02", "soccer_exact_score", "Exact Score: NZ 0 - 2 Japan?"),
                              sport("o25", "totals", "O/U 2.5", 2.5, true, {"Over", "Under"})};
  for (auto& c : cs) c.end_unix = 30 * 86400;
  DetectorConfig cfg;
  cfg.act.min_edge_usd = 0.10;
  cfg.act.min_roc = 0.01;
  Detector d(cfg);
  d.add_contracts(cs);
  d.add_blocks(build_l2(cs));
  require_eq(d.blocks().size(), std::size_t{1}, "block loaded");
  const std::int64_t t = 1'000'000'000;
  auto quote = [&](const char* key, double bid, double ask, std::int64_t at) {
    auto& b = d.book({Venue::P, key});
    b.begin_snapshot(at, at);
    b.set(Side::bid, px_key(bid), 50, at, at);
    b.set(Side::ask, px_key(ask), 50, at, at);
    d.touch({Venue::P, key});
  };
  quote("ex02", 0.08, 0.10, t);
  quote("o25", 0.85, 0.87, t);
  auto evs = d.evaluate(t);
  require(evs.empty(), "coherent: no window");
  quote("ex02", 0.18, 0.20, t + 1);  // Σ bids 1.03
  evs = d.evaluate(t + 1);
  require_eq(evs.size(), std::size_t{1}, "one event");
  require(evs[0].kind == EventKind::act, "opened and acted");
  require_near(evs[0].pi, 0.0, 1.0, "pi set");
  require(evs[0].sized.profit >= 0.10, "edge");
  d.touch({Venue::P, "o25"});
  require(d.evaluate(t + 2).empty() && d.stats().cache_hits == 1, "unchanged inputs: cached");
  quote("o25", 0.80, 0.82, t + 3);
  evs = d.evaluate(t + 3);
  require(evs.size() == 1 && evs[0].kind == EventKind::window_close, "closed");
  // Stale book closes an open window on sweep.
  quote("o25", 0.90, 0.92, t + 4);
  require(d.evaluate(t + 4).at(0).kind == EventKind::act, "reopened");
  const auto swept = d.sweep(t + 4 + 31'000'000'000LL);
  require(swept.size() == 1 && swept[0].kind == EventKind::window_close, "stale close");
}

// Randomized cross-check on ≥ 10k small blocks (PLAN §13 M4).
CMB_TEST(random_cross_check_10k) {
  std::mt19937 rng(20261128);
  std::uniform_real_distribution<double> u01(0.0, 1.0);
  int blocks = 0, arbs = 0, mismatches = 0;
  const RelType types[] = {RelType::implies, RelType::exclusive, RelType::equivalent, RelType::at_most_one,
                           RelType::partition, RelType::conjunction};
  while (blocks < 10'000) {
    const int n = 2 + static_cast<int>(rng() % 5);  // 2..6
    std::vector<Row> rows;
    const int nrel = 1 + static_cast<int>(rng() % 3);
    for (int k = 0; k < nrel; ++k) {
      const RelType t = types[rng() % 6];
      std::vector<int> ix;
      const int want = t == RelType::conjunction ? 3 : (t == RelType::at_most_one || t == RelType::partition) ? 2 + static_cast<int>(rng() % 2) : 2;
      if (want > n) continue;
      while (static_cast<int>(ix.size()) < want) {
        const int i = static_cast<int>(rng() % static_cast<unsigned>(n));
        if (std::find(ix.begin(), ix.end(), i) == ix.end()) ix.push_back(i);
      }
      Relation r;
      r.type = t;
      r.members.resize(ix.size());
      compile(r, ix, rows);
    }
    WorldSet w;
    if (!enumerate_rows(n, rows, w) || w.empty()) continue;
    // Φ from DFS equals the brute-force filter of {0,1}^n.
    WorldSet brute(n);
    for (unsigned mask = 0; mask < (1u << n); ++mask) {
      std::vector<double> z(static_cast<std::size_t>(n));
      for (int i = 0; i < n; ++i) z[static_cast<std::size_t>(i)] = (mask >> i) & 1u ? 1.0 : 0.0;
      WorldSet one(n);
      one.add(z);
      if (rows_hold(rows, one)) brute.add(z);
    }
    brute.normalize();
    if (brute.hash() != w.hash()) ++mismatches;
    if (rng() % 4 == 0) {  // sometimes a void world
      std::vector<double> v(static_cast<std::size_t>(n));
      for (auto& x : v) x = rng() % 3 == 0 ? kFree : (rng() % 2 ? 0.5 : 0.0);
      w.add(v);
      w.normalize();
    }
    Prices pr{std::vector<std::optional<double>>(static_cast<std::size_t>(n)),
              std::vector<std::optional<double>>(static_cast<std::size_t>(n))};
    for (int i = 0; i < n; ++i) {
      const double mid = 0.02 + 0.96 * u01(rng), half = 0.005 + 0.05 * u01(rng);
      if (rng() % 10) pr.bid[static_cast<std::size_t>(i)] = std::max(0.0, mid - half);
      if (rng() % 10) pr.ask[static_cast<std::size_t>(i)] = std::min(1.0, mid + half);
    }
    MasterOptions o;
    o.max_legs = 0;
    const Portfolio p = solve_master(w, pr, o);
    const bool arb = p.profit > 1e-6;
    arbs += arb ? 1 : 0;
    // Prop. 3 on the expanded worlds, an independent LP.
    if (arb == coherent_price_exists(w, pr)) ++mismatches;
    // The profit holds world by world on the expanded set.
    const WorldSet ex = w.expand_free();
    double cash = 0;
    for (int i = 0; i < n; ++i) {
      const auto ii = static_cast<std::size_t>(i);
      if (p.buy[ii] > 0) cash -= *pr.ask[ii] * p.buy[ii];
      if (p.sell[ii] > 0) cash += *pr.bid[ii] * p.sell[ii];
    }
    for (std::size_t k = 0; k < ex.size(); ++k) {
      double v = cash;
      for (int i = 0; i < n; ++i) v += ex.at(k, i) * (p.buy[static_cast<std::size_t>(i)] - p.sell[static_cast<std::size_t>(i)]);
      if (v < p.profit - 1e-7) ++mismatches;
    }
    // Leg cap (every 10th block): ≤ 2 legs, never above the uncapped optimum,
    // and the guarantee holds on its own.
    if (blocks % 10 == 0) {
      MasterOptions c;
      c.max_legs = 2;
      c.milp_time_s = 1.0;
      const Portfolio q = solve_master(w, pr, c);
      if (q.legs > 2 || q.profit > p.profit + 1e-7) ++mismatches;
      double qc = 0;
      for (int i = 0; i < n; ++i) {
        const auto ii = static_cast<std::size_t>(i);
        if (q.buy[ii] > 0) qc -= *pr.ask[ii] * q.buy[ii];
        if (q.sell[ii] > 0) qc += *pr.bid[ii] * q.sell[ii];
      }
      if (q.legs > 0 && std::abs(worst_payoff(w, q.buy, q.sell) + qc - q.profit) > 1e-7) ++mismatches;
    }
    // Small blocks: no grid point beats the LP.
    if (n <= 3) {
      const double steps[] = {0.0, 0.5, 1.0};
      const int dims = 2 * n;
      int combos = 1;
      for (int k = 0; k < dims; ++k) combos *= 3;
      for (int c = 0; c < combos; ++c) {
        std::vector<double> bu(static_cast<std::size_t>(n)), se(static_cast<std::size_t>(n));
        int x = c;
        bool ok = true;
        double gcash = 0;
        for (int i = 0; i < n; ++i) {
          const auto ii = static_cast<std::size_t>(i);
          bu[ii] = steps[x % 3];
          x /= 3;
          se[ii] = steps[x % 3];
          x /= 3;
          if ((bu[ii] > 0 && !pr.ask[ii]) || (se[ii] > 0 && !pr.bid[ii])) ok = false;
          if (ok) gcash += -(bu[ii] > 0 ? *pr.ask[ii] * bu[ii] : 0) + (se[ii] > 0 ? *pr.bid[ii] * se[ii] : 0);
        }
        if (ok && worst_payoff(w, bu, se) + gcash > p.profit + 1e-7) ++mismatches;
      }
    }
    ++blocks;
  }
  require_eq(mismatches, 0, "cross-check mismatches");
  require(arbs > 100 && arbs < 9'900, "both outcomes exercised");
}
