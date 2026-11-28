#pragma once

#include <cstdint>
#include <string>
#include <vector>

// The recorder (PLAN §10.2): normalized events as replay lines, one gzip file
// per UTC hour, <dir>/<prefix>-YYYYMMDD-HH.jsonl.gz. Each file starts with the
// header lines (the catalog snapshot it was built from and "build"), so any
// single file replays on its own with cmb_replay. Files holding an acted window
// are moved to <keep_dir> when they close and kept for good; the rest form a
// ring capped by total bytes and age.
namespace cmb::io {

struct RecorderLimits {
  std::uint64_t max_bytes = 40ull << 30;  // 40 GB (Contabo); 20 GB on Hetzner
  std::int64_t max_age_s = 48 * 3600;
};

class Recorder final {
 public:
  Recorder() = default;
  ~Recorder();
  Recorder(const Recorder&) = delete;
  Recorder& operator=(const Recorder&) = delete;

  bool open(const std::string& dir, const std::string& keep_dir, const std::string& prefix, RecorderLimits limits,
            std::string& error);
  // Written at the top of every new file (and once now, if a file is open).
  void set_header(std::vector<std::string> lines);
  void write(const std::string& line, std::int64_t t_ns);
  // The current file holds an acted window: keep it.
  void pin() noexcept { pinned_ = true; }
  void flush();
  void close();
  // Deletes ring files beyond the limits (not the open one, never keep_dir).
  void prune(std::int64_t now_ns);
  [[nodiscard]] const std::string& current_path() const noexcept { return path_; }
  [[nodiscard]] std::uint64_t lines() const noexcept { return lines_; }

 private:
  bool rotate(std::int64_t t_ns);
  std::string dir_, keep_dir_, prefix_, path_;
  RecorderLimits limits_;
  std::vector<std::string> header_;
  void* gz_ = nullptr;
  std::int64_t hour_ = -1;
  bool pinned_ = false;
  std::uint64_t lines_ = 0;
};

}  // namespace cmb::io
