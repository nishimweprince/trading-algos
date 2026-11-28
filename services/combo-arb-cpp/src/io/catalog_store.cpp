#include "cmb/io/catalog_store.hpp"

#include <fcntl.h>
#include <sys/stat.h>
#include <unistd.h>
#include <zlib.h>

#include <algorithm>
#include <cstdio>
#include <ctime>
#include <filesystem>
#include <fstream>
#include <sstream>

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
}  // namespace

bool write_catalog(const std::string& dir, const std::string& venue, const venue::PullResult& pull, bool append,
                   std::string& error) {
  std::filesystem::create_directories(dir);
  const std::string path = dir + "/current-" + venue + ".jsonl";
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

}  // namespace cmb::io
