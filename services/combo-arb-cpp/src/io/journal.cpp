#include "cmb/io/journal.hpp"

#include <chrono>

#include <unistd.h>

#include <cmath>
#include <ctime>

#include "cmb/common/clock.hpp"
#include "cmb/common/json.hpp"

namespace cmb::io {

std::string fmt(double v) {
  if (!std::isfinite(v)) return "null";
  char buf[48];
  std::snprintf(buf, sizeof buf, "%.10g", v == 0.0 ? 0.0 : v);  // no "-0"
  return buf;
}

Record::Record(std::int64_t t_ns, std::string_view ev) : text_("{") {
  integer("t", t_ns);
  str("ev", ev);
}

void Record::key(std::string_view k) {
  if (text_.size() > 1) text_ += ',';
  json::append_string(text_, k);
  text_ += ':';
}

Record& Record::str(std::string_view k, std::string_view v) {
  key(k);
  json::append_string(text_, v);
  return *this;
}
Record& Record::num(std::string_view k, double v) {
  key(k);
  text_ += fmt(v);
  return *this;
}
Record& Record::integer(std::string_view k, std::int64_t v) {
  key(k);
  text_ += std::to_string(v);
  return *this;
}
Record& Record::boolean(std::string_view k, bool v) {
  key(k);
  text_ += v ? "true" : "false";
  return *this;
}
Record& Record::raw(std::string_view k, std::string_view json) {
  key(k);
  text_ += json;
  return *this;
}
Record& Record::tags(std::string_view layer, std::string_view mode, std::string_view fill_model,
                     std::string_view window_id, std::string_view portfolio_id) {
  return str("layer", layer).str("mode", mode).str("fill_model", fill_model).str("window_id", window_id).str(
      "portfolio_id", portfolio_id);
}

Journal::~Journal() {
  // Untimed records and no event ever came: today's file.
  if (!held_.empty() && !file_)
    roll(std::chrono::duration_cast<std::chrono::nanoseconds>(std::chrono::system_clock::now().time_since_epoch()).count());
  if (file_) {
    flush(true);
    std::fclose(file_);
  }
}

bool Journal::open_file(const std::string& path, std::string& error) {
  file_ = std::fopen(path.c_str(), "w");
  if (!file_) error = "cannot write " + path;
  return file_ != nullptr;
}

bool Journal::open_daily(const std::string& dir, const std::string& prefix, std::string& error) {
  dir_ = dir;
  prefix_ = prefix;
  if (access(dir.c_str(), W_OK) != 0) {
    error = "journal dir not writable: " + dir;
    return false;
  }
  return true;
}

bool Journal::roll(std::int64_t t_ns) {
  if (dir_.empty()) return file_ != nullptr;
  const std::int64_t day = t_ns / (86400 * kNsPerSec);
  if (day == day_ && file_) return true;
  if (file_) {
    flush(true);
    std::fclose(file_);
  }
  const std::time_t secs = static_cast<std::time_t>(day * 86400);
  std::tm tm{};
  gmtime_r(&secs, &tm);
  char name[32];
  std::strftime(name, sizeof name, "%Y%m%d", &tm);
  file_ = std::fopen((dir_ + "/" + prefix_ + "-" + name + ".jsonl").c_str(), "a");
  day_ = day;
  if (file_ && !held_.empty()) {
    std::fwrite(held_.data(), 1, held_.size(), file_);
    held_.clear();
  }
  return file_ != nullptr;
}

void Journal::write(const Record& record, std::int64_t t_ns) {
  const std::string line = record.done();
  // Records without a time (a build's catalog_block lines come before the first event: t 0) go to
  // the file already open. Before any file is open they wait, then lead the first day's file, so
  // the order matches a single-file replay journal. They used to open cmb-<venues>-19700101.jsonl.
  // The record itself keeps t 0.
  if (t_ns <= 0) {
    if (!dir_.empty() && !file_) {
      held_ += line;
      held_ += '\n';
      ++written_;
      return;
    }
    t_ns = day_ * 86400 * kNsPerSec;
  }
  if (!roll(t_ns)) return;
  std::fwrite(line.data(), 1, line.size(), file_);
  std::fputc('\n', file_);
  ++written_;
  const std::int64_t now = mono_ns();
  if (now - last_sync_mono_ >= kNsPerSec) flush(true);
}

void Journal::flush(bool sync) {
  if (!file_) return;
  std::fflush(file_);
  if (sync) {
    fsync(fileno(file_));
    last_sync_mono_ = mono_ns();
  }
}

}  // namespace cmb::io
