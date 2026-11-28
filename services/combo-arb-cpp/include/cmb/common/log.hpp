#pragma once

#include <string_view>

// Line logging to stderr (journald picks it up). The journal (io/journal.hpp)
// is the record of what happened; this is for operators.
namespace cmb::log {

enum class Level : int { debug = 0, info = 1, warn = 2, error = 3 };

void set_level(Level level) noexcept;
[[nodiscard]] Level level() noexcept;
void write(Level level, std::string_view message) noexcept;

inline void debug(std::string_view m) noexcept { write(Level::debug, m); }
inline void info(std::string_view m) noexcept { write(Level::info, m); }
inline void warn(std::string_view m) noexcept { write(Level::warn, m); }
inline void error(std::string_view m) noexcept { write(Level::error, m); }

}  // namespace cmb::log
