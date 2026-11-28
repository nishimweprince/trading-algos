#pragma once

#include <vector>

#include "cmb/detect/sizing.hpp"
#include "cmb/rel/worlds.hpp"

// Leg policy (PLAN §8.3) as pure functions over fills, so every decision is
// unit-tested and the paper sim and the live executors share them.
//   1. retry the unfilled part once at a limit that keeps the whole portfolio
//      at a guaranteed profit ≥ 0;
//   2. then, for the residual (filled but no longer covered): hold it to
//      resolution if its worst-case loss is under CMB_RESIDUAL_HOLD_USD and the
//      layer allows holding; otherwise unwind it with IOC within unwind_max_loss;
//      whatever doesn't unwind is held and flagged.
namespace cmb::exec {

struct LegPolicyConfig {
  int retry_slippage_ticks = 1;
  bool hold_ok = false;
  double unwind_max_loss = 2.0;  // per portfolio
  double residual_hold_usd = 1.0;
};

struct LegState {
  int member = 0;
  detect::Dir dir = detect::Dir::buy;
  double target = 0;
  double filled = 0;
  double cash = 0;     // signed, fees included
  double limit = 0;    // the original FAK limit
  double tick = 0.01;
};

// s = min filled/target over legs: the hedged fraction. residual[i] = filled − s·target.
struct Split {
  double hedged = 0;
  std::vector<double> residual;
  [[nodiscard]] bool broken() const noexcept;
};
[[nodiscard]] Split split(const std::vector<LegState>& legs);

// Signed position per member (+ long YES, − short YES) of `qty[i]` on each leg.
[[nodiscard]] std::vector<double> positions(int members, const std::vector<LegState>& legs,
                                            const std::vector<double>& qty);

// Worst-case value over Φ of the residual, including the cash it cost (≤ 0 is a loss).
[[nodiscard]] double residual_worst(const rel::WorldSet& worlds, const std::vector<LegState>& legs, const Split& s);

// Per-leg retry limits: up to retry_slippage_ticks worse than the original limit,
// reduced until the whole portfolio (filled + retried at the limits) still
// guarantees ≥ 0. Empty if even the original limits fail. fee_per_unit gives
// the fee at a price for the retried quantity.
struct RetryOrder {
  int leg = 0;
  double qty = 0;
  double limit = 0;
};
[[nodiscard]] std::vector<RetryOrder> retry_orders(const rel::WorldSet& worlds, const std::vector<LegState>& legs,
                                                   const LegPolicyConfig& cfg,
                                                   double (*fee_per_unit)(const void* ctx, int leg, double px, double qty),
                                                   const void* ctx);

enum class ResidualAction : std::uint8_t { none, hold, unwind };
[[nodiscard]] ResidualAction decide_residual(double worst_value, const LegPolicyConfig& cfg);

// Unwind orders: each residual leg reversed, limited so the loss on it stays
// within its share of unwind_max_loss (shared by residual quantity).
struct UnwindOrder {
  int leg = 0;
  detect::Dir dir = detect::Dir::sell;  // reverse of the leg
  double qty = 0;
  double limit = 0;
};
[[nodiscard]] std::vector<UnwindOrder> unwind_orders(const std::vector<LegState>& legs, const Split& s,
                                                     const LegPolicyConfig& cfg);

}  // namespace cmb::exec
