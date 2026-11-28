#include "cmb/io/recorder.hpp"

#include <sys/stat.h>
#include <zlib.h>

#include <algorithm>
#include <ctime>
#include <filesystem>

#include "cmb/common/clock.hpp"
#include "cmb/common/log.hpp"

namespace cmb::io {

namespace fs = std::filesystem;

Recorder::~Recorder() { close(); }

bool Recorder::open(const std::string& dir, const std::string& keep_dir, const std::string& prefix,
                    RecorderLimits limits, std::string& error) {
  std::error_code ec;
  fs::create_directories(dir, ec);
  fs::create_directories(keep_dir, ec);
  if (!fs::is_directory(dir) || !fs::is_directory(keep_dir)) {
    error = "recorder dirs not writable: " + dir;
    return false;
  }
  dir_ = dir;
  keep_dir_ = keep_dir;
  prefix_ = prefix;
  limits_ = limits;
  return true;
}

void Recorder::set_header(std::vector<std::string> lines) {
  header_ = std::move(lines);
  if (gz_)
    for (const auto& l : header_) {
      gzwrite(static_cast<gzFile>(gz_), l.data(), static_cast<unsigned>(l.size()));
      gzputc(static_cast<gzFile>(gz_), '\n');
    }
}

bool Recorder::rotate(std::int64_t t_ns) {
  const std::int64_t hour = t_ns / (3600 * kNsPerSec);
  if (gz_ && hour == hour_) return true;
  close();
  const std::time_t secs = static_cast<std::time_t>(hour * 3600);
  std::tm tm{};
  gmtime_r(&secs, &tm);
  char stamp[32];
  std::strftime(stamp, sizeof stamp, "%Y%m%d-%H", &tm);
  path_ = dir_ + "/" + prefix_ + "-" + stamp + ".jsonl.gz";
  // Level 1: compression runs on the event loop, and at level 6 it was about a fifth of the
  // loop's work on Polymarket L1 (2026-11-29). Files come out ~25% larger; the ring cap holds.
  gz_ = gzopen(path_.c_str(), "ab1");
  if (gz_) gzbuffer(static_cast<gzFile>(gz_), 256 * 1024);
  hour_ = hour;
  if (!gz_) {
    log::error("recorder: cannot open " + path_);
    return false;
  }
  for (const auto& l : header_) {
    gzwrite(static_cast<gzFile>(gz_), l.data(), static_cast<unsigned>(l.size()));
    gzputc(static_cast<gzFile>(gz_), '\n');
  }
  return true;
}

void Recorder::write(const std::string& line, std::int64_t t_ns) {
  if (dir_.empty() || !rotate(t_ns)) return;
  gzwrite(static_cast<gzFile>(gz_), line.data(), static_cast<unsigned>(line.size()));
  gzputc(static_cast<gzFile>(gz_), '\n');
  ++lines_;
}

void Recorder::flush() {
  if (gz_) gzflush(static_cast<gzFile>(gz_), Z_SYNC_FLUSH);
}

void Recorder::close() {
  if (!gz_) return;
  gzclose(static_cast<gzFile>(gz_));
  gz_ = nullptr;
  if (pinned_) {
    std::error_code ec;
    fs::rename(path_, fs::path(keep_dir_) / fs::path(path_).filename(), ec);
    if (ec) log::warn("recorder: keep " + path_ + ": " + ec.message());
    pinned_ = false;
  }
}

void Recorder::prune(std::int64_t now_ns) {
  if (dir_.empty()) return;
  struct F {
    fs::path p;
    std::uint64_t size;
    std::int64_t mtime;
  };
  std::vector<F> files;
  std::error_code ec;
  for (const auto& e : fs::directory_iterator(dir_, ec)) {
    if (!e.is_regular_file() || e.path().string() == path_) continue;
    if (e.path().filename().string().rfind(prefix_ + "-", 0) != 0) continue;
    struct stat st {};
    if (::stat(e.path().c_str(), &st) != 0) continue;
    files.push_back({e.path(), static_cast<std::uint64_t>(st.st_size), static_cast<std::int64_t>(st.st_mtime)});
  }
  std::sort(files.begin(), files.end(), [](const F& a, const F& b) { return a.mtime < b.mtime; });
  std::uint64_t total = 0;
  for (const auto& f : files) total += f.size;
  const std::int64_t now_s = now_ns / kNsPerSec;
  for (const auto& f : files) {
    if (total <= limits_.max_bytes && now_s - f.mtime <= limits_.max_age_s) break;
    fs::remove(f.p, ec);
    total -= f.size;
  }
}

}  // namespace cmb::io
