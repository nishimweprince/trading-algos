#pragma once

#include <vector>

#include "cmb/model/contract.hpp"
#include "cmb/rel/block.hpp"
#include "cmb/rel/relation.hpp"

namespace cmb::rel {

// Contracts joined by active relations of one layer (union-find), each as a
// block whose worlds are enumerated from the compiled rows (L1, L3, L4).
// Relations of other layers are ignored. Components over `max_members` or with
// too many worlds are returned with empty worlds and a note.
std::vector<Block> build_components(Layer layer, const std::vector<Relation>& relations, int max_members);

}  // namespace cmb::rel
