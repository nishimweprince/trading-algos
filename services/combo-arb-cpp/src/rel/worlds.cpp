#include "cmb/rel/worlds.hpp"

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

bool add_void_world(const std::vector<const std::string*>& rules, WorldSet& worlds) {
  bool any = false;
  std::vector<double> world(rules.size(), kFree);
  for (std::size_t i = 0; i < rules.size(); ++i) {
    const std::string t = lower(*rules[i]);
    const bool fifty = t.find("50-50") != std::string::npos || t.find("50/50") != std::string::npos;
    const bool voidable = fifty || t.find("cancel") != std::string::npos || t.find("postpone") != std::string::npos ||
                          t.find("void") != std::string::npos;
    if (voidable) any = true;
    if (fifty) world[i] = 0.5;
  }
  if (!any) return false;
  worlds.add(world);
  worlds.normalize();
  return true;
}

}  // namespace cmb::rel
