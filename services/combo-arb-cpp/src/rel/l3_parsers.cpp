#include "cmb/rel/l3_parsers.hpp"

#include <algorithm>
#include <cctype>
#include <cmath>
#include <map>
#include <regex>

#include "cmb/rel/components.hpp"

namespace cmb::rel {

namespace {

std::string lower(std::string s) {
  for (auto& ch : s) ch = static_cast<char>(std::tolower(static_cast<unsigned char>(ch)));
  return s;
}

bool has(const std::string& t, const char* needle) { return t.find(needle) != std::string::npos; }

// The quoted pair in Binance-style rules: "BTC/USDT" (also "BTCUSDT").
std::string pair_of(const std::string& rules) {
  static const std::regex re(R"(\b([A-Z0-9]{2,10})/?(USDT|USDC|USD|BUSD)\b)");
  std::smatch m;
  if (std::regex_search(rules, m, re)) return m[1].str() + "/" + m[2].str();
  return "";
}

std::string exchange_of(const std::string& t) {
  for (const char* x : {"binance", "coinbase", "kraken", "bybit", "okx", "chainlink", "pyth", "tradingview", "volmex",
                        "cf benchmarks"})
    if (has(t, x)) return x;
  return "";
}

// "Brooklyn wins by over 9.5 points" → "brooklyn wins by over # points".
std::string ladder_subject(const std::string& sub) {
  static const std::regex num(R"([-+]?\$?\d[\d,]*(?:\.\d+)?%?)");
  std::string s = std::regex_replace(lower(sub), num, "#");
  std::string out;
  for (const char ch : s)
    if (!(ch == ' ' && (out.empty() || out.back() == ' '))) out += ch;
  while (!out.empty() && out.back() == ' ') out.pop_back();
  return out;
}

}  // namespace

std::optional<double> parse_amount(const std::string& text) {
  static const std::regex re(R"((\d[\d,]*(?:\.\d+)?)\s*([kKmMbB])?\b)");
  std::smatch m;
  if (!std::regex_search(text, m, re)) return std::nullopt;
  std::string num = m[1].str();
  num.erase(std::remove(num.begin(), num.end(), ','), num.end());
  double v = std::stod(num);
  if (m[2].matched) {
    const char s = static_cast<char>(std::tolower(static_cast<unsigned char>(m[2].str()[0])));
    v *= s == 'k' ? 1e3 : s == 'm' ? 1e6 : 1e9;
  }
  return v;
}

std::optional<Measure> parse_measure(const model::Contract& c, std::string& why) {
  Measure m;
  m.id = c.id;
  m.event_id = c.event_id;
  if (c.id.venue == model::Venue::K) {
    // Within one Kalshi event the index, time and rules are shared: the series
    // and the event's close time are the source and instant.
    if (c.strike_type == "greater" && c.has_floor) {
      m.kind = MeasureKind::close_above;
      m.threshold = c.floor_strike;
    } else if (c.strike_type == "less" && c.has_cap) {
      m.kind = MeasureKind::close_below;
      m.threshold = c.cap_strike;
    } else {
      why = "kalshi strike_type " + c.strike_type;
      return std::nullopt;
    }
    // strike_type alone is not trusted (2026-11-30 sweep of 49k markets): "exactly
    // N" buckets come as "less" with floor = cap = N (KXSTARSHIPSPACE, a false
    // ladder that acted in paper), and some "less" markets read "above". The rule
    // text must say the same direction, and nothing of a bucket.
    {
      const std::string primary = lower(c.rules.substr(0, c.rules.find('\n')));
      static const std::regex up(R"(\b(above|more than|over|at least|exceeds?|greater than|or more|higher than)\b)");
      static const std::regex down(R"(\b(below|less than|under|fewer than|at most|or less|lower than)\b)");
      static const std::regex bucket(R"(\b(exactly|between)\b)");
      const bool u = std::regex_search(primary, up), d = std::regex_search(primary, down);
      if ((c.has_floor && c.has_cap) || std::regex_search(primary, bucket)) {
        why = "kalshi bucket, not a ladder";
        return std::nullopt;
      }
      if (m.kind == MeasureKind::close_above ? !(u && !d) : !(d && !u)) {
        why = "kalshi rule text does not say " + c.strike_type;
        return std::nullopt;
      }
    }
    // The subject is part of the ladder: one Kalshi event can hold several
    // (a spread event has "Brooklyn wins by over 9.5" AND "Oklahoma City wins by
    // over 10.5", which are exclusive, not nested; 2026-11-30, exposed once fair
    // prices were taken as coherent). The sub-title with its numbers blanked
    // names it; differently worded members only split a ladder, which is safe.
    m.underlying = c.series + "|" + ladder_subject(c.group_item);
    m.source = "kalshi:" + c.series + ":" + (c.settlement_sources.empty() ? "" : c.settlement_sources.front());
    m.tz = "";
    m.window_end = c.end_unix;
    m.window_start = c.end_unix;
    if (c.end_unix == 0) {
      why = "no close time";
      return std::nullopt;
    }
    return m;
  }
  const std::string q = lower(c.question);
  const std::string rules = c.rules;
  const std::string r = lower(rules);
  const bool high = has(r, "\"high\"") || has(r, "high price") || has(r, "“high”") || has(r, "final high") ||
                    has(r, "high value");
  const bool low = has(r, "\"low\"") || has(r, "low price") || has(r, "“low”") || has(r, "final low");
  const bool any_candle = has(r, "any ") && has(r, "candle");
  if (!any_candle || high == low) {
    why = "not a single-field candle touch market";
    return std::nullopt;
  }
  const bool up_words = has(q, " hit ") || has(q, "reach");
  const bool down_words = has(q, "dip") || has(q, "fall to") || has(q, "drop to");
  if (high && (!up_words || down_words)) {
    why = "question and High field disagree";
    return std::nullopt;
  }
  if (low && !down_words) {
    why = "question and Low field disagree";
    return std::nullopt;
  }
  m.kind = high ? MeasureKind::touch_high : MeasureKind::touch_low;
  // The threshold is "specified in the title": take it from the question.
  const auto dollar = c.question.find('$');
  const auto amount = parse_amount(dollar != std::string::npos ? c.question.substr(dollar) : c.question);
  if (!amount) {
    why = "no threshold in the question";
    return std::nullopt;
  }
  m.threshold = *amount;
  m.underlying = pair_of(rules);
  const std::string ex = exchange_of(r);
  if (m.underlying.empty() || ex.empty()) {
    why = "no exchange/pair in the rules";
    return std::nullopt;
  }
  const std::string candle = has(r, "1 minute") || has(r, "1-minute") ? "1m" : "";
  if (candle.empty()) {
    why = "candle size unclear";
    return std::nullopt;
  }
  m.source = ex + ":" + candle + ":" + (high ? "high" : "low");
  m.tz = has(rules, " ET") || has(r, "et timezone") ? "ET" : has(rules, "UTC") ? "UTC" : "";
  if (m.tz.empty()) {
    why = "timezone not stated";
    return std::nullopt;
  }
  // The window: from the market's creation (stated) to endDate.
  if (has(r, "creation of this market")) {
    m.window_start = c.created_unix;
  } else {
    why = "window start not stated as the market's creation";
    return std::nullopt;
  }
  m.window_end = c.end_unix;
  if (m.window_start == 0 || m.window_end == 0 || m.window_start >= m.window_end) {
    why = "window times missing";
    return std::nullopt;
  }
  return m;
}

namespace {

// a ⇒ b?
bool implies(const Measure& a, const Measure& b, const L3aOptions& o) {
  if (a.kind != b.kind || a.underlying != b.underlying || a.source != b.source || a.tz != b.tz) return false;
  if (a.id.venue != b.id.venue) return false;
  switch (a.kind) {
    case MeasureKind::touch_high:
    case MeasureKind::touch_low: {
      const bool nested = b.window_start <= a.window_start + o.start_slack_s && a.window_end <= b.window_end;
      if (!nested) return false;
      const bool stronger = a.kind == MeasureKind::touch_high ? a.threshold >= b.threshold : a.threshold <= b.threshold;
      // Identical measures are the same contract twice; not a relation.
      const bool same = a.threshold == b.threshold && a.window_start == b.window_start && a.window_end == b.window_end;
      return stronger && !same;
    }
    case MeasureKind::close_above:
      return a.event_id == b.event_id && a.window_end == b.window_end && a.threshold > b.threshold;
    case MeasureKind::close_below:
      return a.event_id == b.event_id && a.window_end == b.window_end && a.threshold < b.threshold;
  }
  return false;
}

}  // namespace

std::vector<Relation> l3a_relations(const std::vector<model::Contract>& contracts, const L3aOptions& o,
                                    L3aReport* report) {
  std::map<std::string, std::vector<std::pair<Measure, const model::Contract*>>> by_key;
  for (const auto& c : contracts) {
    std::string why;
    if (auto m = parse_measure(c, why)) {
      if (report) ++report->parsed;
      // Close-at strikes relate only within one event (one instant): key them by
      // event, so each key is a short chain.
      const bool close = m->kind == MeasureKind::close_above || m->kind == MeasureKind::close_below;
      by_key[std::string(1, model::venue_char(c.id.venue)) + "|" + m->underlying + "|" + m->source + "|" + m->tz +
             (close ? "|" + m->event_id + "|" + std::to_string(static_cast<int>(m->kind)) : "")]
          .push_back({*m, &c});
    } else if (report) {
      ++report->rejected;
      if (report->reasons.size() < 200 && why != "not a single-field candle touch market" &&
          why.rfind("kalshi strike_type", 0) != 0)
        report->reasons.push_back(c.id.str() + ": " + why);
    }
  }
  std::vector<Relation> out;
  for (auto& [key, ms] : by_key) {
    std::sort(ms.begin(), ms.end(), [](const auto& x, const auto& y) { return x.first.id < y.first.id; });
    const std::size_t n = ms.size();
    auto emit = [&](std::size_t i, std::size_t j) {
      Relation r;
      r.layer = Layer::L3a;
      r.type = RelType::implies;
      r.members = {ms[i].first.id, ms[j].first.id};
      r.rules_hashes = {ms[i].second->rules_hash, ms[j].second->rules_hash};
      r.id = make_id(Layer::L3a, RelType::implies, r.members);
      r.evidence = ms[i].second->question + " => " + ms[j].second->question + " [" + key + "]";
      out.push_back(std::move(r));
    };
    const MeasureKind kind = ms.front().first.kind;
    if (kind == MeasureKind::close_above || kind == MeasureKind::close_below) {
      // One instant, one source: a total order by threshold. Neighbours only.
      std::vector<std::size_t> idx(n);
      for (std::size_t i = 0; i < n; ++i) idx[i] = i;
      std::sort(idx.begin(), idx.end(), [&](std::size_t x, std::size_t y) {
        return ms[x].first.threshold != ms[y].first.threshold ? ms[x].first.threshold < ms[y].first.threshold
                                                              : ms[x].first.id < ms[y].first.id;
      });
      for (std::size_t k = 0; k + 1 < n; ++k) {
        const std::size_t lo = idx[k], hi = idx[k + 1];
        if (ms[lo].first.threshold == ms[hi].first.threshold) continue;  // equal strikes: no strict implication
        if (kind == MeasureKind::close_above) emit(hi, lo);  // above the higher ⇒ above the lower
        else emit(lo, hi);                                    // below the lower ⇒ below the higher
      }
      continue;
    }
    // The implication order, then its transitive reduction: a ⇒ b is kept only
    // if no c has a ⇒ c ⇒ b. The rows give the same Φ, and a Kalshi ladder of
    // 188 strikes becomes a chain of 187 rows instead of 17k.
    std::vector<std::vector<char>> imp(n, std::vector<char>(n, 0));
    for (std::size_t i = 0; i < n; ++i)
      for (std::size_t j = 0; j < n; ++j) imp[i][j] = i != j && implies(ms[i].first, ms[j].first, o);
    for (std::size_t i = 0; i < n; ++i)
      for (std::size_t j = 0; j < n; ++j) {
        if (!imp[i][j]) continue;
        bool through = false;
        for (std::size_t k = 0; k < n && !through; ++k) through = k != i && k != j && imp[i][k] && imp[k][j];
        if (through) continue;
        emit(i, j);
      }
  }
  if (report) report->relations = out.size();
  return out;
}

std::vector<Block> build_l3a(const std::vector<model::Contract>& contracts, const L3aOptions& o, L3aReport* report) {
  auto rels = l3a_relations(contracts, o, report);
  auto blocks = build_components(Layer::L3a, rels, o.max_members);
  // Void worlds from the members' rules, as for the other layers.
  std::map<model::ContractId, const model::Contract*> by_id;
  for (const auto& c : contracts) by_id[c.id] = &c;
  for (auto& b : blocks) {
    if (b.worlds.empty()) continue;
    std::vector<const std::string*> rules;
    for (const auto& m : b.members) rules.push_back(&by_id.at(m)->rules);
    if (add_void_world(rules, b.worlds)) b.notes.push_back("void world");
  }
  return blocks;
}

}  // namespace cmb::rel
