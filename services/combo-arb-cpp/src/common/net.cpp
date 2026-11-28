// Forked from services/pk-maker-cpp (not linked), PLAN §4.
#include "cmb/common/net.hpp"

#include <arpa/inet.h>
#include <fcntl.h>
#include <netdb.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <openssl/err.h>
#include <openssl/ssl.h>
#include <openssl/x509v3.h>
#include <poll.h>
#include <sys/socket.h>
#include <unistd.h>

#include <cctype>
#include <cerrno>
#include <charconv>
#include <cstdlib>
#include <cstring>
#include <ctime>

namespace cmb::net {
namespace {

SSL_CTX* client_context() {
  static SSL_CTX* const ctx = [] {
    SSL_CTX* c = SSL_CTX_new(TLS_client_method());
    SSL_CTX_set_min_proto_version(c, TLS1_2_VERSION);
    SSL_CTX_set_verify(c, SSL_VERIFY_PEER, nullptr);
    if (const char* file = std::getenv("SSL_CERT_FILE"); file != nullptr && *file != '\0')
      SSL_CTX_load_verify_locations(c, file, nullptr);
    SSL_CTX_set_default_verify_paths(c);
    SSL_CTX_set_mode(c, SSL_MODE_ENABLE_PARTIAL_WRITE | SSL_MODE_ACCEPT_MOVING_WRITE_BUFFER);
    // Tests point CMB_TLS_CA at a self-signed CA.
    if (const char* ca = std::getenv("CMB_TLS_CA"); ca != nullptr && *ca != '\0') SSL_CTX_load_verify_locations(c, ca, nullptr);
    return c;
  }();
  return ctx;
}

std::string ssl_error_text() {
  const unsigned long code = ERR_get_error();
  if (code == 0) return "tls error";
  char buf[256];
  ERR_error_string_n(code, buf, sizeof(buf));
  return buf;
}

bool wait_fd(int fd, short events, int timeout_ms) {
  pollfd p{fd, events, 0};
  int r = 0;
  do {
    r = ::poll(&p, 1, timeout_ms);
  } while (r < 0 && errno == EINTR);
  return r > 0;
}

}  // namespace

bool parse_url(std::string_view text, Url& out) {
  std::size_t scheme_len = 0;
  if (text.starts_with("https://")) {
    out.tls = true;
    out.port = 443;
    scheme_len = 8;
  } else if (text.starts_with("wss://")) {
    out.tls = true;
    out.port = 443;
    scheme_len = 6;
  } else if (text.starts_with("http://")) {
    out.tls = false;
    out.port = 80;
    scheme_len = 7;
  } else if (text.starts_with("ws://")) {
    out.tls = false;
    out.port = 80;
    scheme_len = 5;
  } else {
    return false;
  }
  text.remove_prefix(scheme_len);
  const auto slash = text.find('/');
  std::string_view authority = text.substr(0, slash);
  out.path = slash == std::string_view::npos ? "/" : std::string(text.substr(slash));
  const auto colon = authority.rfind(':');
  if (colon != std::string_view::npos) {
    unsigned port = 0;
    const auto digits = authority.substr(colon + 1);
    const auto r = std::from_chars(digits.data(), digits.data() + digits.size(), port);
    if (r.ec != std::errc{} || port == 0 || port > 65535) return false;
    out.port = static_cast<std::uint16_t>(port);
    authority = authority.substr(0, colon);
  }
  out.host = std::string(authority);
  return !out.host.empty();
}

std::int64_t now_ns() noexcept {
  timespec ts{};
  clock_gettime(CLOCK_REALTIME, &ts);
  return static_cast<std::int64_t>(ts.tv_sec) * 1'000'000'000LL + ts.tv_nsec;
}

std::int64_t mono_ns() noexcept {
  timespec ts{};
  clock_gettime(CLOCK_MONOTONIC, &ts);
  return static_cast<std::int64_t>(ts.tv_sec) * 1'000'000'000LL + ts.tv_nsec;
}

Connection::~Connection() { close(); }

Connection::Connection(Connection&& other) noexcept : fd_(other.fd_), ssl_(other.ssl_) {
  other.fd_ = -1;
  other.ssl_ = nullptr;
}

Connection& Connection::operator=(Connection&& other) noexcept {
  if (this != &other) {
    close();
    fd_ = other.fd_;
    ssl_ = other.ssl_;
    other.fd_ = -1;
    other.ssl_ = nullptr;
  }
  return *this;
}

void Connection::close() noexcept {
  if (ssl_ != nullptr) {
    SSL_free(static_cast<SSL*>(ssl_));
    ssl_ = nullptr;
  }
  if (fd_ >= 0) {
    ::close(fd_);
    fd_ = -1;
  }
}

namespace {

// Raw TCP connect with a timeout; the socket is left non-blocking.
int tcp_connect(const std::string& host, std::uint16_t port, int timeout_ms, std::string& error) {
  addrinfo hints{};
  hints.ai_family = AF_UNSPEC;
  hints.ai_socktype = SOCK_STREAM;
  addrinfo* result = nullptr;
  const std::string service = std::to_string(port);
  if (const int rc = ::getaddrinfo(host.c_str(), service.c_str(), &hints, &result); rc != 0) {
    error = "resolve " + host + ": " + gai_strerror(rc);
    return -1;
  }
  int out = -1;
  for (addrinfo* ai = result; ai != nullptr; ai = ai->ai_next) {
    const int fd = ::socket(ai->ai_family, ai->ai_socktype | SOCK_CLOEXEC | SOCK_NONBLOCK, ai->ai_protocol);
    if (fd < 0) continue;
    const int one = 1;
    ::setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &one, sizeof(one));
    ::setsockopt(fd, SOL_SOCKET, SO_KEEPALIVE, &one, sizeof(one));
    int rc = ::connect(fd, ai->ai_addr, ai->ai_addrlen);
    if (rc < 0 && errno == EINPROGRESS) {
      if (wait_fd(fd, POLLOUT, timeout_ms)) {
        int so_error = 0;
        socklen_t len = sizeof(so_error);
        ::getsockopt(fd, SOL_SOCKET, SO_ERROR, &so_error, &len);
        rc = so_error == 0 ? 0 : -1;
        errno = so_error;
      } else {
        errno = ETIMEDOUT;
      }
    }
    if (rc == 0) {
      out = fd;
      break;
    }
    error = "connect " + host + ":" + service + ": " + std::strerror(errno);
    ::close(fd);
  }
  ::freeaddrinfo(result);
  if (out < 0 && error.empty()) error = "connect " + host + ": no address";
  return out;
}

bool ipv4(const std::string& s, std::uint32_t& out) {
  in_addr a{};
  if (inet_pton(AF_INET, s.c_str(), &a) != 1) return false;
  out = ntohl(a.s_addr);
  return true;
}

// Plain CONNECT over a fresh TCP socket (blocking reads with a deadline).
bool proxy_connect(int fd, const std::string& host, std::uint16_t port, int timeout_ms, std::string& error) {
  const std::string target = host + ":" + std::to_string(port);
  const std::string req = "CONNECT " + target + " HTTP/1.1\r\nHost: " + target + "\r\n\r\n";
  std::size_t sent = 0;
  const std::int64_t deadline = mono_ns() + static_cast<std::int64_t>(timeout_ms) * 1'000'000;
  while (sent < req.size()) {
    const ssize_t n = ::send(fd, req.data() + sent, req.size() - sent, MSG_NOSIGNAL);
    if (n > 0) {
      sent += static_cast<std::size_t>(n);
      continue;
    }
    const int left = static_cast<int>((deadline - mono_ns()) / 1'000'000);
    if (n < 0 && errno != EAGAIN && errno != EWOULDBLOCK && errno != EINTR) break;
    if (left <= 0 || !wait_fd(fd, POLLOUT, left)) break;
  }
  if (sent < req.size()) {
    error = "proxy: CONNECT write failed";
    return false;
  }
  std::string reply;
  char c = 0;
  // Byte by byte so nothing past the header (the TLS server hello) is eaten.
  while (reply.size() < 8192 && (reply.size() < 4 || reply.compare(reply.size() - 4, 4, "\r\n\r\n") != 0)) {
    const ssize_t n = ::recv(fd, &c, 1, 0);
    if (n == 1) {
      reply.push_back(c);
      continue;
    }
    const int left = static_cast<int>((deadline - mono_ns()) / 1'000'000);
    if (n == 0 || (n < 0 && errno != EAGAIN && errno != EWOULDBLOCK && errno != EINTR) || left <= 0 ||
        !wait_fd(fd, POLLIN, left)) {
      error = "proxy: no CONNECT reply";
      return false;
    }
  }
  const auto sp = reply.find(' ');
  if (sp == std::string::npos || reply.compare(sp + 1, 3, "200") != 0) {
    error = "proxy: " + reply.substr(0, reply.find('\r'));
    return false;
  }
  return true;
}

}  // namespace

