#pragma once

#include <cstdint>
#include <map>
#include <memory>
#include <set>
#include <string>
#include <unordered_map>
#include <vector>

#include "cmb/detect/master.hpp"
#include "cmb/detect/sizing.hpp"
#include "cmb/model/book.hpp"
#include "cmb/model/contract.hpp"
#include "cmb/model/ledger.hpp"
#include "cmb/rel/block.hpp"

// The live detector (PLAN §7): books in, window events and sized decisions out.
// A best-quote change marks the blocks containing that contract dirty; each
// evaluate() solves every dirty block once (coalescing bursts), skipping
// blocks whose inputs hash the same as last time.
namespace cmb::detect {

struct ActRule {
  double min_edge_usd = 0.25;
  double min_roc = 0.015;
  double min_roc_week = 0.0;
  double drift_haircut_usd = 0.0;  // per-layer expected drift over the hold (frozen in PREREG)
};

struct DetectorConfig {
  MasterOptions master;
  ActRule act;
  Caps caps;
  std::int64_t max_book_age_ns = 30'000'000'000LL;
  double open_eps = 1e-6;  // π above this opens a window
  int max_block_l1 = 32;
  int max_block_l2 = 48;
  int max_block_l3 = 256;  // L3a ladders are chains: few worlds however many members
  int max_block_l4 = 64;
  bool brute_check = false;  // debug: cross-check each solve
};

enum class EventKind : std::uint8_t { window_open, window_update, window_close, act, skip };

struct Event {
  EventKind kind = EventKind::skip;
  std::string block_id;
  std::string window_id;
  rel::Layer layer = rel::Layer::L1;
  double pi = 0;              // unit-scaled guaranteed profit at best quotes
  Portfolio direction;
  Sized sized;                // for act
  std::string reason;
  std::int64_t at_ns = 0;
  std::int64_t eval_ns = 0;   // solve time (latency stats)
};

class Detector final {
 public:
  explicit Detector(DetectorConfig config = {}) : cfg_(std::move(config)) {}

  void add_contracts(const std::vector<model::Contract>& contracts);
  void add_blocks(std::vector<rel::Block> blocks);
  // Drops every block and window (a catalog rebuild); books and the ledger stay.
  void clear_blocks();
  [[nodiscard]] const model::Contract* contract(const model::ContractId& id) const;
  model::Book& book(const model::ContractId& id) { return books_[id]; }
  [[nodiscard]] const model::Book* find_book(const model::ContractId& id) const;
  // Every book held, for counting without a lookup per contract (the status page).
  [[nodiscard]] const std::map<model::ContractId, model::Book>& books() const noexcept { return books_; }
  model::Ledger& ledger() noexcept { return ledger_; }
  [[nodiscard]] const std::vector<rel::Block>& blocks() const noexcept { return blocks_; }

  // Book `id` changed; `best_changed` false for depth-only changes (sizing only).
  void touch(const model::ContractId& id, bool best_changed = true);
  // Solve the dirty blocks. `now_ns` is wall time (replay: recorded time).
  std::vector<Event> evaluate(std::int64_t now_ns);
  // Close open windows whose books went stale.
  std::vector<Event> sweep(std::int64_t now_ns);
  [[nodiscard]] bool would_sweep(std::int64_t now_ns) const;

  // Remaining capital the caller (risk) allows for new portfolios.
  void set_capital_left(double usd) noexcept { cfg_.caps.capital_left_usd = usd; }
  [[nodiscard]] const DetectorConfig& config() const noexcept { return cfg_; }

  struct Stats {
    std::uint64_t evaluations = 0, cache_hits = 0, skipped_blocks = 0, windows = 0, acts = 0, brute_mismatch = 0;
  };
  [[nodiscard]] const Stats& stats() const noexcept { return stats_; }
  // Per layer, right now: blocks whose member books all pass (so the solver
  // runs on them), and for the rest the first failing reason (status page).
  [[nodiscard]] std::string readiness_json(std::int64_t now_ns) const;

 private:
  struct WindowState {
    bool open = false;
    std::uint64_t count = 0;
    std::int64_t opened_ns = 0;
    double pi_open = 0;
    std::uint64_t input_hash = 0;
  };
  Event solve_block(std::size_t b, std::int64_t now_ns);
  bool member_books_ok(const rel::Block& block, std::int64_t now_ns) const;

  DetectorConfig cfg_;
  std::map<model::ContractId, model::Contract> contracts_;
  std::map<model::ContractId, model::Book> books_;
  std::map<model::ContractId, std::vector<std::size_t>> blocks_of_;
  std::vector<rel::Block> blocks_;
  std::vector<WindowState> windows_;
  std::set<std::size_t> dirty_;
  model::Ledger ledger_;
  Stats stats_;
};

}  // namespace cmb::detect
