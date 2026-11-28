#include "cmb/common/config.hpp"

#include <cstdlib>
#include <fstream>

namespace cmb {

namespace {
std::string trim(const std::string& s) {
  const auto a = s.find_first_not_of(" \t\r");
  if (a == std::string::npos) return "";
  const auto b = s.find_last_not_of(" \t\r");
  return s.substr(a, b - a + 1);
}
}  // namespace

bool Config::load_file(const std::string& path, std::string& error) {
  std::ifstream in(path);
  if (!in) {
    error = "cannot read " + path;
    return false;
  }
  std::string line;
  while (std::getline(in, line)) {
    line = trim(line);
    if (line.empty() || line[0] == '#') continue;
    if (line.rfind("export ", 0) == 0) line = trim(line.substr(7));
    const auto eq = line.find('=');
    if (eq == std::string::npos) continue;
    std::string value = trim(line.substr(eq + 1));
    if (value.size() >= 2 && (value.front() == '"' || value.front() == '\'')) {
      const auto close = value.find(value.front(), 1);
      value = close == std::string::npos ? value.substr(1) : value.substr(1, close - 1);
    } else if (const auto hash = value.find(" #"); hash != std::string::npos) {
      value = trim(value.substr(0, hash));  // an inline comment after an unquoted value
    } else if (value.size() > 0 && value[0] == '#') {
      value.clear();
    }
    values_[trim(line.substr(0, eq))] = value;
  }
  return true;
}

bool Config::has(const std::string& key) const { return std::getenv(key.c_str()) || values_.count(key); }

std::string Config::str(const std::string& key, const std::string& fallback) const {
  if (const char* env = std::getenv(key.c_str())) return env;
  const auto it = values_.find(key);
  return it == values_.end() ? fallback : it->second;
}

double Config::num(const std::string& key, double fallback) const {
  const std::string v = str(key);
  if (v.empty()) return fallback;
  char* end = nullptr;
  const double d = std::strtod(v.c_str(), &end);
  return end && *end == '\0' ? d : fallback;
}

long long Config::integer(const std::string& key, long long fallback) const {
  const std::string v = str(key);
  if (v.empty()) return fallback;
  char* end = nullptr;
  const long long i = std::strtoll(v.c_str(), &end, 10);
  return end && *end == '\0' ? i : fallback;
}

bool Config::flag(const std::string& key, bool fallback) const {
  const std::string v = str(key);
  if (v.empty()) return fallback;
  return v == "1" || v == "true" || v == "yes" || v == "on";
}

}  // namespace cmb
