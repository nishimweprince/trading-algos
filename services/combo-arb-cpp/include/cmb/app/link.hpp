#pragma once

#include <cstdint>
#include <deque>
#include <map>
#include <memory>
#include <set>
#include <string>
#include <string_view>
#include <vector>

#include "cmb/app/live.hpp"
#include "cmb/common/config.hpp"
#include "cmb/common/json.hpp"

// The host link (PLAN §3.3, §9.4, §12.2): Contabo (cmb-poly, client) ↔ Hetzner
// (cmb-kalshi, server) over WireGuard. One TCP stream of frames, each a 4-byte
// big-endian length and a JSON object:
//   hello     {host, t, nonce, mac}   mac = HMAC-SHA256(CMB_LINK_SECRET, host|t|nonce),
//                                     |t − now| ≤ 30 s, nonces never reused
//   heartbeat {t}                     every 1 s; 5 s of silence closes the link
//   snapshot  {t, open_usd}           every 5 s; feeds the peer's Exposure
//   leg_request {ticket, portfolio, venue, key, dir, qty, limit, valid_until}
//   leg_result  {ticket, filled, notional, fees, reason}
//   kill      {reason}                engages the peer's kill switch
// Down for 30 s → alert. While down, cross-venue entries stop (Exposure goes
// stale) and each side keeps its venue-only limits.
//
// The server side answers leg requests from its own book: refused after
// valid_until, otherwise an IOC at the limit filled at arrival + the Kalshi
// hold against its book less its ledger (the depth its own trading shares).
namespace cmb::app {

// Frame codec (exposed for tests).
std::string link_frame(std::string_view json);
// Appends `data`; returns each complete frame's payload. False on a bad length.
bool link_unframe(std::string& buffer, std::vector<std::string>& out);
std::string link_hello(const std::string& host, std::int64_t t_s, const std::string& nonce, const std::string& secret);
bool link_verify_hello(const json::Value& hello, std::int64_t now_s, const std::string& secret,
                       std::set<std::string>& seen_nonces, std::string& why);

class LinkEndpoint final {
 public:
  enum class Role : std::uint8_t { client, server };
  LinkEndpoint(const Config& cfg, LiveApp& app, Role role);
  ~LinkEndpoint();
  // Disabled (true, no-op) when CMB_LINK_PEER / CMB_LINK_LISTEN is unset.
  bool start(std::string& error);
  void stop();
  [[nodiscard]] bool up() const noexcept { return authed_; }
  [[nodiscard]] std::string status_json() const;

  std::uint64_t sent = 0, received = 0, requests = 0, results = 0, rejected_hellos = 0, reconnects = 0;

 private:
  void dial();
  void accept_ready();
  void on_readable();
  void close_peer(const std::string& why);
  void send(const std::string& json);
  void handle(const json::Value& m);
  void answer_request(const json::Value& m);
  void every_second();

  Config cfg_;
  LiveApp& app_;
  Role role_;
  std::string secret_, host_, peer_, listen_;
  int listen_fd_ = -1;
  int fd_ = -1;
  std::string in_;
  bool authed_ = false, sent_hello_ = false;
  std::set<std::string> seen_nonces_;
  std::int64_t last_rx_ns_ = 0, last_up_ns_ = 0, last_snapshot_ns_ = 0, down_since_ns_ = 0;
  int attempt_ = 0;
  bool dialing_ = false;
  bool kill_sent_ = false;
};

}  // namespace cmb::app
