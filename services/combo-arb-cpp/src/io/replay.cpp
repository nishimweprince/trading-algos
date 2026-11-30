#include "cmb/io/replay.hpp"

#include <algorithm>
#include <cmath>

#include "cmb/common/clock.hpp"
#include "cmb/io/catalog_store.hpp"
#include "cmb/model/catalog_load.hpp"
#include "cmb/rel/l1_groups.hpp"
#include "cmb/rel/l2_sports.hpp"
#include "cmb/rel/l3_parsers.hpp"
#include "cmb/rel/l3_llm_load.hpp"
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
  e.ticket = static_cast<std::uint64_t>(r["ticket"].integer_or(0));
  e.notional = r["notional"].number_or(0);
  e.fees = r["fees"].number_or(0);
  if (e.type == "leg_result") e.size = r["filled"].number_or(0);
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
  if (type == "remote_legs") {
    on_remote_mode(root["local"].raw() == "K" ? model::Venue::K : model::Venue::P);
    return true;
  }
  if (type == "tick") {
    tick(root["t"].integer_or(0));
    return true;
  }
  if (type == "catalog_file") {
    if (root["reset"].boolean_or(false)) catalog_.clear();
    std::vector<model::Contract> cs;
    if (!load_catalog(root["path"].string(), cs, error)) return false;
    add_catalog(std::move(cs));
    return true;
  }
  ReplayEvent ev;
  if (!parse_replay_event(root, ev, error)) return false;
  return apply(ev, error);
}

bool Replay::apply(const ReplayEvent& ev, std::string& error) {
  // A new exchange timestamp: evaluate what the previous batch changed.
  if (pending_ && ev.exch != batch_exch_) evaluate();
  advance_to(ev.t);
  now_ = std::max(now_, ev.t);
  if (ev.type == "book" || ev.type == "level" || ev.type == "delta" || ev.type == "best") {
    apply_book(ev);
    batch_exch_ = ev.exch;
    pending_ = true;
    on_book(ev);
  } else if (ev.type == "trade") {
    on_trade(ev);
  } else if (ev.type == "resolve") {
    if (pending_) evaluate();
    on_resolve(ev);
  } else if (ev.type == "peer_snapshot") {
    on_peer_snapshot(ev);
  } else if (ev.type == "leg_result") {
    if (pending_) evaluate();
    on_leg_result(ev);
  } else {
    error = "unknown type " + ev.type;
    return false;
  }
  return true;
}

bool Replay::tick(std::int64_t now_ns) {
  const std::int64_t now = std::max(now_, now_ns);
  const bool work = pending_ || due(now) || detector_.would_sweep(now);
  if (!work) return false;
  now_ = now;
  if (pending_) evaluate();
  advance_to(now_);
  for (const auto& e : detector_.sweep(now_)) on_event(e);
  return true;
}

void Replay::add_catalog(std::vector<model::Contract> contracts) {
  for (auto& c : contracts) catalog_.push_back(std::move(c));
}

void Replay::finish() {
  if (pending_) evaluate();
  advance_to(now_ + 3600 * kNsPerSec);  // orders still in flight match on the last book
  for (const auto& e : detector_.sweep(now_ + detector_.config().max_book_age_ns + 1)) on_event(e);
  if (journal_) journal_->flush(true);
}

std::vector<rel::Block> Replay::build_blocks(std::vector<model::Contract>& contracts, const rel::TeamAliases& aliases,
                                            const std::string& layers, const std::string& l3b_file) {
  model::dedupe_latest(contracts);
  auto want = [&](rel::Layer l) {
    if (layers.empty()) return true;
    const std::string name(rel::layer_name(l));
    std::size_t at = 0;
    while (at <= layers.size()) {
      std::size_t end = layers.find(',', at);
      if (end == std::string::npos) end = layers.size();
      if (layers.substr(at, end - at) == name) return true;
      at = end + 1;
    }
    return false;
  };
  std::vector<rel::Block> blocks;
  if (want(rel::Layer::L1)) blocks = rel::build_l1(contracts, {});
  if (want(rel::Layer::L2))
    for (auto& b : rel::build_l2(contracts)) blocks.push_back(std::move(b));
  if (want(rel::Layer::L3a))
    for (auto& b : rel::build_l3a(contracts)) blocks.push_back(std::move(b));
  if (want(rel::Layer::L4))
    for (auto& b : rel::build_l4(contracts, aliases)) blocks.push_back(std::move(b));
  // L3b only when its layer is on and a relations file is configured (its own switch).
  if (!l3b_file.empty() && want(rel::Layer::L3b))
    for (auto& b : rel::build_l3b(l3b_file, contracts)) blocks.push_back(std::move(b));
  return blocks;
}

