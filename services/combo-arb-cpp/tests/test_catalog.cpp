#include <filesystem>
#include <fstream>

#include "check.hpp"
#include "fake_http.hpp"
#include "cmb/io/catalog_store.hpp"
#include "cmb/model/catalog_load.hpp"
#include "cmb/venue/catalog_fetch.hpp"

using namespace cmb;
using cmb::test::require;
using cmb::test::require_eq;
using cmb::test::require_near;

namespace {
std::string fx(const std::string& name) { return cmb::test::read_fixture("venue/" + name); }
venue::RetryPolicy fast() { return {4, 1, 0}; }
std::string tmp(const std::string& name) {
  const auto p = std::filesystem::temp_directory_path() / name;
  std::filesystem::remove_all(p);
  return p.string();
}
}  // namespace

CMB_TEST(polymarket_keyset_paging_and_retry) {
  FakeHttp server({{"after_cursor=CURSOR2", {{429, "slow down"}, {200, fx("gamma_keyset_p2.json")}}},
                   {"/markets/keyset", {{200, fx("gamma_keyset_p1.json")}}}});
  http::Client gamma(server.url(), "cmb-test", 3000);
  venue::PolyPullOptions o;
  o.retry = fast();
  const auto r = venue::pull_polymarket(gamma, o);
  require(r.ok, r.error);
  require_eq(r.pages.size(), std::size_t{2}, "two pages");
  require_eq(r.items, std::size_t{5}, "2 + 3 markets");
  const auto paths = server.paths();
  require_eq(paths.size(), std::size_t{3}, "page 1, a 429, page 2");
  require(paths[0].find("closed=false&limit=500") != std::string::npos && paths[0].find("cursor") == std::string::npos,
          "first page without cursor");
  require(paths[2].find("after_cursor=CURSOR2") != std::string::npos, "cursor followed after the retry");
  require(!r.max_updated_at.empty(), "high-water mark");
  // Parsed from the real shapes: feeSchedule fees, outcomes, game start, event title.
  std::vector<model::Contract> cs;
  std::size_t skipped = 0;
  for (const auto& page : r.pages) {
    json::Document doc;
    require(doc.parse(page), "page parses");
    model::parse_gamma_page(doc.root(), cs, skipped);
  }
  require_eq(cs.size(), std::size_t{5}, "all parsed");
  const auto& t = cs[2];
  require_eq(t.sports_type, std::string("totals"), "sports type");
  require(t.outcomes.size() == 2 && t.outcomes[0] == "Over", "Over/Under outcomes");
  require_near(t.fee_rate, 0.05, 1e-12, "sports fee rate from feeSchedule");
  require_near(t.seconds_delay, 1, 0, "1 s hold");
  require(t.start_unix > 0, "gameStartTime with a +00 offset");
  require(t.event_title.find(" vs. ") != std::string::npos, "event title for team parsing");
  require_near(cs[0].fee_rate, 0.01, 1e-12, "politics fee rate");
}

CMB_TEST(polymarket_incremental_stops_at_high_water) {
  FakeHttp server({{"/markets/keyset", {{200, fx("gamma_keyset_p1.json")}}}});
  http::Client gamma(server.url(), "cmb-test", 3000);
  venue::PolyPullOptions o;
  o.retry = fast();
  o.incremental = true;
  o.since_updated_at = "2099-01-01T00:00:00Z";  // every market is older: one page and stop
  const auto r = venue::pull_polymarket(gamma, o);
  require(r.ok && r.pages.size() == 1, "stopped after the first older page");
  require(server.paths()[0].find("order=updatedAt&ascending=false") != std::string::npos, "ordered by updatedAt");
}

CMB_TEST(kalshi_series_and_events) {
  FakeHttp server({{"/series", {{200, fx("kalshi_series.json")}}},
                   {"cursor=KCUR2", {{200, fx("kalshi_events_p2.json")}}},
                   {"/events", {{503, "busy"}, {200, fx("kalshi_events_p1.json")}}}});
  http::Client rest(server.url(), "cmb-test", 3000);
  venue::KalshiPullOptions o;
  o.retry = {4, 1, 0};
  const auto r = venue::pull_kalshi(rest, o);
  require(r.ok, r.error);
  require_near(r.fee_mults.at("KXBTCD"), 0.07, 1e-12, "quadratic × 1");
  require_near(r.fee_mults.at("KXHALF"), 0.035, 1e-12, "quadratic_with_maker_fees × 0.5");
  require_near(r.fee_mults.at("KXODD"), 0.07, 1e-12, "unknown type falls back to 0.07");
  require_eq(r.pages.size(), std::size_t{2}, "cursor to the empty page");
  require(server.paths().back().find("with_nested_markets=true") != std::string::npos, "nested markets");
  // Store, then load through the replay-format file.
  const std::string dir = tmp("cmb-catalog-kalshi");
  std::string error;
  require(io::write_catalog(dir, "kalshi", r, false, error), error);
  std::vector<model::Contract> cs;
  require(io::load_catalog(dir + "/current-kalshi.jsonl", cs, error), error);
  require_eq(cs.size(), std::size_t{3}, "three strikes");
  require(cs[0].strike_type == "greater" && cs[0].has_floor, "strike fields");
  require_near(cs[0].kalshi_fee_mult, 0.07, 1e-12, "series multiplier attached");
  require(!cs[0].settlement_sources.empty() && cs[0].settlement_sources[0] == "CF Benchmarks", "event settlement source");
}