bool proxy_bypassed(const std::string& host, std::string_view no_proxy) {
  std::string h = host;
  for (auto& ch : h) ch = static_cast<char>(std::tolower(static_cast<unsigned char>(ch)));
  std::uint32_t ip = 0;
  const bool is_ip = ipv4(h, ip);
  std::size_t at = 0;
  while (at <= no_proxy.size()) {
    std::size_t end = no_proxy.find(',', at);
    if (end == std::string_view::npos) end = no_proxy.size();
    std::string e(no_proxy.substr(at, end - at));
    at = end + 1;
    while (!e.empty() && std::isspace(static_cast<unsigned char>(e.back()))) e.pop_back();
    while (!e.empty() && std::isspace(static_cast<unsigned char>(e.front()))) e.erase(0, 1);
    for (auto& ch : e) ch = static_cast<char>(std::tolower(static_cast<unsigned char>(ch)));
    if (e.empty()) continue;
    if (e == "*" || e == h) return true;
    if (const auto slash = e.find('/'); slash != std::string::npos && is_ip) {
      std::uint32_t net = 0;
      if (!ipv4(e.substr(0, slash), net)) continue;
      const int bits = std::atoi(e.c_str() + slash + 1);
      const std::uint32_t mask = bits <= 0 ? 0 : bits >= 32 ? 0xFFFFFFFFu : ~((1u << (32 - bits)) - 1);
      if ((ip & mask) == (net & mask)) return true;
      continue;
    }
    std::string suffix = e.rfind("*.", 0) == 0 ? e.substr(1) : e.front() == '.' ? e : "." + e;
    if (h.size() > suffix.size() && h.compare(h.size() - suffix.size(), suffix.size(), suffix) == 0) return true;
  }
  return false;
}

