#include "check.hpp"
#include "cmb/rel/admission.hpp"
#include "cmb/rel/components.hpp"
#include "cmb/rel/l1_groups.hpp"
#include "cmb/rel/l2_sports.hpp"

using namespace cmb;
using namespace cmb::model;
using namespace cmb::rel;
using cmb::test::require;
using cmb::test::require_eq;

namespace {
Contract poly(const std::string& key, const std::string& group, const std::string& rules, const std::string& item = "") {
  Contract c;
  c.id = {Venue::P, key};
  c.neg_risk = !group.empty();
  c.group_id = group;
  c.rules = rules;
  c.rules_hash = fnv1a64(rules);
  c.group_item = item;
  return c;
}
Contract sport(const std::string& key, const std::string& type, const std::string& question, double line = 0,
               bool has_line = false, std::vector<std::string> outcomes = {"Yes", "No"}) {
  Contract c;
  c.id = {Venue::P, key};
  c.sports_type = type;
  c.question = question;
  c.line = line;
  c.has_line = has_line;
  c.outcomes = std::move(outcomes);
  c.event_id = "E1";
  c.event_title = "Auckland FC vs. Wellington Phoenix";
  return c;
}
State goals(int h, int a) {
  State s;
  s.lo[0] = h;
  s.hi[0] = h >= 10 ? kInf : h;
  s.lo[1] = a;
  s.hi[1] = a >= 10 ? kInf : a;
  return s;
}
Relation mkrel(RelType t, std::vector<ContractId> m, Layer layer = Layer::L3a) {
  Relation r;
  r.layer = layer;
  r.type = t;
  r.members = std::move(m);
  r.id = make_id(layer, t, r.members);
  return r;
}
}  // namespace

CMB_TEST(enumerate_partition_and_implication) {
  // a ⇒ b, and {a, c} exclusive: worlds over (a,b,c).
  std::vector<Row> rows;
  compile(mkrel(RelType::implies, {{Venue::P, "a"}, {Venue::P, "b"}}), {0, 1}, rows);
  compile(mkrel(RelType::exclusive, {{Venue::P, "a"}, {Venue::P, "c"}}), {0, 2}, rows);
  WorldSet w;
  require(enumerate_rows(3, rows, w), "enumerate");
  // a=1 forces b=1, c=0: (1,1,0). a=0: b,c free: 4 worlds. Total 5.
  require_eq(w.size(), std::size_t{5}, "world count");
  require(rows_hold(rows, w), "rows hold on their own worlds");
  // A contradiction leaves Φ empty.
  std::vector<Row> bad;
  compile(mkrel(RelType::partition, {{Venue::P, "a"}, {Venue::P, "b"}}), {0, 1}, bad);
  bad.push_back({{{0, -1.0}}, -1.0});  // a = 1
  bad.push_back({{{1, -1.0}}, -1.0});  // b = 1
  WorldSet none;
  enumerate_rows(2, bad, none);
  require(none.empty(), "contradiction gives no worlds");
}

CMB_TEST(enumerate_respects_cap) {
  WorldSet w;
  require(!enumerate_rows(17, {}, w, 1u << 16), "2^17 free worlds exceed the cap");
  require(enumerate_rows(16, {}, w, 1u << 16) && w.size() == 65536, "2^16 fits");
}

CMB_TEST(conjunction_rows) {
  std::vector<Row> rows;
  compile(mkrel(RelType::conjunction, {{Venue::P, "c"}, {Venue::P, "a"}, {Venue::P, "b"}}), {0, 1, 2}, rows);
  WorldSet w;
  enumerate_rows(3, rows, w);
  require_eq(w.size(), std::size_t{4}, "c = a ∧ b has 4 worlds");
  for (std::size_t i = 0; i < w.size(); ++i)
    require_eq(w.at(i, 0), w.at(i, 1) * w.at(i, 2), "c is the product");
}

