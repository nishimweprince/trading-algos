#pragma once

#include <atomic>
#include <deque>
#include <mutex>
#include <vector>

// Forked from services/pk-maker-cpp platform.hpp (stop handler and Mailbox).
namespace cmb::platform {

// SIGINT / SIGTERM set `stop`; SIGPIPE is ignored.
void install_stop_handler(std::atomic<bool>& stop) noexcept;

}  // namespace cmb::platform

namespace cmb {

// Many producers, one consumer.
template <typename T>
class Mailbox final {
 public:
  void push(T value) {
    std::lock_guard<std::mutex> lock(mutex_);
    queue_.push_back(std::move(value));
  }
  bool try_drain(std::vector<T>& out) {
    std::unique_lock<std::mutex> lock(mutex_, std::try_to_lock);
    if (!lock.owns_lock() || queue_.empty()) return false;
    for (auto& v : queue_) out.push_back(std::move(v));
    queue_.clear();
    return true;
  }
  void drain(std::vector<T>& out) {
    std::lock_guard<std::mutex> lock(mutex_);
    for (auto& v : queue_) out.push_back(std::move(v));
    queue_.clear();
  }

 private:
  std::mutex mutex_;
  std::deque<T> queue_;
};

}  // namespace cmb
