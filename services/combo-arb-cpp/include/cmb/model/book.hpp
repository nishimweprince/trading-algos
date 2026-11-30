#pragma once

#include <cmath>
#include <cstdint>
#include <optional>
#include <utility>
#include <vector>

// One YES-equivalent L2 book. Price keys are ticks of 0.0001 as in pkm, but the
// levels are a sorted vector per side, not pkm's fixed 10,001-slot arrays: cmb
// holds books for ~10^5 contracts, and the arrays would cost ~160 KB each.
//
// Integrity (PLAN §7.1): a book is usable only after a snapshot, with both
// sides present, not crossed, agreeing with the venue's reported best quotes,
// and not stale.
namespace cmb::model {

inline constexpr int kMaxKey = 10'000;  // 1.0000
[[nodiscard]] inline int px_key(double price) noexcept { return static_cast<int>(std::lround(price * 10'000.0)); }
[[nodiscard]] inline double key_px(int key) noexcept { return static_cast<double>(key) / 10'000.0; }
[[nodiscard]] inline double round_size(double size) noexcept { return std::round(size * 1e6) / 1e6; }

enum class Side : std::uint8_t { bid, ask };

struct Level {
  int key = 0;
  double size = 0;
  [[nodiscard]] double px() const noexcept { return key_px(key); }
};

struct Quote {
  bool valid = false;
  double bid = 0;
  double ask = 0;
  double bid_size = 0;
  double ask_size = 0;
};

class Book final {
 public:
  void begin_snapshot(std::int64_t exch_ns, std::int64_t recv_ns) noexcept;
  void set(Side side, int key, double size, std::int64_t exch_ns, std::int64_t recv_ns);
  void add(Side side, int key, double delta, std::int64_t exch_ns, std::int64_t recv_ns);
  // Drops the book until the next snapshot (seq gap, disagreement).
  void invalidate() noexcept;

  // Compares our best with the venue's reported best (Polymarket best fields).
  // A mismatch invalidates the book; returns whether they agreed.
  bool check_reported(std::optional<double> best_bid, std::optional<double> best_ask) noexcept;
  // Like check_reported, but first drops our levels that are better than the
  // venue's reported best (levels the venue no longer counts; Polymarket
  // 2026-11-30: 98% of mismatches were such stale 5-share levels). Only a
  // venue best we lack still invalidates. Returns 0 agreed, 1 repaired, 2 invalidated.
  // `trimmed` gets each dropped level (side, key) so the ledgers can zero it.
  int reconcile_reported(std::optional<double> best_bid, std::optional<double> best_ask,
                         std::vector<std::pair<Side, int>>* trimmed = nullptr);

  [[nodiscard]] bool has_snapshot() const noexcept { return snapshot_; }
  [[nodiscard]] std::int64_t exch_ns() const noexcept { return exch_ns_; }
  [[nodiscard]] std::int64_t recv_ns() const noexcept { return recv_ns_; }
  [[nodiscard]] bool stale(std::int64_t now_ns, std::int64_t max_age_ns) const noexcept {
    return now_ns - recv_ns_ > max_age_ns;
  }

  // Levels from the best outward: bids descending, asks ascending.
  [[nodiscard]] const std::vector<Level>& levels(Side side) const noexcept { return side == Side::bid ? bids_ : asks_; }
  [[nodiscard]] double size_at(Side side, int key) const noexcept;
  [[nodiscard]] Quote quote() const noexcept;

  std::uint64_t agreements = 0;
  std::uint64_t repairs = 0;
  std::uint64_t disagreements = 0;

 private:
  std::vector<Level>& side_levels(Side side) noexcept { return side == Side::bid ? bids_ : asks_; }
  std::vector<Level> bids_;
  std::vector<Level> asks_;
  bool snapshot_ = false;
  std::int64_t exch_ns_ = 0;
  std::int64_t recv_ns_ = 0;
};

}  // namespace cmb::model
