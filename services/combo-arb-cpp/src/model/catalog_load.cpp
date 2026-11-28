#include "cmb/model/catalog_load.hpp"

#include <map>

#include "cmb/common/time.hpp"

namespace cmb::model {

namespace {
std::string str(const json::Value& v) { return v.is_string() ? v.string() : std::string(v.raw()); }

// Gamma encodes clobTokenIds as a string holding a JSON array.
std::vector<std::string> string_list(const json::Value& v) {
  std::vector<std::string> out;
  if (v.is_array()) {
    for (const auto item : v) out.push_back(str(item));
    return out;
  }
  if (!v.is_string()) return out;
  const std::string inner = v.string();
  json::Document doc;
  if (!doc.parse(inner) || !doc.root().is_array()) return out;
  for (const auto item : doc.root()) out.push_back(str(item));
  return out;
}

std::int64_t unix_of(const json::Value& v) {
  std::int64_t t = 0;
  if (v.is_string() && iso_to_unix(v.raw(), t)) return t;
  return 0;
}
}  // namespace

bool parse_gamma_market(const json::Value& m, Contract& c, std::string& error) {
  c = Contract{};
  c.id.venue = Venue::P;
  c.id.key = str(m["conditionId"]);
  if (c.id.key.empty()) {
    error = "no conditionId";
    return false;
  }
  if (m["closed"].boolean_or(false)) {
    error = "closed";
    return false;
  }
  // Only markets with a live order book (both flags are absent in older fixtures).
  if (!m["acceptingOrders"].boolean_or(true) || !m["enableOrderBook"].boolean_or(true)) {
    error = "not accepting orders";
    return false;
  }
  const auto tokens = string_list(m["clobTokenIds"]);
  if (tokens.size() != 2) {
    error = "clobTokenIds";
    return false;
  }
  c.yes_token = tokens[0];
  c.no_token = tokens[1];
  c.question = str(m["question"]);
  c.rules = str(m["description"]);
  c.rules_hash = fnv1a64(c.rules);
  c.group_item = str(m["groupItemTitle"]);
  c.neg_risk = m["negRisk"].boolean_or(false);
  c.neg_risk_other = m["negRiskOther"].boolean_or(false);
  if (c.neg_risk) c.group_id = str(m["negRiskMarketID"]);
  c.sports_type = str(m["sportsMarketType"]);
  double line = 0;
  if (m["line"].number(line)) {
    c.line = line;
    c.has_line = true;
  }
  c.seconds_delay = m["secondsDelay"].number_or(0);
  c.fee_type = str(m["feeType"]);
  // Fees from Gamma's feeSchedule (rate, exponent); a market with fees off pays 0.
  if (const auto fs = m["feeSchedule"]; fs.is_object() && m["feesEnabled"].boolean_or(true)) {
    c.fee_rate = fs["rate"].number_or(0);
    c.fee_exponent = fs["exponent"].number_or(1);
  } else {
    c.fee_rate = m["feeRate"].number_or(0);  // hand-written fixtures
  }
  c.resolution_source = str(m["resolutionSource"]);
  {
    std::int64_t t = 0;
    if (m["gameStartTime"].is_string() && iso_to_unix(m["gameStartTime"].raw(), t)) c.start_unix = t;
  }
  c.tick = m["orderPriceMinTickSize"].number_or(0.01);
  c.min_size = m["orderMinSize"].number_or(5);
  c.end_unix = unix_of(m["endDate"]);
  c.created_unix = unix_of(m["startDate"]);
  const auto events = m["events"];
  if (events.is_array() && events.size() > 0) {
    c.event_id = str(events.at(0)["id"]);
    c.event_title = str(events.at(0)["title"]);
  }
  c.outcomes = string_list(m["outcomes"]);
  return true;
}

void parse_gamma_page(const json::Value& root, std::vector<Contract>& out, std::size_t& skipped) {
  // An array, Gamma keyset {"markets":[…],"next_cursor":…}, or {"data":[…]}.
  const auto list = root.is_array() ? root : root["markets"].is_array() ? root["markets"] : root["data"];
  if (!list.is_array()) return;
  for (const auto m : list) {
    Contract c;
    std::string error;
    if (parse_gamma_market(m, c, error))
      out.push_back(std::move(c));
    else
      ++skipped;
  }
}

void parse_kalshi_events_page(const json::Value& root, const json::Value& fee_mults, std::vector<Contract>& out,
                              std::size_t& skipped) {
  for (const auto ev : root["events"]) {
    const std::string series = str(ev["series_ticker"]);
    const double mult = fee_mults[series].number_or(0.07);
    std::string error;
    if (!parse_kalshi_event(ev, mult, out, error)) ++skipped;
  }
}

bool parse_kalshi_event(const json::Value& root, double fee_mult, std::vector<Contract>& out, std::string& error) {
  const auto ev = root["event"].is_object() ? root["event"] : root;
  const std::string event_ticker = str(ev["event_ticker"]);
  if (event_ticker.empty()) {
    error = "no event_ticker";
    return false;
  }
  const bool me = ev["mutually_exclusive"].boolean_or(false);
  std::vector<std::string> sources;
  for (const auto s : ev["settlement_sources"]) sources.push_back(str(s["name"]));
  // Markets nested in the event, or alongside it ({"event":…,"markets":[…]}).
  auto markets = ev["markets"];
  if (!markets.is_array()) markets = root["markets"];
  if (!markets.is_array()) {
    error = "no markets";
    return false;
  }
  for (const auto m : markets) {
    Contract c;
    c.id.venue = Venue::K;
    c.id.key = str(m["ticker"]);
    if (c.id.key.empty()) continue;
    c.event_id = event_ticker;
    c.series = str(ev["series_ticker"]);
    c.mutually_exclusive = me;
    if (me) c.group_id = event_ticker;
    c.collateral_return_type = str(ev["collateral_return_type"]);
    c.question = str(m["title"]);
    c.event_title = str(ev["title"]);
    c.expected_exp_unix = unix_of(m["expected_expiration_time"]);
    c.group_item = str(m["yes_sub_title"]);
    c.rules = str(m["rules_primary"]) + "\n" + str(m["rules_secondary"]);
    c.rules_hash = fnv1a64(c.rules);
    c.strike_type = str(m["strike_type"]);
    c.has_floor = m["floor_strike"].number(c.floor_strike);
    c.has_cap = m["cap_strike"].number(c.cap_strike);
    c.can_close_early = m["can_close_early"].boolean_or(false);
    if (m["status"].is_string() && m["status"].raw() != "active" && m["status"].raw() != "open") continue;
    c.end_unix = unix_of(m["close_time"]);
    c.settlement_sources = sources;
    c.kalshi_fee_mult = fee_mult;
    c.tick = 0.01;
    c.min_size = 1;
    out.push_back(std::move(c));
  }
  return true;
}

void dedupe_latest(std::vector<Contract>& cs) {
  std::map<ContractId, std::size_t> last;
  for (std::size_t i = 0; i < cs.size(); ++i) last[cs[i].id] = i;
  std::vector<Contract> out;
  out.reserve(last.size());
  for (std::size_t i = 0; i < cs.size(); ++i)
    if (last[cs[i].id] == i) out.push_back(std::move(cs[i]));
  cs = std::move(out);
}

}  // namespace cmb::model