bool https_proxy(const std::string& host, std::string& proxy_host, std::uint16_t& proxy_port) {
  const char* p = std::getenv("HTTPS_PROXY");
  if (p == nullptr || *p == '\0') p = std::getenv("https_proxy");
  if (p == nullptr || *p == '\0') return false;
  const char* np = std::getenv("NO_PROXY");
  if (np == nullptr) np = std::getenv("no_proxy");
  if (np != nullptr && proxy_bypassed(host, np)) return false;
  Url u;
  if (!parse_url(p, u)) return false;
  proxy_host = u.host;
  proxy_port = u.port;
  return true;
}

bool Connection::connect(const std::string& host, std::uint16_t port, bool tls, int timeout_ms, std::string& error) {
  close();
  std::string phost;
  std::uint16_t pport = 0;
  // Loopback and private ranges are normally in NO_PROXY; the link and tests stay direct.
  const bool via_proxy = https_proxy(host, phost, pport);
  fd_ = tcp_connect(via_proxy ? phost : host, via_proxy ? pport : port, timeout_ms, error);
  if (fd_ < 0) return false;
  if (via_proxy && !proxy_connect(fd_, host, port, timeout_ms, error)) {
    close();
    return false;
  }
  if (!tls) return true;

  SSL* ssl = SSL_new(client_context());
  ssl_ = ssl;
  SSL_set_fd(ssl, fd_);
  SSL_set_tlsext_host_name(ssl, host.c_str());
  SSL_set1_host(ssl, host.c_str());
  const std::int64_t deadline = mono_ns() + static_cast<std::int64_t>(timeout_ms) * 1'000'000;
  while (true) {
    const int rc = SSL_connect(ssl);
    if (rc == 1) return true;
    const int err = SSL_get_error(ssl, rc);
    const int left_ms = static_cast<int>((deadline - mono_ns()) / 1'000'000);
    if ((err == SSL_ERROR_WANT_READ || err == SSL_ERROR_WANT_WRITE) && left_ms > 0) {
      wait_fd(fd_, err == SSL_ERROR_WANT_READ ? POLLIN : POLLOUT, left_ms);
      continue;
    }
    const long verify = SSL_get_verify_result(ssl);
    error = "tls " + host + ": " + (verify != X509_V_OK ? X509_verify_cert_error_string(verify) : ssl_error_text());
    close();
    return false;
  }
}

