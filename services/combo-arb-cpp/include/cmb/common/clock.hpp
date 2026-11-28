#pragma once

#include <cstdint>

// Nanosecond clocks. Live code reads `Clock::now_ns()`; replay installs a
// manual clock so the same input gives the same journal.
namespace cmb {

class Clock {
 public:
  virtual ~Clock() = default;
  [[nodiscard]] virtual std::int64_t now_ns() const noexcept = 0;
};

// CLOCK_REALTIME in ns (journal timestamps, venue comparisons).
class SystemClock final : public Clock {
 public:
  [[nodiscard]] std::int64_t now_ns() const noexcept override;
};

// Set by the caller; replay advances it to each event's receive time.
class ManualClock final : public Clock {
 public:
  explicit ManualClock(std::int64_t start_ns = 0) noexcept : now_(start_ns) {}
  [[nodiscard]] std::int64_t now_ns() const noexcept override { return now_; }
  void set(std::int64_t ns) noexcept { now_ = ns; }
  void advance(std::int64_t ns) noexcept { now_ += ns; }

 private:
  std::int64_t now_;
};

inline constexpr std::int64_t kNsPerMs = 1'000'000;
inline constexpr std::int64_t kNsPerSec = 1'000'000'000;

// Monotonic ns for latency measurement only.
std::int64_t mono_ns() noexcept;

}  // namespace cmb
