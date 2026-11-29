#include "cmb/io/catalog_store.hpp"

#include <fcntl.h>
#include <sys/stat.h>
#include <unistd.h>
#include <zlib.h>

#include <algorithm>
#include <cstdio>
#include <ctime>
#include <filesystem>
#include <map>
#include <limits>
#include <fstream>
#include <sstream>
#include <string_view>
#include <unordered_map>
#include <vector>

#include "cmb/common/json.hpp"
#include "cmb/io/journal.hpp"
#include "cmb/model/catalog_load.hpp"

namespace cmb::io {

bool read_file(const std::string& path, std::string& out) {
  std::ifstream in(path, std::ios::binary);
  if (!in) return false;
  std::ostringstream s;
  s << in.rdbuf();
  out = s.str();
  return true;
}

bool for_each_line(const std::string& path, const std::function<bool(const std::string&)>& fn, std::string& error) {
  gzFile f = gzopen(path.c_str(), "rb");  // reads plain files too
  if (!f) {
    error = "cannot read " + path;
    return false;
  }
  std::string line;
  char buf[1 << 16];
  bool ok = true;
  while (ok && gzgets(f, buf, sizeof buf) != nullptr) {
    line += buf;
    if (line.empty() || line.back() != '\n') continue;  // a long line: keep reading
    line.pop_back();
    ok = fn(line);
    line.clear();
  }
  if (ok && !line.empty()) ok = fn(line);
  gzclose(f);
  return ok;
}

bool write_file_atomic(const std::string& path, const std::string& content, std::string& error) {
  const std::string tmp = path + ".tmp";
  const int fd = ::open(tmp.c_str(), O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0640);
  if (fd < 0) {
    error = "cannot write " + tmp;
    return false;
  }
  std::size_t off = 0;
  while (off < content.size()) {
    const ssize_t n = ::write(fd, content.data() + off, content.size() - off);
    if (n <= 0) {
      ::close(fd);
      error = "short write " + tmp;
      return false;
    }
    off += static_cast<std::size_t>(n);
  }
  ::fsync(fd);
  ::close(fd);
  if (std::rename(tmp.c_str(), path.c_str()) != 0) {
    error = "rename " + tmp;
    return false;
  }
  return true;
}

namespace {
std::string page_line(const std::string& venue, std::string body, const std::map<std::string, double>& mults) {
  // One page per line: venue bodies end with a newline (Gamma does).
  while (!body.empty() && (body.back() == '\n' || body.back() == '\r' || body.back() == ' ')) body.pop_back();
  for (auto& ch : body)
    if (ch == '\n' || ch == '\r') ch = ' ';  // only whitespace outside strings: JSON escapes them inside
  if (venue == "poly") return "{\"type\":\"gamma\",\"data\":" + body + "}\n";
  std::string m = "{";
  bool first = true;
  for (const auto& [k, v] : mults) {
    if (!first) m += ',';
    first = false;
    json::append_string(m, k);
    m += ':' + fmt(v);
  }
  return "{\"type\":\"kalshi_events\",\"fee_mults\":" + m + "},\"data\":" + body + "}\n";
}

// JSON spans, for copying market objects byte for byte (json::Value::raw() covers scalars only).
// Returns the index just past the value starting at i (whitespace before it skipped).
std::size_t skip_ws(std::string_view s, std::size_t i) {
  while (i < s.size() && (s[i] == ' ' || s[i] == '\t' || s[i] == '\n' || s[i] == '\r')) ++i;
  return i;
}
std::size_t skip_value(std::string_view s, std::size_t i) {
  i = skip_ws(s, i);
  if (i >= s.size()) return i;
  if (s[i] == '"') {
    for (++i; i < s.size(); ++i) {
      if (s[i] == '\\') ++i;
      else if (s[i] == '"') return i + 1;
    }
    return i;
  }
  if (s[i] == '{' || s[i] == '[') {
    int depth = 0;
    for (; i < s.size(); ++i) {
      const char ch = s[i];
      if (ch == '"') {
        i = skip_value(s, i) - 1;
      } else if (ch == '{' || ch == '[') {
        ++depth;
      } else if (ch == '}' || ch == ']') {
        if (--depth == 0) return i + 1;
      }
    }
    return i;
  }
  while (i < s.size() && s[i] != ',' && s[i] != ']' && s[i] != '}') ++i;  // number, true, false, null
  return i;
}
// The elements of the array `v`, as spans of `v`.
std::vector<std::string_view> array_elements(std::string_view v) {
  std::vector<std::string_view> out;
  std::size_t i = skip_ws(v, 0);
  if (i >= v.size() || v[i] != '[') return out;
  i = skip_ws(v, i + 1);
  while (i < v.size() && v[i] != ']') {
    const std::size_t e = skip_value(v, i);
    out.push_back(v.substr(i, e - i));
    i = skip_ws(v, e);
    if (i < v.size() && v[i] == ',') i = skip_ws(v, i + 1);
  }
  return out;
}
// The value of member `key` in the object `v`, or empty.
std::string_view member(std::string_view v, std::string_view key) {
  std::size_t i = skip_ws(v, 0);
  if (i >= v.size() || v[i] != '{') return {};
  i = skip_ws(v, i + 1);
  while (i < v.size() && v[i] == '"') {
    const std::size_t k_end = skip_value(v, i);
    const std::string_view k = v.substr(i + 1, k_end - i - 2);
    i = skip_ws(v, k_end);
    if (i >= v.size() || v[i] != ':') return {};
    const std::size_t vs = skip_ws(v, i + 1), ve = skip_value(v, vs);
    if (k == key) return v.substr(vs, ve - vs);
    i = skip_ws(v, ve);
    if (i < v.size() && v[i] == ',') i = skip_ws(v, i + 1);
  }
  return {};
}
// A Gamma page: an array, {"markets":[…],…} or {"data":[…]} (as parse_gamma_page reads it).
std::vector<std::string_view> gamma_markets(std::string_view page) {
  const std::size_t i = skip_ws(page, 0);
  if (i < page.size() && page[i] == '[') return array_elements(page.substr(i));
  if (const auto m = member(page, "markets"); !m.empty() && m.front() == '[') return array_elements(m);
  return array_elements(member(page, "data"));
}

// Polymarket incremental pulls return every market updated since the last pull, which is most
// of the active set (~60k of ~145k), so appending their pages grew the file ~40% per pull until
// the next full pull (1.07 GB to 2.5 GB in 40 min on 2026-11-29, OOM in the app's rebuild).
// Merge instead: one entry per Gamma market id, the newest wins, in first-seen order, written
// back as pages of 500. The loader's dedupe_latest still runs; this keeps the file the size of
// the live catalog. The old file is read line by line, never whole.
std::string compact_gamma(const std::string& path, const std::vector<std::string>& pages) {
  std::vector<std::string> markets;
  std::unordered_map<std::string, std::size_t> slot;
  std::size_t anon = 0;
  auto take = [&](std::string_view page) {
    for (const auto m : gamma_markets(page)) {
      json::Document doc;
      const bool ok = doc.parse(m);
      std::string key = ok && !doc.root()["id"].is_null() ? std::string(doc.root()["id"].raw()) : "";
      if (key.empty()) key = "#" + std::to_string(anon++);
      std::string raw(m);
      for (auto& ch : raw)
        if (ch == '\n' || ch == '\r') ch = ' ';  // only whitespace outside strings: JSON escapes them inside
      if (const auto it = slot.find(key); it != slot.end()) {
        markets[it->second] = std::move(raw);
      } else {
        slot.emplace(std::move(key), markets.size());
        markets.push_back(std::move(raw));
      }
    }
  };
  if (std::ifstream in(path); in) {
    std::string line;
    while (std::getline(in, line)) {
      if (line.empty() || member(line, "type") != "\"gamma\"") continue;
      take(member(line, "data"));
    }
  }
  for (const auto& body : pages) take(body);
  std::string out;
  constexpr std::size_t kPage = 500;
  for (std::size_t i = 0; i < markets.size(); i += kPage) {
    out += "{\"type\":\"gamma\",\"data\":[";
    for (std::size_t j = i; j < std::min(markets.size(), i + kPage); ++j) {
      if (j > i) out += ',';
      out += markets[j];
    }
    out += "]}\n";
  }
  return out;
}

}  // namespace

bool write_catalog(const std::string& dir, const std::string& venue, const venue::PullResult& pull, bool append,
                   std::string& error) {
  std::filesystem::create_directories(dir);
  const std::string path = dir + "/current-" + venue + ".jsonl";
  if (append && venue == "poly") return write_file_atomic(path, compact_gamma(path, pull.pages), error);
  std::string content;
  if (append) read_file(path, content);  // missing on the first run: a full set of pages then
  // Kalshi pages carry the whole fee map; keep it small by sending only series seen.
  for (const auto& body : pull.pages) {
    std::map<std::string, double> used;
    if (venue == "kalshi") {
      json::Document doc;
      if (doc.parse(body))
        for (const auto e : doc.root()["events"]) {
          const std::string s = e["series_ticker"].string();
          if (const auto it = pull.fee_mults.find(s); it != pull.fee_mults.end()) used[s] = it->second;
        }
    }
    content += page_line(venue, body, used);
  }
  return write_file_atomic(path, content, error);
}

bool write_raw(const std::string& dir, const std::string& venue, const venue::PullResult& pull, std::int64_t now_unix,
               std::string& error) {
  const std::time_t t = static_cast<std::time_t>(now_unix);
  std::tm tm{};
  gmtime_r(&t, &tm);
  char day[16], hms[16];
  std::strftime(day, sizeof day, "%Y%m%d", &tm);
  std::strftime(hms, sizeof hms, "%H%M%S", &tm);
  const std::string sub = dir + "/raw/" + day;
  std::filesystem::create_directories(sub);
  for (std::size_t i = 0; i < pull.pages.size(); ++i) {
    const std::string path = sub + "/" + venue + "-" + hms + "-" + std::to_string(i) + ".json.gz";
    gzFile f = gzopen(path.c_str(), "wb6");
    if (!f) {
      error = "cannot write " + path;
      return false;
    }
    gzwrite(f, pull.pages[i].data(), static_cast<unsigned>(pull.pages[i].size()));
    gzclose(f);
  }
  return true;
}

bool load_catalog(const std::string& path, std::vector<model::Contract>& out, std::string& error) {
  std::ifstream in(path);
  if (!in) {
    error = "cannot read " + path;
    return false;
  }
  std::string line;
  while (std::getline(in, line)) {
    if (line.empty()) continue;
    json::Document doc;
    if (!doc.parse(line)) {
      error = "bad line in " + path;
      return false;
    }
    const auto root = doc.root();
    const std::string type = root["type"].string();
    std::size_t skipped = 0;
    if (type == "gamma") {
      model::parse_gamma_page(root["data"], out, skipped);
    } else if (type == "kalshi_events") {
      model::parse_kalshi_events_page(root["data"], root["fee_mults"], out, skipped);
    } else if (type == "kalshi_event") {
      std::string e;
      model::parse_kalshi_event(root["data"], root["fee_mult"].number_or(0.07), out, e);
    }
  }
  model::dedupe_latest(out);
  return true;
}

std::string catalog_report(const std::vector<model::Contract>& cs) {
  std::map<std::string, std::size_t> sports, fee_types, holds, groups, by_venue;
  for (const auto& c : cs) {
    ++by_venue[c.id.venue == model::Venue::P ? "P" : "K"];
    if (!c.sports_type.empty()) ++sports[c.sports_type];
    ++fee_types[c.id.venue == model::Venue::P ? (c.fee_type.empty() ? "none" : c.fee_type) + "@" + fmt(c.fee_rate)
                                              : "kalshi@" + fmt(c.kalshi_fee_mult)];
    if (c.id.venue == model::Venue::P) ++holds[fmt(c.seconds_delay) + "s"];
    if (!c.group_id.empty()) ++groups[std::string(1, model::venue_char(c.id.venue)) + c.group_id];
  }
  std::vector<std::size_t> sizes;
  for (const auto& [g, n] : groups) sizes.push_back(n);
  std::sort(sizes.begin(), sizes.end());
  auto obj = [](const std::map<std::string, std::size_t>& m) {
    std::string s = "{";
    bool first = true;
    for (const auto& [k, v] : m) {
      if (!first) s += ',';
      first = false;
      json::append_string(s, k);
      s += ':' + std::to_string(v);
    }
    return s + "}";
  };
  return "{\"contracts\":" + obj(by_venue) + ",\"groups\":" + std::to_string(sizes.size()) +
         ",\"group_median\":" + std::to_string(sizes.empty() ? 0 : sizes[sizes.size() / 2]) +
         ",\"sports\":" + obj(sports) + ",\"holds\":" + obj(holds) + ",\"fees\":" + obj(fee_types) + "}";
}

namespace {
// rec-<venues>-YYYYMMDD-HH.jsonl.gz → that hour's start (UTC), or -1.
std::int64_t recording_hour(const std::string& name) {
  const auto end = name.find(".jsonl");
  if (end == std::string::npos || end < 11) return -1;
  const std::string s = name.substr(end - 11, 11);  // YYYYMMDD-HH
  if (s[8] != '-') return -1;
  std::tm tm{};
  try {
    tm.tm_year = std::stoi(s.substr(0, 4)) - 1900;
    tm.tm_mon = std::stoi(s.substr(4, 2)) - 1;
    tm.tm_mday = std::stoi(s.substr(6, 2));
    tm.tm_hour = std::stoi(s.substr(9, 2));
  } catch (...) {
    return -1;
  }
  return static_cast<std::int64_t>(timegm(&tm));
}
}  // namespace

SnapPrune prune_snapshots(const std::string& catalog_dir, const std::string& record_dir, const std::string& keep_dir,
                          const std::vector<std::string>& in_use, std::uint64_t max_bytes) {
  namespace fs = std::filesystem;
  struct Snap {
    fs::path path;
    std::int64_t stamp = 0;
    std::string stem;
    std::uint64_t bytes = 0;  // 0 while it shares its inode with another name (the current file)
    bool keep = false, ring = false;
  };
  std::vector<Snap> snaps;
  std::error_code ec;
  for (const auto& e : fs::directory_iterator(catalog_dir, ec)) {
    const std::string n = e.path().filename().string();
    if (!e.is_regular_file() || n.rfind("snap-", 0) != 0 || n.size() < 12) continue;
    const auto dash = n.find('-', 5);
    if (dash == std::string::npos) continue;
    Snap s;
    s.path = e.path();
    try {
      s.stamp = std::stoll(n.substr(5, dash - 5));
    } catch (...) {
      continue;
    }
    s.stem = n.substr(dash + 1);
    struct stat st {};
    if (::stat(s.path.c_str(), &st) != 0) continue;
    s.bytes = st.st_nlink > 1 ? 0 : static_cast<std::uint64_t>(st.st_size);
    for (const auto& u : in_use) s.keep = s.keep || fs::path(u).filename() == s.path.filename();
    snaps.push_back(std::move(s));
  }
  std::sort(snaps.begin(), snaps.end(), [](const Snap& a, const Snap& b) { return a.stamp < b.stamp; });
  // Marks what the hours [from, to) need: per stem, the newest built before `from`, and all within.
  auto need = [&](std::int64_t from, std::int64_t to, bool Snap::*flag) {
    std::map<std::string, std::size_t> before;
    for (std::size_t i = 0; i < snaps.size(); ++i) {
      if (snaps[i].stamp < from) before[snaps[i].stem] = i;
      else if (snaps[i].stamp < to) snaps[i].*flag = true;
    }
    for (const auto& [stem, i] : before) snaps[i].*flag = true;
  };
  std::int64_t oldest_ring = -1;
  for (const auto& e : fs::directory_iterator(record_dir, ec)) {
    if (!e.is_regular_file()) continue;
    const std::int64_t h = recording_hour(e.path().filename().string());
    if (h >= 0 && (oldest_ring < 0 || h < oldest_ring)) oldest_ring = h;
  }
  if (oldest_ring >= 0) need(oldest_ring, std::numeric_limits<std::int64_t>::max(), &Snap::ring);
  for (const auto& e : fs::directory_iterator(keep_dir, ec)) {
    const std::int64_t h = e.is_regular_file() ? recording_hour(e.path().filename().string()) : -1;
    if (h >= 0) need(h, h + 3600, &Snap::keep);
  }
  SnapPrune out;
  std::uint64_t total = 0;
  std::vector<Snap*> ring_only;
  for (auto& s : snaps) {
    if (!s.keep && !s.ring) {
      if (fs::remove(s.path, ec)) {
        ++out.removed;
        out.freed += s.bytes;
      }
      continue;
    }
    total += s.bytes;
    if (!s.keep) ring_only.push_back(&s);
  }
  for (Snap* s : ring_only) {  // oldest first
    if (total <= max_bytes) break;
    if (s->bytes == 0) continue;
    if (fs::remove(s->path, ec)) {
      ++out.removed;
      out.freed += s->bytes;
      total -= s->bytes;
    }
  }
  return out;
}

}  // namespace cmb::io