long Connection::read(char* buffer, std::size_t size) noexcept {
  if (fd_ < 0) return -1;
  if (ssl_ == nullptr) {
    const ssize_t n = ::recv(fd_, buffer, size, 0);
    if (n > 0) return static_cast<long>(n);
    if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR)) return 0;
    return -1;
  }
  auto* ssl = static_cast<SSL*>(ssl_);
  std::size_t got = 0;
  const int rc = SSL_read_ex(ssl, buffer, size, &got);
  if (rc == 1) return static_cast<long>(got);
  const int err = SSL_get_error(ssl, rc);
  if (err == SSL_ERROR_WANT_READ || err == SSL_ERROR_WANT_WRITE) return 0;
  ERR_clear_error();
  return -1;
}

bool Connection::write_all(std::string_view data, int timeout_ms) noexcept {
  if (fd_ < 0) return false;
  const std::int64_t deadline = mono_ns() + static_cast<std::int64_t>(timeout_ms) * 1'000'000;
  while (!data.empty()) {
    if (ssl_ == nullptr) {
      const ssize_t n = ::send(fd_, data.data(), data.size(), MSG_NOSIGNAL);
      if (n > 0) {
        data.remove_prefix(static_cast<std::size_t>(n));
        continue;
      }
      if (n < 0 && errno != EAGAIN && errno != EWOULDBLOCK && errno != EINTR) return false;
      const int left = static_cast<int>((deadline - mono_ns()) / 1'000'000);
      if (left <= 0 || !wait_fd(fd_, POLLOUT, left)) return false;
      continue;
    }
    auto* ssl = static_cast<SSL*>(ssl_);
    std::size_t written = 0;
    const int rc = SSL_write_ex(ssl, data.data(), data.size(), &written);
    if (rc == 1) {
      data.remove_prefix(written);
      continue;
    }
    const int err = SSL_get_error(ssl, rc);
    if (err != SSL_ERROR_WANT_READ && err != SSL_ERROR_WANT_WRITE) {
      ERR_clear_error();
      return false;
    }
    const int left = static_cast<int>((deadline - mono_ns()) / 1'000'000);
    if (left <= 0 || !wait_fd(fd_, err == SSL_ERROR_WANT_READ ? POLLIN : POLLOUT, left)) return false;
  }
  return true;
}

bool Connection::pending() const noexcept { return ssl_ != nullptr && SSL_pending(static_cast<SSL*>(ssl_)) > 0; }

bool Connection::wait_readable(int timeout_ms) const noexcept {
  if (fd_ < 0) return false;
  if (pending()) return true;
  return wait_fd(fd_, POLLIN, timeout_ms);
}

}  // namespace cmb::net
