#include <algorithm>
#include <string>
#include <vector>

#include "check.hpp"
#include "cmb/rel/l2_sports.hpp"

using namespace cmb;
using cmb::test::require;
using cmb::test::require_eq;

namespace {

const std::string kFair =
    "If the game is not started within 48 hours, the market will resolve to a fair price.";

model::Contract kalshi(const std::string& series, const std::string& game, const std::string& suffix,
                       const std::string& title, const std::string& sub, const std::string& strike = "",
                       double floor = 0, const std::string& rules = "") {
  model::Contract c;
  c.id = {model::Venue::K, series + "-" + game + "-" + suffix};
  c.series = series;
  c.event_id = series + "-" + game;
  c.event_title = title;
  c.group_item = sub;
  c.strike_type = strike;
  c.floor_strike = floor;
  c.has_floor = !strike.empty() && strike != "custom";
  c.rules = rules.empty() ? kFair : rules;
  return c;
}

int index_of(const rel::Block& b, const std::string& key) {
  for (std::size_t i = 0; i < b.members.size(); ++i)
    if (b.members[i].key == key) return static_cast<int>(i);
  return -1;
}

const rel::Block* block_with(const std::vector<rel::Block>& bs, const std::string& id) {
  for (const auto& b : bs)
    if (b.id == id) return &b;
  return nullptr;
}

std::vector<model::Contract> nfl_game() {
  const std::string g = "26NOV30CARTB";
  const std::string tie_rule = "If the game ends in a tie, the market will resolve to $0.50 for each team. " + kFair;
  return {
      kalshi("KXNFLGAME", g, "CAR", "Carolina vs Tampa Bay", "Carolina", "structured", 0, tie_rule),
      kalshi("KXNFLGAME", g, "TB", "Carolina vs Tampa Bay", "Tampa Bay", "structured", 0, tie_rule),
      kalshi("KXNFLSPREAD", g, "TB4", "Carolina vs Tampa Bay: Spread", "Tampa Bay wins by over 3.5 points", "greater", 3.5),
      kalshi("KXNFLSPREAD", g, "CAR7", "Carolina vs Tampa Bay: Spread", "Carolina wins by over 6.5 points", "greater", 6.5),
      kalshi("KXNFLTOTAL", g, "45", "Carolina vs Tampa Bay: Total Points", "Over 44.5 points", "greater", 44.5),
      kalshi("KXNFLTIE", g, "Y", "Carolina vs Tampa Bay: Tie", "Game to end in a tie"),
      kalshi("KXNFLWINMARGIN", g, "TB1", "Carolina vs Tampa Bay: Winning Margin", "Tampa Bay by 1 to 6", "custom"),
      kalshi("KXNFLTEAMTOTAL", g, "TB21", "Carolina vs Tampa Bay: Team Total", "Tampa Bay over 20.5 points", "greater", 20.5),
      // Not the full game: left out.
      kalshi("KXNFL1HTOTAL", g, "21", "Carolina vs Tampa Bay: 1st Half Total", "Over 20.5 points", "greater", 20.5,
             "If over 20.5 points are scored in the 1st half. " + kFair),
  };
}

}  // namespace

// NFL margin × total grid: every world respects the implications between
// results, spreads, ties and margins, and a tie pays 0.5 on both results.
CMB_TEST(kalshi_l2_nfl_margin_total_worlds) {
  rel::set_fair_price_coherent(false);
  const auto cs = nfl_game();
  const auto bs = rel::build_l2_kalshi(cs);
  const auto* b = block_with(bs, "L2:K:NFL-26NOV30CARTB");
  require(b != nullptr, "NFL game block built");
  require_eq(b->members.size(), std::size_t{8}, "full-game markets only (1st half left out)");
  const int car = index_of(*b, "KXNFLGAME-26NOV30CARTB-CAR"), tb = index_of(*b, "KXNFLGAME-26NOV30CARTB-TB");
  const int tb4 = index_of(*b, "KXNFLSPREAD-26NOV30CARTB-TB4"), car7 = index_of(*b, "KXNFLSPREAD-26NOV30CARTB-CAR7");
  const int tie = index_of(*b, "KXNFLTIE-26NOV30CARTB-Y"), m16 = index_of(*b, "KXNFLWINMARGIN-26NOV30CARTB-TB1");
  require(car >= 0 && tb >= 0 && tb4 >= 0 && car7 >= 0 && tie >= 0 && m16 >= 0, "members found");
  bool saw_tie = false, saw_free_world = false;
  for (std::size_t w = 0; w < b->worlds.size(); ++w) {
    const double* z = b->worlds.world(w);
    if (std::any_of(z, z + b->members.size(), [](double v) { return v == rel::kFree; }) && z[car] == rel::kFree) {
      saw_free_world = true;  // the fair-price cancellation world
      continue;
    }
    if (z[tb4] == 1.0) require(z[tb] == 1.0 && z[car] == 0.0, "TB by > 3.5 ⇒ TB wins");
    if (z[car7] == 1.0) require(z[car] == 1.0 && z[tb] == 0.0, "CAR by > 6.5 ⇒ CAR wins");
    if (z[tie] == 1.0) {
      saw_tie = true;
      require(z[car] == 0.5 && z[tb] == 0.5 && z[tb4] == 0.0 && z[m16] == 0.0, "a tie pays 0.5 each");
    }
    if (z[m16] == 1.0) require(z[tb] == 1.0 && z[car] == 0.0 && z[tie] == 0.0, "TB by 1–6 ⇒ TB wins");
    require(z[car] + z[tb] == 1.0, "the two results pay 1 between them (0.5 each on a tie)");
  }
  require(saw_tie, "tie states exist in football");
  require(saw_free_world, "conservative: a fair-price cancellation world");
}

