#pragma once

#include <atomic>
#include <condition_variable>
#include <cstdint>
#include <deque>
#include <functional>
#include <map>
#include <mutex>
#include <thread>
#include <vector>

#include "cmb/common/platform.hpp"

// The live apps' event loop: one thread, epoll with a 10 ms timeout (cmb is
// not latency-critical the way pkm's busy-polled hot thread is), fd handlers,
// periodic timers, and `post` for work handed over from other threads.
// Blocking connects run on a Connector thread and post their result back.
namespace cmb {

class Loop final {
 public:
  using Handler = std::function<void()>;
  Loop();
  ~Loop();
  Loop(const Loop&) = delete;
  Loop& operator=(const Loop&) = delete;

  // `pending` (optional) reports decrypted TLS bytes epoll can't see; the loop
  // calls the handler while it returns true.
  bool add(int fd, Handler on_readable, std::function<bool()> pending = {});
  void remove(int fd);
  // Every `period_ns` from now (monotonic). Returns an id for cancel().
  int every(std::int64_t period_ns, Handler fn);
  void cancel(int timer_id);
  // Once, `delay_ns` from now.
  int after(std::int64_t delay_ns, Handler fn);
  // Thread-safe: runs `fn` on the loop thread.
  void post(Handler fn);

  void run_once(int timeout_ms = 10);
  void run(const std::atomic<bool>& stop);

 private:
  struct Timer {
    std::int64_t period = 0, next = 0;
    Handler fn;
  };
  struct Fd {
    Handler on_readable;
    std::function<bool()> pending;
  };
  int epoll_ = -1;
  int wake_ = -1;  // eventfd for post()
  std::map<int, Fd> fds_;
  std::map<int, Timer> timers_;
  int next_timer_ = 1;
  Mailbox<Handler> posted_;
};

// Runs blocking jobs (connects, REST pulls) off the loop thread.
class Connector final {
 public:
  Connector();
  ~Connector();
  void submit(std::function<void()> job);

 private:
  std::mutex mutex_;
  std::condition_variable cv_;
  std::deque<std::function<void()>> jobs_;
  bool stop_ = false;
  std::thread thread_;
};

// Reconnect backoff: min(10 s, 500 ms << min(attempt − 1, 5)), attempt ≥ 1.
[[nodiscard]] std::int64_t backoff_ns(int attempt) noexcept;

}  // namespace cmb
