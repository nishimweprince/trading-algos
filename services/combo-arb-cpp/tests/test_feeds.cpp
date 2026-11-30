#include <sstream>

#include "check.hpp"
#include "cmb/venue/kalshi_feed.hpp"
#include "cmb/venue/poly_feed.hpp"

using namespace cmb;
using cmb::test::require;
using cmb::test::require_eq;
using cmb::test::require_near;

namespace {
std::vector<std::string> lines(const std::string& text) {
  std::vector<std::string> out;
  std::istringstream in(text);
  std::string l;
  while (std::getline(in, l))
    if (!l.empty()) out.push_back(l);
  return out;
}
}  // namespace

// Frames captured from the live market channel (2026-11-28), trimmed.
CMB_TEST(poly_feed_real_frames) {
  const auto frames = lines(cmb::test::read_fixture("venue/poly_ws_frames.txt"));
  json::Document doc;
  require(doc.parse(frames[0]), "book frame");
  const std::string yes = doc.root()["asset_id"].string();
  const std::string market = doc.root()["market"].string();
  model::Contract c;
  c.id = {model::Venue::P, market};
  c.yes_token = yes;
  c.no_token = "other";
  venue::PolyFeedParser p;
  p.set_universe({c});
  std::vector<io::ReplayEvent> ev;
  for (const auto& f : frames) p.parse(f, 42, ev);
  require(!ev.empty() && ev[0].type == "book" && ev[0].id.key == market, "book first");
  require_eq(ev[0].bids.size(), std::size_t{6}, "bid levels");
  require(ev[0].exch == 1795900161208LL * 1'000'000, "exchange ms → ns");
  std::size_t levels = 0, bests = 0, trades = 0, resolves = 0;
  for (const auto& e : ev) {
    levels += e.type == "level";
    bests += e.type == "best";
    trades += e.type == "trade";
    resolves += e.type == "resolve";
  }
  // Two price_change frames, each with the YES and the NO token: only YES kept,
  // each level followed by the venue's reported best.
  require_eq(levels, std::size_t{2}, "YES levels only");
  require_eq(bests, std::size_t{2}, "reported best after each level");
  require(p.foreign_tokens >= 2, "NO-token updates dropped");
  require_eq(trades, std::size_t{1}, "last_trade_price");
  require(resolves == 1 && ev.back().value == 1.0, "market_resolved: YES won");
  require_eq(p.take_new_markets().size(), std::size_t{1}, "new_market noticed");
  require(p.take_new_markets().empty(), "cleared on read");
  require(venue::poly_subscribe({"a", "b"}, true) ==
              "{\"assets_ids\":[\"a\",\"b\"],\"type\":\"market\",\"custom_feature_enabled\":true}",
          "initial subscribe");
}

