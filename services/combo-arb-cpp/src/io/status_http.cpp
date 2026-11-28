#include "cmb/io/status_http.hpp"

#include <arpa/inet.h>
#include <netinet/in.h>
#include <poll.h>
#include <sys/socket.h>
#include <unistd.h>

#include <cstring>

namespace cmb::io {

int StatusServer::start(int port, std::function<void(const std::string&)> on_kill) {
  on_kill_ = std::move(on_kill);
  fd_ = ::socket(AF_INET, SOCK_STREAM, 0);
  if (fd_ < 0) return -1;
  int one = 1;
  ::setsockopt(fd_, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
  sockaddr_in addr{};
  addr.sin_family = AF_INET;
  addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);  // never 0.0.0.0
  addr.sin_port = htons(static_cast<std::uint16_t>(port));
  if (::bind(fd_, reinterpret_cast<sockaddr*>(&addr), sizeof addr) != 0 || ::listen(fd_, 8) != 0) {
    ::close(fd_);
    fd_ = -1;
    return -1;
  }
  socklen_t len = sizeof addr;
  ::getsockname(fd_, reinterpret_cast<sockaddr*>(&addr), &len);
  running_ = true;
  thread_ = std::thread([this] { loop(); });
  return ntohs(addr.sin_port);
}

void StatusServer::stop() {
  if (!running_.exchange(false)) return;
  if (thread_.joinable()) thread_.join();
  if (fd_ >= 0) ::close(fd_);
  fd_ = -1;
}

void StatusServer::publish(std::string json) {
  const std::lock_guard lock(mutex_);
  status_ = std::move(json);
}

void StatusServer::loop() {
  while (running_) {
    pollfd p{fd_, POLLIN, 0};
    if (::poll(&p, 1, 200) <= 0) continue;
    const int c = ::accept(fd_, nullptr, nullptr);
    if (c < 0) continue;
    timeval tv{1, 0};
    ::setsockopt(c, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
    char buf[2048];
    const ssize_t n = ::recv(c, buf, sizeof buf - 1, 0);
    std::string req(buf, n > 0 ? static_cast<std::size_t>(n) : 0);
    std::string code = "404 Not Found", body = "{\"error\":\"not found\"}";
    if (req.rfind("GET /status", 0) == 0) {
      const std::lock_guard lock(mutex_);
      code = "200 OK";
      body = status_;
    } else if (req.rfind("POST /kill", 0) == 0) {
      if (on_kill_) on_kill_("kill via status endpoint");
      code = "200 OK";
      body = "{\"kill\":true}";
    }
    const std::string resp = "HTTP/1.1 " + code + "\r\nContent-Type: application/json\r\nContent-Length: " +
                             std::to_string(body.size()) + "\r\nConnection: close\r\n\r\n" + body;
    ::send(c, resp.data(), resp.size(), MSG_NOSIGNAL);
    ::close(c);
  }
}

}  // namespace cmb::io
