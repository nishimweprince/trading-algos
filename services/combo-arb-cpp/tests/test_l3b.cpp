#include <filesystem>
#include <fstream>

#include "check.hpp"
#include "cmb/rel/admission.hpp"
#include "cmb/rel/l3_llm_load.hpp"

using namespace cmb;
using namespace cmb::rel;
using cmb::test::require;
using cmb::test::require_eq;

CMB_TEST(l3b_loader_checks_hashes) {
  model::Contract a, b, c;
  a.id = {model::Venue::P, "a"};
  b.id = {model::Venue::P, "b"};
  c.id = {model::Venue::K, "KX"};
  for (auto* x : {&a, &b, &c}) {
    x->rules = "rules of " + x->id.key;
    x->rules_hash = model::fnv1a64(x->rules);
  }
  const auto path = (std::filesystem::temp_directory_path() / "cmb-l3b.jsonl").string();
  {
    std::ofstream f(path);
    auto line = [&](const char* type, const model::Contract& x, const model::Contract& y, std::uint64_t hy) {
      f << "{\"layer\":\"L3b\",\"type\":\"" << type << "\",\"members\":[[\"" << model::venue_char(x.id.venue) << "\",\""
        << x.id.key << "\"],[\"" << model::venue_char(y.id.venue) << "\",\"" << y.id.key << "\"]],\"rules_hashes\":[\""
        << x.rules_hash << "\",\"" << hy << "\"]}\n";
    };
    line("implies", a, b, b.rules_hash);    // good
    line("exclusive", a, c, c.rules_hash);  // good, cross-venue pair in one L3b block
    line("implies", b, c, 12345);           // rules changed since the audit
    f << "{\"type\":\"implies\",\"members\":[[\"P\",\"gone\"],[\"P\",\"a\"]],\"rules_hashes\":[\"1\",\"2\"]}\n";
    f << "{\"type\":\"maybe\",\"members\":[],\"rules_hashes\":[]}\n";
  }
  L3bReport rep;
  const auto blocks = build_l3b(path, {a, b, c}, &rep);
  require_eq(rep.loaded, std::size_t{2}, "two kept");
  require_eq(rep.rules_changed, std::size_t{1}, "hash mismatch dropped");
  require_eq(rep.missing, std::size_t{1}, "missing member dropped");
  require_eq(rep.bad, std::size_t{1}, "unknown type dropped");
  require_eq(blocks.size(), std::size_t{1}, "one component");
  require(blocks[0].layer == Layer::L3b && blocks[0].members.size() == 3, "its own layer");
  require(check_block(blocks[0]).ok, "admissible");
  require(build_l3b("/nonexistent", {a}).empty(), "no file: layer off");
}
