// cmb_replay: a recording through the detector and the paper executor
// (instant, delayed, delayed-50), journal out. Deterministic: the same input gives a byte-identical
// journal.
//
//   cmb_replay --in rec.jsonl --journal out.jsonl [--env cmb.env]
#include <cstdio>
#include <fstream>
#include <iostream>
#include <string>

#include "cmb/common/config.hpp"
#include "cmb/exec/paper_replay.hpp"
#include "cmb/io/catalog_store.hpp"
#include "cmb/io/replay.hpp"
#include <stdexcept>

int main(int argc, char** argv) {
  std::string in_path, journal_path, env_path;
  for (int i = 1; i + 1 < argc; i += 2) {
    const std::string a = argv[i];
    if (a == "--in") in_path = argv[i + 1];
    else if (a == "--journal") journal_path = argv[i + 1];
    else if (a == "--env") env_path = argv[i + 1];
  }
  if (in_path.empty() || journal_path.empty()) {
    std::cerr << "usage: cmb_replay --in rec.jsonl --journal out.jsonl [--env cmb.env]\n";
    return 2;
  }
  cmb::Config cfg;
  std::string error;
  if (!env_path.empty() && !cfg.load_file(env_path, error)) {
    std::cerr << error << '\n';
    return 2;
  }
  cmb::io::Journal journal;
  if (!journal.open_file(journal_path, error)) {
    std::cerr << error << '\n';
    return 2;
  }
  try {
    cmb::exec::PaperReplay replay(cfg, &journal);
    if (const auto aliases = cfg.str("CMB_TEAM_ALIASES"); !aliases.empty()) {
      cmb::rel::TeamAliases al;
      if (!cmb::rel::load_team_aliases(aliases, al, error)) std::cerr << error << '\n';
      replay.set_team_aliases(std::move(al));
    }
    // Plain or gzip (the recorder's hourly files) input.
    std::size_t n = 0;
    std::string step_error;
    const bool ok = cmb::io::for_each_line(in_path, [&](const std::string& line) {
      ++n;
      if (line.empty()) return true;
      if (!replay.step(line, step_error)) {
        step_error = "line " + std::to_string(n) + ": " + step_error;
        return false;
      }
      return true;
    }, error);
    if (!ok) {
      std::cerr << (step_error.empty() ? error : step_error) << '\n';
      return 1;
    }
    replay.finish();
    std::cout << replay.summary_json() << '\n';
  } catch (const std::exception& e) {
    std::cerr << e.what() << '\n';
    return 2;
  }
  return 0;
}
