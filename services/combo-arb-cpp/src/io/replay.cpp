#include "cmb/io/replay.hpp"

#include <algorithm>
#include <cmath>

#include "cmb/common/clock.hpp"
#include "cmb/model/catalog_load.hpp"
#include "cmb/rel/l1_groups.hpp"
#include "cmb/rel/l2_sports.hpp"
#include "cmb/rel/l3_parsers.hpp"
#include "cmb/rel/l4_cross.hpp"

namespace cmb::io {

using model::Side;

double LatencyStats::percentile_us(double q) const {
  if (samples.empty()) return 0;
  auto s = samples;
  std::sort(s.begin(), s.end());
  const auto k = static_cast<std::size_t>(std::min<double>(static_cast<double>(s.size() - 1),
                                                           std::floor(q * static_cast<double>(s.size()))));
  return static_cast<double>(s[k]) / 1000.0;
}
double LatencyStats::max_us() const {
  return samples.empty() ? 0 : static_cast<double>(*std::max_element(samples.begin(), samples.end())) / 1000.0;
}

detect::DetectorConfig detector_config(const Config& c) {
  detect::DetectorConfig d;
  d.master.max_legs = static_cast<int>(c.integer("CMB_MAX_LEGS", 5));
  d.master.milp_time_s = c.num("CMB_MILP_MS", 5) / 1000.0;
  d.act.min_edge_usd = c.num("CMB_MIN_EDGE_USD", 0.25);
  d.act.min_roc = c.num("CMB_MIN_ROC", 0.015);
  d.act.min_roc_week = c.num("CMB_MIN_ROC_WEEK", 0.0);
  d.act.drift_haircut_usd = c.num("CMB_DRIFT_HAIRCUT_USD", 0.0);
  d.caps.leg_usd = c.num("CMB_MAX_LEG_USD", 5);
  d.caps.portfolio_usd = c.num("CMB_MAX_PORTFOLIO_USD", 25);
  d.caps.capital_left_usd = c.num("CMB_MAX_OPEN_USD", 250);
  d.max_book_age_ns = c.integer("CMB_MAX_BOOK_AGE_MS", 30'000) * kNsPerMs;
  d.brute_check = c.flag("CMB_BRUTE_CHECK", false);
  return d;
}

namespace {
bool venue_of(const json::Value& v, model::Venue& out) {
  const auto s = v.raw();
  if (s == "P") out = model::Venue::P;
  else if (s == "K") out = model::Venue::K;
  else return false;
  return true;
}
void levels(const json::Value& arr, std::vector<model::Level>& out) {
  for (const auto lvl : arr) out.push_back({model::px_key(lvl.at(0).number_or(0)), lvl.at(1).number_or(0)});
}
}  // namespace

bool parse_replay_event(const json::Value& r, ReplayEvent& e, std::string& error) {
  e = ReplayEvent{};
  e.type = r["type"].string();
  e.t = r["t"].integer_or(0);
  e.exch = r["exch"].integer_or(e.t);
  if (r["venue"].valid()) {
    if (!venue_of(r["venue"], e.id.venue)) {
      error = "bad venue";
      return false;
    }
    e.id.key = r["key"].string();
  }
  e.side = r["side"].string();
  e.px = r["px"].number_or(0);
  e.size = r["size"].number_or(0);
  e.value = r["value"].number_or(0);
  double x = 0;
  if (r["bid"].number(x)) e.bid = x;
  if (r["ask"].number(x)) e.ask = x;
  levels(r["bids"], e.bids);
  levels(r["asks"], e.asks);
  if (e.type.empty()) {
    error = "no type";
    return false;
  }
  return true;
}

bool Replay::run(std::istream& in, std::string& error) {
  std::string line;
  std::size_t n = 0;
  while (std::getline(in, line)) {
    ++n;
    if (line.empty()) continue;
    if (!step(line, error)) {
      error = "line " + std::to_string(n) + ": " + error;
      return false;
    }
  }
  finish();
  return true;
}

bool Replay::step(const std::string& line, std::string& error) {
  json::Document doc;
  if (!doc.parse(line)) {
    error = "bad json";
    return false;
  }
  const auto root = doc.root();
  const std::string type = root["type"].string();
  if (type == "gamma") {
    std::size_t skipped = 0;
    model::parse_gamma_page(root["data"], catalog_, skipped);
    return true;
  }
  if (type == "kalshi_events") {
    std::size_t skipped = 0;
    model::parse_kalshi_events_page(root["data"], root["fee_mults"], catalog_, skipped);
    return true;
  }
  if (type == "kalshi_event") {
    return model::parse_kalshi_event(root["data"], root["fee_mult"].number_or(0.07), catalog_, error);
  }
  if (type == "build") {
    build();
    return true;
  }
  ReplayEvent ev;
  if (!parse_replay_event(root, ev, error)) return false;
  // A new exchange timestamp: evaluate what the previous batch changed.
  if (pending_ && ev.exch != batch_exch_) evaluate();
  advance_to(ev.t);
  now_ = std::max(now_, ev.t);
  if (ev.type == "book" || ev.type == "level" || ev.type == "best") {
    apply_book(ev);
    batch_exch_ = ev.exch;
    pending_ = true;
    on_book(ev);
  } else if (ev.type == "trade") {
    on_trade(ev);
  } else if (ev.type == "resolve") {
    if (pending_) evaluate();
    on_resolve(ev);
  } else {
    error = "unknown type " + ev.type;
    return false;
  }
  return true;
}

void Replay::finish() {
  if (pending_) evaluate();
  advance_to(now_ + 3600 * kNsPerSec);  // orders still in flight match on the last book
  for (const auto& e : detector_.sweep(now_ + detector_.config().max_book_age_ns + 1)) on_event(e);
  if (journal_) journal_->flush(true);
}

void Replay::build() {
  model::dedupe_latest(catalog_);
  std::vector<rel::Block> blocks = rel::build_l1(catalog_, {});
  for (auto& b : rel::build_l2(catalog_)) blocks.push_back(std::move(b));
  for (auto& b : rel::build_l3a(catalog_)) blocks.push_back(std::move(b));
  for (auto& b : rel::build_l4(catalog_, aliases_)) blocks.push_back(std::move(b));
  detector_.add_contracts(catalog_);
  if (journal_) {
    for (const auto& b : blocks) {
      Record r(now_, "catalog_block");
      r.tags(rel::layer_name(b.layer), "", "", "", "")
          .str("block", b.id)
          .integer("members", static_cast<std::int64_t>(b.members.size()))
          .integer("worlds", static_cast<std::int64_t>(b.worlds.size()))
          .integer("relations", static_cast<std::int64_t>(b.relations.size()));
      std::string notes = "[";
      for (std::size_t i = 0; i < b.notes.size(); ++i) {
        if (i) notes += ',';
        json::append_string(notes, b.notes[i]);
      }
      r.raw("notes", notes + "]");
      journal_->write(r, now_);
    }
  }
  detector_.add_blocks(std::move(blocks));
  Record r(now_, "catalog_build");
  r.tags("", "", "", "", "")
      .integer("contracts", static_cast<std::int64_t>(catalog_.size()))
      .integer("blocks", static_cast<std::int64_t>(detector_.blocks().size()))
      .integer("skipped_blocks", static_cast<std::int64_t>(detector_.stats().skipped_blocks));
  if (journal_) journal_->write(r, now_);
}

void Replay::apply_book(const ReplayEvent& ev) {
  auto& book = detector_.book(ev.id);
  const auto* c = detector_.contract(ev.id);
  const std::string token = c ? detect::ledger_token(*c) : ev.id.str();
  std::vector<model::Ledger*> ledgers{&detector_.ledger()};
  ledgers.insert(ledgers.end(), extra_ledgers_.begin(), extra_ledgers_.end());
  auto display = [&](Side s, int key, double size) {
    for (auto* l : ledgers) l->on_display(token, s, key, size);
  };
  bool best_changed = true;
  if (ev.type == "book") {
    // Levels that vanish count as displayed 0 for the ledger.
    for (const Side s : {Side::bid, Side::ask})
      for (const auto& l : book.levels(s)) display(s, l.key, 0);
    book.begin_snapshot(ev.exch, ev.t);
    for (const auto& l : ev.bids) {
      book.set(Side::bid, l.key, l.size, ev.exch, ev.t);
      display(Side::bid, l.key, l.size);
    }
    for (const auto& l : ev.asks) {
      book.set(Side::ask, l.key, l.size, ev.exch, ev.t);
      display(Side::ask, l.key, l.size);
    }
  } else if (ev.type == "level") {
    const Side s = ev.side == "bid" ? Side::bid : Side::ask;
    const auto& lv = book.levels(s);
    const int best_before = lv.empty() ? -1 : lv.front().key;
    book.set(s, model::px_key(ev.px), ev.size, ev.exch, ev.t);
    display(s, model::px_key(ev.px), ev.size);
    const int best_after = lv.empty() ? -1 : lv.front().key;
    best_changed = best_before != best_after || model::px_key(ev.px) == best_after;
  } else {  // best: venue-reported best quotes
    if (book.check_reported(ev.bid, ev.ask))
      ++book_agree;
    else
      ++book_disagree;
  }
  detector_.touch(ev.id, best_changed);
}

void Replay::evaluate() {
  pending_ = false;
  for (const auto& e : detector_.evaluate(now_)) {
    if (e.eval_ns > 0) latency_.samples.push_back(e.eval_ns);
    on_event(e);
  }
}

void Replay::on_event(const detect::Event& ev) { journal_event(ev, "paper", "none", ""); }

void Replay::journal_event(const detect::Event& ev, std::string_view mode, std::string_view fill_model,
                           std::string_view portfolio_id) {
  if (!journal_) return;
  const char* name = "window_update";
  switch (ev.kind) {
    case detect::EventKind::window_open: name = "window_open"; break;
    case detect::EventKind::window_close: name = "window_close"; break;
    case detect::EventKind::act: name = "window_act"; break;
    default: break;
  }
  // Updates are summaries: at most one per window per second.
  if (ev.kind == detect::EventKind::window_update) {
    auto& last = last_update_journaled_[ev.window_id];
    if (ev.at_ns - last < kNsPerSec) return;
    last = ev.at_ns;
  }
  Record r(ev.at_ns, name);
  r.tags(rel::layer_name(ev.layer), mode, fill_model, ev.window_id, portfolio_id).str("block", ev.block_id);
  if (ev.kind != detect::EventKind::window_close) r.num("pi", ev.pi).integer("legs", ev.direction.legs);
  if (!ev.reason.empty()) r.str("reason", ev.reason);
  if (!ev.sized.empty()) {
    std::string legs = "[";
    for (std::size_t i = 0; i < ev.sized.legs.size(); ++i) {
      const auto& l = ev.sized.legs[i];
      if (i) legs += ',';
      legs += "{\"id\":";
      json::append_string(legs, l.id.str());
      legs += ",\"dir\":\"" + std::string(l.dir == detect::Dir::buy ? "buy" : "sell") + "\",\"qty\":" + fmt(l.qty) +
              ",\"limit\":" + fmt(l.limit_px) + ",\"avg\":" + fmt(l.avg_px) + ",\"fees\":" + fmt(l.fees) + "}";
    }
    r.raw("sized", legs + "]")
        .num("profit", ev.sized.profit)
        .num("capital", ev.sized.capital)
        .num("roc", ev.sized.roc)
        .num("lock_days", ev.sized.lock_days);
  }
  journal_->write(r, ev.at_ns);
}

}  // namespace cmb::io
