#include "check.hpp"
#include "cmb/rel/admission.hpp"
#include "cmb/rel/l3_parsers.hpp"

using namespace cmb;
using namespace cmb::model;
using namespace cmb::rel;
using cmb::test::require;
using cmb::test::require_eq;
using cmb::test::require_near;

namespace {
// Wording as on Polymarket (2026-11-28).
const char* kHigh =
    "This market will immediately resolve to \"Yes\" if any Binance 1 minute candle for Bitcoin (BTC/USDT) from the "
    "creation of this market until 11:59 PM ET on the date specified in the title has a final \"High\" price equal to "
    "or greater than the price specified in the title. Otherwise, this market will resolve to \"No\".";
const char* kLow =
    "This market will resolve to \"Yes\" if any Binance 1 minute candle for BTC/USDT from the creation of this market "
    "through 11:59 PM ET on the last day of the year specified in the title has a final Low price equal to or lower "
    "than the price specified in the title.";

Contract poly(const std::string& key, const std::string& q, const char* rules, std::int64_t created, std::int64_t end,
              const std::string& event = "E") {
  Contract c;
  c.id = {Venue::P, key};
  c.question = q;
  c.rules = rules;
  c.rules_hash = fnv1a64(c.rules);
  c.created_unix = created;
  c.end_unix = end;
  c.event_id = event;
  return c;
}
Contract kalshi(const std::string& key, const std::string& st, double strike, std::int64_t close,
                const std::string& event) {
  Contract c;
  c.id = {Venue::K, key};
  c.series = "KXBTCD";
  c.strike_type = st;
  if (st == "greater") {
    c.floor_strike = strike;
    c.has_floor = true;
  } else {
    c.cap_strike = strike;
    c.has_cap = true;
  }
  c.end_unix = close;
  c.event_id = event;
  c.settlement_sources = {"CF Benchmarks"};
  c.rules = std::string("If the price is ") + (st == "greater" ? "above " : "below ") + std::to_string(strike) +
            ", then the market resolves to Yes.";
  return c;
}
bool has_rel(const std::vector<Relation>& rs, const std::string& a, const std::string& b) {
  for (const auto& r : rs)
    if (r.members[0].key == a && r.members[1].key == b && r.type == RelType::implies) return true;
  return false;
}
constexpr std::int64_t T0 = 1'790'000'000, DAY = 86400;
}  // namespace

CMB_TEST(amounts) {
  require_near(*parse_amount("$150k"), 150000, 0, "k");
  require_near(*parse_amount("$100,000 by"), 100000, 0, "commas");
  require_near(*parse_amount("↓ 60,000"), 60000, 0, "arrow");
  require_near(*parse_amount("$1.25M"), 1.25e6, 0, "M");
  require(!parse_amount("no number here"), "none");
}

CMB_TEST(parse_touch_markets) {
  std::string why;
  auto m = parse_measure(poly("a", "Will Bitcoin hit $100k by September 30, 2026?", kHigh, T0, T0 + 30 * DAY), why);
  require(m && m->kind == MeasureKind::touch_high, "high: " + why);
  require(m->threshold == 100000 && m->underlying == "BTC/USDT" && m->source == "binance:1m:high" && m->tz == "ET",
          "fields");
  require(m->window_start == T0 && m->window_end == T0 + 30 * DAY, "window from creation to end");
  m = parse_measure(poly("b", "Will Bitcoin dip to $60,000 by December 31, 2026?", kLow, T0, T0 + 30 * DAY), why);
  require(m && m->kind == MeasureKind::touch_low && m->threshold == 60000, "low: " + why);
  // Mismatches give nothing.
  require(!parse_measure(poly("c", "Will Bitcoin dip to $60,000?", kHigh, T0, T0 + DAY), why), "dip with High field");
  std::string no_tz = kHigh;
  no_tz.replace(no_tz.find(" ET"), 3, "");
  require(!parse_measure(poly("d", "Will Bitcoin hit $1?", no_tz.c_str(), T0, T0 + DAY), why) && why.find("timezone") != std::string::npos,
          "timezone required");
  require(!parse_measure(poly("e", "Will Bitcoin hit $1?", kHigh, 0, T0 + DAY), why), "creation time required");
  require(!parse_measure(poly("f", "Will Trump win?", "Resolves by AP call.", T0, T0 + DAY), why), "not a measure");
}

