#include "cmb/rel/relation.hpp"

#include <algorithm>

namespace cmb::rel {

std::string_view layer_name(Layer layer) noexcept {
  switch (layer) {
    case Layer::L1: return "L1";
    case Layer::L2: return "L2";
    case Layer::L3a: return "L3a";
    case Layer::L3b: return "L3b";
    case Layer::L4: return "L4";
  }
  return "?";
}

std::string_view rel_type_name(RelType type) noexcept {
  switch (type) {
    case RelType::at_most_one: return "at_most_one";
    case RelType::partition: return "partition";
    case RelType::exclusive: return "exclusive";
    case RelType::implies: return "implies";
    case RelType::equivalent: return "equivalent";
    case RelType::conjunction: return "conjunction";
  }
  return "?";
}

void compile(const Relation& r, const std::vector<int>& ix, std::vector<Row>& out) {
  auto sum_row = [&](double sign, double g) {
    Row row;
    for (const int i : ix) row.coef.emplace_back(i, sign);
    row.g = g;
    out.push_back(std::move(row));
  };
  switch (r.type) {
    case RelType::at_most_one:
    case RelType::exclusive: sum_row(1.0, 1.0); break;
    case RelType::partition:
      sum_row(1.0, 1.0);
      sum_row(-1.0, -1.0);
      break;
    case RelType::implies: out.push_back({{{ix[0], 1.0}, {ix[1], -1.0}}, 0.0}); break;
    case RelType::equivalent:
      out.push_back({{{ix[0], 1.0}, {ix[1], -1.0}}, 0.0});
      out.push_back({{{ix[1], 1.0}, {ix[0], -1.0}}, 0.0});
      break;
    case RelType::conjunction:
      out.push_back({{{ix[0], 1.0}, {ix[1], -1.0}}, 0.0});
      out.push_back({{{ix[0], 1.0}, {ix[2], -1.0}}, 0.0});
      out.push_back({{{ix[1], 1.0}, {ix[2], 1.0}, {ix[0], -1.0}}, 1.0});
      break;
  }
}

std::string make_id(Layer layer, RelType type, std::vector<model::ContractId> members) {
  // Implication and conjunction are directional: keep their order.
  if (type != RelType::implies && type != RelType::conjunction) std::sort(members.begin(), members.end());
  std::string id(layer_name(layer));
  id += ':';
  id += rel_type_name(type);
  id += ':';
  for (std::size_t i = 0; i < members.size(); ++i) {
    if (i) id += '|';
    id += members[i].str();
  }
  return id;
}

}  // namespace cmb::rel
