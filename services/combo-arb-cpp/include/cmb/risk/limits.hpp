#pragma once

#include <cstdint>
#include <deque>
#include <map>
#include <string>

#include "cmb/common/config.hpp"
#include "cmb/model/contract.hpp"
#include "cmb/rel/relation.hpp"
#include "cmb/risk/kill.hpp"

// Hard limits (PLAN §9.1, confirmed 2026-11-28; paper uses the same values so
// paper P&L scales honestly), the long-lock budget (§9.3) and the automatic
// kill triggers that apply without a venue connection (§9.2).
namespace cmb::risk {

struct Limits {
  double leg_usd = 5;
  double portfolio_usd = 25;
  double venue_open_usd = 250;
  double layer_open_usd[rel::kLayers] = {100, 100, 50, 50, 50};  // L1 L2 L3a L3b L4
  double layer_pause_loss_usd = 25;  // daily realized loss → layer pause
  double kill_loss_usd = 50;         // daily realized loss → kill
  double residual_usd = 10;          // max unhedged residual, total
  int acts_per_minute = 30;
  double long_lock_days = 30;
  double long_lock_share = 0.20;     // of venue_open_usd
  int bad_unwinds_per_hour = 3;
};
Limits load_limits(const Config& config);

enum class Verdict : std::uint8_t { ok, killed, layer_paused, venue_cap, layer_cap, portfolio_cap, rate, long_lock,
                                    residual_cap };
[[nodiscard]] const char* verdict_name(Verdict v) noexcept;

class Risk final {
 public:
  Risk(Limits limits, Kill* kill) : limits_(limits), kill_(kill) {}

  // May a new portfolio of `capital` open now?
  [[nodiscard]] Verdict check(rel::Layer layer, model::Venue venue, double capital, double lock_days,
                              std::int64_t now_ns);
  void on_open(rel::Layer layer, model::Venue venue, double capital, double lock_days, std::int64_t now_ns);
  void on_release(rel::Layer layer, model::Venue venue, double capital, double lock_days);
  // Realized P&L (settlement or unwind). Losses count toward the daily stops.
  void on_realized(rel::Layer layer, model::Venue venue, double pnl, std::int64_t now_ns);
  void on_residual(double delta_usd) noexcept { residual_ += delta_usd; }
  // An unwind lost more than its limit; ≥ N in an hour → kill.
  void on_bad_unwind(std::int64_t now_ns);
  // A settled portfolio paid below its guarantee (§6.8): kill.
  void on_tripwire(const std::string& portfolio_id);

  [[nodiscard]] double open_capital(model::Venue v) const noexcept { return venue_open_[vi(v)]; }
  [[nodiscard]] double open_capital(rel::Layer l, model::Venue v) const noexcept {
    return layer_open_[static_cast<int>(l)][vi(v)];
  }
  [[nodiscard]] double daily_loss(model::Venue v) const noexcept { return day_loss_[vi(v)]; }
  [[nodiscard]] bool paused(rel::Layer l, model::Venue v) const noexcept { return paused_[static_cast<int>(l)][vi(v)]; }
  [[nodiscard]] double capital_left(rel::Layer l, model::Venue v) const noexcept;
  [[nodiscard]] const Limits& limits() const noexcept { return limits_; }
  [[nodiscard]] double residual() const noexcept { return residual_; }

 private:
  static int vi(model::Venue v) noexcept { return v == model::Venue::P ? 0 : 1; }
  void roll_day(std::int64_t now_ns);

  Limits limits_;
  Kill* kill_;
  double venue_open_[2]{};
  double layer_open_[rel::kLayers][2]{};
  double long_lock_open_[2]{};
  double day_loss_[2]{};
  double layer_day_loss_[rel::kLayers][2]{};
  bool paused_[rel::kLayers][2]{};
  double residual_ = 0;
  std::int64_t day_ = -1;
  std::deque<std::int64_t> acts_;
  std::deque<std::int64_t> bad_unwinds_;
};

// Position snapshots exchanged between hosts every 5 s (PLAN §9.4). Combined
// limits use both; with the remote snapshot stale, cross-venue entries stop.
struct ExposureSnapshot {
  std::int64_t at_ns = 0;
  double open_usd[2]{};
};
class Exposure final {
 public:
  void set_remote(const ExposureSnapshot& s) noexcept { remote_ = s; }
  [[nodiscard]] bool cross_venue_allowed(std::int64_t now_ns, std::int64_t max_age_ns = 15'000'000'000LL) const noexcept {
    return remote_.at_ns > 0 && now_ns - remote_.at_ns <= max_age_ns;
  }
  [[nodiscard]] const ExposureSnapshot& remote() const noexcept { return remote_; }

 private:
  ExposureSnapshot remote_;
};

}  // namespace cmb::risk
