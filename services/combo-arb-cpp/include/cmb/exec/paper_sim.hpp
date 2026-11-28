#pragma once

#include <cstdint>
#include <functional>
#include <map>
#include <string>
#include <vector>

#include "cmb/detect/detector.hpp"
#include "cmb/exec/executor.hpp"
#include "cmb/exec/leg_policy.hpp"
#include "cmb/io/journal.hpp"
#include "cmb/model/ledger.hpp"
#include "cmb/risk/limits.hpp"

// paper_sim (PLAN §8.4). For an order decided at t0:
//   t_a = t0 + L_net (assumed live-host one-way time),
//   t_m = t_a + H     (venue hold: Polymarket secondsDelay or 210 ms; Kalshi 225 ms),
// and it fills FAK against the recorded book at t_m, less the ledger, at our
// limit. Three fill models run side by side on the same decisions:
//   instant    — the book at t0 (the paper's baseline),
//   delayed    — the model above: the gate metric,
//   delayed50  — delayed, taking 50% of available depth per level.
// Unfilled legs go through the leg policy with the same model.
namespace cmb::exec {

enum class FillModel : std::uint8_t { instant, delayed, delayed50 };
[[nodiscard]] const char* fill_model_name(FillModel m) noexcept;

struct PaperConfig {
  std::int64_t lnet_p_ns = 5'000'000;     // Dublin → CLOB (to measure in M5-live)
  std::int64_t lnet_k_ns = 2'000'000;     // Hetzner → Kalshi, warm RTT/2
  std::int64_t hold_p_ns = 210'000'000;   // Polymarket default when secondsDelay is 0
  std::int64_t hold_k_ns = 225'000'000;   // Kalshi taker delay (pk epoch 14)
  std::int64_t tape_after_ns = 1'000'000'000;
  LegPolicyConfig policy[rel::kLayers];
};
PaperConfig load_paper_config(const Config& config);

struct Trade {
  std::int64_t t = 0;
  double px = 0, size = 0;
  bool taker_buy = false;
};

struct LayerStats {
  std::uint64_t portfolios = 0, full = 0, partial = 0, broken = 0, held = 0, unwound = 0, settled = 0, tripwires = 0;
  std::uint64_t fills = 0, suspect_fills = 0, direction_seen = 0;
  double pnl = 0, guaranteed = 0, unwind_loss = 0;
  std::vector<double> settled_pnl;  // for the gate's t-stat
};

// A leg executed on the other host (cross-venue, PLAN §3.3): sent over the
// link, filled there against that host's book, reported back.
struct RemoteLeg {
  std::uint64_t ticket = 0;
  std::string portfolio_id;
  model::ContractId id;
  detect::Dir dir = detect::Dir::buy;
  double qty = 0;
  double limit = 0;
  std::int64_t sent_ns = 0;
  std::int64_t valid_until_ns = 0;
};

class PaperSim final {
 public:
  PaperSim(FillModel model, PaperConfig config, const detect::Detector& detector, model::Ledger* ledger,
           io::Journal* journal, risk::Risk* risk);

  // Legs over `worlds` (the block's Φ) for the contracts `members`.
  void submit(const LegSet& legs, const rel::WorldSet& worlds, const std::vector<const model::Contract*>& members,
              std::int64_t now_ns);
  // Matches every order due strictly before `t_ns`, then runs tape checks.
  void advance(std::int64_t t_ns);
  void on_trade(const model::ContractId& id, const Trade& trade) { tape_[id].push_back(trade); }
  void on_resolve(const model::ContractId& id, double value, std::int64_t t_ns);
  void finish(std::int64_t t_ns);

  [[nodiscard]] FillModel model() const noexcept { return model_; }

  // Remote legs: orders on contracts of a venue other than `local` go to
  // `send` instead of the local book. A result (or the timeout) completes them.
  void enable_remote(model::Venue local, std::function<void(const RemoteLeg&)> send) {
    remote_local_ = local;
    remote_send_ = std::move(send);
  }
  void on_remote_result(std::uint64_t ticket, double filled, double notional, double fees, std::int64_t t_ns);
  static constexpr std::int64_t kRemoteTimeoutNs = 10'000'000'000LL;
  [[nodiscard]] const LayerStats& stats(rel::Layer l) const noexcept { return stats_[static_cast<int>(l)]; }
  [[nodiscard]] std::size_t pending_orders() const noexcept { return queue_.size(); }
  // Earliest match time of an order in flight (INT64_MAX when none); tape checks count too.
  [[nodiscard]] std::int64_t next_due() const noexcept;
  [[nodiscard]] std::size_t open_portfolios() const noexcept;
  // A portfolio of this window still has orders in flight or a leg policy step to run.
  [[nodiscard]] bool busy(const std::string& window_id) const noexcept;

 private:
  enum class Stage : std::uint8_t { entry, retry, unwind, done };
  enum class Kind : std::uint8_t { entry, retry, unwind };
  struct Portfolio {
    LegSet set;
    rel::WorldSet worlds;
    std::vector<const model::Contract*> members;
    std::vector<LegState> legs;
    std::vector<double> pos;  // per member, + long YES
    double cash = 0;
    Stage stage = Stage::entry;
    int outstanding = 0;
    bool broken = false;
    bool settled = false;
    double residual_flagged = 0;
    std::map<int, double> resolved;  // member → value
    model::Venue venue = model::Venue::P;
  };
  struct Order {
    std::size_t portfolio = 0;
    int leg = 0;
    Kind kind = Kind::entry;
    detect::Dir dir = detect::Dir::buy;
    double qty = 0;
    double limit = 0;
    std::int64_t t0 = 0, ta = 0, tm = 0;
  };
  struct TapeCheck {
    model::ContractId id;
    rel::Layer layer;
    detect::Dir dir;
    double px;
    std::int64_t t0, ta, tm;
  };

  void schedule(Order o);
  void match(const Order& o);
  void apply_fill(const Order& o, double filled, double notional, double fees, std::int64_t at_ns);
  void after_stage(std::size_t p, std::int64_t now_ns);
  void try_settle(std::size_t p, std::int64_t now_ns);
  std::int64_t hold_ns(const model::Contract& c) const noexcept;
  std::int64_t lnet_ns(const model::Contract& c) const noexcept;
  void journal(io::Record& r, const Portfolio& p);

  FillModel model_;
  PaperConfig cfg_;
  const detect::Detector& detector_;
  model::Ledger* ledger_;
  io::Journal* journal_;
  risk::Risk* risk_;
  std::vector<Portfolio> portfolios_;
  std::multimap<std::pair<std::int64_t, std::uint64_t>, Order> queue_;
  std::uint64_t seq_ = 0;
  std::map<model::ContractId, std::vector<Trade>> tape_;
  std::vector<TapeCheck> tape_pending_;
  std::map<model::ContractId, std::vector<std::size_t>> by_contract_;
  std::function<void(const RemoteLeg&)> remote_send_;
  model::Venue remote_local_ = model::Venue::P;
  std::map<std::uint64_t, std::pair<Order, std::int64_t>> remote_;  // ticket → (order, deadline)
  std::uint64_t ticket_seq_ = 0;
  LayerStats stats_[rel::kLayers];
};

}  // namespace cmb::exec
