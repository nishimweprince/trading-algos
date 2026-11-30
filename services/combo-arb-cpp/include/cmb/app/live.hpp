#pragma once

#include <atomic>
#include <cstdint>
#include <functional>
#include <map>
#include <memory>
#include <set>
#include <string>
#include <vector>

#include "cmb/common/config.hpp"
#include "cmb/common/crypto.hpp"
#include "cmb/common/loop.hpp"
#include "cmb/common/ws.hpp"
#include "cmb/exec/paper_replay.hpp"
#include "cmb/io/journal.hpp"
#include "cmb/io/recorder.hpp"
#include "cmb/io/status_http.hpp"
#include "cmb/venue/kalshi_feed.hpp"
#include "cmb/venue/poly_feed.hpp"

// The long-running paper apps (cmb-poly on Contabo, cmb-kalshi on Hetzner):
// venue feeds → normalized events → recorder → the same PaperReplay engine
// cmb_replay uses (PLAN §10). Everything here is paper: modes refuse live.
//
// Config (env file): CMB_VENUES (P, K or P,K — which books this host keeps),
// CMB_LAYERS (the subscription ramp, e.g. "L1,L2"), CMB_STATE_DIR,
// CMB_CATALOG_DIR, CMB_JOURNAL_DIR, CMB_RECORD_DIR, CMB_STATUS_PORT,
// CMB_TEAM_ALIASES, KALSHI_API_KEY_ID + KALSHI_PRIVATE_KEY_PATH (read-only key),
// POLY_WS_URL, KALSHI_WS_URL, CMB_ALERT_CMD.
namespace cmb::app {

struct FeedStatus {
  std::string name;
  bool connected = false;
  std::uint64_t frames = 0, reconnects = 0;
  std::int64_t last_rx_ns = 0;
  std::string last_error;
};

class LiveApp final {
 public:
  explicit LiveApp(Config config);
  ~LiveApp();

  // Loads the catalog, builds blocks, opens journal/recorder/status and starts
  // the feeds. False with `error` when something required is missing.
  bool start(std::string& error);
  void run(const std::atomic<bool>& stop);
  void shutdown();

  // Hooks for the host link (io/link) and tests.
  exec::PaperReplay& engine() noexcept { return *engine_; }
  Loop& loop() noexcept { return loop_; }
  void alert(const std::string& message);
  // Feeds a venue frame as if it came from a socket (tests, fake feeds).
  void inject_poly(std::string_view frame, std::int64_t recv_ns);
  void inject_kalshi(std::string_view frame, std::int64_t recv_ns);
  // One engine tick at `now_ns`, recorded when it changed state (the 10 ms timer calls this).
  void tick_at(std::int64_t now_ns);
  // An event from outside the feeds (the link's leg results): recorded, then applied.
  void apply_external(const io::ReplayEvent& ev);
  void flush_outputs();
  // Extra status fields (the link adds its own).
  std::function<std::string()> extra_status;
  [[nodiscard]] std::string status_json();
  [[nodiscard]] const std::vector<FeedStatus>& feeds() const noexcept { return feed_status_; }

 private:
  struct Feed;
  void load_and_build(bool initial);
  void install(std::vector<model::Contract> contracts, std::vector<rel::Block> blocks, std::vector<std::string> header);
  void apply_events(std::vector<io::ReplayEvent>& events);
  void resubscribe();
  void connect(std::size_t index);
  void drop(std::size_t index, const std::string& why);
  void on_readable(std::size_t index);
  void housekeeping();
  void resnapshot();
  void check_clock();
  void check_cpu();
  void prune_snapshots();

  Config cfg_;
  std::string venues_, layers_, state_dir_, catalog_dir_;
  std::vector<std::string> snaps_in_use_;  // installed build, plus any being built
  Loop loop_;
  // Feed connects only: a reconnect must never wait behind a catalog rebuild (2026-11-29,
  // every dropped feed stayed down for the length of a rebuild).
  Connector connector_;
  // Catalog rebuilds and the new-listing pull: slow, memory-heavy work.
  Connector builder_;
  io::Journal journal_;
  io::Recorder recorder_;
  io::StatusServer status_;
  std::unique_ptr<exec::PaperReplay> engine_;
  venue::PolyFeedParser poly_parser_;
  venue::KalshiSession kalshi_session_;
  crypto::KalshiSigner kalshi_signer_;
  std::vector<std::unique_ptr<Feed>> feeds_;
  std::vector<FeedStatus> feed_status_;
  std::map<std::string, std::int64_t> catalog_mtime_;
  std::vector<std::string> poly_tokens_;   // subscribed universe (sorted)
  std::set<std::string> kalshi_tickers_;
  std::int64_t started_ns_ = 0;
  std::atomic<bool> building_{false};
  bool kill_was_active_ = false;
  std::int64_t new_market_due_ns_ = 0;
  std::uint64_t throttled_usec_ = 0;
  int throttled_minutes_ = 0;
  std::map<std::string, std::int64_t> alert_last_;
  std::uint64_t resnaps_sent_ = 0;
};

}  // namespace cmb::app