void Replay::build() {
  auto blocks = build_blocks(catalog_, aliases_, layers_, l3b_file_);
  install(std::move(catalog_), std::move(blocks));
}

void Replay::install(std::vector<model::Contract> contracts, std::vector<rel::Block> blocks) {
  catalog_ = std::move(contracts);
  detector_.clear_blocks();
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
      for (std::size_t i = 0; i < b.notes.size() && i < 8; ++i) {
        if (i) notes += ',';
        json::append_string(notes, b.notes[i]);
      }
      r.raw("notes", notes + "]");
      journal_->write(r, now_);
    }
  }
  const std::uint64_t skipped_before = detector_.stats().skipped_blocks;
  detector_.add_blocks(std::move(blocks));
  Record r(now_, "catalog_build");
  r.tags("", "", "", "", "")
      .integer("contracts", static_cast<std::int64_t>(catalog_.size()))
      .integer("blocks", static_cast<std::int64_t>(detector_.blocks().size()))
      .integer("skipped_blocks", static_cast<std::int64_t>(detector_.stats().skipped_blocks - skipped_before))
      .str("kalshi_fair_price", rel::fair_price_coherent() ? "coherent" : "free");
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
  } else if (ev.type == "level" || ev.type == "delta") {
    const Side s = ev.side == "bid" ? Side::bid : Side::ask;
    const auto& lv = book.levels(s);
    const int best_before = lv.empty() ? -1 : lv.front().key;
    const int key = model::px_key(ev.px);
    const double size = ev.type == "delta" ? book.size_at(s, key) + ev.size : ev.size;
    book.set(s, key, size, ev.exch, ev.t);
    display(s, key, size < 0 ? 0 : size);
    const int best_after = lv.empty() ? -1 : lv.front().key;
    best_changed = best_before != best_after || key == best_after;
  } else {  // best: venue-reported best quotes
    // A book already invalid has nothing to check: counting it would turn one
    // disagreement into a run of them until the next snapshot.
    if (!book.has_snapshot()) {
      ++book_unchecked;
    } else {
      std::vector<std::pair<Side, int>> dropped;
      switch (book.reconcile_reported(ev.bid, ev.ask, &dropped)) {
        case 0: ++book_agree; break;
        case 1:
          ++book_repaired;
          for (const auto& [s, key] : dropped) display(s, key, 0);
          break;
        default:
          ++book_disagree;
          if (resnap.size() < 100000) resnap.push_back(ev.id);  // the live app asks the venue for a fresh snapshot
      }
    }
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

namespace cmb::io {

std::string replay_line(const ReplayEvent& e) {
  std::string s = "{\"type\":";
  json::append_string(s, e.type);
  s += ",\"t\":" + std::to_string(e.t) + ",\"exch\":" + std::to_string(e.exch) + ",\"venue\":\"" +
       std::string(1, model::venue_char(e.id.venue)) + "\",\"key\":";
  json::append_string(s, e.id.key);
  if (e.type == "book") {
    auto lv = [&](const char* name, const std::vector<model::Level>& v) {
      s += std::string(",\"") + name + "\":[";
      for (std::size_t i = 0; i < v.size(); ++i) s += (i ? ",[" : "[") + fmt(v[i].px()) + "," + fmt(v[i].size) + "]";
      s += "]";
    };
    lv("bids", e.bids);
    lv("asks", e.asks);
  } else if (e.type == "level" || e.type == "delta" || e.type == "trade") {
    s += ",\"side\":";
    json::append_string(s, e.side);
    s += ",\"px\":" + fmt(e.px) + ",\"size\":" + fmt(e.size);
  } else if (e.type == "best") {
    if (e.bid) s += ",\"bid\":" + fmt(*e.bid);
    if (e.ask) s += ",\"ask\":" + fmt(*e.ask);
  } else if (e.type == "resolve" || e.type == "peer_snapshot") {
    s += ",\"value\":" + fmt(e.value);
  } else if (e.type == "leg_result") {
    s += ",\"ticket\":" + std::to_string(e.ticket) + ",\"filled\":" + fmt(e.size) + ",\"notional\":" + fmt(e.notional) +
         ",\"fees\":" + fmt(e.fees);
  }
  return s + "}";
}

}  // namespace cmb::io
