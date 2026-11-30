#include "cmb/model/book.hpp"

#include <algorithm>

namespace cmb::model {

namespace {
// Position of `key` in a side's order (bids descending, asks ascending).
std::vector<Level>::iterator find_pos(std::vector<Level>& v, Side side, int key) {
  if (side == Side::bid)
    return std::lower_bound(v.begin(), v.end(), key, [](const Level& l, int k) { return l.key > k; });
  return std::lower_bound(v.begin(), v.end(), key, [](const Level& l, int k) { return l.key < k; });
}
}  // namespace

void Book::begin_snapshot(std::int64_t exch_ns, std::int64_t recv_ns) noexcept {
  bids_.clear();
  asks_.clear();
  snapshot_ = true;
  exch_ns_ = exch_ns;
  recv_ns_ = recv_ns;
}

void Book::set(Side side, int key, double size, std::int64_t exch_ns, std::int64_t recv_ns) {
  exch_ns_ = exch_ns;
  recv_ns_ = recv_ns;
  if (key < 0 || key > kMaxKey) return;
  size = round_size(size);
  auto& v = side_levels(side);
  auto it = find_pos(v, side, key);
  const bool have = it != v.end() && it->key == key;
  if (size <= 0) {
    if (have) v.erase(it);
    return;
  }
  if (have)
    it->size = size;
  else
    v.insert(it, Level{key, size});
}

void Book::add(Side side, int key, double delta, std::int64_t exch_ns, std::int64_t recv_ns) {
  set(side, key, size_at(side, key) + delta, exch_ns, recv_ns);
}

void Book::invalidate() noexcept {
  bids_.clear();
  asks_.clear();
  snapshot_ = false;
}

int Book::reconcile_reported(std::optional<double> best_bid, std::optional<double> best_ask,
                             std::vector<std::pair<Side, int>>* dropped) {
  const int theirs_bid = best_bid ? px_key(*best_bid) : -1;
  const int theirs_ask = best_ask ? px_key(*best_ask) : -1;
  bool trimmed = false;
  // Bids are descending: drop those above the venue's best (all of them when it reports none).
  while (!bids_.empty() && (theirs_bid < 0 || bids_.front().key > theirs_bid)) {
    if (dropped) dropped->emplace_back(Side::bid, bids_.front().key);
    bids_.erase(bids_.begin());
    trimmed = true;
  }
  // Asks are ascending: drop those below the venue's best.
  while (!asks_.empty() && (theirs_ask < 0 || asks_.front().key < theirs_ask)) {
    if (dropped) dropped->emplace_back(Side::ask, asks_.front().key);
    asks_.erase(asks_.begin());
    trimmed = true;
  }
  if (check_reported(best_bid, best_ask)) {
    if (trimmed) {
      --agreements;
      ++repairs;
    }
    return trimmed ? 1 : 0;
  }
  return 2;
}

double Book::size_at(Side side, int key) const noexcept {
  const auto& v = levels(side);
  auto& mv = const_cast<std::vector<Level>&>(v);
  auto it = find_pos(mv, side, key);
  return it != mv.end() && it->key == key ? it->size : 0.0;
}

Quote Book::quote() const noexcept {
  if (!snapshot_ || bids_.empty() || asks_.empty()) return {};
  if (bids_.front().key >= asks_.front().key) return {};
  return {true, bids_.front().px(), asks_.front().px(), bids_.front().size, asks_.front().size};
}

bool Book::check_reported(std::optional<double> best_bid, std::optional<double> best_ask) noexcept {
  // -1 stands for "no level" on either side.
  const int ours_bid = bids_.empty() ? -1 : bids_.front().key;
  const int ours_ask = asks_.empty() ? -1 : asks_.front().key;
  const int theirs_bid = best_bid ? px_key(*best_bid) : -1;
  const int theirs_ask = best_ask ? px_key(*best_ask) : -1;
  if (ours_bid == theirs_bid && ours_ask == theirs_ask) {
    ++agreements;
    return true;
  }
  ++disagreements;
  invalidate();
  return false;
}

}  // namespace cmb::model
