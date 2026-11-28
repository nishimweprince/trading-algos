#include "cmb/common/clock.hpp"

#include <ctime>

namespace cmb {

static std::int64_t read(clockid_t id) noexcept {
  timespec ts{};
  clock_gettime(id, &ts);
  return static_cast<std::int64_t>(ts.tv_sec) * kNsPerSec + ts.tv_nsec;
}

std::int64_t SystemClock::now_ns() const noexcept { return read(CLOCK_REALTIME); }
std::int64_t mono_ns() noexcept { return read(CLOCK_MONOTONIC); }

}  // namespace cmb
