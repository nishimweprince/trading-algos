#pragma once

#include <functional>
#include <map>
#include <stdexcept>
#include <string>
#include <string_view>
#include <type_traits>
#include <vector>

// The hand-rolled harness the other C++ services use: `require` throws, a
// counter tracks checks, and each file registers its tests at static init.
namespace cmb::test {

inline int& checks() {
  static int n = 0;
  return n;
}

inline std::string& fixtures_dir() {
  static std::string dir;
  return dir;
}

inline void require(bool condition, std::string_view message) {
  ++checks();
  if (!condition) throw std::runtime_error(std::string(message));
}

template <typename A, typename B>
void require_eq(const A& got, const B& want, std::string_view message) {
  ++checks();
  if (!(got == want)) {
    std::string text(message);
    if constexpr (std::is_convertible_v<A, std::string_view> && std::is_convertible_v<B, std::string_view>) {
      text += "\n  got:  ";
      text += std::string_view(got);
      text += "\n  want: ";
      text += std::string_view(want);
    } else if constexpr (requires { std::to_string(got); std::to_string(want); }) {
      text += "\n  got:  " + std::to_string(got) + "\n  want: " + std::to_string(want);
    }
    throw std::runtime_error(text);
  }
}

using TestFn = void (*)();
inline std::vector<std::pair<std::string, TestFn>>& registry() {
  static std::vector<std::pair<std::string, TestFn>> tests;
  return tests;
}

struct Register {
  Register(const char* name, TestFn fn) { registry().emplace_back(name, fn); }
};

// Key=value lines (tests/fixtures/*.txt).
std::map<std::string, std::string> read_vectors(const std::string& name);
std::string read_fixture(const std::string& name);

}  // namespace cmb::test

#define CMB_TEST(name)                                                  \
  static void name();                                                   \
  static const ::cmb::test::Register name##_registered(#name, &name);   \
  static void name()

namespace cmb::test {
inline void require_near(double got, double want, double tol, std::string_view message) {
  ++checks();
  if (!(got <= want + tol && got >= want - tol))
    throw std::runtime_error(std::string(message) + "\n  got:  " + std::to_string(got) + "\n  want: " +
                             std::to_string(want));
}
}  // namespace cmb::test
