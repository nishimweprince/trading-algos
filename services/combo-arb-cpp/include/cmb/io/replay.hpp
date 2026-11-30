#pragma once

#include <cstdint>
#include <functional>
#include <istream>
#include <map>
#include <optional>
#include <set>
#include <string>
#include <vector>

#include "cmb/common/config.hpp"
#include "cmb/common/json.hpp"
#include "cmb/detect/detector.hpp"
#include "cmb/io/journal.hpp"
#include "cmb/rel/l4_cross.hpp"

// Replay of a recording (PLAN §10.2, M4): catalog and book events, in order,
// through the same detector the live apps use. One JSON object per line:
//
//   {"type":"gamma","data":<Gamma page>}                 catalog (Polymarket)
//   {"type":"kalshi_event","fee_mult":0.07,"data":<event>}  catalog (Kalshi)
//   {"type":"build"}                                     build relations, load blocks
//   {"type":"book","t":ns,"exch":ns,"venue":"P","key":"…","bids":[[px,sz],…],"asks":[…]}
//   {"type":"level","t":ns,"exch":ns,"venue":"P","key":"…","side":"bid","px":0.4,"size":10}
//   {"type":"delta","t":ns,"exch":ns,"venue":"K","key":"…","side":"ask","px":0.4,"size":-3}   (relative)
//   {"type":"catalog_file","path":"…/snap-….jsonl"}        catalog pages from a file (recordings)
//   {"type":"tick","t":ns}                                 a live tick that changed state
//   {"type":"remote_legs","local":"P"}                     legs of the other venue go over the link
//   {"type":"peer_snapshot","t":ns,"value":open_usd_peer}  the other host's exposure (gates L4)
//   {"type":"leg_result","t":ns,"ticket":N,"filled":q,"notional":x,"fees":f}  the other host's fill
//   {"type":"best","t":ns,"venue":"P","key":"…","bid":0.4,"ask":0.45}   venue-reported best
//   {"type":"trade","t":ns,"venue":"P","key":"…","px":0.4,"size":5,"side":"buy"}
//   {"type":"resolve","t":ns,"venue":"P","key":"…","value":1}
//
// Books are YES-equivalent (the recorder converts Kalshi NO bids to YES asks).
// Messages sharing an exchange timestamp are applied before one evaluation.
namespace cmb::io {

struct ReplayEvent {
  std::string type;
  std::int64_t t = 0;
  std::int64_t exch = 0;
  model::ContractId id;
  std::string side;
  double px = 0, size = 0, value = 0;
  std::optional<double> bid, ask;
  std::vector<model::Level> bids, asks;
  std::uint64_t ticket = 0;  // leg_result
  double notional = 0, fees = 0;
};

struct LatencyStats {
  std::vector<std::int64_t> samples;
  [[nodiscard]] double percentile_us(double q) const;
  [[nodiscard]] double max_us() const;
};

detect::DetectorConfig detector_config(const Config& cfg);

class Replay {
 public:
  Replay(detect::DetectorConfig config, Journal* journal) : detector_(std::move(config)), journal_(journal) {}
  virtual ~Replay() = default;

  // Runs every line of `in`. False (and `error`) on a malformed line.
  bool run(std::istream& in, std::string& error);
  bool step(const std::string& line, std::string& error);
  void finish();

  // The live apps drive the engine through these, the same path replay takes.
  bool apply(const ReplayEvent& ev, std::string& error);
  // Flushes the pending batch, matches due paper orders, closes stale windows.
  // True if it changed anything; the recorder then writes a "tick" line so a
  // replay reproduces the live run exactly.
  bool tick(std::int64_t now_ns);
  // Catalog in, then (re)build the blocks. A rebuild keeps books and the ledger.
  void add_catalog(std::vector<model::Contract> contracts);
  void build();
  // The pure part of build (safe off the loop thread), and the swap-in.
  // `layers` filters blocks by layer name ("L1,L2,L3a,L3b,L4"; empty = all).
  static std::vector<rel::Block> build_blocks(std::vector<model::Contract>& contracts, const rel::TeamAliases& aliases,
                                              const std::string& layers = "", const std::string& l3b_file = "");
  void set_l3b_file(std::string path) { l3b_file_ = std::move(path); }
  void install(std::vector<model::Contract> contracts, std::vector<rel::Block> blocks);
  [[nodiscard]] const std::vector<model::Contract>& catalog() const noexcept { return catalog_; }

  detect::Detector& detector() noexcept { return detector_; }
  // Team aliases for L4 pairing (config/team_aliases.tsv); set before "build".
  void set_team_aliases(rel::TeamAliases aliases) { aliases_ = std::move(aliases); }
  void set_layers(std::string layers) { layers_ = std::move(layers); }
  [[nodiscard]] const LatencyStats& latency() const noexcept { return latency_; }
  [[nodiscard]] std::int64_t now() const noexcept { return now_; }
  std::uint64_t book_agree = 0, book_disagree = 0, book_unchecked = 0, book_repaired = 0;
  // Books invalidated by a disagreement, for the live app to re-snapshot (replay ignores it).
  std::vector<model::ContractId> resnap;

 protected:
  // Hooks for the paper executor (M5). Default: journal only.
  virtual void on_event(const detect::Event& ev);
  virtual void on_trade(const ReplayEvent&) {}
  virtual void on_resolve(const ReplayEvent&) {}
  virtual void on_book(const ReplayEvent&) {}
  virtual void on_leg_result(const ReplayEvent&) {}
  virtual void on_remote_mode(model::Venue) {}
  virtual void on_peer_snapshot(const ReplayEvent&) {}
  // Called with each non-catalog event's time before it is applied: the paper
  // sim matches orders due before it against the book as it stands.
  virtual void advance_to(std::int64_t) {}
  // Whether advance_to(t) would match anything (paper orders due before t).
  [[nodiscard]] virtual bool due(std::int64_t) const { return false; }
  // Further ledgers (the instant and delayed-50 sims) that see display changes.
  std::vector<model::Ledger*> extra_ledgers_;
  void journal_event(const detect::Event& ev, std::string_view mode, std::string_view fill_model,
                     std::string_view portfolio_id);
  detect::Detector detector_;
  Journal* journal_;

 private:
  void apply_book(const ReplayEvent& ev);
  void evaluate();

  std::vector<model::Contract> catalog_;
  rel::TeamAliases aliases_;
  std::string layers_;
  std::string l3b_file_;
  LatencyStats latency_;
  std::int64_t now_ = 0;
  std::int64_t batch_exch_ = -1;
  bool pending_ = false;
  std::map<std::string, std::int64_t> last_update_journaled_;
};

bool parse_replay_event(const cmb::json::Value& root, ReplayEvent& out, std::string& error);
// One replay line for an event (the recorder's format).
std::string replay_line(const ReplayEvent& ev);

}  // namespace cmb::io
