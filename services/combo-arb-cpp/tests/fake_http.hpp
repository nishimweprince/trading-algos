#pragma once

#include <deque>
#include <mutex>
#include <string>
#include <utility>
#include <vector>

#include "net_util.hpp"

// A keep-alive HTTP/1.1 server for fetcher tests: requests are matched by
// path substring against routes in order; each route serves its queued
// responses one by one (the last repeats). Every request path is logged.
namespace {

struct FakeRoute {
  std::string match;
  std::deque<std::pair<int, std::string>> responses;
};

class FakeHttp final {
 public:
  explicit FakeHttp(std::vector<FakeRoute> routes, int connections = 1) : routes_(std::move(routes)) {
    server_.run([this](Peer& p) { serve(p); }, connections);
  }
  [[nodiscard]] std::string url() const { return "http://127.0.0.1:" + std::to_string(server_.port()); }
  std::vector<std::string> paths() {
    std::lock_guard lock(mutex_);
    return paths_;
  }
  void join() { server_.join(); }

 private:
  void serve(Peer& p) {
    for (;;) {
      const std::string head = p.read_until("\r\n\r\n");
      if (head.empty()) return;
      const auto sp1 = head.find(' '), sp2 = head.find(' ', sp1 + 1);
      const std::string path = head.substr(sp1 + 1, sp2 - sp1 - 1);
      int status = 404;
      std::string body = "{}";
      {
        std::lock_guard lock(mutex_);
        paths_.push_back(path);
        for (auto& r : routes_) {
          if (path.find(r.match) == std::string::npos || r.responses.empty()) continue;
          std::tie(status, body) = r.responses.front();
          if (r.responses.size() > 1) r.responses.pop_front();
          break;
        }
      }
      p.write("HTTP/1.1 " + std::to_string(status) + " X\r\nContent-Length: " + std::to_string(body.size()) +
              "\r\nContent-Type: application/json\r\n\r\n" + body);
    }
  }
  Server server_;
  std::vector<FakeRoute> routes_;
  std::mutex mutex_;
  std::vector<std::string> paths_;
};

}  // namespace
