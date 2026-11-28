#pragma once

#include <string>
#include <string_view>
#include <vector>

#include "cmb/common/json.hpp"
#include "cmb/model/contract.hpp"

// Venue catalog JSON → Contracts. The HTTP fetchers (Gamma /markets/keyset,
// CLOB /fee-rate, Kalshi /series and /events) are M1; this is the parsing they
// feed, tested here against recorded responses.
namespace cmb::model {

// One Gamma market object. False (and `error`) if a required field is missing
// or the market is not tradeable here (closed, no tokens).
bool parse_gamma_market(const json::Value& market, Contract& out, std::string& error);

// A Gamma page: an array of markets, or {"data":[…]} (keyset), appended to `out`.
// Markets that fail to parse are counted in `skipped`.
void parse_gamma_page(const json::Value& root, std::vector<Contract>& out, std::size_t& skipped);

// One Kalshi event with nested markets ({"event":{…}} or the event itself);
// one Contract per market. `fee_mult` is the series multiplier.
bool parse_kalshi_event(const json::Value& root, double fee_mult, std::vector<Contract>& out, std::string& error);

// A Kalshi /events page ({"events":[…]}) with the taker fee multiplier per
// series ({"KXBTCD":0.07,…}; missing series: 0.07).
void parse_kalshi_events_page(const json::Value& root, const json::Value& fee_mults, std::vector<Contract>& out,
                              std::size_t& skipped);

// Later entries replace earlier ones with the same id (incremental pages).
void dedupe_latest(std::vector<Contract>& contracts);

}  // namespace cmb::model
