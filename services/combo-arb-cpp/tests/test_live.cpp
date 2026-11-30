#include <algorithm>
#include <filesystem>
#include <fstream>
#include <sstream>

#include "check.hpp"
#include "cmb/app/live.hpp"
#include "cmb/io/catalog_store.hpp"

using namespace cmb;
using cmb::test::require;
using cmb::test::require_eq;

namespace fs = std::filesystem;

namespace {
std::string fresh_dir(const std::string& name) {
  const auto p = fs::temp_directory_path() / name;
  fs::remove_all(p);
  fs::create_directories(p / "catalog");
  return p.string();
}
std::string slurp_dir(const std::string& dir) {
  std::vector<std::string> files;
  for (const auto& e : fs::directory_iterator(dir)) files.push_back(e.path().string());
  std::sort(files.begin(), files.end());
  std::string all;
  for (const auto& f : files) {
    std::string s;
    io::read_file(f, s);
    all += s;
  }
  return all;
}
// Polymarket market-channel frames in the captured format.
std::string book(const std::string& token, double bid, double ask, std::int64_t ms) {
  std::ostringstream o;
  o << R"({"event_type":"book","market":"m","asset_id":")" << token << R"(","timestamp":")" << ms
    << R"(","bids":[{"price":")" << bid << R"(","size":"200"}],"asks":[{"price":")" << ask << R"(","size":"200"}]})";
  return o.str();
}
std::string price_change(const std::string& token, const char* side, double px, double size, double bb, double ba,
                         std::int64_t ms) {
  std::ostringstream o;
  o << R"({"event_type":"price_change","market":"m","timestamp":")" << ms << R"(","price_changes":[{"asset_id":")" << token
    << R"(","price":")" << px << R"(","size":")" << size << R"(","side":")" << side << R"(","best_bid":")" << bb
    << R"(","best_ask":")" << ba << R"("}]})";
  return o.str();
}
}  // namespace

// The paper parity check (PLAN §8.4, M3): the live loop's journal and a replay
// of its own recording are byte-identical.
CMB_TEST(live_recording_replays_identically) {
  const std::string dir = fresh_dir("cmb-live-parity");
  // The catalog: the replay fixture's markets (tokens t-g0…), as a catalog file.
  std::string fixture = cmb::test::read_fixture("replay_small.jsonl");
  const std::string gamma = fixture.substr(0, fixture.find('\n'));
  {
    std::ofstream f(dir + "/catalog/current-poly.jsonl");
    f << gamma << "\n";
  }
  Config cfg;
  cfg.set("CMB_VENUES", "P");
  cfg.set("CMB_LAYERS", "L1,L2,L3a");
  cfg.set("CMB_STATE_DIR", dir);
  cfg.set("CMB_FEEDS", "off");
  cfg.set("CMB_HOLD_P_MS", "210");
  std::string error;
  {
    app::LiveApp live(cfg);
    require(live.start(error), error);
    require(live.engine().detector().blocks().size() >= 2, "blocks from the catalog file");
    const std::int64_t t0 = 1'795'867'200'000LL;  // ms
    const std::int64_t S = 1'000'000'000;
    for (int k = 0; k < 3; ++k) live.inject_poly(book("t-g" + std::to_string(k), 0.30, 0.33, t0), t0 * 1'000'000);
    // The award group's bids rise above 1 in three updates (each with the venue's best).
    live.inject_poly(price_change("t-g0", "BUY", 0.38, 100, 0.38, 0.40, t0 + 4000), (t0 + 4000) * 1'000'000);
    live.inject_poly(book("t-g0", 0.38, 0.41, t0 + 4000), (t0 + 4000) * 1'000'000);
    live.inject_poly(book("t-g1", 0.36, 0.39, t0 + 4000), (t0 + 4000) * 1'000'000);
    live.inject_poly(book("t-g2", 0.35, 0.38, t0 + 4000), (t0 + 4000) * 1'000'000);
    live.tick_at((t0 + 4001) * 1'000'000);           // flushes the batch: the window acts
    live.tick_at((t0 + 4500) * 1'000'000);           // the delayed fills land (210 ms hold)
    live.tick_at((t0 + 4000) * 1'000'000 + 40 * S);  // books stale: the window closes
    require(live.engine().detector().stats().acts >= 1, "acted on the injected window");
    live.flush_outputs();
  }
  // Replay the recording through a fresh engine.
  // The hour file holding the events (the header also went to the wall-clock
  // hour's file, since the injected events carry 2026-11-28 12:00 times).
  std::string rec_path;
  std::uintmax_t biggest = 0;
  for (const auto& e : fs::directory_iterator(dir + "/recordings"))
    if (e.is_regular_file() && e.file_size() > biggest) {
      biggest = e.file_size();
      rec_path = e.path().string();
    }
  require(!rec_path.empty(), "a recording was written");
  io::Journal j2;
  require(j2.open_file(dir + "/replayed.jsonl", error), error);
  {
    Config rc = cfg;
    exec::PaperReplay replay(rc, &j2);
    replay.set_layers("L1,L2,L3a");
    std::size_t n = 0;
    require(io::for_each_line(rec_path, [&](const std::string& line) {
              ++n;
              return replay.step(line, error);
            }, error),
            "replay: " + error);
    require(n > 5, "recording has the header and events");
    j2.flush(true);
  }
  std::string replayed;
  io::read_file(dir + "/replayed.jsonl", replayed);
  const std::string live_journal = slurp_dir(dir + "/journal");
  require(!live_journal.empty() && live_journal.find("window_act") != std::string::npos, "live journal has the act");
  require(live_journal.find("exec_fill") != std::string::npos, "and the paper fills");
  // Records without a time (the catalog build) go to the wall-clock day's file,
  // so their position in the concatenated live journal depends on today's date.
  // Timed records must match in order; untimed ones as a set.
  auto split = [](const std::string& s, bool timed) {
    std::vector<std::string> out;
    std::istringstream in(s);
    for (std::string l; std::getline(in, l);)
      if (!l.empty() && (l.rfind("{\"t\":0,", 0) != 0) == timed) out.push_back(l);
    return out;
  };
  require(split(replayed, true) == split(live_journal, true),
          "byte-identical timed records (live vs replay of its recording)");
  auto untimed_live = split(live_journal, false), untimed_replay = split(replayed, false);
  std::sort(untimed_live.begin(), untimed_live.end());
  std::sort(untimed_replay.begin(), untimed_replay.end());
  require(!untimed_live.empty() && untimed_live == untimed_replay, "identical untimed records");
}
