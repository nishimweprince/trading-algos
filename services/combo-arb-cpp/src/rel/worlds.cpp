#include "cmb/rel/worlds.hpp"

#include <atomic>

#include <algorithm>
#include <cctype>
#include <cstring>

namespace cmb::rel {

void WorldSet::add(const std::vector<double>& payoff) {
  if (static_cast<int>(payoff.size()) != n_) return;
  data_.insert(data_.end(), payoff.begin(), payoff.end());
}

void WorldSet::normalize() {
  const std::size_t count = size();
  std::vector<std::vector<double>> rows(count);
  for (std::size_t w = 0; w < count; ++w) rows[w].assign(world(w), world(w) + n_);
  std::sort(rows.begin(), rows.end());
  rows.erase(std::unique(rows.begin(), rows.end()), rows.end());
  data_.clear();
  for (const auto& r : rows) data_.insert(data_.end(), r.begin(), r.end());
}

std::uint64_t WorldSet::hash() const noexcept {
  std::uint64_t h = 1469598103934665603ULL ^ static_cast<std::uint64_t>(n_);
  for (const double v : data_) {
    std::uint64_t bits = 0;
    std::memcpy(&bits, &v, sizeof bits);
    h = (h ^ bits) * 1099511628211ULL;
  }
  return h;
}

bool WorldSet::has_free() const noexcept {
  return std::find(data_.begin(), data_.end(), kFree) != data_.end();
}

WorldSet WorldSet::expand_free(std::size_t cap) const {
  WorldSet out(n_);
  std::vector<double> cur(static_cast<std::size_t>(n_));
  for (std::size_t w = 0; w < size(); ++w) {
    std::vector<int> free_ix;
    for (int i = 0; i < n_; ++i)
      if (at(w, i) == kFree) free_ix.push_back(i);
    if (free_ix.size() > 20) return WorldSet(n_);
    const std::size_t combos = std::size_t{1} << free_ix.size();
    if (out.size() + combos > cap) return WorldSet(n_);
    for (std::size_t mask = 0; mask < combos; ++mask) {
      cur.assign(world(w), world(w) + n_);
      for (std::size_t k = 0; k < free_ix.size(); ++k)
        cur[static_cast<std::size_t>(free_ix[k])] = (mask >> k) & 1U ? 1.0 : 0.0;
      out.add(cur);
    }
  }
  out.normalize();
  return out;
}

bool enumerate_rows(int n, const std::vector<Row>& rows, WorldSet& out, std::size_t cap) {
  out = WorldSet(n);
  // Per row, the members it touches, so a partial assignment is bounded fast.
  std::vector<double> z(static_cast<std::size_t>(n), 0.0);
  std::vector<std::vector<std::pair<int, double>>> by_member(static_cast<std::size_t>(n));
  for (std::size_t r = 0; r < rows.size(); ++r)
    for (const auto& [i, c] : rows[r].coef) by_member[static_cast<std::size_t>(i)].emplace_back(static_cast<int>(r), c);
  // Row state: fixed sum of assigned members, and the minimum the unassigned ones can add.
  std::vector<double> fixed(rows.size(), 0.0);
  std::vector<double> min_rest(rows.size(), 0.0);
  for (std::size_t r = 0; r < rows.size(); ++r)
    for (const auto& [i, c] : rows[r].coef) min_rest[r] += std::min(0.0, c);
  bool overflow = false;
  std::vector<double> world(static_cast<std::size_t>(n));

  auto feasible = [&](int i) {
    for (const auto& [r, c] : by_member[static_cast<std::size_t>(i)]) {
      const auto rr = static_cast<std::size_t>(r);
      if (fixed[rr] + min_rest[rr] > rows[rr].g + 1e-9) return false;
    }
    return true;
  };

  auto dfs = [&](auto&& self, int i) -> void {
    if (overflow) return;
    if (i == n) {
      if (out.size() >= cap) {
        overflow = true;
        return;
      }
      out.add(world);
      return;
    }
    for (const double v : {0.0, 1.0}) {
      for (const auto& [r, c] : by_member[static_cast<std::size_t>(i)]) {
        const auto rr = static_cast<std::size_t>(r);
        min_rest[rr] -= std::min(0.0, c);
        fixed[rr] += c * v;
      }
      world[static_cast<std::size_t>(i)] = v;
      if (feasible(i)) self(self, i + 1);
      for (const auto& [r, c] : by_member[static_cast<std::size_t>(i)]) {
        const auto rr = static_cast<std::size_t>(r);
        fixed[rr] -= c * v;
        min_rest[rr] += std::min(0.0, c);
      }
    }
  };
  (void)z;
  dfs(dfs, 0);
  if (overflow) {
    out = WorldSet(n);
    return false;
  }
  out.normalize();
  return true;
}

bool rows_hold(const std::vector<Row>& rows, const WorldSet& worlds) {
  for (std::size_t w = 0; w < worlds.size(); ++w) {
    for (const auto& row : rows) {
      double worst = 0;  // the largest LHS any resolution of kFree gives
      for (const auto& [i, c] : row.coef) {
        const double v = worlds.at(w, i);
        worst += v == kFree ? std::max(0.0, c) : c * v;
      }
      if (worst > row.g + 1e-9) return false;
    }
  }
  return true;
}

namespace {
std::string lower(const std::string& s) {
  std::string out(s);
  for (auto& ch : out) ch = static_cast<char>(std::tolower(static_cast<unsigned char>(ch)));
  return out;
}
}  // namespace

namespace {
// Sentences of the rules that state what happens with no result.
std::vector<std::string> no_result_sentences(const std::string& rules) {
  const std::string t = lower(rules);
  std::vector<std::string> out;
  std::size_t start = 0;
  while (start < t.size()) {
    std::size_t end = t.find_first_of(".\n", start);
    if (end == std::string::npos) end = t.size();
    const std::string sentence = t.substr(start, end - start);
    start = end + 1;
    const bool trigger = sentence.find("cancel") != std::string::npos || sentence.find("postpone") != std::string::npos ||
                         sentence.find("does not start") != std::string::npos ||
                         sentence.find("in any other case") != std::string::npos ||
                         sentence.find("no official result") != std::string::npos;
    if (trigger && (sentence.find("resolve") != std::string::npos || sentence.find("settle") != std::string::npos))
      out.push_back(sentence);
  }
  return out;
}
}  // namespace

bool mentions_no_result(const std::string& rules) {
  const std::string t = lower(rules);
  for (const char* k : {"cancel", "postpone", "abandon", "void", "50-50", "50/50", "fair price"})
    if (t.find(k) != std::string::npos) return true;
  return false;
}

double no_result_value(const std::string& rules, bool zero_zero) {
  const auto sentences = no_result_sentences(rules);
  if (sentences.empty()) return kFree;
  double value = -2;  // unset
  for (const auto& s : sentences) {
    double v = kFree;
    if (s.find("fair price") != std::string::npos || s.find("fair market price") != std::string::npos) v = kFree;
    else if (s.find("50-50") != std::string::npos || s.find("50/50") != std::string::npos) v = 0.5;
    else if (s.find("resolve to \"no\"") != std::string::npos || s.find("resolve to \"under\"") != std::string::npos) v = 0.0;
    else if (s.find("resolve to \"yes\"") != std::string::npos || s.find("resolve to \"over\"") != std::string::npos) v = 1.0;
    else if (s.find("resolve to \"0-0\"") != std::string::npos) v = zero_zero ? 1.0 : 0.0;
    if (value == -2) value = v;
    else if (value != v) return kFree;  // the sentences disagree
  }
  return value == -2 ? kFree : value;
}

bool awarded_result_50_50(const std::string& rules) {
  const std::string t = lower(rules);
  const auto at = t.find("result awarded that differs from the score as played");
  return at != std::string::npos && t.find("50-50", at) != std::string::npos;
}

bool fair_price_settlement(const std::string& rules) {
  const std::string t = lower(rules);
  return t.find("fair price") != std::string::npos || t.find("fair market price") != std::string::npos;
}

namespace {
std::atomic<bool> g_fair_coherent{false};
}  // namespace

void set_fair_price_coherent(bool on) noexcept { g_fair_coherent = on; }
bool fair_price_coherent() noexcept { return g_fair_coherent; }

bool add_void_world(const std::vector<const std::string*>& rules, WorldSet& worlds) {
  if (fair_price_coherent()) {
    bool any_fair = false, all_open = true;
    for (const auto* r : rules) {
      any_fair = any_fair || fair_price_settlement(*r);
      if (mentions_no_result(*r) && !fair_price_settlement(*r) && no_result_value(*r) != kFree) all_open = false;
    }
    if (any_fair && all_open) return false;  // coherent fair prices: a mix of played worlds
  }
  bool any = false;
  std::vector<double> world(rules.size(), kFree);
  for (std::size_t i = 0; i < rules.size(); ++i) {
    if (!mentions_no_result(*rules[i])) continue;
    any = true;
    world[i] = no_result_value(*rules[i]);
    // "50-50" stated without a full sentence match (older/short rules).
    if (world[i] == kFree) {
      const std::string t = lower(*rules[i]);
      const bool fifty = t.find("50-50") != std::string::npos || t.find("50/50") != std::string::npos;
      if (fifty && !fair_price_settlement(*rules[i])) world[i] = 0.5;
    }
  }
  if (!any) return false;
  worlds.add(world);
  worlds.normalize();
  return true;
}

}  // namespace cmb::rel
