// cmb_catalog: pulls a venue's open markets into the catalog dir (PLAN §6.1).
//
//   cmb_catalog --venue poly|kalshi [--incremental] --dir /var/lib/cmb-poly/catalog
//               [--env /etc/cmb-poly.env] [--max-pages N]
//
// Full pulls replace current-<venue>.jsonl; incremental pulls (Polymarket:
// markets updated since the last run's high-water mark) append to it. The apps
// watch the file and reload. Exit status is non-zero on failure, so the timer
// unit's ExecStopPost alert fires.
#include <cstdio>
#include <iostream>
#include <string>

#include "cmb/common/clock.hpp"
#include "cmb/common/config.hpp"
#include "cmb/common/json.hpp"
#include "cmb/common/log.hpp"
#include "cmb/io/catalog_store.hpp"
#include "cmb/venue/catalog_fetch.hpp"

int main(int argc, char** argv) {
  std::string venue, dir, env_path;
  bool incremental = false;
  int max_pages = 0;
  for (int i = 1; i < argc; ++i) {
    const std::string a = argv[i];
    auto next = [&]() -> std::string { return i + 1 < argc ? argv[++i] : ""; };
    if (a == "--venue") venue = next();
    else if (a == "--dir") dir = next();
    else if (a == "--env") env_path = next();
    else if (a == "--max-pages") max_pages = std::atoi(next().c_str());
    else if (a == "--incremental") incremental = true;
    else if (a == "--full") incremental = false;
  }
  if ((venue != "poly" && venue != "kalshi") || dir.empty()) {
    std::cerr << "usage: cmb_catalog --venue poly|kalshi [--incremental] --dir DIR [--env FILE] [--max-pages N]\n";
    return 2;
  }
  cmb::Config cfg;
  std::string error;
  if (!env_path.empty() && !cfg.load_file(env_path, error)) {
    std::cerr << error << '\n';
    return 2;
  }
  const std::string ua = "cmb-catalog/0.1";
  const std::int64_t now = cmb::SystemClock{}.now_ns() / cmb::kNsPerSec;
  cmb::venue::PullResult pull;
  bool append = false;
  const std::string state_path = dir + "/state-" + venue + ".json";
  if (venue == "poly") {
    cmb::http::Client gamma(cfg.str("POLY_GAMMA_URL", "https://gamma-api.polymarket.com"), ua, 30'000);
    cmb::venue::PolyPullOptions o;
    o.max_pages = max_pages;
    o.retry.pace_ms = cfg.integer("CMB_CATALOG_PACE_MS", 50);
    if (incremental) {
      std::string state;
      cmb::json::Document doc;
      if (cmb::io::read_file(state_path, state) && doc.parse(state)) o.since_updated_at = doc.root()["max_updated_at"].string();
      // No high-water mark yet: an incremental run is a full one.
      o.incremental = !o.since_updated_at.empty();
      append = o.incremental;
    }
    pull = cmb::venue::pull_polymarket(gamma, o, [](const cmb::venue::PullResult& p) {
      if (p.pages.size() % 50 == 0) cmb::log::info("gamma pages " + std::to_string(p.pages.size()));
    });
  } else {
    cmb::http::Client rest(cfg.str("KALSHI_REST_URL", "https://api.elections.kalshi.com/trade-api/v2"), ua, 30'000);
    cmb::venue::KalshiPullOptions o;
    o.max_pages = max_pages;
    pull = cmb::venue::pull_kalshi(rest, o);
  }
  if (!pull.ok) {
    std::cerr << "pull failed: " << pull.error << '\n';
    return 1;
  }
  if (!cmb::io::write_catalog(dir, venue, pull, append, error) || !cmb::io::write_raw(dir, venue, pull, now, error)) {
    std::cerr << error << '\n';
    return 1;
  }
  if (venue == "poly" && !pull.max_updated_at.empty()) {
    std::string old_state, keep = pull.max_updated_at;
    cmb::json::Document doc;
    if (cmb::io::read_file(state_path, old_state) && doc.parse(old_state)) {
      const std::string prev = doc.root()["max_updated_at"].string();
      if (prev > keep) keep = prev;
    }
    std::string s = "{\"max_updated_at\":";
    cmb::json::append_string(s, keep);
    if (!cmb::io::write_file_atomic(state_path, s + "}", error)) std::cerr << error << '\n';
  }
  std::vector<cmb::model::Contract> contracts;
  if (!cmb::io::load_catalog(dir + "/current-" + venue + ".jsonl", contracts, error)) {
    std::cerr << error << '\n';
    return 1;
  }
  const std::string report = cmb::io::catalog_report(contracts);
  cmb::io::write_file_atomic(dir + "/report-" + venue + ".json", report, error);
  std::printf("{\"venue\":\"%s\",\"mode\":\"%s\",\"pages\":%zu,\"items\":%zu,\"report\":%s}\n", venue.c_str(),
              append ? "incremental" : "full", pull.pages.size(), pull.items, report.c_str());
  return 0;
}
