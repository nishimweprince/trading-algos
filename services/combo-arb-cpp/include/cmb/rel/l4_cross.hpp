#pragma once

#include <map>
#include <string>
#include <vector>

#include "cmb/model/contract.hpp"
#include "cmb/rel/block.hpp"
#include "cmb/rel/l2_sports.hpp"

// L4: cross-venue relations, Polymarket ↔ Kalshi (PLAN §6.5). v1 is soccer:
// a Polymarket match and a Kalshi game/total event for the same fixture get
// one score-grid block over both venues' markets, so equivalence (and every
// other relation) comes out of the grid rather than being asserted.
//
// Pairing: both teams match after normalization (or the alias table) and the
// Kalshi expected expiration falls in [kickoff, kickoff + 6 h].
// Rule-difference check, failing closed: both venues must settle on 90 minutes
// plus stoppage time (no extra time). Cancellation and abandonment come from
// each member's own rules (grid_block): Kalshi's "fair price" makes its
// members kFree in those worlds, which leaves no guaranteed cross-venue
// position in either direction for soccer under the 2026-11-28 rules. The
// layer still builds, so a future rule set can light it up, and the report
// says why it is dark.
//
// Crypto candidates (same underlying, overlapping dates) are counted and
// rejected when the indices differ (Binance candles vs CF Benchmarks BRTI).
namespace cmb::rel {

struct L4Report {
  std::size_t poly_matches = 0, kalshi_events = 0, pairs = 0, blocks = 0;
  std::size_t rule_rejects = 0, crypto_candidates = 0, crypto_rejects = 0;
  std::vector<std::string> reasons;  // first 200
};

// "Everton FC" → "everton"; "Brighton & Hove Albion FC" → "brighton and hove albion".
[[nodiscard]] std::string normalize_team(const std::string& name);

// Alias table lines "kalshi name<TAB>polymarket name" (normalized on load).
using TeamAliases = std::map<std::string, std::string>;
bool load_team_aliases(const std::string& path, TeamAliases& out, std::string& error);

// Whether two names refer to the same team: equal after normalization or via an
// alias, or one's tokens are a leading run of the other's (≥ 4 letters).
[[nodiscard]] bool same_team(const std::string& a, const std::string& b, const TeamAliases& aliases);

// A Kalshi soccer market as a SportsMarket on (home, away) from the Polymarket side.
[[nodiscard]] std::optional<SportsMarket> classify_kalshi_soccer(const model::Contract& k, const std::string& home,
                                                                 const std::string& away, const TeamAliases& aliases,
                                                                 std::string& why);

std::vector<Block> build_l4(const std::vector<model::Contract>& contracts, const TeamAliases& aliases = {},
                            L4Report* report = nullptr, const GridLimits& limits = {});

}  // namespace cmb::rel
