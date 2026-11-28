#pragma once

#include <cstdint>
#include <string>
#include <string_view>
#include <vector>

#include "cmb/model/contract.hpp"

// Relations between contracts and their compiled form F z ≤ g (PLAN §5, §6).
// Each layer is its own constraint system; relations are never mixed across
// layers, so a bad relation can't make a false guarantee elsewhere.
namespace cmb::rel {

enum class Layer : std::uint8_t { L1, L2, L3a, L3b, L4 };
[[nodiscard]] std::string_view layer_name(Layer layer) noexcept;
inline constexpr int kLayers = 5;

enum class RelType : std::uint8_t {
  at_most_one,  // Σ z ≤ 1 over members
  partition,    // Σ z = 1 (exhaustive and exclusive)
  exclusive,    // pairwise z_a + z_b ≤ 1 (same as at_most_one on 2)
  implies,      // members[0] ⇒ members[1]: z_a ≤ z_b
  equivalent,   // z_a = z_b
  conjunction,  // members[0] = members[1] ∧ members[2]
};
[[nodiscard]] std::string_view rel_type_name(RelType type) noexcept;

enum class Status : std::uint8_t { active, suspended, excised };

struct Relation {
  std::string id;  // stable across rebuilds: layer + type + sorted member keys
  Layer layer = Layer::L1;
  RelType type = RelType::at_most_one;
  std::vector<model::ContractId> members;
  std::vector<std::uint64_t> rules_hashes;  // per member, at admission
  std::string evidence;
  Status status = Status::active;
};

// One row of F z ≤ g over a block's local member indices.
struct Row {
  std::vector<std::pair<int, double>> coef;  // (member index, coefficient)
  double g = 0;
};

// Rows for a relation whose members sit at `index` (same order as members).
void compile(const Relation& relation, const std::vector<int>& index, std::vector<Row>& out);

// A stable id: "L1:partition:P:0xa|P:0xb".
[[nodiscard]] std::string make_id(Layer layer, RelType type, std::vector<model::ContractId> members);

}  // namespace cmb::rel
