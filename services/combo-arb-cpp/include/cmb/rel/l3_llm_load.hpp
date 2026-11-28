#pragma once

#include <string>
#include <vector>

#include "cmb/model/contract.hpp"
#include "cmb/rel/block.hpp"

// L3b: relations found offline by tools/relations_llm (PLAN §6.6), loaded as a
// layer of their own: never merged with L1–L3a, with their own switch (the
// layer list / CMB_L3B_FILE unset). A relation whose members are missing, or
// whose rules hash no longer matches the live catalog, is dropped (§6.1).
namespace cmb::rel {

struct L3bReport {
  std::size_t loaded = 0, missing = 0, rules_changed = 0, bad = 0;
};

std::vector<Relation> load_l3b(const std::string& path, const std::vector<model::Contract>& catalog,
                               L3bReport* report = nullptr);
std::vector<Block> build_l3b(const std::string& path, const std::vector<model::Contract>& catalog,
                             L3bReport* report = nullptr, int max_members = 16);

}  // namespace cmb::rel
