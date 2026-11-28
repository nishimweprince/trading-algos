#include "check.hpp"
#include "cmb/detect/master.hpp"
#include "cmb/rel/admission.hpp"
#include "cmb/rel/l4_cross.hpp"

using namespace cmb;
using namespace cmb::model;
using namespace cmb::rel;
using cmb::test::require;
using cmb::test::require_eq;

namespace {
// Rule wording as on both venues (2026-11-28), trimmed.
const char* kPolyWin =
    "If Everton FC wins, this market will resolve to \"Yes\". Otherwise, this market will resolve to \"No\". If the game "
    "is canceled, does not start by Tuesday, December 1, 2026, 11:59 PM ET, or is abandoned with no official result by "
    "that time, this market will resolve to \"No\". In any other case, this market will resolve to \"No\". This market "
    "refers only to the outcome within the first 90 minutes of regular play plus stoppage time.";
const char* kPolyDraw =
    "If the game ends in a draw, this market will resolve to \"Yes\". If the game is canceled, does not start by Tuesday, "
    "December 1, 2026, 11:59 PM ET, or is abandoned with no official result by that time, this market will resolve to "
    "\"Yes\". In any other case, this market will resolve to \"Yes\". This market refers only to the outcome within the "
    "first 90 minutes of regular play plus stoppage time.";
const char* kKalshiWin =
    "If Everton wins the Everton vs Liverpool professional EPL soccer game originally scheduled for Nov 29, 2026 after "
    "90 minutes plus stoppage time (does not include extra time or penalties), then the market resolves to Yes.\n"
    "If the game is cancelled or rescheduled to over 48 hours away, the market will resolve to a fair price.";
constexpr std::int64_t KICK = 1'796'040'000;  // 2026-11-29 12:00 UTC

Contract poly(const std::string& key, const std::string& q, const std::string& item, const char* rules) {
  Contract c;
  c.id = {Venue::P, key};
  c.question = q;
  c.group_item = item;
  c.rules = rules;
  c.sports_type = "moneyline";
  c.outcomes = {"Yes", "No"};
  c.event_id = "PE";
  c.event_title = "Everton FC vs. Liverpool FC";
  c.start_unix = KICK;
  return c;
}
Contract kalshi(const std::string& key, const std::string& item, const std::string& rules) {
  Contract c;
  c.id = {Venue::K, key};
  c.series = "KXEPLGAME";
  c.group_item = item;
  c.rules = rules;
  c.event_title = "Everton vs Liverpool";
  c.event_id = "KXEPLGAME-26NOV29EVELFC";
  c.mutually_exclusive = true;
  c.expected_exp_unix = KICK + 3 * 3600;
  return c;
}
std::vector<Contract> fixture(const std::string& kalshi_rules) {
  return {poly("pe", "Will Everton FC win on 2026-11-29?", "Everton FC", kPolyWin),
          poly("pd", "Will Everton FC vs. Liverpool FC end in a draw?", "Draw", kPolyDraw),
          poly("pl", "Will Liverpool FC win on 2026-11-29?", "Liverpool FC", kPolyWin),
          kalshi("ke", "Everton", kalshi_rules), kalshi("kt", "Tie", kalshi_rules), kalshi("kl", "Liverpool", kalshi_rules)};
}
}  // namespace

CMB_TEST(team_names) {
  require_eq(normalize_team("Brighton & Hove Albion FC"), std::string("brighton and hove albion"), "normalize");
  const TeamAliases none;
  require(same_team("Everton", "Everton FC", none), "FC dropped");
  require(same_team("Brighton", "Brighton & Hove Albion FC", none), "leading tokens");
  require(!same_team("Manchester City", "Manchester United", none), "different clubs");
  require(!same_team("Man", "Manchester City", none), "short prefix refused");
  TeamAliases al{{normalize_team("Man City"), normalize_team("Manchester City")}};
  require(same_team("Man City", "Manchester City FC", al), "alias");
  TeamAliases file;
  std::string error;
  require(load_team_aliases(cmb::test::fixtures_dir() + "/../../config/team_aliases.tsv", file, error), error);
  require(same_team("Spurs", "Tottenham Hotspur FC", file), "alias file");
}

