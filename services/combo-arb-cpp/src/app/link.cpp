#include "cmb/app/link.hpp"

#include <arpa/inet.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <openssl/rand.h>
#include <sys/socket.h>
#include <unistd.h>

#include <cerrno>
#include <cmath>
#include <cstring>

#include "cmb/common/clock.hpp"
#include "cmb/common/crypto.hpp"
#include "cmb/common/log.hpp"
#include "cmb/io/journal.hpp"
#include "cmb/model/fees.hpp"

namespace cmb::app {

namespace {
constexpr std::size_t kMaxFrame = 1 << 20;
std::int64_t wall() { return SystemClock{}.now_ns(); }

std::string hex(const unsigned char* p, std::size_t n) {
  static const char* h = "0123456789abcdef";
  std::string out;
  for (std::size_t i = 0; i < n; ++i) {
    out.push_back(h[p[i] >> 4]);
    out.push_back(h[p[i] & 15]);
  }
  return out;
}

std::string mac_of(const std::string& secret, const std::string& host, std::int64_t t, const std::string& nonce) {
  const std::vector<std::uint8_t> key(secret.begin(), secret.end());
  const auto mac = crypto::hmac_sha256(key, host + "|" + std::to_string(t) + "|" + nonce);
  return hex(mac.data(), mac.size());
}

bool split_host_port(const std::string& s, std::string& host, std::uint16_t& port) {
  const auto c = s.rfind(':');
  if (c == std::string::npos) return false;
  host = s.substr(0, c);
  port = static_cast<std::uint16_t>(std::atoi(s.c_str() + c + 1));
  return port > 0;
}
}  // namespace

std::string link_frame(std::string_view json) {
  const auto n = static_cast<std::uint32_t>(json.size());
  std::string out(4, '\0');
  out[0] = static_cast<char>((n >> 24) & 0xFF);
  out[1] = static_cast<char>((n >> 16) & 0xFF);
  out[2] = static_cast<char>((n >> 8) & 0xFF);
  out[3] = static_cast<char>(n & 0xFF);
  return out.append(json);
}

bool link_unframe(std::string& buf, std::vector<std::string>& out) {
  for (;;) {
    if (buf.size() < 4) return true;
    const std::uint32_t n = (static_cast<std::uint32_t>(static_cast<unsigned char>(buf[0])) << 24) |
                            (static_cast<std::uint32_t>(static_cast<unsigned char>(buf[1])) << 16) |
                            (static_cast<std::uint32_t>(static_cast<unsigned char>(buf[2])) << 8) |
                            static_cast<std::uint32_t>(static_cast<unsigned char>(buf[3]));
    if (n > kMaxFrame) return false;
    if (buf.size() < 4 + static_cast<std::size_t>(n)) return true;
    out.push_back(buf.substr(4, n));
    buf.erase(0, 4 + static_cast<std::size_t>(n));
  }
}

std::string link_hello(const std::string& host, std::int64_t t_s, const std::string& nonce, const std::string& secret) {
  std::string s = "{\"type\":\"hello\",\"host\":";
  json::append_string(s, host);
  s += ",\"t\":" + std::to_string(t_s) + ",\"nonce\":";
  json::append_string(s, nonce);
  return s + ",\"mac\":\"" + mac_of(secret, host, t_s, nonce) + "\"}";
}

bool link_verify_hello(const json::Value& h, std::int64_t now_s, const std::string& secret,
                       std::set<std::string>& seen, std::string& why) {
  const std::string host = h["host"].string(), nonce = h["nonce"].string(), mac = h["mac"].string();
  const std::int64_t t = h["t"].integer_or(0);
  if (h["type"].raw() != "hello" || host.empty() || nonce.size() < 16) {
    why = "malformed hello";
    return false;
  }
  if (std::llabs(now_s - t) > 30) {
    why = "hello timestamp outside 30 s";
    return false;
  }
  if (seen.count(nonce)) {
    why = "nonce replayed";
    return false;
  }
  if (mac != mac_of(secret, host, t, nonce)) {
    why = "bad mac";
    return false;
  }
  seen.insert(nonce);
  return true;
}

LinkEndpoint::LinkEndpoint(const Config& cfg, LiveApp& app, Role role) : cfg_(cfg), app_(app), role_(role) {
  secret_ = cfg_.str("CMB_LINK_SECRET");
  host_ = cfg_.str("CMB_HOST_TAG", role == Role::client ? "contabo" : "hetzner");
  peer_ = cfg_.str("CMB_LINK_PEER");
  listen_ = cfg_.str("CMB_LINK_LISTEN");
}

LinkEndpoint::~LinkEndpoint() { stop(); }

bool LinkEndpoint::start(std::string& error) {
  const bool configured = role_ == Role::client ? !peer_.empty() : !listen_.empty();
  if (!configured) {
    log::warn("link disabled (no CMB_LINK_PEER / CMB_LINK_LISTEN): cross-venue entries stay off");
    return true;
  }
  if (secret_.size() < 16) {
    error = "CMB_LINK_SECRET must be at least 16 characters";
    return false;
  }
  if (role_ == Role::server) {
    std::string host;
    std::uint16_t port = 0;
    if (!split_host_port(listen_, host, port)) {
      error = "CMB_LINK_LISTEN must be host:port";
      return false;
    }
    listen_fd_ = ::socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
    const int one = 1;
    ::setsockopt(listen_fd_, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    sockaddr_in a{};
    a.sin_family = AF_INET;
    a.sin_port = htons(port);
    if (inet_pton(AF_INET, host.c_str(), &a.sin_addr) != 1 ||
        ::bind(listen_fd_, reinterpret_cast<sockaddr*>(&a), sizeof a) != 0 || ::listen(listen_fd_, 4) != 0) {
      error = "link: cannot listen on " + listen_ + " (" + std::strerror(errno) + ")";
      return false;
    }
    app_.loop().add(listen_fd_, [this] { accept_ready(); });
  } else {
    // cmb-poly: cross-venue legs go to the peer.
    app_.engine().enable_remote(model::Venue::P, [this](const exec::RemoteLeg& r) {
      ++requests;
      std::string s = "{\"type\":\"leg_request\",\"ticket\":" + std::to_string(r.ticket) + ",\"portfolio\":";
      json::append_string(s, r.portfolio_id);
      s += ",\"venue\":\"" + std::string(1, model::venue_char(r.id.venue)) + "\",\"key\":";
      json::append_string(s, r.id.key);
      s += ",\"dir\":\"" + std::string(r.dir == detect::Dir::buy ? "buy" : "sell") + "\",\"qty\":" + io::fmt(r.qty) +
           ",\"limit\":" + io::fmt(r.limit) + ",\"valid_until\":" + std::to_string(r.valid_until_ns) + "}";
      send(s);
    });
    dial();
  }
  down_since_ns_ = wall();
  app_.loop().every(kNsPerSec, [this] { every_second(); });
  app_.extra_status = [this] { return "\"link\":" + status_json(); };
  return true;
}

void LinkEndpoint::stop() {
  if (fd_ >= 0) {
    app_.loop().remove(fd_);
    ::close(fd_);
    fd_ = -1;
  }
  if (listen_fd_ >= 0) {
    app_.loop().remove(listen_fd_);
    ::close(listen_fd_);
    listen_fd_ = -1;
  }
  authed_ = false;
}

void LinkEndpoint::dial() {
  if (dialing_ || fd_ >= 0) return;
  std::string host;
  std::uint16_t port = 0;
  if (!split_host_port(peer_, host, port)) return;
  dialing_ = true;
  // A short blocking connect: the peer is one WireGuard hop away.
  const int fd = ::socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC, 0);
  sockaddr_in a{};
  a.sin_family = AF_INET;
  a.sin_port = htons(port);
  timeval tv{2, 0};
  ::setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof tv);
  const bool ok = inet_pton(AF_INET, host.c_str(), &a.sin_addr) == 1 &&
                  ::connect(fd, reinterpret_cast<sockaddr*>(&a), sizeof a) == 0;
  dialing_ = false;
  if (!ok) {
    ::close(fd);
    ++attempt_;
    app_.loop().after(backoff_ns(attempt_), [this] { dial(); });
    return;
  }
  ::fcntl(fd, F_SETFL, ::fcntl(fd, F_GETFL) | O_NONBLOCK);
  const int one = 1;
  ::setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one);
  fd_ = fd;
  in_.clear();
  last_rx_ns_ = wall();
  app_.loop().add(fd_, [this] { on_readable(); });
  unsigned char n[16];
  RAND_bytes(n, sizeof n);
  send(link_hello(host_, wall() / kNsPerSec, hex(n, sizeof n), secret_));
  sent_hello_ = true;
}