CMB_TEST(void_world_from_rules) {
  WorldSet w(2);
  w.add({1, 0});
  const std::string fifty = "If the game is cancelled with no make-up, this market resolves 50-50.";
  const std::string plain = "Resolves to the official result.";
  require(add_void_world({&fifty, &plain}, w), "added");
  require_eq(w.size(), std::size_t{2}, "one more world");
  bool found = false;
  for (std::size_t i = 0; i < w.size(); ++i) found = found || (w.at(i, 0) == 0.5 && w.at(i, 1) == kFree);
  require(found, "50-50 member pays 0.5, others free");
  require(!add_void_world({&plain, &plain}, w), "no void wording, no world");
  require_eq(w.expand_free().size(), std::size_t{3}, "free expands to 0 and 1");
}

CMB_TEST(l1_poly_group_classifier) {
  const std::set<std::string> none;
  auto a = poly("a", "g", "Resolves YES if Alpha wins. Exactly one market in this group resolves YES.");
  auto b = poly("b", "g", "Resolves YES if Beta wins.");
  require(classify_poly_group({&a, &b}, none).exhaustive == Exhaustive::rules, "exactly-one proof");
  auto c = poly("c", "g", "If no candidate wins, all markets will resolve No.");
  require(classify_poly_group({&a, &c}, none).exhaustive == Exhaustive::no, "open-ended wins over proof");
  auto o = poly("o", "g", "Resolves YES if Alpha wins. If no other listed candidate wins this resolves to Other.", "Other");
  o.neg_risk_other = true;
  require(classify_poly_group({&b, &o}, none).exhaustive == Exhaustive::no, "negRiskOther placeholder keeps <= 1");
  o.neg_risk_other = false;
  require(classify_poly_group({&b, &o}, none).exhaustive == Exhaustive::rules, "fixed Other fallback");
  auto d = poly("d", "g", "Resolves YES if Delta wins.");
  require(classify_poly_group({&b, &d}, none).exhaustive == Exhaustive::no, "silence is not a proof");
  require(classify_poly_group({&b, &d}, {"g"}).exhaustive == Exhaustive::allow_list, "allow-list");
}

CMB_TEST(l1_kalshi_strike_cover) {
  auto k = [](const std::string& t, const std::string& st, double f, bool hf, double cap, bool hc) {
    Contract c;
    c.id = {Venue::K, t};
    c.strike_type = st;
    c.floor_strike = f;
    c.has_floor = hf;
    c.cap_strike = cap;
    c.has_cap = hc;
    return c;
  };
  auto lo = k("lo", "less", 0, false, 40, true);
  auto mid = k("mid", "between", 40, true, 44, true);
  auto hi = k("hi", "greater", 44, true, 0, false);
  require(classify_kalshi_event({&lo, &mid, &hi}).exhaustive == Exhaustive::strike_cover, "covered");
  require(classify_kalshi_event({&lo, &hi}).exhaustive == Exhaustive::no, "gap 40..44");
  require(classify_kalshi_event({&mid, &hi}).exhaustive == Exhaustive::no, "no low end");
}

CMB_TEST(l1_blocks_and_worlds) {
  std::vector<Contract> cs = {poly("a", "g", "Exactly one market resolves YES."), poly("b", "g", "x"),
                              poly("c", "h", "x"), poly("d", "h", "x"), poly("e", "", "x")};
  const auto blocks = build_l1(cs, {});
  require_eq(blocks.size(), std::size_t{2}, "two groups");
  require(blocks[0].exhaustive && blocks[0].worlds.size() == 2, "partition: one world per member");
  require(!blocks[1].exhaustive && blocks[1].worlds.size() == 3, "at most one: plus the all-NO world");
  require(check_block(blocks[0]).ok && check_block(blocks[1]).ok, "admissible");
}