CMB_TEST(catalog_store_full_incremental_raw) {
  const std::string dir = tmp("cmb-catalog-poly");
  venue::PullResult full;
  full.ok = true;
  full.pages = {fx("gamma_keyset_p1.json") + "\n", fx("gamma_keyset_p2.json")};
  std::string error;
  require(io::write_catalog(dir, "poly", full, false, error), error);
  require(!std::filesystem::exists(dir + "/current-poly.jsonl.tmp"), "no temp left");
  // An incremental page that changes one market's question: the latest wins.
  std::string p1 = fx("gamma_keyset_p1.json");
  const auto q = p1.find("\"question\": \"") != std::string::npos ? p1.find("\"question\": \"") : p1.find("\"question\":\"");
  require(q != std::string::npos, "fixture has a question");
  const auto start = p1.find('"', p1.find(':', q) + 1) + 1;
  p1.replace(start, p1.find('"', start) - start, "UPDATED QUESTION");
  venue::PullResult inc;
  inc.ok = true;
  inc.pages = {p1};
  require(io::write_catalog(dir, "poly", inc, true, error), error);
  std::vector<model::Contract> cs;
  require(io::load_catalog(dir + "/current-poly.jsonl", cs, error), error);
  require_eq(cs.size(), std::size_t{5}, "deduped by id");
  bool updated = false;
  for (const auto& c : cs) updated = updated || c.question == "UPDATED QUESTION";
  require(updated, "incremental page overrides");
  require(io::write_raw(dir, "poly", full, 1795867200, error), error);
  require(std::filesystem::exists(dir + "/raw/20261128/poly-120000-0.json.gz"), "gzip raw page");
  const std::string rep = io::catalog_report(cs);
  require(rep.find("\"totals\":3") != std::string::npos && rep.find("\"1s\":3") != std::string::npos, rep);
}

CMB_TEST(catalog_store_incremental_does_not_grow) {
  // 2026-11-29: each incremental Polymarket pull appended its pages, so the file grew ~40% per
  // pull. Repeated incrementals of the same markets must leave it the same size.
  const std::string dir = tmp("cmb-catalog-grow");
  venue::PullResult full;
  full.ok = true;
  full.pages = {fx("gamma_keyset_p1.json"), fx("gamma_keyset_p2.json")};
  std::string error;
  require(io::write_catalog(dir, "poly", full, false, error), error);
  venue::PullResult inc;
  inc.ok = true;
  inc.pages = {fx("gamma_keyset_p1.json"), fx("gamma_keyset_p2.json")};
  require(io::write_catalog(dir, "poly", inc, true, error), error);
  const auto once = std::filesystem::file_size(dir + "/current-poly.jsonl");
  for (int i = 0; i < 5; ++i) require(io::write_catalog(dir, "poly", inc, true, error), error);
  require_eq(std::filesystem::file_size(dir + "/current-poly.jsonl"), once, "compacted, not appended");
  std::vector<model::Contract> cs;
  require(io::load_catalog(dir + "/current-poly.jsonl", cs, error), error);
  require_eq(cs.size(), std::size_t{5}, "same contracts");
}

CMB_TEST(prune_snapshots_keeps_what_recordings_need) {
  namespace fs = std::filesystem;
  const std::string base = tmp("cmb-snap-prune");
  const std::string cat = base + "/catalog", rec = base + "/rec", keep = rec + "/keep";
  fs::create_directories(cat);
  fs::create_directories(keep);
  auto put = [](const std::string& p, std::size_t n) { std::ofstream(p) << std::string(n, 'x'); };
  // 2026-11-28 20:00 UTC = 1795896000. Snapshots at 19:50, 20:30, 21:10, 22:10, 23:10.
  const std::int64_t h20 = 1795896000;
  const std::vector<std::int64_t> at = {h20 - 600, h20 + 1800, h20 + 4200, h20 + 7800, h20 + 11400};
  for (const auto t : at) put(cat + "/snap-" + std::to_string(t) + "-current-poly.jsonl", 1000);
  // A kept recording for 20:00 and a ring starting at 22:00.
  put(keep + "/rec-P-20261128-20.jsonl.gz", 10);
  put(rec + "/rec-P-20261128-22.jsonl.gz", 10);
  put(rec + "/rec-P-20261128-23.jsonl.gz", 10);
  const std::string current = cat + "/snap-" + std::to_string(at[4]) + "-current-poly.jsonl";
  auto r = io::prune_snapshots(cat, rec, keep, {current}, std::uint64_t{1} << 30);
  // 19:50 and 20:30 serve the kept 20:00 hour; 21:10 was in use when the ring's 22:00 began;
  // 22:10 and 23:10 fall inside the ring. Nothing to remove.
  require_eq(r.removed, std::size_t{0}, "all needed");
  fs::remove(keep + "/rec-P-20261128-20.jsonl.gz");
  r = io::prune_snapshots(cat, rec, keep, {current}, std::uint64_t{1} << 30);
  require_eq(r.removed, std::size_t{2}, "the kept hour's two go with it");
  require(!fs::exists(cat + "/snap-" + std::to_string(at[0]) + "-current-poly.jsonl"), "19:50 gone");
  require(fs::exists(cat + "/snap-" + std::to_string(at[2]) + "-current-poly.jsonl"), "21:10 stays (in use at 22:00)");
  // The size cap: 1.5 KB leaves room for one 1 KB copy, and the current one is never removed.
  r = io::prune_snapshots(cat, rec, keep, {current}, 1500);
  require_eq(r.removed, std::size_t{2}, "oldest ring-only first, down to the cap");
  require(fs::exists(current), "the current one stays");
}