void LinkEndpoint::accept_ready() {
  const int c = ::accept4(listen_fd_, nullptr, nullptr, SOCK_NONBLOCK | SOCK_CLOEXEC);
  if (c < 0) return;
  if (fd_ >= 0) close_peer("replaced by a new connection");
  const int one = 1;
  ::setsockopt(c, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one);
  fd_ = c;
  in_.clear();
  sent_hello_ = false;
  last_rx_ns_ = wall();
  app_.loop().add(fd_, [this] { on_readable(); });
}

void LinkEndpoint::close_peer(const std::string& why) {
  if (fd_ >= 0) {
    app_.loop().remove(fd_);
    ::close(fd_);
    fd_ = -1;
  }
  if (authed_) {
    log::warn("link down: " + why);
    down_since_ns_ = wall();
    ++reconnects;
  }
  authed_ = false;
  if (role_ == Role::client) {
    ++attempt_;
    app_.loop().after(backoff_ns(attempt_), [this] { dial(); });
  }
}

void LinkEndpoint::send(const std::string& json) {
  if (fd_ < 0) return;
  const std::string f = link_frame(json);
  std::size_t off = 0;
  while (off < f.size()) {
    const ssize_t n = ::send(fd_, f.data() + off, f.size() - off, MSG_NOSIGNAL);
    if (n > 0) {
      off += static_cast<std::size_t>(n);
      continue;
    }
    if (n < 0 && (errno == EAGAIN || errno == EINTR)) continue;  // small frames, one LAN-like hop
    close_peer("send failed");
    return;
  }
  ++sent;
}

