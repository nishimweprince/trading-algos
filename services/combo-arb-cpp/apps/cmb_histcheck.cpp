// cmb_histcheck: the historical check of relation blocks (PLAN §6.8, M2).
// Builds blocks from a catalog of SETTLED markets exactly as the live apps do,
// then checks that each block's settled outcome vector is one of its worlds
// (a kFree payoff matches any value). A block whose outcome is not a world
// holds a false relation.
//
//   cmb_histcheck --catalog settled.jsonl --results results.jsonl --layers L2,L3a [--env cmb.env]
//
// results.jsonl: one {"id":"K:TICKER","value":0|0.5|1|…} per settled market.
// Values outside {0, 0.5, 1} are fair-price settlements (a cancelled game) and
// are reported apart: under CMB_KALSHI_FAIR_PRICE=coherent no world holds them.
#include <cmath>
#include <iostream>
#include <map>
#include <string>

#include "cmb/common/config.hpp"
#include "cmb/common/json.hpp"
#include "cmb/exec/paper_replay.hpp"
#include "cmb/io/catalog_store.hpp"
#include "cmb/io/replay.hpp"

using namespace cmb;

int main(int argc, char** argv) {
  std::string catalog, results, layers = "L1,L2,L3a", env;
  int show = 20;
  for (int i = 1; i + 1 < argc; i += 2) {
    const std::string a = argv[i];
    if (a == "--catalog") catalog = argv[i + 1];
    else if (a == "--results") results = argv[i + 1];
    else if (a == "--layers") layers = argv[i + 1];
    else if (a == "--env") env = argv[i + 1];
    else if (a == "--show") show = std::stoi(argv[i + 1]);
  }
  if (catalog.empty() || results.empty()) {
    std::cerr << "usage: cmb_histcheck --catalog settled.jsonl --results results.jsonl [--layers L2,L3a] [--env f]\n";
    return 2;
  }
  Config cfg;
  std::string error;
  if (!env.empty() && !cfg.load_file(env, error)) {
    std::cerr << error << '\n';
    return 2;
  }
  // Sets the fair-price model from the env, as the live apps do.
  exec::PaperReplay settings(cfg, nullptr);
  std::vector<model::Contract> cs;
  if (!io::load_catalog(catalog, cs, error)) {
    std::cerr << error << '\n';
    return 2;
  }
  std::map<std::string, double> value;
  const bool ok = io::for_each_line(results, [&](const std::string& line) {
    json::Document d;
    double v = 0;
    if (d.parse(line) && d.root()["value"].number(v)) value[d.root()["id"].string()] = v;
    return true;
  }, error);
  if (!ok) {
    std::cerr << error << '\n';
    return 2;
  }
  rel::TeamAliases aliases;
  const auto blocks = io::Replay::build_blocks(cs, aliases, layers, "");
  std::map<std::string, int> checked, violated, fair, incomplete;
  int shown = 0;
  for (const auto& b : blocks) {
    const std::string L = rel::layer_name(b.layer);
    if (b.members.size() < 2 || b.worlds.empty()) continue;
    std::vector<double> z;
    bool all = true, fair_price = false;
    for (const auto& m : b.members) {
      const auto it = value.find(m.str());
      if (it == value.end()) {
        all = false;
        break;
      }
      const double v = it->second;
      if (!(v == 0.0 || v == 1.0 || v == 0.5)) fair_price = true;
      z.push_back(v);
    }
    if (!all) {
      ++incomplete[L];
      continue;
    }
    if (fair_price) {
      ++fair[L];
      continue;
    }
    ++checked[L];
    bool found = false;
    for (std::size_t w = 0; w < b.worlds.size() && !found; ++w) {
      bool match = true;
      for (std::size_t i = 0; i < z.size() && match; ++i) {
        const double x = b.worlds.at(w, static_cast<int>(i));
        match = x == rel::kFree || std::fabs(x - z[i]) < 1e-9;
      }
      found = match;
    }
    if (found) continue;
    ++violated[L];
    if (shown++ < show) {
      std::cout << "VIOLATION " << b.id << " (" << b.members.size() << " members, " << b.worlds.size() << " worlds)\n";
      for (std::size_t i = 0; i < z.size(); ++i) {
        const auto* c = [&]() -> const model::Contract* {
          for (const auto& x : cs)
            if (x.id == b.members[i]) return &x;
          return nullptr;
        }();
        std::cout << "  " << b.members[i].key << " = " << z[i] << "  " << (c ? c->group_item : "") << '\n';
      }
    }
  }
  std::cout << "layer checked violated fair_price_settled incomplete\n";
  for (const auto& L : {"L1", "L2", "L3a", "L3b", "L4"})
    if (checked.count(L) || incomplete.count(L) || fair.count(L))
      std::cout << L << ' ' << checked[L] << ' ' << violated[L] << ' ' << fair[L] << ' ' << incomplete[L] << '\n';
  int total = 0;
  for (const auto& [L, n] : violated) total += n;
  return total == 0 ? 0 : 1;
}