CMB_TEST(kalshi_feed_frames_and_session) {
  venue::KalshiSession s;
  auto first = s.sync({"KXA", "KXB"});
  require(first.size() == 1 && first[0].find("\"channels\":[\"orderbook_delta\",\"trade\"]") != std::string::npos,
          "one subscribe for books and trades");
  require(s.sync({"KXA", "KXB", "KXC"}).empty(), "adds wait for the sid");
  json::Document d;
  std::vector<std::string> send;
  require(d.parse(R"({"type":"subscribed","id":1,"msg":{"channel":"orderbook_delta","sid":7}})"), "ack");
  require(s.on_frame(d.root(), send) == venue::KalshiSession::Verdict::ok && s.sid() == 7, "sid");
  require(send.size() == 1 && send[0].find("add_markets") != std::string::npos, "pending add sent after the ack");
  std::vector<io::ReplayEvent> ev;
  require(d.parse(R"({"type":"orderbook_snapshot","sid":7,"seq":1,"msg":{"market_ticker":"KXA","yes_dollars_fp":[["0.40","10.00"],["0.42","5.00"]],"no_dollars_fp":[["0.55","7.00"]]}})"), "snap");
  require(s.on_frame(d.root(), send) == venue::KalshiSession::Verdict::ok, "seq 1");
  venue::parse_kalshi(d.root(), 100, ev);
  require(ev.size() == 1 && ev[0].type == "book" && ev[0].bids.size() == 2, "YES bids");
  require_near(ev[0].asks.at(0).px(), 0.45, 1e-12, "NO bid 0.55 is a YES ask 0.45");
  require(d.parse(R"({"type":"orderbook_delta","sid":7,"seq":2,"msg":{"market_ticker":"KXA","price_dollars":"0.55","delta_fp":"-2.00","side":"no"}})"), "delta");
  require(s.on_frame(d.root(), send) == venue::KalshiSession::Verdict::ok, "seq 2");
  venue::parse_kalshi(d.root(), 101, ev);
  require(ev.back().type == "delta" && ev.back().side == "ask" && ev.back().size == -2, "relative YES-ask delta");
  require_near(ev.back().px, 0.45, 1e-12, "at 1 − 0.55");
  require(d.parse(R"({"type":"orderbook_delta","sid":7,"seq":4,"msg":{"market_ticker":"KXA","price":40,"delta":1,"side":"yes"}})"), "gap");
  require(s.on_frame(d.root(), send) == venue::KalshiSession::Verdict::gap, "seq gap detected");
  require(d.parse(R"({"type":"trade","sid":8,"msg":{"market_ticker":"KXA","yes_price_dollars":"0.43","count_fp":"3.00","taker_side":"yes"}})"), "trade");
  venue::parse_kalshi(d.root(), 102, ev);
  require(ev.back().type == "trade" && ev.back().side == "buy" && ev.back().size == 3, "trade");
  require(d.parse(R"({"type":"market_lifecycle_v2","sid":9,"msg":{"market_ticker":"KXA","event_type":"settled","result":"no"}})"), "life");
  venue::parse_kalshi(d.root(), 103, ev);
  require(ev.back().type == "resolve" && ev.back().value == 0.0, "settled NO");
  const std::size_t before = ev.size();
  require(d.parse(R"({"type":"market_lifecycle_v2","msg":{"market_ticker":"KXA","event_type":"settled","result":"scalar?"}})"), "x");
  venue::parse_kalshi(d.root(), 104, ev);
  require_eq(ev.size(), before, "unknown result: no settlement rather than a wrong one");
}

CMB_TEST(replay_line_round_trip) {
  io::ReplayEvent e;
  e.type = "delta";
  e.t = 5;
  e.exch = 6;
  e.id = {model::Venue::K, "KXA"};
  e.side = "ask";
  e.px = 0.45;
  e.size = -2;
  json::Document d;
  const std::string line = io::replay_line(e);
  require(d.parse(line), line);
  io::ReplayEvent back;
  std::string error;
  require(io::parse_replay_event(d.root(), back, error), error);
  require(back.type == "delta" && back.id.key == "KXA" && back.px == 0.45 && back.size == -2 && back.exch == 6, line);
  io::ReplayEvent b;
  b.type = "book";
  b.id = {model::Venue::P, "c"};
  b.bids = {{model::px_key(0.4), 10}};
  require(d.parse(io::replay_line(b)) && io::parse_replay_event(d.root(), back, error) && back.bids.size() == 1, "book");
}

// best_bid_ask precedes the price_change it describes (Hetzner recording
// 2026-11-30), so it is not an integrity check: the parser drops it.
CMB_TEST(poly_feed_ignores_best_bid_ask) {
  model::Contract c;
  c.id = {model::Venue::P, "m"};
  c.yes_token = "y";
  c.no_token = "n";
  venue::PolyFeedParser p;
  p.set_universe({c});
  std::vector<io::ReplayEvent> ev;
  p.parse(R"({"event_type":"best_bid_ask","market":"m","asset_id":"y","best_bid":"0.4","best_ask":"0.6","timestamp":"1"})",
          1, ev);
  require(ev.empty(), "no event from best_bid_ask");
  require_eq(p.ignored_best_bid_ask, std::uint64_t{1}, "counted as ignored");
}
