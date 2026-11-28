#include "check.hpp"
#include "cmb/common/time.hpp"
#include "cmb/model/book.hpp"
#include "cmb/model/catalog_load.hpp"
#include "cmb/model/fees.hpp"
#include "cmb/model/ledger.hpp"

using namespace cmb;
using namespace cmb::model;
using cmb::test::require;
using cmb::test::require_eq;
using cmb::test::require_near;

CMB_TEST(iso_dates) {
  std::int64_t t = 0;
  require(iso_to_unix("1970-01-01T00:00:00Z", t) && t == 0, "epoch");
  require(iso_to_unix("2026-11-28T12:00:00.250Z", t) && t == 1795867200, "fractional");
  require(iso_to_unix("2026-11-28T14:00:00+02:00", t) && t == 1795867200, "offset");
  require(iso_to_unix("2026-11-28", t) && t == 1795824000, "date only");
  require(!iso_to_unix("2026-13-01", t), "bad month");
}

CMB_TEST(book_levels_sorted_and_quote) {
  Book b;
  require(!b.quote().valid, "no snapshot");
  b.begin_snapshot(1, 1);
  b.set(Side::bid, px_key(0.40), 10, 1, 1);
  b.set(Side::bid, px_key(0.42), 5, 1, 1);
  b.set(Side::ask, px_key(0.47), 7, 1, 1);
  b.set(Side::ask, px_key(0.45), 3, 1, 1);
  auto q = b.quote();
  require(q.valid, "valid");
  require_near(q.bid, 0.42, 1e-12, "best bid");
  require_near(q.ask, 0.45, 1e-12, "best ask");
  require_eq(b.levels(Side::ask).at(1).key, px_key(0.47), "asks ascending");
  b.add(Side::bid, px_key(0.42), -5, 2, 2);
  require_near(b.quote().bid, 0.40, 1e-12, "level removed");
  b.set(Side::bid, px_key(0.46), 1, 3, 3);
  require(!b.quote().valid, "crossed has no quote");
  require(!b.check_reported(0.40, 0.45), "disagreement");
  require(!b.has_snapshot(), "invalidated");
  require(b.stale(31 * 1'000'000'000LL, 30 * 1'000'000'000LL), "stale");
}

CMB_TEST(polymarket_fee) {
  Contract c;
  c.fee_rate = 0.0625;
  require_near(poly_fee_per_share(0.0625, 0.5), 0.015625, 1e-12, "r p (1-p)");
  require_near(buy_cost(c, 0.40, 10), 0.40 + 0.0625 * 0.4 * 0.6, 1e-12, "buy");
  require_near(sell_proceeds(c, 0.40, 10), 0.40 - 0.0625 * 0.4 * 0.6, 1e-12, "sell");
}

CMB_TEST(kalshi_fee_rounds_per_order) {
  // 0.07 × 1 × 0.5 × 0.5 = 0.0175 → 0.02; ×10 = 0.175 → 0.18; ×100 = 1.75 exactly.
  require_near(kalshi_order_fee(0.07, 1, 0.5), 0.02, 1e-12, "1 contract");
  require_near(kalshi_order_fee(0.07, 10, 0.5), 0.18, 1e-12, "10 contracts");
  require_near(kalshi_order_fee(0.07, 100, 0.5), 1.75, 1e-12, "exact cents not bumped");
  Contract k;
  k.id.venue = Venue::K;
  require_near(fee_per_unit(k, 0.5, 10), 0.018, 1e-12, "per unit at size");
  require(fee_per_unit(k, 0.5, 1) > fee_per_unit(k, 0.5, 100), "small orders pay more per unit");
}

// PLAN §14: 100 displayed, we take 100, the level re-posts to 130 → 30 available.
CMB_TEST(ledger_100_to_130) {
  Ledger l;
  require_near(l.available("t", Side::ask, 4500, 100), 100, 1e-12, "untracked = displayed");
  l.consume("t", Side::ask, 4500, 100, 100);
  require_near(l.available("t", Side::ask, 4500, 100), 0, 1e-12, "consumed");
  l.on_display("t", Side::ask, 4500, 0);  // the venue removes the level after our take
  l.on_display("t", Side::ask, 4500, 130);
  require_near(l.available("t", Side::ask, 4500, 130), 130, 1e-12, "re-posted from 0: all new");
  // Without the intermediate removal: 100 stays shown, then 130 → only the 30 added.
  Ledger m;
  m.consume("t", Side::ask, 4500, 100, 100);
  m.on_display("t", Side::ask, 4500, 130);
  require_near(m.available("t", Side::ask, 4500, 130), 30, 1e-12, "max(0, 0 + 130 - 100)");
  m.on_display("t", Side::ask, 4500, 20);
  require_near(m.available("t", Side::ask, 4500, 20), 0, 1e-12, "shrink floors at 0");
  require_near(m.available("t", Side::bid, 4500, 50), 50, 1e-12, "other side untouched");
}

CMB_TEST(gamma_page_parses) {
  const auto text = cmb::test::read_fixture("gamma_page.json");
  json::Document doc;
  require(doc.parse(text), "parse");
  std::vector<Contract> out;
  std::size_t skipped = 0;
  parse_gamma_page(doc.root(), out, skipped);
  require_eq(out.size(), std::size_t{2}, "two open markets");
  require_eq(skipped, std::size_t{2}, "closed and id-less skipped");
  require_eq(out[0].yes_token, std::string("111"), "yes token from string-encoded array");
  require_eq(out[0].group_id, std::string("0xg1"), "negRisk group");
  require(out[1].has_line && out[1].line == 2.5, "line");
  require_near(out[1].seconds_delay, 1, 0, "hold");
  require_near(out[1].tick, 0.001, 1e-12, "tick");
  require(out[0].rules_hash != 0 && out[0].rules_hash != out[1].rules_hash, "rules hashed");
}

CMB_TEST(kalshi_event_parses) {
  const auto text = cmb::test::read_fixture("kalshi_event.json");
  json::Document doc;
  require(doc.parse(text), "parse");
  std::vector<Contract> out;
  std::string error;
  require(parse_kalshi_event(doc.root(), 0.07, out, error), error);
  require_eq(out.size(), std::size_t{3}, "three buckets");
  require(out[0].mutually_exclusive && out[0].group_id == "KXHIGHNY-26NOV29", "ME group");
  require(out[0].has_cap && !out[0].has_floor && out[0].cap_strike == 40, "less strike");
  require(out[1].has_floor && out[1].has_cap, "between strike");
  require_eq(out[2].settlement_sources.at(0), std::string("National Weather Service"), "source");
}
