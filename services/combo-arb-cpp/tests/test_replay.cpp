#include <filesystem>
#include <fstream>
#include <sstream>

#include "check.hpp"
#include "cmb/exec/executor.hpp"
#include "cmb/io/journal.hpp"
#include "cmb/io/replay.hpp"
#include "cmb/io/catalog_store.hpp"

using namespace cmb;
using cmb::test::require;
using cmb::test::require_eq;

namespace {
std::string run_replay(const std::string& out_path) {
  io::Journal journal;
  std::string error;
  require(journal.open_file(out_path, error), error);
  io::Replay replay(detect::DetectorConfig{}, &journal);
  std::istringstream in(cmb::test::read_fixture("replay_small.jsonl"));
  require(replay.run(in, error), error);
  require_eq(replay.detector().stats().windows, std::uint64_t{2}, "two windows");
  require_eq(replay.detector().stats().acts, std::uint64_t{2}, "both acted");
  journal.flush(true);
  std::ifstream f(out_path);
  std::stringstream text;
  text << f.rdbuf();
  return text.str();
}
}  // namespace

CMB_TEST(replay_is_deterministic) {
  const std::string a = run_replay("/tmp/cmb-replay-a.jsonl");
  const std::string b = run_replay("/tmp/cmb-replay-b.jsonl");
  require(!a.empty(), "journal written");
  require(a == b, "byte-identical journals");
  require(a.find("\"ev\":\"window_act\",\"layer\":\"L2\"") != std::string::npos, "L2 implication acted");
  require(a.find("\"ev\":\"window_act\",\"layer\":\"L1\"") != std::string::npos, "L1 basket acted");
  require(a.find("\"reason\":\"book invalid or stale\"") != std::string::npos, "reported-best mismatch closed it");
}

CMB_TEST(replay_rejects_bad_lines) {
  io::Replay replay(detect::DetectorConfig{}, nullptr);
  std::string error;
  std::istringstream in("{\"type\":\"book\",\"venue\":\"X\",\"key\":\"a\"}\n");
  require(!replay.run(in, error) && error.find("line 1") != std::string::npos, "bad venue reported with line");
  std::istringstream junk("not json\n");
  require(!replay.run(junk, error), "bad json");
}

CMB_TEST(config_env_file) {
  const std::string path = "/tmp/cmb-config-test.env";
  {
    std::ofstream f(path);
    f << "# comment\nCMB_MIN_EDGE_USD=0.5\nexport CMB_MODE_L1_P=\"paper\"\nCMB_BRUTE_CHECK=yes\n";
  }
  Config c;
  std::string error;
  require(c.load_file(path, error), error);
  require(c.num("CMB_MIN_EDGE_USD", 0) == 0.5, "number");
  require_eq(c.str("CMB_MODE_L1_P"), std::string("paper"), "quoted, exported");
  require(c.flag("CMB_BRUTE_CHECK", false), "flag");
  require(io::detector_config(c).act.min_edge_usd == 0.5, "detector config reads it");
  {
    std::ofstream f(path);
    f << "A=/var/lib/x          # inline comment\nB=\"quoted # kept\"  # comment\nC=   # only a comment\n";
  }
  Config d;
  require(d.load_file(path, error), error);
  require_eq(d.str("A"), std::string("/var/lib/x"), "inline comment stripped");
  require_eq(d.str("B"), std::string("quoted # kept"), "quoted value keeps #");
  require_eq(d.str("C", "default"), std::string(""), "comment-only value is empty");
  // The shipped example files load with their inline comments.
  Config ex;
  require(ex.load_file(cmb::test::fixtures_dir() + "/../../config/cmb-poly.example.env", error), error);
  require_eq(ex.str("CMB_VENUES"), std::string("P"), "example CMB_VENUES (P alone until the L4 step)");
  require_eq(ex.integer("CMB_STATUS_PORT", 0), 8096LL, "example status port");
  exec::Modes modes;
  require(exec::load_modes(ex, modes, error), "example modes all paper: " + error);
}

CMB_TEST(journal_untimed_records_lead_the_first_day_file) {
  // A build's catalog_block records carry t 0. They must not open a 1970 file, and they must lead
  // the first day's file so a daily journal reads in the same order as a single-file replay.
  namespace fs = std::filesystem;
  const std::string dir = fs::temp_directory_path().string() + "/cmb-journal-untimed";
  fs::remove_all(dir);
  fs::create_directories(dir);
  {
    io::Journal j;
    std::string error;
    require(j.open_daily(dir, "cmb-P", error), error);
    j.write(io::Record(0, "catalog_block").str("id", "b1"), 0);
    j.write(io::Record(0, "catalog_block").str("id", "b2"), 0);
    j.write(io::Record(1795896000LL * 1000000000LL, "window_act").str("id", "w1"), 1795896000LL * 1000000000LL);  // 2026-11-28 20:00 UTC
    j.write(io::Record(0, "catalog_block").str("id", "b3"), 0);                            // a rebuild: same file
  }
  std::vector<std::string> files;
  for (const auto& e : fs::directory_iterator(dir)) files.push_back(e.path().filename().string());
  require_eq(files.size(), std::size_t{1}, "one file");
  require_eq(files[0], std::string("cmb-P-20261128.jsonl"), "the first event's day, not 1970");
  std::string s;
  io::read_file(dir + "/" + files[0], s);
  const auto b1 = s.find("b1"), b2 = s.find("b2"), w1 = s.find("w1"), b3 = s.find("b3");
  require(b1 < b2 && b2 < w1 && w1 < b3 && b3 != std::string::npos, "held records lead, in order");
}
