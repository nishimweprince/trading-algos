#pragma once

#include <map>
#include <string>

// KEY=VALUE env files (/etc/cmb-*.env, mode 600) with the process environment
// on top. Keys are never logged with their values.
namespace cmb {

class Config final {
 public:
  // False if the file can't be read. Lines: KEY=VALUE, '#' comments, optional quotes.
  bool load_file(const std::string& path, std::string& error);
  void set(const std::string& key, const std::string& value) { values_[key] = value; }
  [[nodiscard]] std::string str(const std::string& key, const std::string& fallback = "") const;
  [[nodiscard]] double num(const std::string& key, double fallback) const;
  [[nodiscard]] long long integer(const std::string& key, long long fallback) const;
  [[nodiscard]] bool flag(const std::string& key, bool fallback) const;
  [[nodiscard]] bool has(const std::string& key) const;

 private:
  std::map<std::string, std::string> values_;
};

}  // namespace cmb
