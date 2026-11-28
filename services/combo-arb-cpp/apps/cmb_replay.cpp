// cmb_replay: a recording through the detector (and, from M5, the paper
// executor), journal out. Deterministic: the same input gives a byte-identical
// journal.
//
//   cmb_replay --in rec.jsonl --journal out.jsonl [--env cmb.env]
#include <cstdio>
#include <fstream>
#include <iostream>
#include <string>

#include "cmb/common/config.hpp"
#include "cmb/io/replay.hpp"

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
  cmb::io::Replay replay(cmb::io::detector_config(cfg), &journal);
  if (!replay.run(in, error)) {
    std::cerr << error << '\n';
    return 1;
  }
  const auto& st = replay.detector().stats();
  const auto& lat = replay.latency();
  std::printf("{\"blocks\":%zu,\"evaluations\":%llu,\"cache_hits\":%llu,\"windows\":%llu,\"acts\":%llu,"
              "\"eval_us_p50\":%.1f,\"eval_us_p99\":%.1f,\"eval_us_max\":%.1f}\n",
              replay.detector().blocks().size(), static_cast<unsigned long long>(st.evaluations),
              static_cast<unsigned long long>(st.cache_hits), static_cast<unsigned long long>(st.windows),
              static_cast<unsigned long long>(st.acts), lat.percentile_us(0.5), lat.percentile_us(0.99), lat.max_us());
  return 0;
}