CMB_TEST(l3a_threshold_and_time_implications) {
  std::vector<Contract> cs = {
      poly("h150", "Will Bitcoin hit $150k by December 31?", kHigh, T0, T0 + 60 * DAY),
      poly("h120", "Will Bitcoin hit $120k by December 31?", kHigh, T0, T0 + 60 * DAY),
      poly("h120mar", "Will Bitcoin hit $120k by March 31?", kHigh, T0, T0 + 150 * DAY),
      poly("h120late", "Will Bitcoin hit $120k by June 30?", kHigh, T0 + 1, T0 + 240 * DAY),  // created 1 s later
      poly("d60", "Will Bitcoin dip to $60,000 by December 31?", kLow, T0, T0 + 60 * DAY),
      poly("d50", "Will Bitcoin dip to $50,000 by December 31?", kLow, T0, T0 + 60 * DAY),
  };
  L3aReport rep;
  const auto rs = l3a_relations(cs, {}, &rep);
  require(has_rel(rs, "h150", "h120"), "higher touch implies lower");
  require(!has_rel(rs, "h120", "h150"), "not the converse");
  require(has_rel(rs, "h120", "h120mar"), "by Dec implies by Mar (same start)");
  require(!has_rel(rs, "h120", "h120late"), "a window starting 1 s later is not nested (strict)");
  require(has_rel(rs, "d50", "d60"), "dip to 50k implies dip to 60k");
  require(!has_rel(rs, "d60", "d50"), "not the converse");
  require(!has_rel(rs, "h150", "d60") && !has_rel(rs, "d60", "h150"), "high and low never related");
  L3aOptions slack;
  slack.start_slack_s = 1;
  // With slack, h120mar ⇒ h120late is admitted; h120 ⇒ h120late then follows
  // through h120mar, so the transitive reduction keeps only the direct edge.
  const auto with_slack = l3a_relations(cs, slack);
  require(has_rel(with_slack, "h120mar", "h120late"), "slack admits it when configured");
  require(!has_rel(with_slack, "h120", "h120late"), "implied edges are reduced away");
  require(!has_rel(rs, "h150", "h120mar"), "h150 ⇒ h120mar is implied via h120, not stored");
  require_eq(rep.parsed, std::size_t{6}, "all parsed");
  // Blocks: admissible, and every relation holds on its worlds.
  const auto blocks = build_l3a(cs);
  require(!blocks.empty(), "components");
  for (const auto& b : blocks) require(check_block(b).ok, "admissible: " + b.id);
}

CMB_TEST(l3a_kalshi_strike_ladders) {
  const std::int64_t close = T0 + DAY;
  std::vector<Contract> cs = {kalshi("g52", "greater", 52099.99, close, "EV1"), kalshi("g53", "greater", 53099.99, close, "EV1"),
                              kalshi("g54other", "greater", 54099.99, close + 3600, "EV2"),
                              kalshi("l50", "less", 50000, close, "EV1"), kalshi("l49", "less", 49000, close, "EV1")};
  const auto rs = l3a_relations(cs, {});
  require(has_rel(rs, "g53", "g52"), "above 53.1k implies above 52.1k");
  require(!has_rel(rs, "g54other", "g52"), "other event (other hour): no relation");
  require(has_rel(rs, "l49", "l50"), "below 49k implies below 50k");
  for (const auto& r : rs) require(r.members[0].venue == r.members[1].venue, "never across venues in L3a");
}

// PLAN §13 M6: a false L3a relation injected in replay trips the wire. Two
// "hit" markets whose rules claim nested windows, quoted so that selling the
// stronger and buying the weaker looks like a free 0.05; then the stronger
// resolves YES and the weaker NO, which no world of the relation allows.
#include <sstream>

#include "cmb/exec/paper_replay.hpp"

