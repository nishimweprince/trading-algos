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

  detect::Detector& detector() noexcept { return detector_; }
  // Team aliases for L4 pairing (config/team_aliases.tsv); set before "build".
  void set_team_aliases(rel::TeamAliases aliases) { aliases_ = std::move(aliases); }
  [[nodiscard]] const LatencyStats& latency() const noexcept { return latency_; }
  [[nodiscard]] std::int64_t now() const noexcept { return now_; }
  std::uint64_t book_agree = 0, book_disagree = 0;

 protected:
  // Hooks for the paper executor (M5). Default: journal only.
  virtual void on_event(const detect::Event& ev);
  virtual void on_trade(const ReplayEvent&) {}
  virtual void on_resolve(const ReplayEvent&) {}
  virtual void on_book(const ReplayEvent&) {}
  // Called with each non-catalog event's time before it is applied: the paper
  // sim matches orders due before it against the book as it stands.
  virtual void advance_to(std::int64_t) {}
  // Further ledgers (the instant and delayed-50 sims) that see display changes.
  std::vector<model::Ledger*> extra_ledgers_;
  void journal_event(const detect::Event& ev, std::string_view mode, std::string_view fill_model,
                     std::string_view portfolio_id);
  detect::Detector detector_;
  Journal* journal_;

 private:
  void build();
  void apply_book(const ReplayEvent& ev);
  void evaluate();

  std::vector<model::Contract> catalog_;
  rel::TeamAliases aliases_;
  LatencyStats latency_;
  std::int64_t now_ = 0;
  std::int64_t batch_exch_ = -1;
  bool pending_ = false;
  std::map<std::string, std::int64_t> last_update_journaled_;
};

bool parse_replay_event(const cmb::json::Value& root, ReplayEvent& out, std::string& error);

}  // namespace cmb::io
