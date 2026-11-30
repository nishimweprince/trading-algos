#pragma once

#include <cstdint>
#include <cstdio>
#include <string>
#include <string_view>

// The journal (PLAN §10.3): JSONL, one record per line, fsync at most once a
// second. Every record carries t (event ns), ev, layer, mode, fill_model,
// window_id and portfolio_id (empty when they don't apply), so the review
// scripts can group by any of them. Content depends only on the events, never
// on wall time, so a replay gives a byte-identical file.
namespace cmb::io {

// A JSON object built field by field.
class Record final {
 public:
  Record(std::int64_t t_ns, std::string_view ev);
  Record& str(std::string_view key, std::string_view value);
  Record& num(std::string_view key, double value);
  Record& integer(std::string_view key, std::int64_t value);
  Record& boolean(std::string_view key, bool value);
  Record& raw(std::string_view key, std::string_view json);  // a pre-built JSON value
  // The common fields; call once per record (defaults are empty strings).
  Record& tags(std::string_view layer, std::string_view mode, std::string_view fill_model, std::string_view window_id,
               std::string_view portfolio_id);
  [[nodiscard]] std::string done() const { return text_ + "}"; }

 private:
  void key(std::string_view k);
  std::string text_;
};

// Shortest round-trip-free fixed formatting for prices and dollars (%.10g).
std::string fmt(double value);

class Journal final {
 public:
  Journal() = default;
  ~Journal();
  Journal(const Journal&) = delete;
  Journal& operator=(const Journal&) = delete;

  // One file (replay, tests).
  bool open_file(const std::string& path, std::string& error);
  // A file per UTC day under `dir`: <prefix>-YYYYMMDD.jsonl, rolled by event time.
  bool open_daily(const std::string& dir, const std::string& prefix, std::string& error);
  void write(const Record& record, std::int64_t t_ns);
  void flush(bool sync);
  [[nodiscard]] std::uint64_t written() const noexcept { return written_; }
  [[nodiscard]] bool is_open() const noexcept { return file_ != nullptr; }

 private:
  bool roll(std::int64_t t_ns);
  std::FILE* file_ = nullptr;
  std::string dir_, prefix_;
  std::string held_;  // untimed records waiting for the first day file
  std::int64_t day_ = -1;
  std::int64_t last_sync_mono_ = 0;
  std::uint64_t written_ = 0;
};

}  // namespace cmb::io
