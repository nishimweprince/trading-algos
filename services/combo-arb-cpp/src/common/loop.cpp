#include "cmb/common/loop.hpp"

#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <unistd.h>

#include <algorithm>
#include <memory>

#include "cmb/common/clock.hpp"

namespace cmb {

Loop::Loop() {
  epoll_ = epoll_create1(EPOLL_CLOEXEC);
  wake_ = eventfd(0, EFD_NONBLOCK | EFD_CLOEXEC);
  epoll_event ev{};
  ev.events = EPOLLIN;
  ev.data.fd = wake_;
  epoll_ctl(epoll_, EPOLL_CTL_ADD, wake_, &ev);
}

Loop::~Loop() {
  if (wake_ >= 0) ::close(wake_);
  if (epoll_ >= 0) ::close(epoll_);
}

bool Loop::add(int fd, Handler on_readable, std::function<bool()> pending) {
  epoll_event ev{};
  ev.events = EPOLLIN | EPOLLRDHUP;
  ev.data.fd = fd;
  if (epoll_ctl(epoll_, EPOLL_CTL_ADD, fd, &ev) != 0) return false;
  fds_[fd] = Fd{std::move(on_readable), std::move(pending)};
  return true;
}

void Loop::remove(int fd) {
  epoll_ctl(epoll_, EPOLL_CTL_DEL, fd, nullptr);
  fds_.erase(fd);
}

int Loop::every(std::int64_t period_ns, Handler fn) {
  const int id = next_timer_++;
  timers_[id] = Timer{period_ns, mono_ns() + period_ns, std::move(fn)};
  return id;
}

void Loop::cancel(int timer_id) { timers_.erase(timer_id); }

int Loop::after(std::int64_t delay_ns, Handler fn) {
  const int id = next_timer_++;
  auto shared = std::make_shared<Handler>(std::move(fn));
  timers_[id] = Timer{delay_ns, mono_ns() + delay_ns, [this, id, shared] {
                        timers_.erase(id);
                        (*shared)();
                      }};
  return id;
}

void Loop::post(Handler fn) {
  posted_.push(std::move(fn));
  const std::uint64_t one = 1;
  if (::write(wake_, &one, sizeof one) < 0) return;
}

void Loop::run_once(int timeout_ms) {
  // Don't sleep past the next timer.
  const std::int64_t now = mono_ns();
  for (const auto& [id, t] : timers_)
    timeout_ms = std::min<int>(timeout_ms, static_cast<int>(std::max<std::int64_t>(0, (t.next - now) / 1'000'000)));
  bool any_pending = false;
  for (const auto& [fd, h] : fds_) any_pending = any_pending || (h.pending && h.pending());
  epoll_event events[64];
  const int n = epoll_wait(epoll_, events, 64, any_pending ? 0 : timeout_ms);
  std::vector<int> ready;
  for (int i = 0; i < n; ++i) {
    if (events[i].data.fd == wake_) {
      std::uint64_t v = 0;
      if (::read(wake_, &v, sizeof v) < 0) {
      }
      continue;
    }
    ready.push_back(events[i].data.fd);
  }
  for (const auto& [fd, h] : fds_)
    if (h.pending && h.pending() && std::find(ready.begin(), ready.end(), fd) == ready.end()) ready.push_back(fd);
  for (const int fd : ready) {
    const auto it = fds_.find(fd);  // a handler may remove another fd
    if (it != fds_.end()) {
      const Handler h = it->second.on_readable;
      h();
    }
  }
  std::vector<Handler> posted;
  posted_.drain(posted);
  for (auto& fn : posted) fn();
  const std::int64_t t = mono_ns();
  std::vector<int> due;
  for (const auto& [id, timer] : timers_)
    if (timer.next <= t) due.push_back(id);
  for (const int id : due) {
    const auto it = timers_.find(id);
    if (it == timers_.end()) continue;
    it->second.next = t + it->second.period;
    const Handler fn = it->second.fn;  // a copy: one-shot timers erase themselves
    fn();
  }
}

void Loop::run(const std::atomic<bool>& stop) {
  while (!stop.load()) run_once(10);
}

Connector::Connector() {
  thread_ = std::thread([this] {
    for (;;) {
      std::function<void()> job;
      {
        std::unique_lock lock(mutex_);
        cv_.wait(lock, [this] { return stop_ || !jobs_.empty(); });
        if (stop_ && jobs_.empty()) return;
        job = std::move(jobs_.front());
        jobs_.pop_front();
      }
      job();
    }
  });
}

Connector::~Connector() {
  {
    std::lock_guard lock(mutex_);
    stop_ = true;
  }
  cv_.notify_all();
  if (thread_.joinable()) thread_.join();
}

void Connector::submit(std::function<void()> job) {
  {
    std::lock_guard lock(mutex_);
    jobs_.push_back(std::move(job));
  }
  cv_.notify_one();
}

std::int64_t backoff_ns(int attempt) noexcept {
  const int shift = std::min(std::max(attempt, 1) - 1, 5);
  return std::min<std::int64_t>(10'000'000'000LL, 500'000'000LL << shift);
}

}  // namespace cmb
