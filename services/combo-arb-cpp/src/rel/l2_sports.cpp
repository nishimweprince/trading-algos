#include "cmb/rel/l2_sports.hpp"

#include <algorithm>
#include <cctype>
#include <cmath>
#include <functional>
#include <map>
#include <optional>
#include <regex>

namespace cmb::rel {

namespace {

constexpr int kGoalMax = 9;  // explicit buckets 0..9, then "≥ 10"

struct Lin {
  long lo = 0, hi = 0;
};
Lin var(const State& s, Var v) { return {s.lo[static_cast<int>(v)], s.hi[static_cast<int>(v)]}; }
Lin plus(Lin a, Lin b) {
  return {a.lo + b.lo, (a.hi >= kInf || b.hi >= kInf) ? kInf : a.hi + b.hi};
}
Lin minus(Lin a, Lin b) {
  return {b.hi >= kInf ? -kInf : a.lo - b.hi, a.hi >= kInf ? kInf : a.hi - b.lo};
}
Lin neg(Lin a) { return {a.hi >= kInf ? -kInf : -a.hi, -a.lo}; }

// A monotone step f(e) = 1 if e > t, 0.5 if e == t (push), 0 if e < t; constant
// over the interval or kFree.
double step(Lin e, double t, bool push) {
  auto f = [&](long x) {
    const double d = static_cast<double>(x) - t;
    if (d > 1e-9) return 1.0;
    if (d < -1e-9) return 0.0;
    return push ? 0.5 : 0.0;
  };
  if (e.lo == e.hi) return f(e.lo);
  if (e.hi < kInf && e.lo > -kInf) {
    // Integer points only: check every value in a short interval.
    const double first = f(e.lo);
    for (long x = e.lo + 1; x <= e.hi; ++x)
      if (f(x) != first) return kFree;
    return first;
  }
  const double a = f(e.lo <= -kInf ? -kInf : e.lo);
  const double b = f(e.hi >= kInf ? kInf : e.hi);
  return a == b ? a : kFree;
}
double eq(Lin e, long v) {
  if (e.lo == e.hi) return e.lo == v ? 1.0 : 0.0;
  return (v < e.lo || v > e.hi) ? 0.0 : kFree;
}
double both(double a, double b) {
  if (a == 0.0 || b == 0.0) return 0.0;
  if (a == 1.0 && b == 1.0) return 1.0;
  return kFree;
}
double win(Lin home, Lin away, Team team) {
  if (team == Team::none) return eq(minus(home, away), 0);
  const Lin margin = team == Team::home ? minus(home, away) : minus(away, home);
  return step(margin, 0.0, false);
}
double over_under(Lin e, double line, bool over) { return over ? step(e, line, true) : step(neg(e), -line, true); }

}  // namespace

double payoff(const SportsMarket& m, const State& s) noexcept {
  const Lin H = var(s, Var::H), A = var(s, Var::A);
  const Lin side = m.team == Team::home ? H : A;
  switch (m.kind) {
    case Kind::win: return win(H, A, m.team);
    case Kind::spread: {
      const Lin margin = m.team == Team::home ? minus(H, A) : minus(A, H);
      return step(margin, -m.line, true);
    }
    case Kind::total: return over_under(plus(H, A), m.line, m.over);
    case Kind::team_total: return over_under(side, m.line, m.over);
    case Kind::exact_score: return both(eq(H, m.sh), eq(A, m.sa));
    case Kind::btts: return both(step(H, 0.5, false), step(A, 0.5, false));
    case Kind::ht_win: return win(var(s, Var::H1), var(s, Var::A1), m.team);
    case Kind::fh_total: return over_under(plus(var(s, Var::H1), var(s, Var::A1)), m.line, m.over);
    case Kind::corners_total: return over_under(plus(var(s, Var::CH), var(s, Var::CA)), m.line, m.over);
    case Kind::team_corners:
      return over_under(m.team == Team::home ? var(s, Var::CH) : var(s, Var::CA), m.line, m.over);
  }
  return kFree;
}

namespace {
std::string lower(std::string_view s) {
  std::string out(s);
  for (auto& ch : out) ch = static_cast<char>(std::tolower(static_cast<unsigned char>(ch)));
  return out;
}
std::string trim(std::string s) {
  while (!s.empty() && std::isspace(static_cast<unsigned char>(s.back()))) s.pop_back();
  std::size_t i = 0;
  while (i < s.size() && std::isspace(static_cast<unsigned char>(s[i]))) ++i;
  return s.substr(i);
}
bool contains(const std::string& hay, const std::string& needle) {
  return !needle.empty() && lower(hay).find(lower(needle)) != std::string::npos;
}
}  // namespace

bool parse_teams(const std::string& title, std::string& home, std::string& away) {
  for (const char* sep : {" vs. ", " vs ", " v "}) {
    const auto at = title.find(sep);
    if (at != std::string::npos) {
      home = trim(title.substr(0, at));
      away = trim(title.substr(at + std::char_traits<char>::length(sep)));
      // "Home vs. Away - More Markets" style suffixes.
      for (const char* tail : {" - ", " | ", ": "}) {
        const auto t = away.find(tail);
        if (t != std::string::npos) away = trim(away.substr(0, t));
      }
      return !home.empty() && !away.empty() && !contains(home, away) && !contains(away, home);
    }
  }
  const auto at = title.find(" @ ");
  if (at != std::string::npos) {
    away = trim(title.substr(0, at));
    home = trim(title.substr(at + 3));
    return !home.empty() && !away.empty();
  }
  return false;
}

std::optional<SportsMarket> classify(const model::Contract& c, const std::string& home, const std::string& away,
                                     std::string& why) {
  const std::string type = c.sports_type;
  const std::string text = c.question + " " + c.group_item;
  bool yes_no = false, over_under_out = false, team_out = false;
  if (c.outcomes.size() == 2) {
    const std::string o0 = lower(c.outcomes[0]), o1 = lower(c.outcomes[1]);
    yes_no = o0 == "yes" && o1 == "no";
    over_under_out = o0 == "over" && o1 == "under";
    // Team-name outcomes: YES is outcomes[0] (token 0).
    team_out = (contains(c.outcomes[0], home) && contains(c.outcomes[1], away)) ||
               (contains(c.outcomes[0], away) && contains(c.outcomes[1], home));
  }
  if (!yes_no && !over_under_out && !(team_out && (type == "spreads"))) {
    why = team_out ? "team-name outcomes (only spreads supported)" : "outcomes are not Yes/No or Over/Under";
    return std::nullopt;
  }
  // The team a market is about: groupItemTitle ("Fulham FC O/U 2.5"), else the
  // question after its last ':' (the question often starts with the event title).
  std::string team_text = c.group_item;
  if (team_text.empty()) {
    const auto colon = c.question.rfind(':');
    team_text = colon == std::string::npos ? c.question : c.question.substr(colon + 1);
  }
  auto team_in = [&](const std::string& t) -> std::optional<Team> {
    const bool h = contains(t, home), a = contains(t, away);
    if (h && !a) return Team::home;
    if (a && !h) return Team::away;
    // One name inside the other ("Inter" / "Inter Miami"): the longer match wins.
    if (h && a) {
      if (home.size() > away.size() && contains(home, away)) return Team::home;
      if (away.size() > home.size() && contains(away, home)) return Team::away;
    }
    return std::nullopt;
  };
  auto team_of = [&]() -> std::optional<Team> {
    if (auto t = team_in(team_text)) return t;
    return team_in(c.question);
  };
  auto ou = [&](SportsMarket mk) -> std::optional<SportsMarket> {
    if (!c.has_line) {
      why = "no line";
      return std::nullopt;
    }
    mk.line = c.line;
    if (over_under_out) {
      mk.over = true;
    } else {
      const std::string t = lower(text);
      const bool says_over = t.find("over") != std::string::npos, says_under = t.find("under") != std::string::npos;
      if (says_over == says_under) {
        why = "over/under side unclear";
        return std::nullopt;
      }
      mk.over = says_over;
    }
    return mk;
  };
  SportsMarket m;
  if (type == "moneyline" || type == "soccer_halftime_result" || type == "first_half_moneyline") {
    if (!yes_no) {
      why = "moneyline outcomes";
      return std::nullopt;
    }
    m.kind = type == "moneyline" ? Kind::win : Kind::ht_win;
    if (contains(text, "draw") || contains(text, "tie")) {
      // "Will Home vs Away end in a draw?" names both teams, or neither.
      if (contains(c.question, home) != contains(c.question, away)) {
        why = "draw market names one team";
        return std::nullopt;
      }
      m.team = Team::none;
      return m;
    }
    const auto t = team_of();
    if (!t) {
      why = "team ambiguous";
      return std::nullopt;
    }
    m.team = *t;
    return m;
  }
  if (type == "spreads" || type == "first_half_spreads") {
    if (type != "spreads") {
      why = "first-half spreads unsupported";
      return std::nullopt;
    }
    // "Spread: Home (-1.5)": the number in parentheses is the team's line.
    static const std::regex re(R"(\(([+-]?\s*\d+(?:\.\d+)?)\))");
    std::smatch mt;
    if (!std::regex_search(text, mt, re)) {
      why = "spread line not found";
      return std::nullopt;
    }
    std::string num = mt[1].str();
    num.erase(std::remove(num.begin(), num.end(), ' '), num.end());
    const bool negative = !num.empty() && num[0] == '-';
    if (!num.empty() && (num[0] == '-' || num[0] == '+')) num.erase(0, 1);
    const auto t = team_of();
    if (!t || num.empty()) {
      why = "spread team ambiguous";
      return std::nullopt;
    }
    if (team_out && team_in(c.outcomes[0]) != t) {
      why = "spread line is not on outcomes[0]";
      return std::nullopt;
    }
    m.kind = Kind::spread;
    m.team = *t;
    m.line = (negative ? -1.0 : 1.0) * std::stod(num);
    return m;
  }
  if (type == "totals") {
    m.kind = Kind::total;
    return ou(m);
  }
  if (type == "first_half_totals") {
    m.kind = Kind::fh_total;
    return ou(m);
  }
  if (type == "soccer_team_totals" || type == "team_totals") {
    const auto t = team_of();
    if (!t) {
      why = "team ambiguous";
      return std::nullopt;
    }
    m.kind = Kind::team_total;
    m.team = *t;
    return ou(m);
  }
  if (type == "soccer_exact_score") {
    static const std::regex re(R"((\d+)\s*-\s*(\d+))");
    std::smatch mt;
    if (!yes_no || !std::regex_search(text, mt, re)) {
      why = "score not found (\"any other score\" is excluded)";
      return std::nullopt;
    }
    m.kind = Kind::exact_score;
    m.sh = std::stoi(mt[1].str());
    m.sa = std::stoi(mt[2].str());
    if (m.sh > kGoalMax || m.sa > kGoalMax) {
      why = "score beyond grid";
      return std::nullopt;
    }
    return m;
  }
  if (type == "both_teams_to_score" || type == "btts" || type == "soccer_btts") {
    if (!yes_no) {
      why = "btts outcomes";
      return std::nullopt;
    }
    m.kind = Kind::btts;
    return m;
  }
  if (type.find("corners") != std::string::npos) {
    if (type.find("team") != std::string::npos) {
      const auto t = team_of();
      if (!t) {
        why = "team ambiguous";
        return std::nullopt;
      }
      m.kind = Kind::team_corners;
      m.team = *t;
    } else {
      m.kind = Kind::corners_total;
    }
    return ou(m);
  }
  why = "unsupported sportsMarketType " + type;
  return std::nullopt;
}

namespace {

std::vector<Var> vars_of(const SportsMarket& m) {
  switch (m.kind) {
    case Kind::win:
    case Kind::spread:
    case Kind::total:
    case Kind::exact_score:
    case Kind::btts: return {Var::H, Var::A};
    case Kind::team_total: return {m.team == Team::home ? Var::H : Var::A};
    case Kind::ht_win:
    case Kind::fh_total: return {Var::H1, Var::A1, Var::H, Var::A};  // H1 ≤ H ties them
    case Kind::corners_total: return {Var::CH, Var::CA};
    case Kind::team_corners: return {m.team == Team::home ? Var::CH : Var::CA};
  }
  return {};
}

// Explicit buckets 0..max then overflow [max+1, ∞).
int bucket_max(Var v, const std::vector<SportsMarket>& ms) {
  if (v == Var::CH || v == Var::CA) {
    double top = 0;
    for (const auto& m : ms)
      if (m.kind == Kind::corners_total || m.kind == Kind::team_corners) top = std::max(top, m.line);
    return static_cast<int>(std::ceil(top));  // one team at ≥ ceil(line)+1 settles any over
  }
  return kGoalMax;
}

// Rule-defined worlds beyond the played score (PLAN §6.7), read per member:
//  (a) an awarded result that differs from the score as played: markets
//      following the award sit at a state, BTTS-style markets pay 0.5;
//  (b) abandonment where Kalshi settles undetermined markets at a "fair
//      price": its members are kFree over any state;
//  (c) no result at all: each member pays its rule-stated value.
// With fair prices taken as coherent (worlds.hpp), (b) and (c) are left out
// when every member settles at a fair price or states nothing.
void add_rule_worlds(Block& b, const std::vector<const model::Contract*>& used,
                     const std::function<bool(std::size_t)>& zero_zero) {
  const int n = static_cast<int>(used.size());
  bool coherent_skip = false;
  if (fair_price_coherent()) {
    bool any_fair = false, all_open = true;
    for (const auto* c : used) {
      const bool fair = c->id.venue == model::Venue::K && fair_price_settlement(c->rules);
      any_fair = any_fair || fair;
      if (!fair && (c->id.venue != model::Venue::K ||
                    (mentions_no_result(c->rules) && no_result_value(c->rules) != kFree)))
        all_open = false;
    }
    coherent_skip = any_fair && all_open;
  }
  const std::size_t played = b.worlds.size();
  std::vector<std::size_t> awarded, fair;
  for (std::size_t i = 0; i < used.size(); ++i) {
    if (awarded_result_50_50(used[i]->rules)) awarded.push_back(i);
    if (!coherent_skip && used[i]->id.venue == model::Venue::K && fair_price_settlement(used[i]->rules)) fair.push_back(i);
  }
  for (std::size_t k = 0; k < played && (!awarded.empty() || !fair.empty()); ++k) {
    std::vector<double> base(b.worlds.world(k), b.worlds.world(k) + n);
    if (!awarded.empty()) {
      auto a = base;
      for (const auto i : awarded) a[i] = 0.5;
      b.worlds.add(a);
    }
    if (!fair.empty()) {
      auto f = base;
      for (const auto i : fair) f[i] = kFree;
      b.worlds.add(f);
    }
  }
  if (!awarded.empty()) b.notes.push_back("awarded-result worlds");
  if (!fair.empty()) b.notes.push_back("fair-price abandonment worlds");
  if (coherent_skip) {
    b.notes.push_back("fair price taken as coherent: no cancellation world");
    return;
  }
  bool any = false;
  std::vector<double> none(static_cast<std::size_t>(n), kFree);
  for (std::size_t i = 0; i < used.size(); ++i) {
    if (!mentions_no_result(used[i]->rules)) continue;
    any = true;
    none[i] = no_result_value(used[i]->rules, zero_zero(i));
  }
  if (any) {
    b.worlds.add(none);
    b.notes.push_back("no-result world");
  }
}

}  // namespace

Block grid_block(Layer layer, std::string id, std::vector<const model::Contract*> used, std::vector<SportsMarket> ms,
               const GridLimits& limits, std::vector<std::string> notes) {
  Block b;
  b.layer = layer;
  b.id = std::move(id);
  b.notes = std::move(notes);
  // Variables in use, then the state cap: drop the least-used variable (and
  // every market needing it) until the grid fits. Type II omission: safe.
  for (;;) {
    std::map<Var, int> uses;
    for (const auto& m : ms)
      for (const Var v : vars_of(m)) ++uses[v];
    double states = 1;
    for (const auto& [v, n] : uses) states *= bucket_max(v, ms) + 2;
    if (states <= limits.max_states) break;
    if (uses.empty()) break;
    Var drop = uses.begin()->first;
    int least = uses.begin()->second;
    for (const auto& [v, n] : uses)
      if (n < least || (n == least && v > drop)) drop = v, least = n;  // ties: corners before goals
    std::vector<const model::Contract*> keep_c;
    std::vector<SportsMarket> keep_m;
    for (std::size_t i = 0; i < ms.size(); ++i) {
      const auto vs = vars_of(ms[i]);
      if (std::find(vs.begin(), vs.end(), drop) == vs.end()) {
        keep_c.push_back(used[i]);
        keep_m.push_back(ms[i]);
      } else {
        b.notes.push_back("dropped for state cap: " + used[i]->id.key);
      }
    }
    used = std::move(keep_c);
    ms = std::move(keep_m);
  }
  // Member cap: keep the most liquid kinds first (match result, totals,
  // spreads, …), never by dropping a score variable.
  if (static_cast<int>(ms.size()) > limits.max_members) {
    auto rank = [](Kind k) {
      switch (k) {
        case Kind::win: return 0;
        case Kind::total: return 1;
        case Kind::spread: return 2;
        case Kind::btts: return 3;
        case Kind::team_total: return 4;
        case Kind::ht_win: return 5;
        case Kind::fh_total: return 6;
        case Kind::exact_score: return 7;
        default: return 8;
      }
    };
    std::vector<std::size_t> order(ms.size());
    for (std::size_t i = 0; i < order.size(); ++i) order[i] = i;
    std::stable_sort(order.begin(), order.end(), [&](std::size_t x, std::size_t y) {
      // The other venue's markets first in mixed blocks (they are why L4 exists).
      const bool kx = used[x]->id.venue == model::Venue::K, ky = used[y]->id.venue == model::Venue::K;
      if (kx != ky) return kx;
      return rank(ms[x].kind) < rank(ms[y].kind);
    });
    order.resize(static_cast<std::size_t>(limits.max_members));
    std::sort(order.begin(), order.end());
    std::vector<const model::Contract*> keep_c;
    std::vector<SportsMarket> keep_m;
    for (const auto i : order) {
      keep_c.push_back(used[i]);
      keep_m.push_back(ms[i]);
    }
    b.notes.push_back("member cap: kept " + std::to_string(order.size()) + " of " + std::to_string(ms.size()));
    used = std::move(keep_c);
    ms = std::move(keep_m);
  }
  if (used.size() < 2) {
    b.notes.push_back("fewer than 2 usable markets");
    return b;
  }
  std::vector<Var> vars;
  for (const auto& m : ms)
    for (const Var v : vars_of(m))
      if (std::find(vars.begin(), vars.end(), v) == vars.end()) vars.push_back(v);
  std::sort(vars.begin(), vars.end());

  const int n = static_cast<int>(used.size());
  for (const auto* c : used) b.members.push_back(c->id);
  b.worlds = WorldSet(n);
  // A state world can leave payoffs open (an overflow bucket). Members with the
  // same market definition (e.g. one venue's "Everton win" and the other's)
  // are the same function of the same unknown score, so they take one value
  // together: such worlds are expanded per group of identical definitions.
  // Distinct definitions stay independent, which is conservative.
  auto same_def = [&](std::size_t i, std::size_t j) {
    const auto &x = ms[i], &y = ms[j];
    return x.kind == y.kind && x.team == y.team && x.over == y.over && x.line == y.line && x.sh == y.sh && x.sa == y.sa;
  };
  auto add_state = [&](const std::vector<double>& world) {
    std::vector<int> group(world.size(), -1);
    std::vector<std::size_t> reps;
    for (std::size_t i = 0; i < world.size(); ++i) {
      if (world[i] != kFree) continue;
      for (std::size_t g = 0; g < reps.size() && group[i] < 0; ++g)
        if (same_def(reps[g], i)) group[i] = static_cast<int>(g);
      if (group[i] < 0) {
        group[i] = static_cast<int>(reps.size());
        reps.push_back(i);
      }
    }
    // A group of one is already exact as kFree (worst case per side); only
    // groups of identical definitions need a shared value.
    std::vector<int> size(reps.size(), 0);
    for (const int g : group)
      if (g >= 0) ++size[static_cast<std::size_t>(g)];
    std::vector<int> shared_index(reps.size(), -1);
    int shared = 0;
    for (std::size_t g = 0; g < reps.size(); ++g)
      if (size[g] > 1) shared_index[g] = shared++;
    if (shared == 0 || shared > 8) {
      b.worlds.add(world);
      return;
    }
    for (auto& g : group)
      if (g >= 0) g = shared_index[static_cast<std::size_t>(g)];
    reps.resize(static_cast<std::size_t>(shared));
    std::vector<double> x = world;
    for (std::size_t mask = 0; mask < (std::size_t{1} << reps.size()); ++mask) {
      for (std::size_t i = 0; i < world.size(); ++i)
        if (group[i] >= 0) x[i] = (mask >> static_cast<unsigned>(group[i])) & 1U ? 1.0 : 0.0;
      b.worlds.add(x);
    }
  };
  State s;
  std::vector<double> w(static_cast<std::size_t>(n));
  auto rec = [&](auto&& self, std::size_t k) -> void {
    if (k == vars.size()) {
      // Halves: H1 ≤ H and A1 ≤ A where both are present.
      auto ok = [&](Var half, Var full) {
        const bool hv = std::find(vars.begin(), vars.end(), half) != vars.end();
        return !hv || s.lo[static_cast<int>(half)] <= s.hi[static_cast<int>(full)];
      };
      if (!ok(Var::H1, Var::H) || !ok(Var::A1, Var::A)) return;
      for (int i = 0; i < n; ++i) w[static_cast<std::size_t>(i)] = payoff(ms[static_cast<std::size_t>(i)], s);
      add_state(w);
      return;
    }
    const Var v = vars[k];
    const int top = bucket_max(v, ms);
    for (int x = 0; x <= top + 1; ++x) {
      s.lo[static_cast<int>(v)] = x;
      s.hi[static_cast<int>(v)] = x <= top ? x : kInf;
      self(self, k + 1);
    }
  };
  rec(rec, 0);
  add_rule_worlds(b, used, [&](std::size_t i) {
    return ms[i].kind == Kind::exact_score && ms[i].sh == 0 && ms[i].sa == 0;
  });
  b.worlds.normalize();
  b.relations = derive_pairwise(b);
  return b;
}

std::vector<Block> build_l2(const std::vector<model::Contract>& contracts, const GridLimits& limits) {
  std::map<std::string, std::vector<const model::Contract*>> matches;
  for (const auto& c : contracts)
    if (c.id.venue == model::Venue::P && !c.sports_type.empty() && !c.event_id.empty()) matches[c.event_id].push_back(&c);

  std::vector<Block> out;
  for (auto& [event, cs] : matches) {
    Block b;
    b.layer = Layer::L2;
    b.id = "L2:P:" + event;
    std::string home, away;
    if (!parse_teams(cs.front()->event_title, home, away)) {
      b.notes.push_back("teams unclear: " + cs.front()->event_title);
      out.push_back(std::move(b));
      continue;
    }
    std::sort(cs.begin(), cs.end(), [](const auto* x, const auto* y) { return x->id < y->id; });
    std::vector<const model::Contract*> used;
    std::vector<SportsMarket> ms;
    for (const auto* c : cs) {
      std::string why;
      if (auto m = classify(*c, home, away, why)) {
        used.push_back(c);
        ms.push_back(*m);
      } else {
        b.notes.push_back("excluded " + c->id.key + ": " + why);
      }
    }
    out.push_back(grid_block(Layer::L2, b.id, std::move(used), std::move(ms), limits, std::move(b.notes)));
    continue;
  }
  for (auto& b : build_l2_kalshi(contracts, limits)) out.push_back(std::move(b));
  return out;
}

std::vector<Relation> derive_pairwise(const Block& b) {
  std::vector<Relation> out;
  const int n = b.worlds.members();
  if (n > 48 || b.worlds.empty()) return out;
  auto hi = [](double v) { return v == kFree ? 1.0 : v; };
  auto lo = [](double v) { return v == kFree ? 0.0 : v; };
  for (int i = 0; i < n; ++i) {
    for (int j = 0; j < n; ++j) {
      if (i == j) continue;
      bool implies = true, exclusive = j > i;
      for (std::size_t w = 0; w < b.worlds.size(); ++w) {
        const double zi = b.worlds.at(w, i), zj = b.worlds.at(w, j);
        if (hi(zi) > lo(zj) + 1e-9) implies = false;
        if (hi(zi) + hi(zj) > 1.0 + 1e-9) exclusive = false;
      }
      auto add = [&](RelType t) {
        Relation r;
        r.layer = b.layer;
        r.type = t;
        r.members = {b.members[static_cast<std::size_t>(i)], b.members[static_cast<std::size_t>(j)]};
        r.id = make_id(b.layer, t, r.members);
        r.evidence = "score grid";
        out.push_back(std::move(r));
      };
      if (implies) add(RelType::implies);
      if (exclusive) add(RelType::exclusive);
    }
  }
  return out;
}


// ---------------------------------------------------------------- Kalshi L2

namespace {

enum class SportClass : std::uint8_t { soccer, football, basketball };

struct KSport {
  const char* prefix;  // after "KX"
  SportClass cls;
};
// Longest prefixes first where one is a prefix of another.
constexpr KSport kKSports[] = {
    {"NCAAMB", SportClass::basketball}, {"NCAAWB", SportClass::basketball}, {"NCAAF", SportClass::football},
    {"WNBA", SportClass::basketball},   {"NBA", SportClass::basketball},    {"NFL", SportClass::football},
    {"EPL", SportClass::soccer},        {"LALIGA", SportClass::soccer},     {"SERIEA", SportClass::soccer},
    {"BUNDESLIGA", SportClass::soccer}, {"LIGUE1", SportClass::soccer},     {"UCL", SportClass::soccer},
    {"UEL", SportClass::soccer},        {"MLS", SportClass::soccer},
};

// Margin × total market (US sports). Team-relative: "away" flips the margin.
struct MtMarket {
  enum class K : std::uint8_t { win, spread, total, tie, margin_range, team_total, both_min } k = K::win;
  Team team = Team::none;
  double line = 0;      // spread / total / team_total: YES iff value > line
  long lo = 0, hi = 0;  // margin_range [lo, hi]; both_min: lo
  double tie_value = kFree;  // win on a tie (NFL: 0.5 by rule)
};

constexpr long kBig = kInf;

struct Cell {
  long lo, hi;
};

// Integer cells split after each boundary c (between c and c + 1).
std::vector<Cell> cells_of(std::vector<long> cuts, long floor_lo) {
  std::sort(cuts.begin(), cuts.end());
  cuts.erase(std::unique(cuts.begin(), cuts.end()), cuts.end());
  std::vector<Cell> out;
  long lo = floor_lo;
  for (const long c : cuts) {
    if (c < lo) continue;
    out.push_back({lo, c});
    lo = c + 1;
  }
  out.push_back({lo, kBig});
  return out;
}

// Some integers h, a ≥ 0 with h − a ∈ m and h + a ∈ t (exact: parity and |m| ≤ t).
long parity_of(long x) { return ((x % 2) + 2) % 2; }

bool feasible(Cell m, Cell t) {
  for (long p = 0; p < 2; ++p) {
    // The margin of parity p in the cell nearest 0 (|m| small leaves most room for t).
    long c;
    if (m.lo <= 0 && 0 <= m.hi) {
      if (p == 0) c = 0;
      else if (1 <= m.hi) c = 1;
      else if (-1 >= m.lo) c = -1;
      else continue;
    } else if (m.lo > 0) {
      c = parity_of(m.lo) == p ? m.lo : m.lo + 1;
      if (c > m.hi) continue;
    } else {
      c = parity_of(m.hi) == p ? m.hi : m.hi - 1;
      if (c < m.lo) continue;
    }
    long tmin = std::max(t.lo, std::labs(c));
    if (parity_of(tmin) != p) ++tmin;
    if (tmin <= t.hi) return true;
  }
  return false;
}

// 1 if the predicate holds over the whole interval, 0 if nowhere, else kFree.
double over_interval(double lo, double hi, double line) {  // value > line
  if (std::ceil(lo) > line) return 1.0;
  if (std::floor(hi) <= line) return 0.0;
  return kFree;
}

double mt_payoff(const MtMarket& x, Cell m, Cell t) {
  const bool away = x.team == Team::away;
  const double ml = away ? -static_cast<double>(m.hi) : static_cast<double>(m.lo);
  const double mh = away ? -static_cast<double>(m.lo) : static_cast<double>(m.hi);
  switch (x.k) {
    case MtMarket::K::win:
      if (ml > 0) return 1.0;
      if (mh < 0) return 0.0;
      if (ml == 0 && mh == 0) return x.tie_value;
      return kFree;
    case MtMarket::K::spread: return over_interval(ml, mh, x.line);
    case MtMarket::K::total: return over_interval(static_cast<double>(t.lo), static_cast<double>(t.hi), x.line);
    case MtMarket::K::tie:
      if (m.lo == 0 && m.hi == 0) return 1.0;
      if (m.lo > 0 || m.hi < 0) return 0.0;
      return kFree;
    case MtMarket::K::margin_range:
      if (ml >= static_cast<double>(x.lo) && mh <= static_cast<double>(x.hi)) return 1.0;
      if (mh < static_cast<double>(x.lo) || ml > static_cast<double>(x.hi)) return 0.0;
      return kFree;
    case MtMarket::K::team_total:
    case MtMarket::K::both_min: {
      // Outer bounds of each team's score over the cell: (T ± M) / 2, at least 0.
      auto score = [&](bool home) {
        const double sl = std::max(0.0, (static_cast<double>(t.lo) + static_cast<double>(home ? m.lo : -m.hi)) / 2.0);
        const double sh = t.hi >= kBig ? 1e18 : (static_cast<double>(t.hi) + static_cast<double>(home ? m.hi : -m.lo)) / 2.0;
        return std::pair<double, double>{sl, sh};
      };
      if (x.k == MtMarket::K::team_total) {
        const auto [l, h] = score(x.team == Team::home);
        return over_interval(l, h, x.line);
      }
      const auto [hl, hh] = score(true);
      const auto [al, ah] = score(false);
      const double k = static_cast<double>(x.lo) - 0.5;  // ≥ lo  ⇔  > lo − 0.5
      const double ph = over_interval(hl, hh, k), pa = over_interval(al, ah, k);
      if (ph == 0.0 || pa == 0.0) return 0.0;
      if (ph == 1.0 && pa == 1.0) return 1.0;
      return kFree;
    }
  }
  return kFree;
}

// Which team a sub-title starts with ("Tampa Bay wins by over 13.5 points").
std::optional<Team> team_prefix(const std::string& text, const std::string& home, const std::string& away) {
  const std::string t = lower(text);
  auto starts = [&](const std::string& name) {
    const std::string n = lower(name);
    return t.size() >= n.size() && t.compare(0, n.size(), n) == 0 && (t.size() == n.size() || t[n.size()] == ' ');
  };
  const bool h = starts(home), a = starts(away);
  if (h && a) return home.size() > away.size() ? Team::home : Team::away;
  if (h) return Team::home;
  if (a) return Team::away;
  return std::nullopt;
}

bool full_game_scope(const std::string& rules, SportClass cls) {
  const std::string r = lower(rules);
  if (cls == SportClass::soccer) return r.find("90 minutes") != std::string::npos;
  for (const char* part : {"regulation", "excluding overtime", "1st half", "2nd half", "quarter", "period"})
    if (r.find(part) != std::string::npos) return false;
  return true;
}

double nfl_tie_value(const std::string& rules) {
  const std::string r = lower(rules);
  return r.find("tie") != std::string::npos && r.find("$0.50") != std::string::npos ? 0.5 : kFree;
}

// "Tampa Bay by 1 to 6", "Tampa Bay by 15 or more", "New Orleans wins by 21+ points",
// "New Orleans wins by 11-20 points": the margin range after the team name.
bool parse_margin_range(const std::string& rest, long& lo, long& hi) {
  static const std::regex to(R"(^(?:wins )?by (\d+) to (\d+))"), more(R"(^(?:wins )?by (\d+) or more)"),
      plus(R"(^(?:wins )?by (\d+)\+)"), dash(R"(^(?:wins )?by (\d+)-(\d+))");
  std::smatch m;
  if (std::regex_search(rest, m, to) || std::regex_search(rest, m, dash)) {
    lo = std::stol(m[1]);
    hi = std::stol(m[2]);
    return lo <= hi;
  }
  if (std::regex_search(rest, m, more) || std::regex_search(rest, m, plus)) {
    lo = std::stol(m[1]);
    hi = kBig;
    return true;
  }
  return false;
}

Block margin_total_block(std::string id, std::vector<const model::Contract*> used, std::vector<MtMarket> ms,
                         SportClass cls, const GridLimits& limits, std::vector<std::string> notes) {
  Block b;
  b.layer = Layer::L2;
  b.id = std::move(id);
  b.notes = std::move(notes);
  // Member cap: results, then spreads and totals nearest their kind's median line.
  if (static_cast<int>(ms.size()) > limits.max_members) {
    auto rank = [](MtMarket::K k) {
      switch (k) {
        case MtMarket::K::win: return 0;
        case MtMarket::K::tie: return 1;
        case MtMarket::K::spread: return 2;
        case MtMarket::K::total: return 3;
        case MtMarket::K::margin_range: return 4;
        case MtMarket::K::team_total: return 5;
        default: return 6;
      }
    };
    std::map<int, std::vector<double>> lines;
    for (const auto& x : ms) lines[rank(x.k)].push_back(x.line);
    std::map<int, double> median;
    for (auto& [r, v] : lines) {
      std::sort(v.begin(), v.end());
      median[r] = v[v.size() / 2];
    }
    std::vector<std::size_t> order(ms.size());
    for (std::size_t i = 0; i < order.size(); ++i) order[i] = i;
    std::stable_sort(order.begin(), order.end(), [&](std::size_t x, std::size_t y) {
      const int rx = rank(ms[x].k), ry = rank(ms[y].k);
      if (rx != ry) return rx < ry;
      return std::fabs(ms[x].line - median[rx]) < std::fabs(ms[y].line - median[ry]);
    });
    order.resize(static_cast<std::size_t>(limits.max_members));
    std::sort(order.begin(), order.end());
    std::vector<const model::Contract*> keep_c;
    std::vector<MtMarket> keep_m;
    for (const auto i : order) {
      keep_c.push_back(used[i]);
      keep_m.push_back(ms[i]);
    }
    b.notes.push_back("member cap: kept " + std::to_string(order.size()) + " of " + std::to_string(ms.size()));
    used = std::move(keep_c);
    ms = std::move(keep_m);
  }
  if (used.size() < 2) {
    b.notes.push_back("fewer than 2 usable markets");
    return b;
  }
  // Cuts: 0 is always its own margin cell (results and ties).
  std::vector<long> mcuts{-1, 0}, tcuts;
  for (const auto& x : ms) {
    const bool away = x.team == Team::away;
    switch (x.k) {
      case MtMarket::K::spread:  // team margin > L
        mcuts.push_back(away ? static_cast<long>(std::ceil(-x.line)) - 1 : static_cast<long>(std::floor(x.line)));
        break;
      case MtMarket::K::margin_range:
        if (away) {
          if (x.hi < kBig) mcuts.push_back(-x.hi - 1);
          mcuts.push_back(-x.lo);
        } else {
          mcuts.push_back(x.lo - 1);
          if (x.hi < kBig) mcuts.push_back(x.hi);
        }
        break;
      case MtMarket::K::total: tcuts.push_back(static_cast<long>(std::floor(x.line))); break;
      default: break;
    }
  }
  const auto mc = cells_of(mcuts, -kBig), tc = cells_of(tcuts, 0);
  if (static_cast<double>(mc.size()) * static_cast<double>(tc.size()) > limits.max_states) {
    b.notes.push_back("over the state cap");
    return b;
  }
  const int n = static_cast<int>(used.size());
  for (const auto* c : used) b.members.push_back(c->id);
  b.worlds = WorldSet(n);
  std::vector<double> w(static_cast<std::size_t>(n));
  for (const auto& m : mc)
    for (const auto& t : tc) {
      if (cls == SportClass::basketball && m.lo == 0 && m.hi == 0) continue;  // no ties after overtime
      if (!feasible(m, t)) continue;
      for (int i = 0; i < n; ++i) w[static_cast<std::size_t>(i)] = mt_payoff(ms[static_cast<std::size_t>(i)], m, t);
      b.worlds.add(w);
    }
  add_rule_worlds(b, used, [](std::size_t) { return false; });
  b.worlds.normalize();
  b.relations = derive_pairwise(b);
  return b;
}

}  // namespace

std::vector<Block> build_l2_kalshi(const std::vector<model::Contract>& contracts, const GridLimits& limits) {
  static const std::regex date(R"(^\d{2}[A-Z]{3}\d{2})");
  struct Game {
    SportClass cls{};
    std::vector<std::pair<const model::Contract*, std::string>> members;  // contract, series kind
  };
  std::map<std::string, Game> games;
  for (const auto& c : contracts) {
    if (c.id.venue != model::Venue::K || c.series.size() < 3 || c.series.compare(0, 2, "KX") != 0) continue;
    if (c.event_id.size() <= c.series.size() + 1) continue;
    const std::string suffix = c.event_id.substr(c.series.size() + 1);
    if (!std::regex_search(suffix, date)) continue;
    for (const auto& s : kKSports) {
      const std::string p = s.prefix;
      if (c.series.compare(2, p.size(), p) != 0) continue;
      const std::string kind = c.series.substr(2 + p.size());
      auto& g = games[p + "-" + suffix];
      g.cls = s.cls;
      g.members.emplace_back(&c, kind);
      break;
    }
  }
  std::vector<Block> out;
  for (auto& [key, g] : games) {
    std::string home, away;
    std::vector<std::string> notes;
    // Teams from the winner market's event title, else the first member that parses.
    bool teams = false;
    for (const auto& [c, kind] : g.members)
      if (kind == "GAME" && parse_teams(c->event_title, home, away)) {
        teams = true;
        break;
      }
    for (const auto& [c, kind] : g.members) {
      if (teams) break;
      teams = parse_teams(c->event_title, home, away);
    }
    if (!teams) continue;
    std::sort(g.members.begin(), g.members.end(), [](const auto& x, const auto& y) { return x.first->id < y.first->id; });
    const std::string id = "L2:K:" + key;
    if (g.cls == SportClass::soccer) {
      std::vector<const model::Contract*> used;
      std::vector<SportsMarket> ms;
      for (const auto& [c, kind] : g.members) {
        std::string h2, a2;
        if (!parse_teams(c->event_title, h2, a2) || h2 != home || a2 != away) continue;
        if (!full_game_scope(c->rules, g.cls)) {
          notes.push_back("excluded " + c->id.key + ": not 90 minutes");
          continue;
        }
        SportsMarket m;
        const auto team = team_prefix(c->group_item, home, away);
        const bool greater = c->strike_type == "greater" && c->has_floor;
        if (kind == "GAME") {
          if (lower(c->group_item) == "tie") m.team = Team::none;
          else if (team && lower(trim(c->group_item)) == lower(*team == Team::home ? home : away)) m.team = *team;
          else continue;
          m.kind = Kind::win;
        } else if (kind == "SPREAD" && team && greater) {
          m.kind = Kind::spread;
          m.team = *team;
          m.line = -c->floor_strike;
        } else if (kind == "TOTAL" && greater) {
          m.kind = Kind::total;
          m.line = c->floor_strike;
        } else if (kind == "TEAMTOTAL" && team && greater) {
          m.kind = Kind::team_total;
          m.team = *team;
          m.line = c->floor_strike;
        } else if (kind == "BTTS") {
          m.kind = Kind::btts;
        } else {
          continue;
        }
        used.push_back(c);
        ms.push_back(m);
      }
      // Winner markets alone are the L1 basket already.
      const bool beyond_l1 = std::any_of(ms.begin(), ms.end(), [](const SportsMarket& m) { return m.kind != Kind::win; });
      if (used.size() >= 2 && beyond_l1)
        out.push_back(grid_block(Layer::L2, id, std::move(used), std::move(ms), limits, std::move(notes)));
      continue;
    }
    std::vector<const model::Contract*> used;
    std::vector<MtMarket> ms;
    for (const auto& [c, kind] : g.members) {
      std::string h2, a2;
      if (!parse_teams(c->event_title, h2, a2) || h2 != home || a2 != away) continue;
      static const char* kinds[] = {"GAME", "SPREAD", "TOTAL", "TOTALPRECISE", "TEAMTOTAL", "TIE", "WINMARGIN", "BOTH"};
      if (std::find_if(std::begin(kinds), std::end(kinds), [&](const char* k) { return kind == k; }) == std::end(kinds))
        continue;
      if (!full_game_scope(c->rules, g.cls)) {
        notes.push_back("excluded " + c->id.key + ": not the full game");
        continue;
      }
      MtMarket m;
      const auto team = team_prefix(c->group_item, home, away);
      const bool greater = c->strike_type == "greater" && c->has_floor;
      if (kind == "GAME") {
        if (!team || lower(trim(c->group_item)) != lower(*team == Team::home ? home : away)) continue;
        m.k = MtMarket::K::win;
        m.team = *team;
        m.tie_value = g.cls == SportClass::football ? nfl_tie_value(c->rules) : kFree;
      } else if (kind == "SPREAD" && team && greater) {
        m.k = MtMarket::K::spread;
        m.team = *team;
        m.line = c->floor_strike;
      } else if ((kind == "TOTAL" || kind == "TOTALPRECISE") && greater) {
        m.k = MtMarket::K::total;
        m.line = c->floor_strike;
      } else if (kind == "TEAMTOTAL" && team && greater) {
        m.k = MtMarket::K::team_total;
        m.team = *team;
        m.line = c->floor_strike;
      } else if (kind == "TIE" || (kind == "WINMARGIN" && lower(trim(c->group_item)) == "tie")) {
        m.k = MtMarket::K::tie;
      } else if (kind == "WINMARGIN" && team) {
        const std::string name = *team == Team::home ? home : away;
        const std::string rest = lower(trim(c->group_item.substr(name.size())));
        if (!parse_margin_range(rest, m.lo, m.hi)) {
          notes.push_back("excluded " + c->id.key + ": margin text");
          continue;
        }
        m.k = MtMarket::K::margin_range;
        m.team = *team;
      } else if (kind == "BOTH" && c->strike_type == "greater_or_equal" && c->has_floor) {
        m.k = MtMarket::K::both_min;
        m.lo = static_cast<long>(std::lround(c->floor_strike));
      } else {
        continue;
      }
      used.push_back(c);
      ms.push_back(m);
    }
    const bool beyond_l1 = std::any_of(ms.begin(), ms.end(), [](const MtMarket& m) { return m.k != MtMarket::K::win; });
    if (used.size() >= 2 && beyond_l1)
      out.push_back(margin_total_block(id, std::move(used), std::move(ms), g.cls, limits, std::move(notes)));
  }
  return out;
}

}  // namespace cmb::rel