// With fair prices taken as coherent, the cancellation world is left out and
// the block says so.
CMB_TEST(kalshi_l2_coherent_fair_price_drops_cancel_world) {
  rel::set_fair_price_coherent(true);
  const auto cs = nfl_game();
  const auto bs = rel::build_l2_kalshi(cs);
  rel::set_fair_price_coherent(false);
  const auto* b = block_with(bs, "L2:K:NFL-26NOV30CARTB");
  require(b != nullptr, "block built");
  const int car = index_of(*b, "KXNFLGAME-26NOV30CARTB-CAR");
  for (std::size_t w = 0; w < b->worlds.size(); ++w) require(b->worlds.at(w, car) != rel::kFree, "no open result payoff");
  require(std::find(b->notes.begin(), b->notes.end(), "fair price taken as coherent: no cancellation world") != b->notes.end(),
          "noted");
}

// Basketball games cannot end tied: no margin-0 states.
CMB_TEST(kalshi_l2_basketball_no_ties) {
  rel::set_fair_price_coherent(true);
  const std::string g = "26NOV30NOSAC";
  std::vector<model::Contract> cs{
      kalshi("KXNBAGAME", g, "NO", "New Orleans vs Sacramento", "New Orleans", "structured"),
      kalshi("KXNBAGAME", g, "SAC", "New Orleans vs Sacramento", "Sacramento", "structured"),
      kalshi("KXNBASPREAD", g, "SAC5", "New Orleans vs Sacramento: Spread", "Sacramento wins by over 4.5 points", "greater", 4.5),
      kalshi("KXNBATOTAL", g, "220", "New Orleans vs Sacramento: Total Points", "Over 219.5 points", "greater", 219.5),
  };
  const auto bs = rel::build_l2_kalshi(cs);
  rel::set_fair_price_coherent(false);
  const auto* b = block_with(bs, "L2:K:NBA-26NOV30NOSAC");
  require(b != nullptr, "NBA block");
  const int no = index_of(*b, "KXNBAGAME-26NOV30NOSAC-NO"), sac = index_of(*b, "KXNBAGAME-26NOV30NOSAC-SAC");
  for (std::size_t w = 0; w < b->worlds.size(); ++w)
    require(b->worlds.at(w, no) + b->worlds.at(w, sac) == 1.0, "exactly one winner in every world");
}

// Soccer goes on the goals grid: home, draw and away are a partition.
CMB_TEST(kalshi_l2_soccer_goals_grid) {
  rel::set_fair_price_coherent(true);
  const std::string g = "26DEC06TOTARS";
  const std::string r = "after 90 minutes plus stoppage time (does not include extra time or penalties). " + kFair;
  std::vector<model::Contract> cs{
      kalshi("KXEPLGAME", g, "TOT", "Tottenham vs Arsenal", "Tottenham", "structured", 0, r),
      kalshi("KXEPLGAME", g, "ARS", "Tottenham vs Arsenal", "Arsenal", "structured", 0, r),
      kalshi("KXEPLGAME", g, "TIE", "Tottenham vs Arsenal", "Tie", "structured", 0, r),
      kalshi("KXEPLSPREAD", g, "ARS2", "Tottenham vs Arsenal: Spread", "Arsenal wins by more than 1.5 goals", "greater", 1.5, r),
      kalshi("KXEPLTOTAL", g, "1", "Tottenham vs Arsenal: Total Goals", "Over 0.5 goals scored", "greater", 0.5, r),
  };
  const auto bs = rel::build_l2_kalshi(cs);
  rel::set_fair_price_coherent(false);
  const auto* b = block_with(bs, "L2:K:EPL-26DEC06TOTARS");
  require(b != nullptr, "EPL block");
  require_eq(b->members.size(), std::size_t{5}, "all five markets");
  const int t = index_of(*b, "KXEPLGAME-26DEC06TOTARS-TOT"), a = index_of(*b, "KXEPLGAME-26DEC06TOTARS-ARS"),
            d = index_of(*b, "KXEPLGAME-26DEC06TOTARS-TIE"), a2 = index_of(*b, "KXEPLSPREAD-26DEC06TOTARS-ARS2"),
            o = index_of(*b, "KXEPLTOTAL-26DEC06TOTARS-1");
  for (std::size_t w = 0; w < b->worlds.size(); ++w) {
    const double* z = b->worlds.world(w);
    // The overflow bucket (≥ 10 goals) leaves results open (kFree): skip those.
    if (z[t] == rel::kFree || z[a] == rel::kFree || z[d] == rel::kFree) continue;
    require(z[t] + z[a] + z[d] == 1.0, "one result");
    if (z[a2] == 1.0) require(z[a] == 1.0 && z[o] == 1.0, "Arsenal by 2+ ⇒ Arsenal win and a goal");
    if (z[d] == 1.0) require(z[a2] == 0.0, "a draw is no Arsenal margin");
  }
}