CMB_TEST(score_grid_payoffs) {
  SportsMarket over25{Kind::total, Team::none, true, 2.5};
  require_eq(payoff(over25, goals(1, 2)), 1.0, "3 goals over 2.5");
  require_eq(payoff(over25, goals(1, 1)), 0.0, "2 goals");
  require_eq(payoff(over25, goals(10, 0)), 1.0, "overflow determines over 2.5");
  SportsMarket under25{Kind::total, Team::none, false, 2.5};
  require_eq(payoff(under25, goals(10, 0)), 0.0, "and under 2.5");
  SportsMarket over11{Kind::total, Team::none, true, 11.5};
  require_eq(payoff(over11, goals(10, 0)), kFree, "overflow leaves over 11.5 open");
  SportsMarket ou2{Kind::total, Team::none, true, 2.0};
  require_eq(payoff(ou2, goals(1, 1)), 0.5, "integer line pushes");
  SportsMarket home{Kind::win, Team::home};
  SportsMarket draw{Kind::win, Team::none};
  SportsMarket away{Kind::win, Team::away};
  require_eq(payoff(home, goals(2, 1)), 1.0, "home win");
  require_eq(payoff(draw, goals(2, 2)), 1.0, "draw");
  require_eq(payoff(away, goals(2, 2)), 0.0, "no away win on draw");
  require_eq(payoff(home, goals(10, 3)), 1.0, "overflow vs 3");
  require_eq(payoff(home, goals(10, 10)), kFree, "overflow vs overflow");
  SportsMarket spread{Kind::spread, Team::home, true, -1.5};
  require_eq(payoff(spread, goals(2, 0)), 1.0, "covers -1.5");
  require_eq(payoff(spread, goals(1, 0)), 0.0, "fails -1.5");
  SportsMarket exact{Kind::exact_score, Team::none, true, 0, 0, 2};
  require_eq(payoff(exact, goals(0, 2)), 1.0, "0-2");
  require_eq(payoff(exact, goals(10, 2)), 0.0, "overflow is never a listed score");
  SportsMarket btts{Kind::btts};
  require_eq(payoff(btts, goals(1, 1)), 1.0, "btts");
  require_eq(payoff(btts, goals(3, 0)), 0.0, "btts no");
  SportsMarket tt{Kind::team_total, Team::away, true, 1.5};
  require_eq(payoff(tt, goals(0, 2)), 1.0, "away over 1.5");
  State half = goals(2, 1);
  half.lo[2] = half.hi[2] = 1;  // H1
  half.lo[3] = half.hi[3] = 1;  // A1
  SportsMarket ht{Kind::ht_win, Team::none};
  require_eq(payoff(ht, half), 1.0, "halftime draw");
  SportsMarket fh{Kind::fh_total, Team::none, true, 1.5};
  require_eq(payoff(fh, half), 1.0, "first half over 1.5");
}

CMB_TEST(classify_sports_markets) {
  const std::string H = "Auckland FC", A = "Wellington Phoenix";
  std::string why;
  auto m = classify(sport("m1", "moneyline", "Will Auckland FC win on 2026-11-29?"), H, A, why);
  require(m && m->kind == Kind::win && m->team == Team::home, "home moneyline");
  m = classify(sport("m2", "moneyline", "Will Auckland FC vs. Wellington Phoenix end in a draw?"), H, A, why);
  require(m && m->team == Team::none, "draw");
  m = classify(sport("t", "totals", "Auckland FC vs. Wellington Phoenix: O/U 2.5", 2.5, true, {"Over", "Under"}), H, A,
               why);
  require(m && m->kind == Kind::total && m->over && m->line == 2.5, "totals over/under outcomes");
  m = classify(sport("s", "spreads", "Spread: Wellington Phoenix (-1.5)"), H, A, why);
  require(m && m->kind == Kind::spread && m->team == Team::away && m->line == -1.5, "spread");
  m = classify(sport("x", "soccer_exact_score", "Exact Score: Auckland FC 0 - 2 Wellington Phoenix?"), H, A, why);
  require(m && m->sh == 0 && m->sa == 2, "exact score");
  require(!classify(sport("p", "soccer_player_goals_plus_assists", "Player G+A"), H, A, why), "props excluded");
  require(!classify(sport("w", "moneyline", "Will Auckland FC beat Wellington Phoenix?"), H, A, why),
          "both teams named: ambiguous");
  require(!classify(sport("o", "moneyline", "Who wins?", 0, false, {"Auckland FC", "Wellington Phoenix"}), H, A, why),
          "team-name outcomes excluded in v1");
}

CMB_TEST(parse_team_titles) {
  std::string h, a;
  require(parse_teams("Auckland FC vs. Wellington Phoenix", h, a) && h == "Auckland FC" && a == "Wellington Phoenix",
          "vs.");
  require(parse_teams("Lakers @ Celtics", h, a) && h == "Celtics" && a == "Lakers", "@ puts home second");
  require(!parse_teams("Premier League Winner", h, a), "not a match");
}

