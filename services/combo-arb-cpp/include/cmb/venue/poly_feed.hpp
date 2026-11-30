#pragma once

#include <cstdint>
#include <map>
#include <set>
#include <string>
#include <string_view>
#include <vector>

#include "cmb/io/replay.hpp"
#include "cmb/model/contract.hpp"

// Polymarket market channel (wss://ws-subscriptions-clob.polymarket.com/ws/market)
// into normalized replay events. Formats as captured 2026-11-28:
//   book          {asset_id, market, timestamp(ms), bids[{price,size}], asks[…]}
//   price_change  {market, timestamp, price_changes[{asset_id, price, size(abs),
//                  side BUY|SELL, best_bid, best_ask}]}  — both of a market's
//                  tokens, even when only YES is subscribed
//   best_bid_ask  {asset_id, best_bid, best_ask, timestamp}
//   last_trade_price {asset_id, price, size, side, timestamp}
//   market_resolved  {market, winning_asset_id}
//   new_market    {condition_id, assets_ids, question, …}  (catalog delta)
//   "PONG"
// Only YES tokens are books (YES-equivalent, PLAN §10.1); NO-token updates are
// the mirror and are dropped. Every level update is followed by the venue's
// reported best for the §7.1 agreement check.
namespace cmb::venue {

class PolyFeedParser final {
 public:
  // YES token → contract id (and condition id → YES token, for resolutions).
  void set_universe(const std::vector<model::Contract>& contracts);
  void parse(std::string_view frame, std::int64_t recv_ns, std::vector<io::ReplayEvent>& out);
  // condition ids of new_market frames since the last call (cleared on read).
  std::vector<std::string> take_new_markets();
  [[nodiscard]] std::size_t yes_tokens() const noexcept { return by_token_.size(); }

  std::uint64_t frames = 0, unknown = 0, foreign_tokens = 0, ignored_best_bid_ask = 0;

 private:
  std::map<std::string, model::ContractId> by_token_;
  std::map<std::string, std::string> yes_of_condition_;
  std::vector<std::string> new_markets_;
};

// Subscription messages: the first on a socket carries "type":"market", later
// ones "operation":"subscribe" / "unsubscribe" (500 tokens a socket at most).
std::string poly_subscribe(const std::vector<std::string>& tokens, bool initial);
std::string poly_unsubscribe(const std::vector<std::string>& tokens);
inline constexpr std::size_t kPolyTokensPerSocket = 500;

}  // namespace cmb::venue
