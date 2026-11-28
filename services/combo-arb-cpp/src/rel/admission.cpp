#include "cmb/rel/admission.hpp"

#include <map>

namespace cmb::rel {

namespace {
// Rows of the relation over its own members (local indices 0..k-1).
std::vector<Row> own_rows(const Relation& r) {
  std::vector<int> ix(r.members.size());
  for (std::size_t i = 0; i < ix.size(); ++i) ix[i] = static_cast<int>(i);
  std::vector<Row> rows;
  compile(r, ix, rows);
  return rows;
}
}  // namespace

AdmissionResult check_block(const Block& b) {
  AdmissionResult out;
  if (b.worlds.empty()) {
    out.ok = false;
    out.reasons.push_back("no admissible world (contradiction or cap)");
    return out;
  }
  std::map<model::ContractId, int> local;
  for (std::size_t i = 0; i < b.members.size(); ++i) local[b.members[i]] = static_cast<int>(i);
  for (const auto& r : b.relations) {
    if (r.status != Status::active) continue;
    std::vector<int> ix;
    for (const auto& m : r.members) {
      const auto it = local.find(m);
      if (it == local.end()) {
        out.ok = false;
        out.reasons.push_back(r.id + ": member outside block");
        ix.clear();
        break;
      }
      ix.push_back(it->second);
    }
    if (ix.empty()) continue;
    std::vector<Row> rows;
    compile(r, ix, rows);
    // A void world pays 0.5 or kFree, where an L1 partition can't hold; the
    // relation is checked on the settled (non-void) worlds only.
    WorldSet settled(b.worlds.members());
    for (std::size_t w = 0; w < b.worlds.size(); ++w) {
      bool binary = true;
      for (int i = 0; i < b.worlds.members(); ++i) {
        const double v = b.worlds.at(w, i);
        binary = binary && (v == 0.0 || v == 1.0);
      }
      if (binary) settled.add(std::vector<double>(b.worlds.world(w), b.worlds.world(w) + b.worlds.members()));
    }
    if (!rows_hold(rows, settled)) {
      out.ok = false;
      out.reasons.push_back(r.id + ": fails on an admissible world");
    }
  }
  return out;
}

std::vector<std::string> historical_violations(const std::vector<Relation>& relations, const Resolutions& resolved) {
  std::vector<std::string> out;
  for (const auto& r : relations) {
    std::vector<double> z;
    for (const auto& m : r.members) {
      const auto it = resolved.find(m);
      if (it == resolved.end()) break;
      z.push_back(it->second);
    }
    if (z.size() != r.members.size()) continue;
    bool voided = false;
    for (const double v : z) voided = voided || (v != 0.0 && v != 1.0);
    if (voided) continue;  // void settlements are checked against void worlds, not rows
    WorldSet w(static_cast<int>(z.size()));
    w.add(z);
    if (!rows_hold(own_rows(r), w)) out.push_back(r.id);
  }
  return out;
}

std::vector<std::string> suspend_on_rules_change(std::vector<Relation>& relations,
                                                 const std::map<model::ContractId, std::uint64_t>& current) {
  std::vector<std::string> out;
  for (auto& r : relations) {
    if (r.status != Status::active || r.rules_hashes.size() != r.members.size()) continue;
    for (std::size_t i = 0; i < r.members.size(); ++i) {
      const auto it = current.find(r.members[i]);
      if (it != current.end() && it->second != r.rules_hashes[i]) {
        r.status = Status::suspended;
        out.push_back(r.id);
        break;
      }
    }
  }
  return out;
}

}  // namespace cmb::rel
