#pragma once

#include <cstdint>
#include <functional>
#include <map>
#include <string>
#include <vector>

#include "cmb/common/http.hpp"

// Catalog fetchers (PLAN §6.1, M1). They return raw page bodies; parsing is
// model/catalog_load, storage io/catalog_store. Measured 2026-11-28:
//  - Gamma /markets/keyset returns {"markets":[…],"next_cursor":"…"} and honours
//    order=updatedAt&ascending=false (used for incremental pulls);
//  - each market carries feeSchedule {rate, exponent}, so no /fee-rate calls;
//  - Kalshi /series returns all 17k series unpaged; fee_type is quadratic*
//    everywhere, so the taker multiplier is 0.07 × fee_multiplier;
//  - /events?with_nested_markets=true pages by cursor, 200 events a page.
namespace cmb::venue {

struct RetryPolicy {
  int tries = 5;
  std::int64_t first_backoff_ms = 1000;  // doubled each retry
  std::int64_t pace_ms = 0;              // pause between successful pages
};

// GET with retries on transport failures, 429 and 5xx. Never throws.
http::Response get_with_retry(http::Client& client, const std::string& path, const std::string& headers,
                              const RetryPolicy& policy);

struct PolyPullOptions {
  int page_size = 500;
  bool incremental = false;
  std::string since_updated_at;  // incremental: stop once a page goes older than this
  int max_pages = 0;             // 0 = all (smoke runs set a small number)
  RetryPolicy retry;
};
struct PullResult {
  bool ok = false;
  std::string error;
  std::vector<std::string> pages;  // raw bodies, in order
  std::size_t items = 0;           // markets (Polymarket) or events (Kalshi)
  std::string max_updated_at;      // Polymarket high-water mark
  std::map<std::string, double> fee_mults;  // Kalshi: series → taker multiplier
};

PullResult pull_polymarket(http::Client& gamma, const PolyPullOptions& options,
                           const std::function<void(const PullResult&)>& progress = {});

struct KalshiPullOptions {
  int page_size = 200;
  int max_pages = 0;
  RetryPolicy retry{5, 1000, 60};  // well under the basic tier's 20 req/s
};
PullResult pull_kalshi(http::Client& rest, const KalshiPullOptions& options,
                       const std::function<void(const PullResult&)>& progress = {});

// 0.07 × fee_multiplier for the quadratic fee types; nullopt-like −1 for others.
[[nodiscard]] double kalshi_taker_mult(const std::string& fee_type, double fee_multiplier) noexcept;

}  // namespace cmb::venue