void LinkEndpoint::on_readable() {
  char buf[65536];
  for (;;) {
    const ssize_t n = ::recv(fd_, buf, sizeof buf, 0);
    if (n > 0) {
      in_.append(buf, static_cast<std::size_t>(n));
      continue;
    }
    if (n == 0) {
      close_peer("closed by peer");
      return;
    }
    if (errno == EAGAIN || errno == EWOULDBLOCK) break;
    close_peer(std::strerror(errno));
    return;
  }
  std::vector<std::string> frames;
  if (!link_unframe(in_, frames)) {
    close_peer("bad frame length");
    return;
  }
  for (const auto& f : frames) {
    json::Document doc;
    if (!doc.parse(f)) {
      close_peer("bad json");
      return;
    }
    last_rx_ns_ = wall();
    ++received;
    if (!authed_) {
      std::string why;
      if (!link_verify_hello(doc.root(), wall() / kNsPerSec, secret_, seen_nonces_, why)) {
        ++rejected_hellos;
        log::warn("link: hello refused: " + why);
        close_peer(why);
        return;
      }
      authed_ = true;
      attempt_ = 0;
      last_up_ns_ = wall();
      log::info("link up with " + doc.root()["host"].string());
      if (!sent_hello_) {
        unsigned char nn[16];
        RAND_bytes(nn, sizeof nn);
        send(link_hello(host_, wall() / kNsPerSec, hex(nn, sizeof nn), secret_));
        sent_hello_ = true;
      }
      continue;
    }
    handle(doc.root());
    if (fd_ < 0) return;
  }
}

void LinkEndpoint::handle(const json::Value& m) {
  const auto type = m["type"].raw();
  if (type == "heartbeat") return;
  if (type == "snapshot") {
    // Recorded through the engine so a replay sees the same gate.
    io::ReplayEvent e;
    e.type = "peer_snapshot";
    e.t = wall();
    e.exch = e.t;
    e.value = m["open_usd"].number_or(0);
    std::string error;
    app_.engine().apply(e, error);
    return;
  }
  if (type == "kill") {
    app_.engine().kill().engage("peer: " + m["reason"].string());
    return;
  }
  if (type == "leg_request" && role_ == Role::server) {
    answer_request(m);
    return;
  }
  if (type == "leg_result" && role_ == Role::client) {
    ++results;
    io::ReplayEvent e;
    e.type = "leg_result";
    e.t = wall();
    e.exch = e.t;
    e.ticket = static_cast<std::uint64_t>(m["ticket"].integer_or(0));
    e.size = m["filled"].number_or(0);
    e.notional = m["notional"].number_or(0);
    e.fees = m["fees"].number_or(0);
    app_.apply_external(e);
  }
}

