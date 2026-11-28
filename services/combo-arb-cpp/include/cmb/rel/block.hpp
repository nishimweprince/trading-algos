#pragma once

#include <string>
#include <vector>

#include "cmb/model/contract.hpp"
#include "cmb/rel/relation.hpp"
#include "cmb/rel/worlds.hpp"

// A component's detection unit (PLAN §5): its members, the relations in force
// and the admissible worlds. L1 groups are marked as baskets so the detector
// can use the closed form.
namespace cmb::rel {

struct Block {
  std::string id;
  Layer layer = Layer::L1;
  std::vector<model::ContractId> members;
  std::vector<Relation> relations;
  WorldSet worlds;
  bool basket = false;      // L1 group: closed form, exempt from the leg cap
  bool exhaustive = false;  // basket is a partition (buy side licensed)
  bool cross_venue = false; // L4: act only on portfolios with legs on both venues
  std::vector<std::string> notes;  // exclusions and downgrades, for the catalog report
};

}  // namespace cmb::rel