CMB_TEST(no_result_values_from_rules) {
  require_eq(no_result_value(kPolyWin), 0.0, "team win: No");
  require_eq(no_result_value(kPolyDraw), 1.0, "draw: Yes");
  require_eq(no_result_value(kKalshiWin), kFree, "Kalshi fair price");
  require_eq(no_result_value("If the game is canceled this market will resolve 50-50."), 0.5, "50-50");
  require_eq(no_result_value("If the match is canceled this market will resolve to \"0-0\".", true), 1.0, "0-0 market");
  require_eq(no_result_value("If the match is canceled this market will resolve to \"0-0\".", false), 0.0, "other scores");
  require_eq(no_result_value("If the game is canceled it resolves to \"No\". In any other case it will resolve 50-50."), kFree,
             "disagreeing sentences give nothing");
}

// Real-shaped pair: one block over both venues; with Kalshi's fair price on
// cancellation and abandonment there is no guaranteed cross-venue position,
// however far apart the prices.
CMB_TEST(l4_soccer_pair_fair_price_blocks_guarantees) {
  const auto cs = fixture(kKalshiWin);
  L4Report rep;
  const auto bs = build_l4(cs, {}, &rep);
  require_eq(bs.size(), std::size_t{1}, "one fixture pair");
  const auto& b = bs[0];
  require(b.cross_venue && b.members.size() == 6, "both venues' markets");
  require(check_block(b).ok, "admissible");
  const std::size_t n = b.members.size();
  detect::Prices p{std::vector<std::optional<double>>(n), std::vector<std::optional<double>>(n)};
  for (std::size_t i = 0; i < n; ++i) {
    const bool k = b.members[i].venue == Venue::K;
    p.ask[i] = k ? 0.01 : 0.99;
    p.bid[i] = k ? 0.0 : 0.98;
  }
  require(detect::solve_master(b.worlds, p, {0, 0.005, 1e-7}).profit < 1e-9, "no guarantee under fair-price rules");
}

// The same pair if Kalshi stated deterministic outcomes (as Polymarket does):
// then buying Everton on Kalshi and selling it on Polymarket is a guaranteed edge.
CMB_TEST(l4_soccer_pair_with_deterministic_rules_finds_cross_venue_edge) {
  const std::string det =
      "If Everton wins the Everton vs Liverpool professional EPL soccer game after 90 minutes plus stoppage time (does "
      "not include extra time or penalties), then the market resolves to Yes. If the game is cancelled, the market "
      "will resolve to \"No\".";
  auto cs = fixture(det);
  cs[4].rules = "If the soccer game ends in a tie after 90 minutes plus stoppage time (does not include extra time or "
                "penalties) the market resolves to Yes. If the game is cancelled, the market will resolve to \"Yes\".";
  const auto bs = build_l4(cs, {});
  require_eq(bs.size(), std::size_t{1}, "pair");
  const auto& b = bs[0];
  const std::size_t n = b.members.size();
  detect::Prices p{std::vector<std::optional<double>>(n), std::vector<std::optional<double>>(n)};
  for (std::size_t i = 0; i < n; ++i) {
    p.ask[i] = 0.40;
    p.bid[i] = 0.30;
    if (b.members[i].key == "pe") p.bid[i] = 0.45;  // Polymarket bids Everton at 0.45
    if (b.members[i].key == "ke") p.ask[i] = 0.38;  // Kalshi offers Everton at 0.38
  }
  const auto r = detect::solve_master(b.worlds, p, {5, 0.5, 1e-7});
  require(r.profit > 0.069 && r.profit < 0.0701, "0.45 − 0.38 = 0.07, got " + std::to_string(r.profit));
  bool p_leg = false, k_leg = false;
  for (std::size_t i = 0; i < n; ++i)
    if (r.buy[i] > 0 || r.sell[i] > 0) (b.members[i].venue == Venue::P ? p_leg : k_leg) = true;
  require(p_leg && k_leg, "legs on both venues");
}

CMB_TEST(l4_pairing_requires_time_and_teams) {
  auto cs = fixture(kKalshiWin);
  for (auto& c : cs)
    if (c.id.venue == Venue::K) c.expected_exp_unix = KICK + 30 * 3600;  // next day
  require(build_l4(cs, {}).empty(), "expiry outside [kickoff, +6 h]");
  cs = fixture(kKalshiWin);
  for (auto& c : cs)
    if (c.id.venue == Venue::K) c.event_title = "Everton vs Arsenal";
  require(build_l4(cs, {}).empty(), "different opponent");
}
