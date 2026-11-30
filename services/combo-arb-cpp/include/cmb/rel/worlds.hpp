#pragma once

#include <cstdint>
#include <string>
#include <vector>

#include "cmb/rel/relation.hpp"

// The admissible payoff set Φ of a block: one row per world, one column per
// member. Payoffs are in [0,1] (void worlds pay 0.5 or a rule value), and
// kFree marks a payoff the rules leave open in that world ("last fair price",
// an overflow score bucket). The detector treats kFree conservatively: worst
// case 0 for a long position, 1 for a short one (PLAN §6.7).
namespace cmb::rel {

inline constexpr double kFree = -1.0;

class WorldSet final {
 public:
  WorldSet() = default;
  explicit WorldSet(int members) : n_(members) {}

  [[nodiscard]] int members() const noexcept { return n_; }
  [[nodiscard]] std::size_t size() const noexcept { return n_ == 0 ? 0 : data_.size() / static_cast<std::size_t>(n_); }
  [[nodiscard]] bool empty() const noexcept { return data_.empty(); }
  [[nodiscard]] const double* world(std::size_t w) const noexcept { return data_.data() + w * static_cast<std::size_t>(n_); }
  [[nodiscard]] double at(std::size_t w, int i) const noexcept { return world(w)[i]; }
  void add(const std::vector<double>& payoff);
  // Sorted and de-duplicated, so the cache key and LP rows are canonical.
  void normalize();
  [[nodiscard]] std::uint64_t hash() const noexcept;
  // Every kFree expanded to both 0 and 1 (for brute-force checks). Empty if
  // the expansion would exceed `cap` worlds.
  [[nodiscard]] WorldSet expand_free(std::size_t cap = 1u << 16) const;
  [[nodiscard]] bool has_free() const noexcept;

 private:
  int n_ = 0;
  std::vector<double> data_;
};

// All z ∈ {0,1}^n with F z ≤ g, by DFS with bound pruning. Returns false if
// more than `cap` worlds exist (the block is then skipped, PLAN §7.3).
bool enumerate_rows(int n, const std::vector<Row>& rows, WorldSet& out, std::size_t cap = 1u << 16);

// Whether every world satisfies every row (kFree checked at both ends).
[[nodiscard]] bool rows_hold(const std::vector<Row>& rows, const WorldSet& worlds);

// What a contract pays if its game/event has no result (cancelled, not
// started in time, abandoned without a result), read from its own rules:
//   "resolve 50-50" → 0.5; resolve to "No"/"Under" → 0; "Yes"/"Over" → 1;
//   "resolve to "0-0"" → 1 for the 0-0 exact-score market (`zero_zero`), else 0;
//   Kalshi "fair price", or anything unclear → kFree.
// Every no-result sentence of the rules must agree, or the answer is kFree.
[[nodiscard]] double no_result_value(const std::string& rules, bool zero_zero = false);
// Rules naming any no-result case at all (cancel, postpone, abandon, void).
[[nodiscard]] bool mentions_no_result(const std::string& rules);
// Polymarket BTTS-style: "a result awarded that differs from the score as
// played … 50-50" (the other markets follow the awarded score).
[[nodiscard]] bool awarded_result_50_50(const std::string& rules);
// Kalshi: unresolved markets "settle at the fair price" on cancellation or abandonment.
[[nodiscard]] bool fair_price_settlement(const std::string& rules);

// Kalshi "fair price" settlement taken as coherent across a block's members
// (CMB_KALSHI_FAIR_PRICE=coherent, paper only, 2026-11-30): fair prices that are
// consistent with some distribution over the played outcomes make a no-result
// world a mix of played worlds, so it adds nothing and is left out. Applies only
// where every member settles at a fair price or states nothing (Kalshi-only
// blocks); a member with a definite no-result value keeps the world.
void set_fair_price_coherent(bool on) noexcept;
[[nodiscard]] bool fair_price_coherent() noexcept;

// A void/cancel world from rule text (PLAN §6.7): added if any member's rules
// name a no-result case; each member pays its no_result_value (kFree when its
// rules say nothing usable). Returns whether a world was added.
bool add_void_world(const std::vector<const std::string*>& rules, WorldSet& worlds);

}  // namespace cmb::rel
