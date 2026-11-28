#include <fstream>
#include <iostream>
#include <sstream>

#include "check.hpp"

namespace cmb::test {

std::string read_fixture(const std::string& name) {
  std::ifstream in(fixtures_dir() + "/" + name);
  if (!in) throw std::runtime_error("missing fixture " + name);
  std::ostringstream text;
  text << in.rdbuf();
  return text.str();
}

std::map<std::string, std::string> read_vectors(const std::string& name) {
  std::map<std::string, std::string> out;
  std::istringstream in(read_fixture(name));
  std::string line;
  while (std::getline(in, line)) {
    const auto eq = line.find('=');
    if (eq != std::string::npos) out[line.substr(0, eq)] = line.substr(eq + 1);
  }
  return out;
}

}  // namespace cmb::test

int main(int argc, char** argv) {
  if (argc < 2) {
    std::cerr << "usage: cmb-tests <fixtures-dir> [test-name]\n";
    return 2;
  }
  cmb::test::fixtures_dir() = argv[1];
  const std::string only = argc > 2 ? argv[2] : "";
  int ran = 0;
  for (const auto& [name, fn] : cmb::test::registry()) {
    if (!only.empty() && name != only) continue;
    try {
      fn();
      ++ran;
    } catch (const std::exception& error) {
      std::cerr << "FAIL " << name << " after " << cmb::test::checks() << " checks: " << error.what() << '\n';
      return 1;
    }
  }
  std::cout << ran << " tests, " << cmb::test::checks() << " checks passed\n";
  return 0;
}
