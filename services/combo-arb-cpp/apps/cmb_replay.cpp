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
  std::ifstream in(in_path);
  if (!in) {
    std::cerr << "cannot read " << in_path << '\n';
    return 2;
  }
  try {
    cmb::exec::PaperReplay replay(cfg, &journal);
    if (!replay.run(in, error)) {
      std::cerr << error << '\n';
      return 1;
    }
    std::cout << replay.summary_json() << '\n';
  } catch (const std::exception& e) {
    std::cerr << e.what() << '\n';
    return 2;
  }
  return 0;
}
