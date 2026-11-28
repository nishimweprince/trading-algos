#include "cmb/venue/catalog_fetch.hpp"

#include <chrono>
#include <thread>

#include "cmb/common/json.hpp"
#include "cmb/common/log.hpp"

namespace cmb::venue {

namespace {
void sleep_ms(std::int64_t ms) {
  if (ms > 0) std::this_thread::sleep_for(std::chrono::milliseconds(ms));
}
std::string urlencode(const std::string& s) {
  static const char* hex = "0123456789ABCDEF";
  std::string out;
  for (const unsigned char c : s) {
    if (std::isalnum(c) || c == '-' || c == '_' || c == '.' || c == '~') {
      out.push_back(static_cast<char>(c));
    } else {
      out.push_back('%');
      out.push_back(hex[c >> 4]);
      out.push_back(hex[c & 15]);
    }
  }
  return out;
}
}  // namespace

http::Response get_with_retry(http::Client& client, const std::string& path, const std::string& headers,
                              const RetryPolicy& p) {
  http::Response r;
  std::int64_t wait = p.first_backoff_ms;
  for (int i = 0; i < p.tries; ++i) {
    r = client.get(path, headers);
    const bool retry = r.status == 0 || r.status == 429 || r.status >= 500;
    if (!retry) return r;
    log::warn("GET " + path.substr(0, 80) + " -> " + std::to_string(r.status) + " " + r.error + "; retrying");
    sleep_ms(wait);
    wait *= 2;
  }
  return r;
}

double kalshi_taker_mult(const std::string& fee_type, double fee_multiplier) noexcept {
  if (fee_type.rfind("quadratic", 0) == 0) return 0.07 * fee_multiplier;
  return -1;
}

PullResult pull_polymarket(http::Client& gamma, const PolyPullOptions& o,
                           const std::function<void(const PullResult&)>& progress) {
  PullResult out;
  std::string cursor;
  int pages = 0;
  for (;;) {
    std::string path = "/markets/keyset?closed=false&limit=" + std::to_string(o.page_size);
    if (o.incremental) path += "&order=updatedAt&ascending=false";
    if (!cursor.empty()) path += "&after_cursor=" + urlencode(cursor);
    const auto r = get_with_retry(gamma, path, "", o.retry);
    if (!r.ok()) {
      out.error = "gamma " + std::to_string(r.status) + " " + r.error;
      return out;
    }
    json::Document doc;
    if (!doc.parse(r.body) || !doc.root()["markets"].is_array()) {
      out.error = "gamma: unexpected page";
      return out;
    }
    const auto ms = doc.root()["markets"];
    bool older = false;
    for (const auto m : ms) {
      const std::string u = m["updatedAt"].string();
      if (u > out.max_updated_at) out.max_updated_at = u;
      if (o.incremental && !o.since_updated_at.empty() && u < o.since_updated_at) older = true;
    }
    out.items += ms.size();
    out.pages.push_back(r.body);
    ++pages;
    if (progress) progress(out);
    cursor = doc.root()["next_cursor"].is_string() ? doc.root()["next_cursor"].string() : "";
    if (cursor.empty() || ms.size() == 0 || older || (o.max_pages > 0 && pages >= o.max_pages)) break;
    sleep_ms(o.retry.pace_ms);
  }
  out.ok = true;
  return out;
}

PullResult pull_kalshi(http::Client& rest, const KalshiPullOptions& o,
                       const std::function<void(const PullResult&)>& progress) {
  PullResult out;
  const auto s = get_with_retry(rest, "/series", "", o.retry);
  if (!s.ok()) {
    out.error = "kalshi /series " + std::to_string(s.status) + " " + s.error;
    return out;
  }
  {
    json::Document doc;
    if (!doc.parse(s.body) || !doc.root()["series"].is_array()) {
      out.error = "kalshi /series: unexpected body";
      return out;
    }
    for (const auto x : doc.root()["series"]) {
      const double mult = kalshi_taker_mult(x["fee_type"].string(), x["fee_multiplier"].number_or(1));
      if (mult < 0) {
        log::warn("kalshi series " + x["ticker"].string() + ": unknown fee_type " + x["fee_type"].string() +
                  ", using 0.07");
        out.fee_mults[x["ticker"].string()] = 0.07;
      } else {
        out.fee_mults[x["ticker"].string()] = mult;
      }
    }
  }
  std::string cursor;
  int pages = 0;
  for (;;) {
    std::string path = "/events?status=open&with_nested_markets=true&limit=" + std::to_string(o.page_size);
    if (!cursor.empty()) path += "&cursor=" + urlencode(cursor);
    const auto r = get_with_retry(rest, path, "", o.retry);
    if (!r.ok()) {
      out.error = "kalshi /events " + std::to_string(r.status) + " " + r.error;
      return out;
    }
    json::Document doc;
    if (!doc.parse(r.body) || !doc.root()["events"].is_array()) {
      out.error = "kalshi /events: unexpected page";
      return out;
    }
    out.items += doc.root()["events"].size();
    out.pages.push_back(r.body);
    ++pages;
    if (progress) progress(out);
    cursor = doc.root()["cursor"].is_string() ? doc.root()["cursor"].string() : "";
    if (cursor.empty() || doc.root()["events"].size() == 0 || (o.max_pages > 0 && pages >= o.max_pages)) break;
    sleep_ms(o.retry.pace_ms);
  }
  out.ok = true;
  return out;
}

}  // namespace cmb::venue
