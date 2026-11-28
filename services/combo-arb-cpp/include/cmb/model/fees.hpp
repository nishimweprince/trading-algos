#pragma once

#include <cmath>

#include "cmb/model/contract.hpp"

// Taker fees (PLAN §7.4). Every price the detector sees is fee-adjusted.
namespace cmb::model {

// Polymarket: fee per share r·(p(1−p))^e (Gamma feeSchedule; e = 1 on every
// market seen 2026-11-28, which is the paper's r·p·(1−p)).
[[nodiscard]] inline double poly_fee_per_share(double rate, double p, double exponent = 1.0) noexcept {
  const double x = p * (1.0 - p);
  return rate * (exponent == 1.0 ? x : std::pow(x, exponent));
}

// Kalshi: ceil-to-cent of mult·C·P·(1−P) per order, C contracts at price P.
[[nodiscard]] inline double kalshi_order_fee(double mult, double contracts, double p) noexcept {
  const double cents = mult * contracts * p * (1.0 - p) * 100.0;
  return std::ceil(cents - 1e-9) / 100.0;
}

// Fee per unit for an order of `qty` at `p` on this contract.
[[nodiscard]] inline double fee_per_unit(const Contract& c, double p, double qty) noexcept {
  if (qty <= 0) return 0;
  if (c.id.venue == Venue::P) return poly_fee_per_share(c.fee_rate, p, c.fee_exponent);
  return kalshi_order_fee(c.kalshi_fee_mult, qty, p) / qty;
}

// Buying YES at ask a costs a + fee; selling YES at bid b yields b − fee.
[[nodiscard]] inline double buy_cost(const Contract& c, double ask, double qty) noexcept {
  return ask + fee_per_unit(c, ask, qty);
}
[[nodiscard]] inline double sell_proceeds(const Contract& c, double bid, double qty) noexcept {
  return bid - fee_per_unit(c, bid, qty);
}

// Detection at best quotes uses a nominal size for Kalshi's per-order rounding.
inline constexpr double kKalshiNominal = 10.0;
[[nodiscard]] inline double nominal_qty(const Contract& c) noexcept {
  return c.id.venue == Venue::K ? kKalshiNominal : 1.0;
}

}  // namespace cmb::model
