#pragma once

#include <optional>
#include <string>
#include <vector>

#include "cmb/model/contract.hpp"
#include "cmb/rel/block.hpp"

// L2: venue-derived sports relations from a per-match score grid (PLAN §6.3).
// Each typed market is a payoff function on the match state; Φ is the set of
// payoff vectors the states produce, plus void worlds. Variables are only
// those the match's markets reference. A goal count is 0..9 or the overflow
// bucket "≥ 10"; a payoff that the overflow bucket does not determine is kFree.
namespace cmb::rel {

enum class Var : std::uint8_t { H, A, H1, A1, CH, CA };
inline constexpr int kVars = 6;

enum class Kind : std::uint8_t {
  win,          // team wins (regulation), or draw when team == none
  spread,       // team margin + line > 0 (push at 0 → 0.5)
  total,        // H + A over / under line (push → 0.5)
  team_total,   // team goals over / under line
  exact_score,  // H == sh && A == sa
  btts,         // H ≥ 1 && A ≥ 1
  ht_win,       // first-half result, as `win` on (H1, A1)
  fh_total,     // H1 + A1 over / under line
  corners_total,
  team_corners,
};

enum class Team : std::uint8_t { none, home, away };

struct SportsMarket {
  Kind kind = Kind::win;
  Team team = Team::none;
  bool over = true;  // totals: YES is Over
  double line = 0;
  int sh = 0;
  int sa = 0;
};

// Interval of a variable in one state: [lo, hi], hi = kInf for overflow.
inline constexpr int kInf = 1 << 20;
struct State {
  int lo[kVars]{};
  int hi[kVars]{};
};

// YES payoff of a market in a state: 0, 0.5, 1 or kFree.
[[nodiscard]] double payoff(const SportsMarket& m, const State& s) noexcept;

// "Home vs. Away" (also "vs", "v", "@" with away first). False if unclear.
bool parse_teams(const std::string& title, std::string& home, std::string& away);

// A typed Polymarket market as a SportsMarket, or nullopt (excluded) when its
// type is unsupported (player props), its team is ambiguous, or its outcomes
// are not Yes/No or Over/Under.
[[nodiscard]] std::optional<SportsMarket> classify(const model::Contract& c, const std::string& home,
                                                   const std::string& away, std::string& why);

struct GridLimits {
  int max_states = 20'000;
  int max_members = 48;
};

// A score-grid block over typed markets of one match (any venues): the state
// cap, the grid's worlds, the void world from the members' rules, and the
// pairwise relations. L2 and L4 (cross-venue soccer) both use it.
Block grid_block(Layer layer, std::string id, std::vector<const model::Contract*> used, std::vector<SportsMarket> ms,
                 const GridLimits& limits, std::vector<std::string> notes = {});

// One block per match (contracts sharing an event_id with a parseable title).
std::vector<Block> build_l2(const std::vector<model::Contract>& contracts, const GridLimits& limits = {});

// L2 for Kalshi game series (2026-11-30). Markets of one game share the event
// ticker's suffix (KXNFLSPREAD-26NOV30CARTB, KXNFLTOTAL-26NOV30CARTB, …).
// Soccer (90 minutes + stoppage) goes on the goals grid above. NFL, NCAAF,
// NBA, WNBA and NCAA basketball full-game markets (overtime included) go on a
// grid of cells of home margin M = H − A and total T = H + A, cut at the
// markets' own lines; a payoff the cell does not determine is kFree. NHL is
// left out (its shootout counts as a goal in some series only).
std::vector<Block> build_l2_kalshi(const std::vector<model::Contract>& contracts, const GridLimits& limits = {});

// Pairwise implications and exclusions implied by a block's worlds (for the
// catalog report and the historical check). Conservative over kFree.
std::vector<Relation> derive_pairwise(const Block& block);

}  // namespace cmb::rel
