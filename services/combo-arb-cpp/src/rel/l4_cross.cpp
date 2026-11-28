#include "cmb/rel/l4_cross.hpp"

#include <algorithm>
#include <cctype>
#include <fstream>
#include <sstream>

namespace cmb::rel {

namespace {

std::string lower(std::string s) {
  for (auto& ch : s) ch = static_cast<char>(std::tolower(static_cast<unsigned char>(ch)));
  return s;
}

std::vector<std::string> tokens(const std::string& s) {
  std::vector<std::string> out;
  std::istringstream in(s);
  std::string t;
  while (in >> t) out.push_back(t);
  return out;
}

bool regulation_only(const std::string& rules) {
  const std::string t = lower(rules);
  const bool ninety = t.find("90 minutes") != std::string::npos;
  const bool extra_out = t.find("does not include extra time") != std::string::npos ||
                         t.find("first 90 minutes of regular play") != std::string::npos ||
                         t.find("regulation") != std::string::npos;
  return ninety && extra_out;
}

void note(L4Report* r, const std::string& s) {
  if (r && r->reasons.size() < 200) r->reasons.push_back(s);
}

}  // namespace

std::string normalize_team(const std::string& name) {
  std::string s;
  for (const char c : lower(name)) {
    if (c == '&') s += " and ";
    else if (std::isalnum(static_cast<unsigned char>(c)) || (static_cast<unsigned char>(c) >= 0x80)) s.push_back(c);
    else s.push_back(' ');
  }
  static const std::vector<std::string> drop = {"fc", "afc", "cf", "sc", "ac", "cd", "fk", "sk", "bk", "if", "club", "the"};
  std::string out;
  for (const auto& t : tokens(s)) {
    if (std::find(drop.begin(), drop.end(), t) != drop.end()) continue;
    if (!out.empty()) out.push_back(' ');
    out += t;
  }
  return out;
}

bool load_team_aliases(const std::string& path, TeamAliases& out, std::string& error) {
  std::ifstream in(path);
  if (!in) {
    error = "cannot read " + path;
    return false;
  }
  std::string line;
  while (std::getline(in, line)) {
    if (line.empty() || line[0] == '#') continue;
    const auto tab = line.find('\t');
    if (tab == std::string::npos) continue;
    out[normalize_team(line.substr(0, tab))] = normalize_team(line.substr(tab + 1));
  }
  return true;
}

bool same_team(const std::string& a, const std::string& b, const TeamAliases& aliases) {
  const std::string x = normalize_team(a), y = normalize_team(b);
  if (x.empty() || y.empty()) return false;
  if (x == y) return true;
  if (const auto it = aliases.find(x); it != aliases.end() && it->second == y) return true;
  if (const auto it = aliases.find(y); it != aliases.end() && it->second == x) return true;
  const auto tx = tokens(x), ty = tokens(y);
  const auto& shorter = tx.size() <= ty.size() ? tx : ty;
  const auto& longer = tx.size() <= ty.size() ? ty : tx;
  if (shorter.empty() || shorter.front().size() < 4) return false;
  for (std::size_t i = 0; i < shorter.size(); ++i)
    if (shorter[i] != longer[i]) return false;
  return true;
}

std::optional<SportsMarket> classify_kalshi_soccer(const model::Contract& k, const std::string& home,
                                                   const std::string& away, const TeamAliases& aliases,
                                                   std::string& why) {
  SportsMarket m;
  const std::string series = k.series;
  auto ends_with = [&](const char* suf) {
    const std::string s(suf);
    return series.size() >= s.size() && series.compare(series.size() - s.size(), s.size(), s) == 0;
  };
  if (ends_with("GAME")) {
    m.kind = Kind::win;
    if (lower(k.group_item) == "tie") {
      m.team = Team::none;
      return m;
    }
    const bool h = same_team(k.group_item, home, aliases), a = same_team(k.group_item, away, aliases);
    if (h == a) {
      why = "kalshi team unclear: " + k.group_item;
      return std::nullopt;
    }
    m.team = h ? Team::home : Team::away;
    return m;
  }
  if (ends_with("TOTAL") && k.strike_type == "greater" && k.has_floor) {
    m.kind = Kind::total;
    m.over = true;
    m.line = k.floor_strike;
    return m;
  }
  why = "kalshi series not mapped: " + series;
  return std::nullopt;
}

std::vector<Block> build_l4(const std::vector<model::Contract>& contracts, const TeamAliases& aliases,
                            L4Report* report, const GridLimits& limits) {
  // Polymarket matches (event id → markets) with a kickoff time.
  struct PolyMatch {
    std::string home, away;
    std::int64_t kickoff = 0;
    std::vector<const model::Contract*> markets;
    bool regulation = true;
  };
  std::map<std::string, PolyMatch> poly;
  // Kalshi soccer events grouped by fixture: (normalized title teams, date).
  struct KalshiFixture {
    std::string a, b;
    std::int64_t expiry = 0;
    std::vector<const model::Contract*> markets;
    bool regulation = true;
  };
  std::map<std::string, KalshiFixture> kalshi;
  for (const auto& c : contracts) {
    if (c.id.venue == model::Venue::P && !c.sports_type.empty() && c.start_unix > 0) {
      // "X vs. Y - More Markets" and the main event share the kickoff; key by teams + kickoff.
      std::string h, a;
      if (!parse_teams(c.event_title, h, a)) continue;
      auto& pm = poly[normalize_team(h) + "|" + normalize_team(a) + "|" + std::to_string(c.start_unix)];
      pm.home = h;
      pm.away = a;
      pm.kickoff = c.start_unix;
      pm.markets.push_back(&c);

    } else if (c.id.venue == model::Venue::K && lower(c.rules).find("soccer") != std::string::npos) {
      std::string title = c.event_title;
      if (const auto colon = title.find(':'); colon != std::string::npos) title = title.substr(0, colon);
      std::string a, b;
      if (!parse_teams(title, a, b) || c.expected_exp_unix == 0) continue;
      // One fixture per team pair and day of expiry.
      auto& kf = kalshi[normalize_team(a) + "|" + normalize_team(b) + "|" + std::to_string(c.expected_exp_unix / 86400)];
      kf.a = a;
      kf.b = b;
      kf.expiry = std::max(kf.expiry, c.expected_exp_unix);
      kf.markets.push_back(&c);

    }
  }
  if (report) {
    report->poly_matches = poly.size();
    report->kalshi_events = kalshi.size();
  }
  std::vector<Block> out;
  for (auto& [pkey, pm] : poly) {
    for (auto& [kkey, kf] : kalshi) {
      const bool teams = (same_team(kf.a, pm.home, aliases) && same_team(kf.b, pm.away, aliases)) ||
                         (same_team(kf.a, pm.away, aliases) && same_team(kf.b, pm.home, aliases));
      if (!teams) continue;
      if (kf.expiry < pm.kickoff || kf.expiry > pm.kickoff + 6 * 3600) continue;
      if (report) ++report->pairs;
      // Rule-difference check, per market: only markets whose own rules say
      // 90 minutes + stoppage time with no extra time take part.
      std::vector<const model::Contract*> used;
      std::vector<SportsMarket> ms;
      std::vector<std::string> notes;
      std::size_t dropped = 0;
      for (const auto* c : pm.markets) {
        std::string why;
        if (!regulation_only(c->rules)) {
          ++dropped;
          continue;
        }
        // Only the kinds Kalshi lists (match result, totals): the rest are L2's.
        if (auto m = classify(*c, pm.home, pm.away, why); m && (m->kind == Kind::win || m->kind == Kind::total)) {
          used.push_back(c);
          ms.push_back(*m);
        }
      }
      const std::size_t poly_n = used.size();
      for (const auto* c : kf.markets) {
        std::string why;
        if (!regulation_only(c->rules)) {
          ++dropped;
          continue;
        }
        if (auto m = classify_kalshi_soccer(*c, pm.home, pm.away, aliases, why)) {
          used.push_back(c);
          ms.push_back(*m);
        } else {
          notes.push_back("excluded " + c->id.key + ": " + why);
        }
      }
      if (dropped > 0) notes.push_back(std::to_string(dropped) + " markets without a 90-minute settlement statement");
      if (poly_n == 0 || used.size() == poly_n) {  // needs both venues
        if (report) ++report->rule_rejects;
        note(report, pm.home + " vs " + pm.away + ": no market pair settles on the same period");
        continue;
      }
      Block b = grid_block(Layer::L4, "L4:" + pkey + "|" + kkey, std::move(used), std::move(ms), limits, std::move(notes));
      b.cross_venue = true;
      if (report) ++report->blocks;
      out.push_back(std::move(b));
    }
  }
  // Crypto: Polymarket Binance-candle markets against Kalshi CF Benchmarks
  // index markets on the same asset are never the same quantity.
  std::size_t poly_btc = 0, kalshi_btc = 0;
  for (const auto& c : contracts) {
    const std::string r = lower(c.rules);
    if (c.id.venue == model::Venue::P && r.find("binance") != std::string::npos && r.find("btc") != std::string::npos) ++poly_btc;
    if (c.id.venue == model::Venue::K && c.series.rfind("KXBTC", 0) == 0) ++kalshi_btc;
  }
  if (report && poly_btc > 0 && kalshi_btc > 0) {
    report->crypto_candidates = poly_btc * kalshi_btc;
    report->crypto_rejects = report->crypto_candidates;
    note(report, "crypto BTC: index differs (Binance BTC/USDT candles vs CF Benchmarks BRTI)");
  }
  return out;
}

}  // namespace cmb::rel
