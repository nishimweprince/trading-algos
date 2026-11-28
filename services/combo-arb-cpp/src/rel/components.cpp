#include "cmb/rel/components.hpp"

#include <algorithm>
#include <map>
#include <numeric>

namespace cmb::rel {

std::vector<Block> build_components(Layer layer, const std::vector<Relation>& relations, int max_members) {
  std::map<model::ContractId, int> index;
  std::vector<model::ContractId> ids;
  for (const auto& r : relations) {
    if (r.layer != layer || r.status != Status::active) continue;
    for (const auto& m : r.members)
      if (index.emplace(m, static_cast<int>(ids.size())).second) ids.push_back(m);
  }
  std::vector<int> parent(ids.size());
  std::iota(parent.begin(), parent.end(), 0);
  auto find = [&](int x) {
    auto at = [&](int i) -> int& { return parent[static_cast<std::size_t>(i)]; };
    while (at(x) != x) {
      at(x) = at(at(x));  // path halving
      x = at(x);
    }
    return x;
  };
  for (const auto& r : relations) {
    if (r.layer != layer || r.status != Status::active || r.members.empty()) continue;
    const int a = find(index[r.members[0]]);
    for (const auto& m : r.members) parent[static_cast<std::size_t>(find(index[m]))] = a;
  }
  std::map<int, Block> by_root;
  for (std::size_t i = 0; i < ids.size(); ++i) by_root[find(static_cast<int>(i))].members.push_back(ids[i]);
  for (const auto& r : relations) {
    if (r.layer != layer || r.status != Status::active || r.members.empty()) continue;
    by_root[find(index[r.members[0]])].relations.push_back(r);
  }
  std::vector<Block> out;
  for (auto& [root, b] : by_root) {
    std::sort(b.members.begin(), b.members.end());
    b.layer = layer;
    b.id = std::string(layer_name(layer)) + ":" + b.members.front().str();
    if (static_cast<int>(b.members.size()) > max_members) {
      b.worlds = WorldSet(static_cast<int>(b.members.size()));
      b.notes.push_back("over member cap");
      out.push_back(std::move(b));
      continue;
    }
    std::map<model::ContractId, int> local;
    for (std::size_t i = 0; i < b.members.size(); ++i) local[b.members[i]] = static_cast<int>(i);
    std::vector<Row> rows;
    for (const auto& r : b.relations) {
      std::vector<int> ix;
      for (const auto& m : r.members) ix.push_back(local[m]);
      compile(r, ix, rows);
    }
    if (!enumerate_rows(static_cast<int>(b.members.size()), rows, b.worlds)) b.notes.push_back("over world cap");
    out.push_back(std::move(b));
  }
  return out;
}

}  // namespace cmb::rel
