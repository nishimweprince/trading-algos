#pragma once

#include <cstdint>
#include <string_view>

namespace cmb {

// RFC 3339 / ISO 8601 → unix seconds ("2026-10-26T12:00:00Z", fractional seconds,
// offsets, a space for the T, or a bare date). False if it does not parse.
bool iso_to_unix(std::string_view text, std::int64_t& out) noexcept;

}  // namespace cmb
