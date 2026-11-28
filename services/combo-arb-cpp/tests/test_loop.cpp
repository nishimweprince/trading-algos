#include <unistd.h>

#include <atomic>
#include <thread>

#include "check.hpp"
#include "cmb/common/clock.hpp"
#include "cmb/common/loop.hpp"

using namespace cmb;
using cmb::test::require;
using cmb::test::require_eq;

CMB_TEST(loop_fds_timers_posts) {
  Loop loop;
  int fds[2];
  require(::pipe(fds) == 0, "pipe");
  int reads = 0, ticks = 0, posts = 0;
  loop.add(fds[0], [&] {
    char b[16];
    if (::read(fds[0], b, sizeof b) > 0) ++reads;
  });
  const int timer = loop.every(5'000'000, [&] { ++ticks; });
  std::thread other([&] { loop.post([&] { ++posts; }); });
  other.join();
  require(::write(fds[1], "x", 1) == 1, "write");
  const std::int64_t until = mono_ns() + 60'000'000;
  while (mono_ns() < until) loop.run_once(10);
  require_eq(reads, 1, "readable handler");
  require_eq(posts, 1, "post from another thread");
  require(ticks >= 5 && ticks <= 14, "5 ms timer over 60 ms: " + std::to_string(ticks));
  loop.cancel(timer);
  const int before = ticks;
  for (int i = 0; i < 3; ++i) loop.run_once(10);
  require_eq(ticks, before, "cancelled");
  // `pending` makes the loop call a handler with nothing on the fd.
  bool flag = true;
  int pend = 0;
  int other_fds[2];
  require(::pipe(other_fds) == 0, "pipe 2");
  loop.add(other_fds[0], [&] {
    ++pend;
    flag = false;
  }, [&] { return flag; });
  loop.run_once(10);
  require_eq(pend, 1, "pending bytes drained");
  loop.remove(other_fds[0]);
  for (const int fd : {fds[0], fds[1], other_fds[0], other_fds[1]}) ::close(fd);
}

CMB_TEST(connector_and_backoff) {
  Loop loop;
  std::atomic<int> done{0};
  {
    Connector c;
    c.submit([&] { loop.post([&] { ++done; }); });
  }  // joins after running the job
  loop.run_once(10);
  require_eq(done.load(), 1, "job result posted back");
  require_eq(backoff_ns(1), std::int64_t{500'000'000}, "first retry 500 ms");
  require_eq(backoff_ns(3), std::int64_t{2'000'000'000}, "doubles");
  require_eq(backoff_ns(9), std::int64_t{10'000'000'000}, "capped at 10 s");
}
