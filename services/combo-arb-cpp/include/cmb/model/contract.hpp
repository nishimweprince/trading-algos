#pragma once

#include <cstdint>
#include <functional>
#include <string>
#include <string_view>
#include <vector>

// Contracts in YES-equivalent units (PLAN §5): every price is the price of the
// YES payoff z ∈ {0,1} (or [0,1] in void worlds). A NO bid at b is a YES ask at
// 1 − b, a NO ask at a is a YES bid at 1 − a.
namespace cmb::model {

enum class Venue : std::uint8_t { P, K };  // Polymarket international, Kalshi

[[nodiscard]] constexpr char venue_char(Venue v) noexcept { return v == Venue::P ? 'P' : 'K'; }

struct ContractId {
  Venue venue = Venue::P;
  std::string key;  // Polymarket conditionId, or Kalshi ticker

  friend bool operator==(const ContractId&, const ContractId&) = default;
  friend auto operator<=>(const ContractId&, const ContractId&) = default;
  [[nodiscard]] std::string str() const { return std::string(1, venue_char(venue)) + ":" + key; }
};

struct Contract {
  ContractId id;
  std::string question;
  std::string rules;           // Polymarket description; Kalshi rules_primary + "\n" + rules_secondary
  std::uint64_t rules_hash = 0;  // fnv1a64(rules) at retrieval (§6.1)
  std::string event_id;        // Polymarket event id / Kalshi event_ticker
  std::string group_id;        // Polymarket negRiskMarketID / Kalshi event_ticker when mutually exclusive
  std::string group_item;      // groupItemTitle / yes_sub_title
  std::string event_title;     // Polymarket events[0].title ("Home vs. Away")
  std::vector<std::string> outcomes;  // Polymarket outcomes; token 0 is outcomes[0]
  std::string yes_token;       // Polymarket clobTokenIds[0]
  std::string no_token;        // Polymarket clobTokenIds[1]
  std::int64_t end_unix = 0;

  // Polymarket
  bool neg_risk = false;
  bool neg_risk_other = false;  // the group's "Other" member
  std::string sports_type;      // sportsMarketType
  double line = 0;
  bool has_line = false;
  double seconds_delay = 0;     // order hold (secondsDelay)
  std::string fee_type;         // feeType
  double fee_rate = 0;          // Polymarket feeSchedule.rate: fee/share = r·(p(1−p))^exponent
  double fee_exponent = 1;      // feeSchedule.exponent
  std::int64_t start_unix = 0;  // gameStartTime (sports), for cross-venue pairing
  std::int64_t created_unix = 0;
  std::int64_t expected_exp_unix = 0;  // Kalshi expected_expiration_time (≈ game end)  // Gamma startDate (windows "from the creation of this market")
  std::string resolution_source;

  // Kalshi
  std::string series;
  double kalshi_fee_mult = 0.07;  // series fee multiplier
  std::string strike_type;        // greater / less / between / …
  double floor_strike = 0;
  double cap_strike = 0;
  bool has_floor = false;
  bool has_cap = false;
  bool can_close_early = false;
  bool mutually_exclusive = false;  // event flag
  std::string collateral_return_type;
  std::vector<std::string> settlement_sources;

  double tick = 0.01;
  double min_size = 1;  // Polymarket orderMinSize (5 shares); Kalshi 1 contract
};

// YES-equivalent conversions.
[[nodiscard]] constexpr double yes_ask_from_no_bid(double no_bid) noexcept { return 1.0 - no_bid; }
[[nodiscard]] constexpr double yes_bid_from_no_ask(double no_ask) noexcept { return 1.0 - no_ask; }

[[nodiscard]] std::uint64_t fnv1a64(std::string_view text) noexcept;

}  // namespace cmb::model

template <>
struct std::hash<cmb::model::ContractId> {
  std::size_t operator()(const cmb::model::ContractId& id) const noexcept {
    return std::hash<std::string>{}(id.key) ^ static_cast<std::size_t>(id.venue);
  }
};
