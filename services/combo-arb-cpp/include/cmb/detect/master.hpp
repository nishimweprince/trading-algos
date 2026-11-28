#pragma once

#include <optional>
#include <vector>

#include "cmb/rel/worlds.hpp"

// Detection at best quotes (PLAN §7.3). Prices are fee-adjusted and
// YES-equivalent: ask[i] is what buying one YES of member i costs, bid[i] what
// selling one yields. A missing side is nullopt.
namespace cmb::detect {

struct Prices {
  std::vector<std::optional<double>> ask;
  std::vector<std::optional<double>> bid;
};

// A unit-scaled portfolio: buy[i], sell[i] ∈ [0,1].
struct Portfolio {
  std::vector<double> buy;
  std::vector<double> sell;
  double profit = 0;  // guaranteed: min over worlds of payoff, less net cost
  int legs = 0;
  bool milp = false;      // the 5-leg cap needed the MILP
  bool timed_out = false; // the MILP hit its time limit
};

struct MasterOptions {
  int max_legs = 5;         // 0 = no cap (L1 basket sales are exempt, §7.3)
  double milp_time_s = 0.005;
  double eps = 1e-7;
};

// Worst case of a unit-scaled position over the worlds (kFree: long 0, short 1).
[[nodiscard]] double worst_payoff(const rel::WorldSet& worlds, const std::vector<double>& buy,
                                  const std::vector<double>& sell);

// The maximin LP, then the leg-capped MILP only if the LP uses too many legs.
[[nodiscard]] Portfolio solve_master(const rel::WorldSet& worlds, const Prices& prices, const MasterOptions& options = {});

// L1 closed form (paper Table B.1): sell every quoted member when Σ bid > 1;
// buy every member of an exhaustive group, all quoted, when Σ ask < 1.
// Only valid for plain baskets (no void world).
[[nodiscard]] Portfolio solve_basket(const Prices& prices, bool exhaustive);

// Prop. 3: an executable arbitrage exists iff no coherent price fits inside
// every [bid, ask]. True if such a price exists (no arbitrage).
[[nodiscard]] bool coherent_price_exists(const rel::WorldSet& worlds, const Prices& prices);

// Props. 1–2: ℓ1 distance from p to conv(Φ) (kFree worlds expanded).
[[nodiscard]] double l1_distance(const rel::WorldSet& worlds, const std::vector<double>& p);

}  // namespace cmb::detect