void LinkEndpoint::answer_request(const json::Value& m) {
  ++requests;
  const std::uint64_t ticket = static_cast<std::uint64_t>(m["ticket"].integer_or(0));
  const std::int64_t valid_until = m["valid_until"].integer_or(0);
  const model::ContractId id{m["venue"].raw() == "K" ? model::Venue::K : model::Venue::P, m["key"].string()};
  const bool buy = m["dir"].raw() == "buy";
  const double qty = m["qty"].number_or(0), limit = m["limit"].number_or(0);
  auto reply = [this, ticket](double filled, double notional, double fees, const std::string& reason) {
    std::string s = "{\"type\":\"leg_result\",\"ticket\":" + std::to_string(ticket) + ",\"filled\":" + io::fmt(filled) +
                    ",\"notional\":" + io::fmt(notional) + ",\"fees\":" + io::fmt(fees) + ",\"reason\":";
    json::append_string(s, reason);
    send(s + "}");
  };
  if (wall() > valid_until) {
    reply(0, 0, 0, "expired");
    return;
  }
  // Re-check against this host's fresher book at arrival + hold (§3.3, §8.4).
  const std::int64_t hold = cfg_.integer("CMB_HOLD_K_MS", 225) * kNsPerMs;
  app_.loop().after(hold, [this, id, buy, qty, limit, reply] {
    auto& det = app_.engine().detector();
    const auto* c = det.contract(id);
    const auto* book = det.find_book(id);
    if (!c || !book || !book->has_snapshot()) {
      reply(0, 0, 0, "no book");
      return;
    }
    const std::string token = detect::ledger_token(*c);
    const model::Side side = buy ? model::Side::ask : model::Side::bid;
    double left = qty, filled = 0, notional = 0, fees = 0;
    for (const auto& l : book->levels(side)) {
      if (left <= 0) break;
      const double px = l.px();
      if (buy ? px > limit + 1e-9 : px < limit - 1e-9) break;
      const double avail = det.ledger().available(token, side, l.key, l.size);
      const double q = std::floor(std::min(left, avail) + 1e-9);
      if (q <= 0) continue;
      det.ledger().consume(token, side, l.key, q, l.size);
      notional += px * q;
      fees += model::kalshi_order_fee(c->kalshi_fee_mult, q, px);
      filled += q;
      left -= q;
    }
    reply(filled, notional, fees, filled > 0 ? "filled" : "no depth at the limit");
  });
}

void LinkEndpoint::every_second() {
  const std::int64_t now = wall();
  if (fd_ >= 0 && authed_) {
    send("{\"type\":\"heartbeat\",\"t\":" + std::to_string(now) + "}");
    if (now - last_snapshot_ns_ >= 5 * kNsPerSec) {
      last_snapshot_ns_ = now;
      const double open = app_.engine().risk().open_capital(role_ == Role::client ? model::Venue::P : model::Venue::K);
      send("{\"type\":\"snapshot\",\"t\":" + std::to_string(now) + ",\"open_usd\":" + io::fmt(open) + "}");
    }
    if (now - last_rx_ns_ > 5 * kNsPerSec) close_peer("peer silent 5 s");
  }
  // The local kill goes to the peer once.
  if (app_.engine().kill().active() && !kill_sent_ && authed_) {
    std::string s = "{\"type\":\"kill\",\"reason\":";
    json::append_string(s, app_.engine().kill().reason());
    send(s + "}");
    kill_sent_ = true;
  }
  if (!authed_ && down_since_ns_ > 0 && now - down_since_ns_ > 30 * kNsPerSec) app_.alert("link down > 30 s");
}

std::string LinkEndpoint::status_json() const {
  return std::string("{\"up\":") + (authed_ ? "true" : "false") + ",\"role\":\"" +
         (role_ == Role::client ? "client" : "server") + "\",\"sent\":" + std::to_string(sent) +
         ",\"received\":" + std::to_string(received) + ",\"requests\":" + std::to_string(requests) +
         ",\"results\":" + std::to_string(results) + ",\"rejected_hellos\":" + std::to_string(rejected_hellos) +
         ",\"reconnects\":" + std::to_string(reconnects) + "}";
}

}  // namespace cmb::app
