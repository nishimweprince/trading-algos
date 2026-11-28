#pragma once

#include <cstdint>
#include <optional>
#include <string>
#include <vector>

#include "cmb/model/contract.hpp"
#include "cmb/rel/block.hpp"
#include "cmb/rel/relation.hpp"

// L3a: parsed relations, deterministic (PLAN §6.4). Implications only, never
// equality or exhaustiveness. A pair is related only when the underlying, the
// measured quantity, the source (exchange, pair, candle, field), the timezone
// and the time window all match or nest exactly; anything unparsed or
// mismatched gives no relation, and the reason is kept for the report.
namespace cmb::rel {

enum class MeasureKind : std::uint8_t {
  touch_high,  // any candle's High ≥ X within the window
  touch_low,   // any candle's Low ≤ X within the window
  close_above, // the Close at one instant > X (Kalshi "greater")
  close_below, // the Close at one instant < X (Kalshi "less")
};

struct Measure {
  model::ContractId id;
  MeasureKind kind = MeasureKind::touch_high;
  std::string underlying;  // e.g. "BTC/USDT"
  std::string source;      // e.g. "binance:1m:high" or "kalshi:KXBTCD" (series + event fix the index and time)
  std::string tz;          // "ET", "UTC", or "" when the rules name none
  double threshold = 0;
  std::int64_t window_start = 0;  // touch: first instant counted
  std::int64_t window_end = 0;    // touch: last instant; close: the measurement instant
  std::string event_id;
};

// Parses one contract; nullopt with `why` when any field is missing or unclear.
[[nodiscard]] std::optional<Measure> parse_measure(const model::Contract& c, std::string& why);

struct L3aOptions {
  std::int64_t start_slack_s = 0;  // window-start tolerance for nesting; 0 = strict
  int max_members = 256;  // chains have n + 1 worlds; the world cap (2^16) is what binds
};

struct L3aReport {
  std::size_t parsed = 0, rejected = 0, relations = 0;
  std::vector<std::string> reasons;  // "<id>: <why>" (first 200)
};

// Implications between parsed measures:
//   touch_high X1 ⇒ touch_high X2 when X1 ≥ X2 and window1 ⊆ window2;
//   touch_low  X1 ⇒ touch_low  X2 when X1 ≤ X2 and window1 ⊆ window2;
//   close_above X1 ⇒ close_above X2 when X1 > X2 at the same instant (and below, mirrored).
// Only between contracts of one venue and one source.
std::vector<Relation> l3a_relations(const std::vector<model::Contract>& contracts, const L3aOptions& options,
                                    L3aReport* report = nullptr);

// Components of the L3a relations as blocks (worlds from the rows).
std::vector<Block> build_l3a(const std::vector<model::Contract>& contracts, const L3aOptions& options = {},
                             L3aReport* report = nullptr);

// "$150k", "95,000", "$1.2M", "↑ 120,000", "70%" → the number.
[[nodiscard]] std::optional<double> parse_amount(const std::string& text);

}  // namespace cmb::rel