// The paper's Fig. 1(a) relation shape: "NZ 0-2" and "Over 2.5" are exclusive
// (0-2 has 2 goals). Fig. 1(b): Over 3.5 ⇒ Over 2.5.
CMB_TEST(l2_block_derives_relations) {
  std::vector<Contract> cs = {
      sport("ex02", "soccer_exact_score", "Exact Score: Auckland FC 0 - 2 Wellington Phoenix?"),
      sport("o25", "totals", "O/U 2.5", 2.5, true, {"Over", "Under"}),
      sport("o35", "totals", "O/U 3.5", 3.5, true, {"Over", "Under"}),
      sport("prop", "soccer_player_goals_plus_assists", "Player"),
  };
  const auto blocks = build_l2(cs);
  require_eq(blocks.size(), std::size_t{1}, "one match");
  const auto& b = blocks[0];
  require_eq(b.members.size(), std::size_t{3}, "prop excluded");
  require(check_block(b).ok, "admissible");
  auto has = [&](RelType t, const std::string& x, const std::string& y) {
    for (const auto& r : b.relations)
      if (r.type == t && r.members[0].key == x && r.members[1].key == y) return true;
    return false;
  };
  require(has(RelType::exclusive, "ex02", "o25"), "0-2 excludes over 2.5");
  require(has(RelType::implies, "o35", "o25"), "over 3.5 implies over 2.5");
  require(!has(RelType::implies, "o25", "o35"), "not the converse");
  require(has(RelType::implies, "ex02", "o25") == false, "0-2 does not imply over 2.5");
}

CMB_TEST(l2_state_cap_drops_least_used) {
  std::vector<Contract> cs = {
      sport("o25", "totals", "O/U 2.5", 2.5, true, {"Over", "Under"}),
      sport("ml", "moneyline", "Will Auckland FC win?"),
      sport("c9", "total_corners", "Corners O/U 9.5", 9.5, true, {"Over", "Under"}),
  };
  GridLimits small;
  small.max_states = 200;  // 11×11 goals fit; × 12×12 corners do not
  const auto b = build_l2(cs, small).at(0);
  require_eq(b.members.size(), std::size_t{2}, "corners market dropped");
  const auto full = build_l2(cs).at(0);
  require_eq(full.members.size(), std::size_t{3}, "fits under the default cap");
}

CMB_TEST(components_split_by_layer) {
  std::vector<Relation> rs = {
      mkrel(RelType::implies, {{Venue::P, "a"}, {Venue::P, "b"}}),
      mkrel(RelType::implies, {{Venue::P, "b"}, {Venue::P, "c"}}),
      mkrel(RelType::exclusive, {{Venue::P, "x"}, {Venue::P, "y"}}),
      mkrel(RelType::implies, {{Venue::P, "c"}, {Venue::P, "x"}}, Layer::L3b),  // other layer: no join
  };
  const auto blocks = build_components(Layer::L3a, rs, 16);
  require_eq(blocks.size(), std::size_t{2}, "two components");
  require_eq(blocks[0].members.size(), std::size_t{3}, "a-b-c");
  require_eq(blocks[0].worlds.size(), std::size_t{4}, "chain a⇒b⇒c has 4 worlds");
}

CMB_TEST(history_and_rules_hash) {
  std::vector<Relation> rs = {mkrel(RelType::implies, {{Venue::P, "a"}, {Venue::P, "b"}})};
  Resolutions res{{{Venue::P, "a"}, 1.0}, {{Venue::P, "b"}, 0.0}};
  require_eq(historical_violations(rs, res).size(), std::size_t{1}, "a=1, b=0 violates a ⇒ b");
  res[{Venue::P, "b"}] = 1.0;
  require(historical_violations(rs, res).empty(), "consistent");
  rs[0].rules_hashes = {11, 22};
  require(suspend_on_rules_change(rs, {{{Venue::P, "a"}, 11}}).empty(), "unchanged");
  require_eq(suspend_on_rules_change(rs, {{{Venue::P, "b"}, 23}}).size(), std::size_t{1}, "changed");
  require(rs[0].status == Status::suspended, "suspended");
}
