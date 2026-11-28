#include "cmb/common/log.hpp"

#include <atomic>
#include <cstdio>
#include <mutex>

namespace cmb::log {

namespace {
std::atomic<int> g_level{static_cast<int>(Level::info)};
std::mutex g_mutex;
constexpr const char* kNames[] = {"debug", "info", "warn", "error"};
}  // namespace

void set_level(Level l) noexcept { g_level.store(static_cast<int>(l)); }
Level level() noexcept { return static_cast<Level>(g_level.load()); }

void write(Level l, std::string_view message) noexcept {
  if (static_cast<int>(l) < g_level.load()) return;
  const std::lock_guard lock(g_mutex);
  std::fprintf(stderr, "[%s] %.*s\n", kNames[static_cast<int>(l)], static_cast<int>(message.size()), message.data());
}

}  // namespace cmb::log
