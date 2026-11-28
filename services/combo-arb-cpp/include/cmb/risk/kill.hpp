#pragma once

#include <string>

// The kill switch (PLAN §9.2): a KILL file in the state dir, so it survives
// restarts until a person removes it. While engaged: no new entries, resting
// orders cancelled; feeds and journal keep running.
namespace cmb::risk {

class Kill final {
 public:
  explicit Kill(std::string state_dir = "") : dir_(std::move(state_dir)) { reload(); }
  // Engages (idempotent; the first reason is kept). Writes the file.
  void engage(const std::string& reason);
  [[nodiscard]] bool active() const noexcept { return active_; }
  [[nodiscard]] const std::string& reason() const noexcept { return reason_; }
  // Re-reads the file (start-up, and the status loop).
  void reload();
  // By hand only (operator tooling and tests); the engine never calls it.
  void clear_by_hand();
  [[nodiscard]] std::string path() const { return dir_.empty() ? "" : dir_ + "/KILL"; }

 private:
  std::string dir_;
  bool active_ = false;
  std::string reason_;
};

}  // namespace cmb::risk
