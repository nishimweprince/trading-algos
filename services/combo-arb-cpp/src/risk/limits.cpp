#include "cmb/risk/limits.hpp"

#include <algorithm>

#include "cmb/common/clock.hpp"

namespace cmb::risk {

Limits load_limits(const Config& c) {
  Limits l;
  l.leg_usd = c.num("CMB_MAX_LEG_USD", l.leg_usd);
  l.portfolio_usd = c.num("CMB_MAX_PORTFOLIO_USD", l.portfolio_usd);
  l.venue_open_usd = c.num("CMB_MAX_OPEN_USD", l.venue_open_usd);
  for (int i = 0; i < rel::kLayers; ++i)
    l.layer_open_usd[i] =
        c.num("CMB_MAX_OPEN_" + std::string(rel::layer_name(static_cast<rel::Layer>(i))) + "_USD", l.layer_open_usd[i]);
  l.layer_pause_loss_usd = c.num("CMB_DAILY_PAUSE_USD", l.layer_pause_loss_usd);
  l.kill_loss_usd = c.num("CMB_DAILY_KILL_USD", l.kill_loss_usd);
  l.residual_usd = c.num("CMB_MAX_RESIDUAL_USD", l.residual_usd);
  l.acts_per_minute = static_cast<int>(c.integer("CMB_MAX_ACTS_PER_MIN", l.acts_per_minute));
  l.long_lock_share = c.num("CMB_LONG_LOCK_SHARE", l.long_lock_share);
  return l;
}

const char* verdict_name(Verdict v) noexcept {
  switch (v) {
    case Verdict::ok: return "ok";
    case Verdict::killed: return "killed";
    case Verdict::layer_paused: return "layer_paused";
    case Verdict::venue_cap: return "venue_cap";
    case Verdict::layer_cap: return "layer_cap";
    case Verdict::portfolio_cap: return "portfolio_cap";
    case Verdict::rate: return "rate";
    case Verdict::long_lock: return "long_lock";
    case Verdict::residual_cap: return "residual_cap";
  }
  return "?";
}

void Risk::roll_day(std::int64_t now_ns) {
  const std::int64_t day = now_ns / (86400 * kNsPerSec);
  if (day == day_) return;
  day_ = day;
  for (auto& v : day_loss_) v = 0;
  for (auto& row : layer_day_loss_)
    for (auto& v : row) v = 0;
  for (auto& row : paused_)
    for (auto& v : row) v = false;
}

double Risk::capital_left(rel::Layer l, model::Venue v) const noexcept {
  return std::max(0.0, std::min(limits_.venue_open_usd - venue_open_[vi(v)],
                                limits_.layer_open_usd[static_cast<int>(l)] - layer_open_[static_cast<int>(l)][vi(v)]));
}

Verdict Risk::check(rel::Layer layer, model::Venue venue, double capital, double lock_days, std::int64_t now_ns) {
  roll_day(now_ns);
  if (kill_ && kill_->active()) return Verdict::killed;
  if (paused_[static_cast<int>(layer)][vi(venue)]) return Verdict::layer_paused;
  if (capital > limits_.portfolio_usd + 1e-9) return Verdict::portfolio_cap;
  if (venue_open_[vi(venue)] + capital > limits_.venue_open_usd + 1e-9) return Verdict::venue_cap;
  if (layer_open_[static_cast<int>(layer)][vi(venue)] + capital > limits_.layer_open_usd[static_cast<int>(layer)] + 1e-9)
    return Verdict::layer_cap;
  if (lock_days > limits_.long_lock_days &&
      long_lock_open_[vi(venue)] + capital > limits_.long_lock_share * limits_.venue_open_usd + 1e-9)
    return Verdict::long_lock;
  if (residual_ > limits_.residual_usd) return Verdict::residual_cap;
  while (!acts_.empty() && now_ns - acts_.front() >= 60 * kNsPerSec) acts_.pop_front();
  if (static_cast<int>(acts_.size()) >= limits_.acts_per_minute) return Verdict::rate;
  return Verdict::ok;
}

void Risk::on_open(rel::Layer layer, model::Venue venue, double capital, double lock_days, std::int64_t now_ns) {
  venue_open_[vi(venue)] += capital;
  layer_open_[static_cast<int>(layer)][vi(venue)] += capital;
  if (lock_days > limits_.long_lock_days) long_lock_open_[vi(venue)] += capital;
  acts_.push_back(now_ns);
}

void Risk::on_release(rel::Layer layer, model::Venue venue, double capital, double lock_days) {
  venue_open_[vi(venue)] = std::max(0.0, venue_open_[vi(venue)] - capital);
  auto& lo = layer_open_[static_cast<int>(layer)][vi(venue)];
  lo = std::max(0.0, lo - capital);
  if (lock_days > limits_.long_lock_days) long_lock_open_[vi(venue)] = std::max(0.0, long_lock_open_[vi(venue)] - capital);
}

void Risk::on_realized(rel::Layer layer, model::Venue venue, double pnl, std::int64_t now_ns) {
  roll_day(now_ns);
  if (pnl >= 0) return;
  day_loss_[vi(venue)] += -pnl;
  layer_day_loss_[static_cast<int>(layer)][vi(venue)] += -pnl;
  if (layer_day_loss_[static_cast<int>(layer)][vi(venue)] >= limits_.layer_pause_loss_usd)
    paused_[static_cast<int>(layer)][vi(venue)] = true;
  if (day_loss_[vi(venue)] >= limits_.kill_loss_usd && kill_)
    kill_->engage("daily realized loss stop (" + std::to_string(day_loss_[vi(venue)]) + " USD)");
}

void Risk::on_bad_unwind(std::int64_t now_ns) {
  bad_unwinds_.push_back(now_ns);
  while (!bad_unwinds_.empty() && now_ns - bad_unwinds_.front() > 3600 * kNsPerSec) bad_unwinds_.pop_front();
  if (static_cast<int>(bad_unwinds_.size()) >= limits_.bad_unwinds_per_hour && kill_)
    kill_->engage("3 unwinds above unwind_max_loss within 1 h");
}

void Risk::on_tripwire(const std::string& portfolio_id) {
  if (kill_) kill_->engage("settled below guarantee: " + portfolio_id);
}

}  // namespace cmb::risk
