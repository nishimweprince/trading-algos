#pragma once

#include <atomic>
#include <cstdint>
#include <functional>
#include <mutex>
#include <string>
#include <thread>

// The status page (PLAN §10.4): 127.0.0.1 only, reached through the existing
// cloudflared tunnels. GET /status returns the JSON the app last published;
// POST /kill engages the kill switch. One small thread, blocking accept.
namespace cmb::io {

class StatusServer final {
 public:
  StatusServer() = default;
  ~StatusServer() { stop(); }
  StatusServer(const StatusServer&) = delete;
  StatusServer& operator=(const StatusServer&) = delete;

  // Port 0 picks a free one (tests); returns the bound port, or -1.
  int start(int port, std::function<void(const std::string&)> on_kill);
  void stop();
  void publish(std::string json);

 private:
  void loop();
  int fd_ = -1;
  std::atomic<bool> running_{false};
  std::thread thread_;
  std::mutex mutex_;
  std::string status_ = "{}";
  std::function<void(const std::string&)> on_kill_;
};

}  // namespace cmb::io