CMB_TEST(l3a_false_relation_trips_in_replay) {
  const std::int64_t S = 1'000'000'000, t0 = 1'795'867'200LL * S;
  auto market = [](const std::string& id, const std::string& q, int k) {
    return std::string("{\"conditionId\":\"") + id + "\",\"question\":\"" + q +
           "\",\"description\":\"Resolves Yes if any Binance 1 minute candle for BTC/USDT from the creation of this "
           "market until 11:59 PM ET has a final High price equal to or greater than the price in the title.\","
           "\"clobTokenIds\":\"[\\\"t" + std::to_string(k) + "\\\",\\\"n" + std::to_string(k) +
           "\\\"]\",\"outcomes\":\"[\\\"Yes\\\",\\\"No\\\"]\",\"startDate\":\"2026-11-01T00:00:00Z\","
           "\"endDate\":\"2026-12-31T00:00:00Z\",\"orderMinSize\":5,\"orderPriceMinTickSize\":0.01,"
           "\"events\":[{\"id\":\"EV\",\"title\":\"BTC\"}]}";
  };
  std::ostringstream rec;
  rec << "{\"type\":\"gamma\",\"data\":{\"markets\":[" << market("h150", "Will Bitcoin hit $150k by December 31?", 1)
      << "," << market("h120", "Will Bitcoin hit $120k by December 31?", 2) << "]}}\n";
  rec << "{\"type\":\"build\"}\n";
  auto book = [&](const char* key, double bid, double ask, std::int64_t t) {
    rec << "{\"type\":\"book\",\"t\":" << t << ",\"exch\":" << t << ",\"venue\":\"P\",\"key\":\"" << key
        << "\",\"bids\":[[" << bid << ",200]],\"asks\":[[" << ask << ",200]]}\n";
  };
  book("h150", 0.40, 0.42, t0);
  book("h120", 0.33, 0.35, t0);  // bid(h150) 0.40 > ask(h120) 0.35
  rec << "{\"type\":\"resolve\",\"t\":" << t0 + 10 * S << ",\"venue\":\"P\",\"key\":\"h150\",\"value\":1}\n";
  rec << "{\"type\":\"resolve\",\"t\":" << t0 + 10 * S << ",\"venue\":\"P\",\"key\":\"h120\",\"value\":0}\n";
  Config cfg;
  cfg.set("CMB_HOLD_P_MS", "0");
  exec::PaperReplay replay(cfg, nullptr);
  std::istringstream in(rec.str());
  std::string error;
  require(replay.run(in, error), error);
  require(replay.detector().stats().acts >= 1, "the L3a window acted");
  require(replay.sim(exec::FillModel::delayed).stats(Layer::L3a).tripwires == 1, "tripwire on the impossible outcome");
  require(replay.kill().active(), "and the kill switch engaged");
}

// One Kalshi spread event holds both teams' "wins by over" markets: those are
// exclusive, never a ladder (2026-11-30 live false relation).
CMB_TEST(l3a_kalshi_spread_teams_are_separate_ladders) {
  const std::int64_t close = T0 + DAY;
  auto spread = [&](const std::string& key, const std::string& sub, double line) {
    Contract c = kalshi(key, "greater", line, close, "KXNBA1HSPREAD-26NOV30OKCBKN");
    c.series = "KXNBA1HSPREAD";
    c.group_item = sub;
    return c;
  };
  std::vector<Contract> cs = {spread("BKN10", "Brooklyn wins by over 9.5 points", 9.5),
                              spread("BKN7", "Brooklyn wins by over 6.5 points", 6.5),
                              spread("OKC11", "Oklahoma City wins by over 10.5 points", 10.5)};
  const auto rs = l3a_relations(cs, {});
  require(has_rel(rs, "BKN10", "BKN7"), "same team: by > 9.5 implies by > 6.5");
  require(!has_rel(rs, "OKC11", "BKN10") && !has_rel(rs, "OKC11", "BKN7") && !has_rel(rs, "BKN10", "OKC11"),
          "no ladder across teams");
}

// Kalshi labels "exactly N" buckets "less" with floor = cap = N, and some "less"
// markets read "above": neither may form a ladder (2026-11-30 false relations).
CMB_TEST(l3a_kalshi_rule_text_must_agree_with_strike_type) {
  const std::int64_t close = T0 + DAY;
  auto exact = [&](const std::string& key, double n) {
    Contract c = kalshi(key, "less", n, close, "KXSTARSHIPSPACE-26");
    c.series = "KXSTARSHIPSPACE";
    c.floor_strike = n;
    c.has_floor = true;
    c.rules = "If exactly " + std::to_string(static_cast<int>(n)) + " Starship launches reach Space in 2026, then the market resolves to Yes.";
    return c;
  };
  std::vector<Contract> cs = {exact("S4", 4), exact("S5", 5), exact("S8", 8)};
  require(l3a_relations(cs, {}).empty(), "exactly-N buckets: no ladder");
  auto opposite = [&](const std::string& key, double x) {
    Contract c = kalshi(key, "less", x, close, "KXPOPVOTEMOVD-28");
    c.series = "KXPOPVOTEMOVD";
    c.rules = "If a member of the democratic party wins the popular vote by a margin above " + std::to_string(x) + "%, then the market resolves to Yes.";
    return c;
  };
  std::vector<Contract> os = {opposite("D1", 1), opposite("D2", 2), opposite("D3", 3)};
  require(l3a_relations(os, {}).empty(), "less with 'above' wording: no ladder");
}
