#pragma once

#include <functional>
#include <map>
#include <cstdint>
#include <string>
#include <vector>

#include "cmb/model/contract.hpp"
#include "cmb/venue/catalog_fetch.hpp"

// Catalog files (PLAN §6.1). `current-<venue>.jsonl` holds the pages in the
// replay format, so the apps, cmb_replay and tests load them the same way:
//   {"type":"gamma","data":<keyset page>}
//   {"type":"kalshi_events","fee_mults":{…},"data":<events page>}
// Every write is atomic (tmp, fsync, rename). Raw pages also go to
// raw/YYYYMMDD/<venue>-<HHMMSS>-<n>.json.gz.
namespace cmb::io {

// Full pull: replaces the file. Incremental: the old file plus the new pages
// (later pages win on load, see model::dedupe_latest).
bool write_catalog(const std::string& dir, const std::string& venue, const venue::PullResult& pull, bool append,
                   std::string& error);
bool write_raw(const std::string& dir, const std::string& venue, const venue::PullResult& pull, std::int64_t now_unix,
               std::string& error);

// Contracts from a catalog file (deduped, latest wins).
bool load_catalog(const std::string& path, std::vector<model::Contract>& out, std::string& error);

// Counts by class (the PLAN §2 table): markets, groups and median size, typed
// sports by type, holds, fee types / multipliers.
std::string catalog_report(const std::vector<model::Contract>& contracts);

bool write_file_atomic(const std::string& path, const std::string& content, std::string& error);

// Catalog snapshots (snap-<unix>-<stem>.jsonl, one per build, PLAN §6.2) let a recording replay on
// the exact catalog it ran on. They were never deleted: on Hetzner each 15-min catalog refresh left
// a 437 MB copy (42 GB a day). Keeps the snapshots in `in_use`, those any recording still present
// needs (ring or keep/: the newest one built before the recording's hour began, plus any built
// during it), and removes the rest. Then, if the survivors pass max_bytes, it removes the oldest
// ones only the ring needs (the ring's oldest hours stop replaying exactly; keep/ always does).
// Hard-linked snapshots that still share the current file cost nothing and are not counted.
struct SnapPrune {
  std::size_t removed = 0;
  std::uint64_t freed = 0;
};
SnapPrune prune_snapshots(const std::string& catalog_dir, const std::string& record_dir, const std::string& keep_dir,
                          const std::vector<std::string>& in_use, std::uint64_t max_bytes);
bool read_file(const std::string& path, std::string& out);
// Calls `fn` per line of a plain or .gz file; stops (false) when fn does.
bool for_each_line(const std::string& path, const std::function<bool(const std::string&)>& fn, std::string& error);

}  // namespace cmb::io
