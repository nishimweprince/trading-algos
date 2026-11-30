#include "cmb/detect/detector.hpp"

#include <map>

#include <cstring>

#include "cmb/common/clock.hpp"
#include "cmb/model/fees.hpp"

namespace cmb::detect {

void Detector::add_contracts(const std::vector<model::Contract>& contracts) {
  for (const auto& c : contracts) contracts_[c.id] = c;
}

void Detector::add_blocks(std::vector<rel::Block> blocks) {
  for (auto& b : blocks) {
    const int cap = b.layer == rel::Layer::L1 ? cfg_.max_block_l1
                    : b.layer == rel::Layer::L2 ? cfg_.max_block_l2
                    : b.layer == rel::Layer::L4 ? cfg_.max_block_l4
                                                : cfg_.max_block_l3;
    bool known = true;
    for (const auto& m : b.members) known = known && contracts_.count(m);
    if (b.worlds.empty() || static_cast<int>(b.members.size()) > cap || !known || b.members.size() < 2) {
      ++stats_.skipped_blocks;  // recorded and skipped (PLAN §7.3)
      continue;
    }
    const std::size_t index = blocks_.size();
    for (const auto& m : b.members) blocks_of_[m].push_back(index);
    blocks_.push_back(std::move(b));
    windows_.emplace_back();
  }
}

void Detector::clear_blocks() {
  blocks_.clear();
  windows_.clear();
  blocks_of_.clear();
  dirty_.clear();
}

const model::Contract* Detector::contract(const model::ContractId& id) const {
  const auto it = contracts_.find(id);
  return it == contracts_.end() ? nullptr : &it->second;
}

const model::Book* Detector::find_book(const model::ContractId& id) const {
  const auto it = books_.find(id);
  return it == books_.end() ? nullptr : &it->second;
}

void Detector::touch(const model::ContractId& id, bool best_changed) {
  const auto it = blocks_of_.find(id);
  if (it == blocks_of_.end()) return;
  for (const std::size_t b : it->second)
    if (best_changed || windows_[b].open) dirty_.insert(b);
}

std::string Detector::readiness_json(std::int64_t now_ns) const {
  struct R {
    std::uint64_t blocks = 0, ready = 0, no_book = 0, no_snapshot = 0, stale = 0, crossed = 0, one_sided = 0;
  };
  std::map<std::string, R> by;
  for (const auto& b : blocks_) {
    auto& r = by[std::string(rel::layer_name(b.layer))];
    ++r.blocks;
    const char* why = nullptr;
    bool one_sided = false;
    for (const auto& m : b.members) {
      const auto* book = find_book(m);
      if (!book) { why = "no_book"; break; }
      if (!book->has_snapshot()) { why = "no_snapshot"; break; }
      if (book->stale(now_ns, cfg_.max_book_age_ns)) { why = "stale"; break; }
      const auto& bids = book->levels(model::Side::bid);
      const auto& asks = book->levels(model::Side::ask);
      if (!bids.empty() && !asks.empty() && bids.front().key >= asks.front().key) { why = "crossed"; break; }
      if (bids.empty() || asks.empty()) one_sided = true;
    }
    if (!why) {
      ++r.ready;
      if (one_sided) ++r.one_sided;
    } else if (std::string(why) == "no_book") ++r.no_book;
    else if (std::string(why) == "no_snapshot") ++r.no_snapshot;
    else if (std::string(why) == "stale") ++r.stale;
    else ++r.crossed;
  }
  std::string out = "{";
  for (const auto& [layer, r] : by) {
    if (out.size() > 1) out += ",";
    out += "\"" + layer + "\":{\"blocks\":" + std::to_string(r.blocks) + ",\"ready\":" + std::to_string(r.ready) +
           ",\"ready_with_one_sided_member\":" + std::to_string(r.one_sided) + ",\"no_book\":" + std::to_string(r.no_book) +
           ",\"no_snapshot\":" + std::to_string(r.no_snapshot) + ",\"stale\":" + std::to_string(r.stale) +
           ",\"crossed\":" + std::to_string(r.crossed) + "}";
  }
  return out + "}";
}

bool Detector::member_books_ok(const rel::Block& block, std::int64_t now_ns) const {
  for (const auto& m : block.members) {
    const auto* book = find_book(m);
    if (!book || !book->has_snapshot() || book->stale(now_ns, cfg_.max_book_age_ns)) return false;
    const auto& bids = book->levels(model::Side::bid);
    const auto& asks = book->levels(model::Side::ask);
    if (!bids.empty() && !asks.empty() && bids.front().key >= asks.front().key) return false;  // crossed
  }
  return true;
}

namespace {
std::uint64_t mix(std::uint64_t h, double v) {
  std::uint64_t bits = 0;
  std::memcpy(&bits, &v, sizeof bits);
  return (h ^ bits) * 1099511628211ULL;
}
}  // namespace

Event Detector::solve_block(std::size_t bi, std::int64_t now_ns) {
  const auto& block = blocks_[bi];
  auto& win = windows_[bi];
  Event ev;
  ev.block_id = block.id;
  ev.layer = block.layer;
  ev.at_ns = now_ns;
  auto close = [&](const char* why) {
    if (!win.open) return ev;
    win.open = false;
    ev.kind = EventKind::window_close;
    ev.window_id = block.id + "#" + std::to_string(win.count);
    ev.reason = why;
    return ev;
  };
  if (!member_books_ok(block, now_ns)) {
    win.input_hash = 0;
    return close("book invalid or stale");
  }
  const std::size_t n = block.members.size();
  Prices prices{std::vector<std::optional<double>>(n), std::vector<std::optional<double>>(n)};
  std::vector<const model::Contract*> members(n);
  std::vector<const model::Book*> books(n);
  std::uint64_t h = 1469598103934665603ULL ^ bi;
  for (std::size_t i = 0; i < n; ++i) {
    members[i] = &contracts_.at(block.members[i]);
    books[i] = find_book(block.members[i]);
    const auto& c = *members[i];
    const auto& asks = books[i]->levels(model::Side::ask);
    const auto& bids = books[i]->levels(model::Side::bid);
    const double nominal = model::nominal_qty(c);
    if (!asks.empty()) prices.ask[i] = model::buy_cost(c, asks.front().px(), nominal);
    if (!bids.empty()) prices.bid[i] = model::sell_proceeds(c, bids.front().px(), nominal);
    h = mix(mix(h, prices.ask[i].value_or(-1)), prices.bid[i].value_or(-1));
    h = mix(mix(h, asks.empty() ? 0 : asks.front().size), bids.empty() ? 0 : bids.front().size);
  }
  if (h == win.input_hash) {
    ++stats_.cache_hits;
    return ev;  // nothing new: same window state
  }
  win.input_hash = h;
  ++stats_.evaluations;
  const std::int64_t t0 = mono_ns();
  // L1 baskets without void worlds: closed form. Everything else: the LP.
  const bool plain_basket = block.basket && !block.worlds.has_free() && [&] {
    for (std::size_t w = 0; w < block.worlds.size(); ++w)
      for (int i = 0; i < block.worlds.members(); ++i)
        if (block.worlds.at(w, i) != 0.0 && block.worlds.at(w, i) != 1.0) return false;
    return true;
  }();
  MasterOptions mo = cfg_.master;
  if (block.basket) mo.max_legs = 0;  // basket sales are exempt from the leg cap
  ev.direction = plain_basket ? solve_basket(prices, block.exhaustive) : solve_master(block.worlds, prices, mo);
  ev.pi = ev.direction.profit;
  // L4 exists for cross-venue positions; a one-venue solution belongs to L1-L3.
  if (block.cross_venue && ev.pi > cfg_.open_eps) {
    bool p = false, k = false;
    for (std::size_t i = 0; i < n; ++i)
      if (ev.direction.buy[i] > 0 || ev.direction.sell[i] > 0)
        (block.members[i].venue == model::Venue::P ? p : k) = true;
    if (!(p && k)) ev.pi = 0;
  }
  if (cfg_.brute_check && block.worlds.members() <= 12) {
    // Prop. 3: π > 0 iff no coherent price fits inside every [bid, ask].
    const bool arb = ev.pi > 1e-6;
    if (arb == coherent_price_exists(block.worlds, prices)) ++stats_.brute_mismatch;
  }
  ev.eval_ns = mono_ns() - t0;

  if (ev.pi <= cfg_.open_eps) return close("pi <= 0");
  if (!win.open) {
    win.open = true;
    ++win.count;
    ++stats_.windows;
    win.opened_ns = now_ns;
    win.pi_open = ev.pi;
    ev.kind = EventKind::window_open;
  } else {
    ev.kind = EventKind::window_update;
  }
  ev.window_id = block.id + "#" + std::to_string(win.count);

  SizingInput in{&block.worlds, members, books, &ledger_, &ev.direction, now_ns / kNsPerSec};
  Sized sized = size_portfolio(in, cfg_.caps);
  if (sized.empty()) {
    ev.reason = "no size after caps and rounding";
    return ev;
  }
  const double edge = sized.profit - cfg_.act.drift_haircut_usd;
  if (edge < cfg_.act.min_edge_usd) {
    ev.reason = "edge below CMB_MIN_EDGE_USD";
  } else if (sized.roc < cfg_.act.min_roc) {
    ev.reason = "roc below CMB_MIN_ROC";
  } else if (sized.roc_week < cfg_.act.min_roc_week) {
    ev.reason = "roc/week below CMB_MIN_ROC_WEEK";
  } else {
    ++stats_.acts;
    ev.sized = std::move(sized);
    // The open (or update) carries the decision; the caller sees kind act.
    ev.reason = ev.kind == EventKind::window_open ? "open+act" : "act";
    ev.kind = EventKind::act;
    return ev;
  }
  ev.sized = std::move(sized);
  return ev;
}

std::vector<Event> Detector::evaluate(std::int64_t now_ns) {
  std::vector<Event> out;
  const auto dirty = std::move(dirty_);
  dirty_.clear();
  for (const std::size_t b : dirty) {
    Event ev = solve_block(b, now_ns);
    if (ev.kind != EventKind::skip) out.push_back(std::move(ev));
  }
  return out;
}

bool Detector::would_sweep(std::int64_t now_ns) const {
  for (std::size_t b = 0; b < blocks_.size(); ++b)
    if (windows_[b].open && !member_books_ok(blocks_[b], now_ns)) return true;
  return false;
}

std::vector<Event> Detector::sweep(std::int64_t now_ns) {
  std::vector<Event> out;
  for (std::size_t b = 0; b < blocks_.size(); ++b)
    if (windows_[b].open && !member_books_ok(blocks_[b], now_ns)) {
      windows_[b].open = false;
      windows_[b].input_hash = 0;
      Event ev;
      ev.kind = EventKind::window_close;
      ev.block_id = blocks_[b].id;
      ev.layer = blocks_[b].layer;
      ev.window_id = blocks_[b].id + "#" + std::to_string(windows_[b].count);
      ev.reason = "book invalid or stale";
      ev.at_ns = now_ns;
      out.push_back(std::move(ev));
    }
  return out;
}

}  // namespace cmb::detect
