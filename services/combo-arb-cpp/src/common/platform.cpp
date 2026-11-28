#include "cmb/common/platform.hpp"

#include <csignal>

namespace cmb::platform {
namespace {
std::atomic<bool>* g_stop = nullptr;
void on_signal(int) {
  if (g_stop != nullptr) g_stop->store(true);
}
}  // namespace

void install_stop_handler(std::atomic<bool>& stop) noexcept {
  g_stop = &stop;
  std::signal(SIGINT, on_signal);
  std::signal(SIGTERM, on_signal);
  std::signal(SIGPIPE, SIG_IGN);
}

}  // namespace cmb::platform
