#pragma once

#include <map>
#include <string>
#include <vector>

#include "cmb/model/contract.hpp"
#include "cmb/rel/block.hpp"

// Relation admission checks (PLAN §6.8) and rules-hash suspension (§6.1).
namespace cmb::rel {

struct AdmissionResult {
  bool ok = true;
  std::vector<std::string> reasons;
};

// Φ ≠ ∅ and every relation's rows hold on every world of the block.
[[nodiscard]] AdmissionResult check_block(const Block& block);

// A resolved outcome per contract: 0, 1, or 0.5 (voided).
using Resolutions = std::map<model::ContractId, double>;

// Relations violated by settled history. Only relations whose members are all
// resolved are tested; a violation rejects the relation.
[[nodiscard]] std::vector<std::string> historical_violations(const std::vector<Relation>& relations,
                                                             const Resolutions& resolved);

// Suspends every active relation touching a contract whose rules hash changed.
// Returns the ids suspended.
std::vector<std::string> suspend_on_rules_change(std::vector<Relation>& relations,
                                                 const std::map<model::ContractId, std::uint64_t>& current_hashes);

}  // namespace cmb::rel
