#include "cmb/exec/paper_replay.hpp"

#include <cmath>
#include <stdexcept>

namespace cmb::exec {

namespace {
Modes modes_or_throw(const Config& c) {
  Modes m;
  std::string error;
  if (!load_modes(c, m, error)) throw std::runtime_error(error);
  return m;
}
}  // namespace

PaperReplay::PaperReplay(const Config& c, io::Journal* journal)
    : io::Replay(io::detector_config(c), journal),
      modes_(modes_or_throw(c)),
      kill_(c.str("CMB_STATE_DIR", "")),
      risk_(risk::load_limits(c), &kill_) {
  // How Kalshi "fair price" cancellation worlds are modelled (worlds.hpp); the
  // journal's catalog_build line records it.
  rel::set_fair_price_coherent(c.str("CMB_KALSHI_FAIR_PRICE", "free") == "coherent");
  const PaperConfig pc = load_paper_config(c);
  sims_[0] = std::make_unique<PaperSim>(FillModel::instant, pc, detector_, &instant_ledger_, journal, nullptr);
  sims_[1] = std::make_unique<PaperSim>(FillModel::delayed, pc, detector_, &detector_.ledger(), journal, &risk_);
  sims_[2] = std::make_unique<PaperSim>(FillModel::delayed50, pc, detector_, &half_ledger_, journal, nullptr);
  extra_ledgers_ = {&instant_ledger_, &half_ledger_};
}

void PaperReplay::on_event(const detect::Event& ev) {
  journal_event(ev, "paper", "none", "");
  if (ev.kind != detect::EventKind::act || ev.sized.empty()) return;
  const auto& legs = ev.sized.legs;
  const model::Venue venue = legs.front().id.venue;
  auto breach = [&](const std::string& why) {
    ++breaches_;
    ++breach_by_reason_[why];
    if (!journal_) return;
    io::Record r(ev.at_ns, "risk_breach");
    r.tags(rel::layer_name(ev.layer), "paper", "", ev.window_id, "").str("reason", why).num("capital", ev.sized.capital);
    journal_->write(r, ev.at_ns);
  };
  // One portfolio per window at a time: no second take on depth we are
  // already waiting to fill against.
  if (sims_[1]->busy(ev.window_id)) {
    ++in_flight_skips_;
    return;
  }
  bool cross = false;
  for (const auto& l : legs) cross = cross || l.id.venue != venue;
  if (cross) {
    if (!remote_) return breach("cross_venue_without_link");
    // A stale peer snapshot means the link is down: no new cross-venue entries (§9.4).
    if (!exposure_.cross_venue_allowed(ev.at_ns)) return breach("link_down");
  }
  if (modes_.of(ev.layer, venue) != Mode::paper) return breach("mode");
  const risk::Verdict v = risk_.check(ev.layer, venue, ev.sized.capital, ev.sized.lock_days, ev.at_ns);
  if (v != risk::Verdict::ok) return breach(risk::verdict_name(v));

  // Rebuilt after every catalog rebuild (the block list is replaced then).
  if (block_index_.size() != detector_.blocks().size() || !block_index_.count(ev.block_id)) {
    block_index_.clear();
    for (std::size_t i = 0; i < detector_.blocks().size(); ++i) block_index_[detector_.blocks()[i].id] = i;
  }
  const auto bit = block_index_.find(ev.block_id);
  if (bit == block_index_.end()) return;
  const auto& block = detector_.blocks()[bit->second];
  std::vector<const model::Contract*> members;
  for (const auto& m : block.members) members.push_back(detector_.contract(m));

  LegSet set;
  set.portfolio_id = ev.window_id + "/p" + std::to_string(++portfolio_seq_);
  set.window_id = ev.window_id;
  set.layer = ev.layer;
  set.decided_ns = ev.at_ns;
  set.legs = legs;
  set.guaranteed = ev.sized.profit;
  set.capital = ev.sized.capital;
  set.lock_days = ev.sized.lock_days;
  risk_.on_open(ev.layer, venue, set.capital, set.lock_days, ev.at_ns);
  for (auto& sim : sims_) sim->submit(set, block.worlds, members, ev.at_ns);
}

void PaperReplay::on_trade(const io::ReplayEvent& ev) {
  const Trade t{ev.t, ev.px, ev.size, ev.side == "buy"};
  for (auto& sim : sims_) sim->on_trade(ev.id, t);
}

void PaperReplay::on_resolve(const io::ReplayEvent& ev) {
  for (auto& sim : sims_) sim->on_resolve(ev.id, ev.value, ev.t);
}

void PaperReplay::enable_remote(model::Venue local, std::function<void(const RemoteLeg&)> send) {
  remote_ = true;
  sims_[1]->enable_remote(local, std::move(send));
}

void PaperReplay::on_remote_mode(model::Venue local) {
  // Replay of a recording made with the link: results come from the file.
  if (!remote_) enable_remote(local, [](const RemoteLeg&) {});
}

void PaperReplay::on_peer_snapshot(const io::ReplayEvent& ev) {
  risk::ExposureSnapshot snap;
  snap.at_ns = ev.t;
  snap.open_usd[0] = ev.value;
  exposure_.set_remote(snap);
}

void PaperReplay::on_leg_result(const io::ReplayEvent& ev) {
  sims_[1]->on_remote_result(ev.ticket, ev.size, ev.notional, ev.fees, ev.t);
}

bool PaperReplay::due(std::int64_t t) const {
  for (const auto& sim : sims_)
    if (sim->next_due() < t) return true;
  return false;
}

void PaperReplay::advance_to(std::int64_t t) {
  for (auto& sim : sims_) sim->advance(t);
}

std::string PaperReplay::summary_json() const {
  const auto& st = detector_.stats();
  std::string out = "{\"windows\":" + std::to_string(st.windows) + ",\"acts\":" + std::to_string(st.acts) +
                    ",\"breaches\":" + std::to_string(breaches_) + ",\"in_flight_skips\":" +
                    std::to_string(in_flight_skips_) + ",\"kill\":" + (kill_.active() ? "true" : "false") +
                    ",\"eval_us_p99\":" + io::fmt(latency().percentile_us(0.99)) + ",\"models\":{";
  for (int m = 0; m < 3; ++m) {
    if (m) out += ',';
    out += "\"" + std::string(fill_model_name(static_cast<FillModel>(m))) + "\":{";
    bool first = true;
    for (int l = 0; l < rel::kLayers; ++l) {
      const auto& s = sims_[m]->stats(static_cast<rel::Layer>(l));
      if (s.portfolios == 0) continue;
      if (!first) out += ',';
      first = false;
      double mean = 0, var = 0;
      const auto n = static_cast<double>(s.settled_pnl.size());
      for (const double x : s.settled_pnl) mean += x / n;
      for (const double x : s.settled_pnl) var += (x - mean) * (x - mean) / std::max(1.0, n - 1);
      const double t_stat = n > 1 && var > 0 ? mean / std::sqrt(var / n) : 0;
      out += "\"" + std::string(rel::layer_name(static_cast<rel::Layer>(l))) + "\":{\"portfolios\":" +
             std::to_string(s.portfolios) + ",\"full\":" + std::to_string(s.full) + ",\"partial\":" + std::to_string(s.partial) + ",\"broken\":" +
             std::to_string(s.broken) + ",\"held\":" + std::to_string(s.held) + ",\"unwound\":" +
             std::to_string(s.unwound) + ",\"settled\":" + std::to_string(s.settled) + ",\"pnl\":" + io::fmt(s.pnl) +
             ",\"guaranteed\":" + io::fmt(s.guaranteed) + ",\"t_unclustered\":" + io::fmt(t_stat) +
             ",\"tripwires\":" + std::to_string(s.tripwires) + ",\"fills\":" + std::to_string(s.fills) +
             ",\"suspect_fills\":" + std::to_string(s.suspect_fills) + ",\"direction_seen\":" +
             std::to_string(s.direction_seen) + "}";
    }
    out += "}";
  }
  return out + "}}";
}

}  // namespace cmb::exec
