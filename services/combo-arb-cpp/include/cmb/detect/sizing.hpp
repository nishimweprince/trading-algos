#pragma once

#include <string>
#include <vector>

#include "cmb/detect/master.hpp"
#include "cmb/model/book.hpp"
#include "cmb/model/contract.hpp"
#include "cmb/model/ledger.hpp"
#include "cmb/rel/worlds.hpp"

// Sizing against full depth (Prop. 3, PLAN §7.5): the legs and directions from
// the master solve, then per-level quantities bounded by ledger-available depth
// and the caps, maximizing the guaranteed profit. Rounded down to whole units,
// minimum sizes enforced, and the guarantee re-checked exactly after rounding.
namespace cmb::detect {

enum class Dir : std::uint8_t { buy, sell };  // sell = short YES (placed as buy NO)

struct Leg {
  int member = 0;
  model::ContractId id;
  std::string token;  // ledger key: Polymarket YES token, else the contract key
  Dir dir = Dir::buy;
  double qty = 0;
  double limit_px = 0;  // the worst level taken (FAK limit)
  double avg_px = 0;
  double fees = 0;
  double capital = 0;   // cash locked: buy a+fee; sell (1−b)+fee
};

struct Sized {
  std::vector<Leg> legs;
  double cash = 0;        // − cost of buys + proceeds of sells, fees included
  double capital = 0;
  double worst_payoff = 0;
  double profit = 0;      // guaranteed: worst_payoff + cash
  double roc = 0;         // profit / capital
  double lock_days = 0;
  double roc_week = 0;    // roc per week of lock
  [[nodiscard]] bool empty() const noexcept { return legs.empty(); }
};

struct Caps {
  double leg_usd = 5;
  double portfolio_usd = 25;
  double capital_left_usd = 250;  // what the venue/layer caps still allow
  int max_levels = 20;
};

struct SizingInput {
  const rel::WorldSet* worlds = nullptr;
  std::vector<const model::Contract*> members;
  std::vector<const model::Book*> books;
  const model::Ledger* ledger = nullptr;
  const Portfolio* direction = nullptr;
  std::int64_t now_unix = 0;
};

[[nodiscard]] std::string ledger_token(const model::Contract& c);

// Exact cost of fixed leg quantities against the books (less the ledger):
// walks levels, Kalshi fees per level fill. Legs whose depth runs out are cut
// to what is available.
[[nodiscard]] Sized evaluate_legs(const SizingInput& in, std::vector<Leg> legs);

[[nodiscard]] Sized size_portfolio(const SizingInput& in, const Caps& caps);

}  // namespace cmb::detect
