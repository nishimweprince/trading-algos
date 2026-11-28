#pragma once

#include <set>
#include <string>
#include <vector>

#include "cmb/model/contract.hpp"
#include "cmb/rel/block.hpp"

// L1: venue-asserted groups (PLAN §6.2).
//  - Polymarket negRisk groups: at most one YES always. Exhaustive (Σz = 1) only
//    with a rule-text proof that exactly one member resolves YES, or an entry
//    in the reviewed allow-list; never when the group has a negRiskOther
//    placeholder (its meaning moves as members are added) or "none of the
//    above"-style wording.
//  - Kalshi mutually exclusive events: at most one YES. Exhaustive only when
//    the strike buckets cover the whole line, with open ends at both sides.
namespace cmb::rel {

enum class Exhaustive : std::uint8_t { no, rules, allow_list, strike_cover };

struct GroupVerdict {
  Exhaustive exhaustive = Exhaustive::no;
  std::string reason;
};

// Rule-text classifier for one Polymarket negRisk group (all its members).
[[nodiscard]] GroupVerdict classify_poly_group(const std::vector<const model::Contract*>& members,
                                               const std::set<std::string>& allow_list);
// Strike-cover check for one Kalshi mutually exclusive event.
[[nodiscard]] GroupVerdict classify_kalshi_event(const std::vector<const model::Contract*>& members);

// One basket block per group with ≥ 2 members. Worlds: each member alone
// (plus "none" unless exhaustive), plus a void world when rules allow it.
std::vector<Block> build_l1(const std::vector<model::Contract>& contracts, const std::set<std::string>& allow_list);

}  // namespace cmb::rel
