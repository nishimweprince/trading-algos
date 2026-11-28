#include "cmb/risk/kill.hpp"

#include <cstdio>
#include <fstream>
#include <sstream>

#include "cmb/common/log.hpp"

namespace cmb::risk {

void Kill::engage(const std::string& reason) {
  if (active_) return;
  active_ = true;
  reason_ = reason;
  log::error("KILL: " + reason);
  if (dir_.empty()) return;
  std::ofstream f(path(), std::ios::trunc);
  f << reason << '\n';
  if (!f) log::error("KILL file not written (" + path() + "): the kill holds in this process only");
}

void Kill::reload() {
  if (dir_.empty()) return;
  std::ifstream f(path());
  if (!f) return;  // a missing file never clears an engaged kill in this process
  std::stringstream s;
  s << f.rdbuf();
  active_ = true;
  reason_ = s.str();
  while (!reason_.empty() && (reason_.back() == '\n' || reason_.back() == '\r')) reason_.pop_back();
}

void Kill::clear_by_hand() {
  active_ = false;
  reason_.clear();
  if (!dir_.empty()) std::remove(path().c_str());
}

}  // namespace cmb::risk
