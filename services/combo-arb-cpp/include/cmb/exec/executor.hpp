#pragma once

#include <cstdint>
#include <string>
#include <vector>

#include "cmb/common/config.hpp"
#include "cmb/detect/sizing.hpp"
#include "cmb/rel/relation.hpp"

// One executor interface, three backends (PLAN §8.1): paper_sim (built here),
// live_kalshi and live_poly (M5-live, not in this build). Mode is per layer and
// per venue: CMB_MODE_<layer>_<P|K>, all default paper.
namespace cmb::exec {

enum class Mode : std::uint8_t { paper, live };

// The modes for every layer × venue. This build has no live backend, so any
// value other than "paper" is refused here rather than silently ignored.
struct Modes {
  Mode mode[rel::kLayers][2]{};
  [[nodiscard]] Mode of(rel::Layer layer, model::Venue venue) const noexcept {
    return mode[static_cast<int>(layer)][venue == model::Venue::P ? 0 : 1];
  }
};
bool load_modes(const Config& config, Modes& out, std::string& error);

struct LegSet {
  std::string portfolio_id;
  std::string window_id;
  rel::Layer layer = rel::Layer::L1;
  std::int64_t decided_ns = 0;
  std::vector<detect::Leg> legs;  // sized legs (target qty, FAK limit)
  double guaranteed = 0;           // sized guarantee at decision
  double capital = 0;
  double lock_days = 0;
};

struct LegFill {
  int leg = 0;
  double qty = 0;
  double avg_px = 0;
  double fees = 0;
  double cash = 0;  // signed: − paid, + received (fees included)
  std::int64_t arrive_ns = 0;
  std::int64_t match_ns = 0;
};

class Executor {
 public:
  virtual ~Executor() = default;
  // Accepts the legs; fills arrive later (paper: at the simulated match time).
  virtual void submit(const LegSet& legs) = 0;
};

}  // namespace cmb::exec
