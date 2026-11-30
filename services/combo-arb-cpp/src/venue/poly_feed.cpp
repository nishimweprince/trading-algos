#include "cmb/venue/poly_feed.hpp"

#include "cmb/common/json.hpp"
#include "cmb/model/book.hpp"

namespace cmb::venue {

namespace {
double num(const json::Value& v) { return v.number_or(-1); }
std::int64_t exch_ns(const json::Value& ts, std::int64_t fallback) {
  std::int64_t ms = 0;
  return ts.integer(ms) && ms > 0 ? ms * 1'000'000 : fallback;
}
void levels(const json::Value& arr, std::vector<model::Level>& out) {
  for (const auto l : arr) out.push_back({model::px_key(num(l["price"])), l["size"].number_or(0)});
}
void append_list(std::string& out, const std::vector<std::string>& items) {
  out.push_back('[');
  for (std::size_t i = 0; i < items.size(); ++i) {
    if (i) out.push_back(',');
    json::append_string(out, items[i]);
  }
  out.push_back(']');
}
}  // namespace

void PolyFeedParser::set_universe(const std::vector<model::Contract>& contracts) {
  by_token_.clear();
  yes_of_condition_.clear();
  for (const auto& c : contracts) {
    if (c.id.venue != model::Venue::P || c.yes_token.empty()) continue;
    by_token_[c.yes_token] = c.id;
    yes_of_condition_[c.id.key] = c.yes_token;
  }
}

std::vector<std::string> PolyFeedParser::take_new_markets() {
  std::vector<std::string> out;
  out.swap(new_markets_);
  return out;
}

void PolyFeedParser::parse(std::string_view frame, std::int64_t recv_ns, std::vector<io::ReplayEvent>& out) {
  ++frames;
  if (frame == "PONG" || frame.empty()) return;
  json::Document doc;
  if (!doc.parse(frame)) {
    ++unknown;
    return;
  }
  auto one = [&](const json::Value& x) {
    const std::string type = x["event_type"].string();
    const std::int64_t exch = exch_ns(x["timestamp"], recv_ns);
    auto find = [&](const json::Value& asset) -> const model::ContractId* {
      const auto it = by_token_.find(asset.string());
      if (it == by_token_.end()) {
        ++foreign_tokens;
        return nullptr;
      }
      return &it->second;
    };
    if (type == "book" || (type.empty() && x["bids"].is_array())) {
      const auto* id = find(x["asset_id"]);
      if (!id) return;
      io::ReplayEvent e;
      e.type = "book";
      e.t = recv_ns;
      e.exch = exch;
      e.id = *id;
      levels(x["bids"], e.bids);
      levels(x["asks"], e.asks);
      out.push_back(std::move(e));
    } else if (type == "price_change") {
      for (const auto ch : x["price_changes"]) {
        const auto* id = find(ch["asset_id"]);
        if (!id) continue;  // the NO token: its book mirrors YES
        io::ReplayEvent e;
        e.type = "level";
        e.t = recv_ns;
        e.exch = exch;
        e.id = *id;
        e.side = ch["side"].raw() == "BUY" ? "bid" : "ask";
        e.px = num(ch["price"]);
        e.size = ch["size"].number_or(0);
        out.push_back(e);
        double b = 0, a = 0;
        if (ch["best_bid"].number(b) && ch["best_ask"].number(a)) {
          io::ReplayEvent best;
          best.type = "best";
          best.t = recv_ns;
          best.exch = exch;
          best.id = *id;
          if (b > 0) best.bid = b;
          if (a > 0 && a < 1) best.ask = a;
          out.push_back(std::move(best));
        }
      }
    } else if (type == "best_bid_ask") {
      // Ignored. It arrives just BEFORE the price_change it describes, so checked
      // against our book it disagreed 99.9% of the time and wiped the book (Hetzner
      // recording 2026-11-30: 94,397 of 94,492; 97.7% match after the next
      // price_change). The best fields inside price_change agree 99.6% and are the check.
      ++ignored_best_bid_ask;
    } else if (type == "last_trade_price") {
      const auto* id = find(x["asset_id"]);
      if (!id) return;
      io::ReplayEvent e;
      e.type = "trade";
      e.t = recv_ns;
      e.exch = exch;
      e.id = *id;
      e.px = num(x["price"]);
      e.size = x["size"].number_or(0);
      e.side = x["side"].raw() == "BUY" ? "buy" : "sell";
      out.push_back(std::move(e));
    } else if (type == "market_resolved") {
      const std::string cond = x["market"].string();
      const auto it = yes_of_condition_.find(cond);
      if (it == yes_of_condition_.end()) return;
      io::ReplayEvent e;
      e.type = "resolve";
      e.t = recv_ns;
      e.exch = exch;
      e.id = {model::Venue::P, cond};
      e.value = x["winning_asset_id"].string() == it->second ? 1.0 : 0.0;
      out.push_back(std::move(e));
    } else if (type == "new_market") {
      new_markets_.push_back(x["condition_id"].string());
    } else if (type != "tick_size_change") {
      ++unknown;
    }
  };
  const auto root = doc.root();
  if (root.is_array())
    for (const auto x : root) one(x);
  else
    one(root);
}

std::string poly_subscribe(const std::vector<std::string>& tokens, bool initial) {
  std::string out = "{\"assets_ids\":";
  append_list(out, tokens);
  out += initial ? ",\"type\":\"market\",\"custom_feature_enabled\":true}" : ",\"operation\":\"subscribe\",\"custom_feature_enabled\":true}";
  return out;
}

std::string poly_unsubscribe(const std::vector<std::string>& tokens) {
  std::string out = "{\"assets_ids\":";
  append_list(out, tokens);
  return out + ",\"operation\":\"unsubscribe\"}";
}

}  // namespace cmb::venue
