#pragma once

#include <cstdint>
#include <map>
#include <set>
#include <string>
#include <string_view>
#include <vector>

#include "cmb/common/json.hpp"
#include "cmb/io/replay.hpp"
#include "cmb/model/contract.hpp"

// Kalshi WebSocket (wss://api.elections.kalshi.com/trade-api/ws/v2, signed
// handshake: KALSHI-ACCESS-* over "GET /trade-api/ws/v2"), into normalized
// replay events. Channels: orderbook_delta (snapshot + deltas, seq-checked per
// sid), trade, market_lifecycle_v2. YES-equivalent: a NO bid at p is a YES ask
// at 1 − p. The session logic is forked from pk-maker-cpp's KalshiSession.
//
// Field names for orderbook messages follow pkm's tested parser (dollars or
// cents, _fp sizes). trade and market_lifecycle_v2 are parsed tolerantly
// (yes_price_dollars | yes_price cents; count_fp | count; result "yes"/"no" or
// settlement_value) and must be confirmed on Hetzner with a real key (RUNBOOK).
namespace cmb::venue {

class KalshiSession final {
 public:
  void reset() noexcept;
  // Messages so the orderbook_delta (+ trade) subscription becomes `wanted`.
  std::vector<std::string> sync(const std::set<std::string>& wanted);
  // The lifecycle channel (all markets, no tickers), sent once per socket.
  std::string lifecycle_subscribe();
  enum class Verdict : std::uint8_t { ok, gap, error };
  Verdict on_frame(const json::Value& root, std::vector<std::string>& to_send);
  [[nodiscard]] const std::set<std::string>& subscribed() const noexcept { return subscribed_; }
  [[nodiscard]] std::int64_t sid() const noexcept { return sid_; }
  std::string last_error;

 private:
  std::int64_t next_id() noexcept { return ++cmd_id_; }
  std::int64_t sid_ = -1;
  bool subscribe_in_flight_ = false;
  std::int64_t cmd_id_ = 0;
  std::map<std::int64_t, std::int64_t> seq_;
  std::set<std::string> subscribed_;
  std::set<std::string> pending_add_;
};

// One frame into events. `book_sid` frames feed books; resolutions come from
// lifecycle frames. Unknown tickers are ignored.
void parse_kalshi(const json::Value& root, std::int64_t recv_ns, std::vector<io::ReplayEvent>& out);

}  // namespace cmb::venue
