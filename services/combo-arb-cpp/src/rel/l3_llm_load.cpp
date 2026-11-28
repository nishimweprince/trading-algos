#include "cmb/rel/l3_llm_load.hpp"

#include <fstream>
#include <map>

#include "cmb/common/json.hpp"
#include "cmb/rel/components.hpp"

namespace cmb::rel {

std::vector<Relation> load_l3b(const std::string& path, const std::vector<model::Contract>& catalog, L3bReport* rep) {
  std::vector<Relation> out;
  std::ifstream in(path);
  if (!in) return out;
  std::map<model::ContractId, const model::Contract*> by_id;
  for (const auto& c : catalog) by_id[c.id] = &c;
  std::string line;
  while (std::getline(in, line)) {
    if (line.empty()) continue;
    json::Document d;
    if (!d.parse(line)) {
      if (rep) ++rep->bad;
      continue;
    }
    const auto r = d.root();
    Relation rel;
    rel.layer = Layer::L3b;
    const auto type = r["type"].raw();
    if (type == "implies") rel.type = RelType::implies;
    else if (type == "exclusive") rel.type = RelType::exclusive;
    else if (type == "equivalent") rel.type = RelType::equivalent;
    else {
      if (rep) ++rep->bad;
      continue;
    }
    bool ok = r["members"].size() == 2 && r["rules_hashes"].size() == 2;
    for (std::size_t i = 0; ok && i < 2; ++i) {
      const auto m = r["members"].at(i);
      const model::ContractId id{m.at(0).raw() == "K" ? model::Venue::K : model::Venue::P, m.at(1).string()};
      const auto it = by_id.find(id);
      if (it == by_id.end()) {
        if (rep) ++rep->missing;
        ok = false;
        break;
      }
      const auto want = std::stoull(r["rules_hashes"].at(i).string());
      if (it->second->rules_hash != want) {
        if (rep) ++rep->rules_changed;  // re-audit before it comes back (§6.1)
        ok = false;
        break;
      }
      rel.members.push_back(id);
      rel.rules_hashes.push_back(want);
    }
    if (!ok) continue;
    rel.id = make_id(Layer::L3b, rel.type, rel.members);
    rel.evidence = "llm dual audit";
    out.push_back(std::move(rel));
    if (rep) ++rep->loaded;
  }
  return out;
}

std::vector<Block> build_l3b(const std::string& path, const std::vector<model::Contract>& catalog, L3bReport* rep,
                             int max_members) {
  auto blocks = build_components(Layer::L3b, load_l3b(path, catalog, rep), max_members);
  std::map<model::ContractId, const model::Contract*> by_id;
  for (const auto& c : catalog) by_id[c.id] = &c;
  for (auto& b : blocks) {
    if (b.worlds.empty()) continue;
    std::vector<const std::string*> rules;
    for (const auto& m : b.members) rules.push_back(&by_id.at(m)->rules);
    if (add_void_world(rules, b.worlds)) b.notes.push_back("void world");
  }
  return blocks;
}

}  // namespace cmb::rel
