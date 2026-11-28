#include "cmb/venue/kalshi_feed.hpp"

#include "cmb/model/book.hpp"

namespace cmb::venue {

namespace {
void append_list(std::string& out, const std::vector<std::string>& items) {
  out.push_back('[');
  for (std::size_t i = 0; i < items.size(); ++i) {
    if (i) out.push_back(',');
    json::append_string(out, items[i]);
  }
  out.push_back(']');
}

// Levels: ["0.5300","5.00"] (dollars) or [53, 5] (cents), as pkm parses them.
template <typename F>
void levels(const json::Value& msg, bool yes, F&& put) {
  const auto fp = msg[yes ? "yes_dollars_fp" : "no_dollars_fp"];
  const auto dollars = fp ? fp : msg[yes ? "yes_dollars" : "no_dollars"];
  if (dollars.is_array()) {
    for (const auto pair : dollars) put(pair.at(0).number_or(-1), pair.at(1).number_or(0));
    return;
  }
  for (const auto pair : msg[yes ? "yes" : "no"])
    put(static_cast<double>(pair.at(0).integer_or(-100)) / 100.0, pair.at(1).number_or(0));
}

double dollars_or_cents(const json::Value& msg, const char* dollars, const char* cents) {
  double d = 0;
  if (msg[dollars].number(d)) return d;
  const std::int64_t c = msg[cents].integer_or(-1);
  return c < 0 ? -1 : static_cast<double>(c) / 100.0;
}
}  // namespace

void KalshiSession::reset() noexcept {
  sid_ = -1;
  subscribe_in_flight_ = false;
  seq_.clear();
  subscribed_.clear();
  pending_add_.clear();
  last_error.clear();
}

std::vector<std::string> KalshiSession::sync(const std::set<std::string>& wanted) {
  std::vector<std::string> out, add, remove;
  for (const auto& t : wanted)
    if (!subscribed_.contains(t) && !pending_add_.contains(t)) add.push_back(t);
  for (const auto& t : subscribed_)
    if (!wanted.contains(t)) remove.push_back(t);
  if (!add.empty()) {
    if (sid_ < 0 && subscribe_in_flight_) {
      pending_add_.insert(add.begin(), add.end());
    } else {
      std::string body = "{\"id\":" + std::to_string(next_id());
      if (sid_ < 0) {
        subscribe_in_flight_ = true;
        body += ",\"cmd\":\"subscribe\",\"params\":{\"channels\":[\"orderbook_delta\",\"trade\"],\"market_tickers\":";
        append_list(body, add);
        body += "}}";
      } else {
        body += ",\"cmd\":\"update_subscription\",\"params\":{\"sids\":[" + std::to_string(sid_) + "],\"market_tickers\":";
        append_list(body, add);
        body += ",\"action\":\"add_markets\"}}";
      }
      out.push_back(std::move(body));
      subscribed_.insert(add.begin(), add.end());
    }
  }
  if (!remove.empty() && sid_ >= 0) {
    std::string body = "{\"id\":" + std::to_string(next_id()) + ",\"cmd\":\"update_subscription\",\"params\":{\"sids\":[" +
                       std::to_string(sid_) + "],\"market_tickers\":";
    append_list(body, remove);
    body += ",\"action\":\"delete_markets\"}}";
    out.push_back(std::move(body));
    for (const auto& t : remove) subscribed_.erase(t);
  }
  return out;
}

std::string KalshiSession::lifecycle_subscribe() {
  return "{\"id\":" + std::to_string(next_id()) + ",\"cmd\":\"subscribe\",\"params\":{\"channels\":[\"market_lifecycle_v2\"]}}";
}

KalshiSession::Verdict KalshiSession::on_frame(const json::Value& root, std::vector<std::string>& to_send) {
  const auto kind = root["type"].raw();
  if (kind == "subscribed") {
    const std::int64_t sid = root["msg"]["sid"].integer_or(-1);
    const auto channel = root["msg"]["channel"].raw();
    // The first subscribe's sid (orderbook_delta) carries the updates.
    if (sid >= 0 && sid_ < 0 && (channel.empty() || channel == "orderbook_delta")) sid_ = sid;
    subscribe_in_flight_ = false;
    if (!pending_add_.empty()) {
      std::set<std::string> wanted = subscribed_;
      wanted.insert(pending_add_.begin(), pending_add_.end());
      pending_add_.clear();
      for (auto& m : sync(wanted)) to_send.push_back(std::move(m));
    }
  } else if (kind == "error") {
    last_error = "kalshi error: " + root["msg"]["msg"].string();
    return Verdict::error;
  }
  // seq is contiguous per sid on orderbook messages.
  const std::int64_t seq = root["seq"].integer_or(-1);
  const std::int64_t sid = root["sid"].integer_or(-1);
  if (seq >= 0 && sid >= 0 && (kind == "orderbook_snapshot" || kind == "orderbook_delta")) {
    auto it = seq_.find(sid);
    if (it != seq_.end() && seq != it->second + 1) {
      last_error = "seq gap on sid " + std::to_string(sid) + ": " + std::to_string(it->second) + " -> " + std::to_string(seq);
      return Verdict::gap;
    }
    seq_[sid] = seq;
  }
  return Verdict::ok;
}

void parse_kalshi(const json::Value& root, std::int64_t recv_ns, std::vector<io::ReplayEvent>& out) {
  const auto kind = root["type"].raw();
  const auto msg = root["msg"];
  const std::string ticker = msg["market_ticker"].string();
  if (ticker.empty()) return;
  io::ReplayEvent base;
  base.t = recv_ns;
  base.exch = recv_ns;  // Kalshi frames carry seq, not a timestamp: receive order is exchange order
  base.id = {model::Venue::K, ticker};
  if (kind == "orderbook_snapshot") {
    io::ReplayEvent e = base;
    e.type = "book";
    levels(msg, true, [&](double px, double sz) { e.bids.push_back({model::px_key(px), sz}); });
    levels(msg, false, [&](double px, double sz) { e.asks.push_back({model::px_key(1.0 - px), sz}); });
    out.push_back(std::move(e));
  } else if (kind == "orderbook_delta") {
    io::ReplayEvent e = base;
    e.type = "delta";
    const double px = dollars_or_cents(msg, "price_dollars", "price");
    double d = 0;
    if (!msg["delta_fp"].number(d)) d = msg["delta"].number_or(0);
    const bool yes = msg["side"].raw() == "yes";
    e.side = yes ? "bid" : "ask";
    e.px = yes ? px : 1.0 - px;
    e.size = d;
    if (px >= 0) out.push_back(std::move(e));
  } else if (kind == "trade") {
    io::ReplayEvent e = base;
    e.type = "trade";
    e.px = dollars_or_cents(msg, "yes_price_dollars", "yes_price");
    double c = 0;
    if (!msg["count_fp"].number(c)) c = msg["count"].number_or(0);
    e.size = c;
    e.side = msg["taker_side"].raw() == "yes" ? "buy" : "sell";
    if (e.px >= 0) out.push_back(std::move(e));
  } else if (kind == "market_lifecycle_v2") {
    const auto ev = msg["event_type"].raw();
    if (ev != "settled" && ev != "determined") return;
    io::ReplayEvent e = base;
    e.type = "resolve";
    double v = -1;
    if (msg["settlement_value"].number(v) || msg["settlement_value_dollars"].number(v)) {
      e.value = v > 1.0 ? v / 100.0 : v;
    } else {
      const auto r = msg["result"].raw();
      if (r == "yes") e.value = 1;
      else if (r == "no") e.value = 0;
      else return;  // unknown: no settlement rather than a wrong one
    }
    out.push_back(std::move(e));
  }
}

}  // namespace cmb::venue
