#pragma once

#include <map>
#include <memory>
#include <string>

#include "cmb/common/config.hpp"
#include "cmb/exec/executor.hpp"
#include "cmb/exec/paper_sim.hpp"
#include "cmb/io/replay.hpp"
#include "cmb/risk/kill.hpp"
#include "cmb/risk/limits.hpp"

// Replay with the paper executor attached: every act passes the risk check,
// then goes to the three fill models (instant, delayed, delayed-50). Risk
// limits, the kill switch and the daily stops run on the delayed model, which
// is the gate metric (PLAN §11 G2).
namespace cmb::exec {

class PaperReplay final : public io::Replay {
 public:
  // Throws std::runtime_error if any CMB_MODE_* asks for live.
  PaperReplay(const Config& config, io::Journal* journal);

  [[nodiscard]] std::string summary_json() const;
  risk::Risk& risk() noexcept { return risk_; }
  risk::Kill& kill() noexcept { return kill_; }
  [[nodiscard]] const PaperSim& sim(FillModel m) const noexcept { return *sims_[static_cast<int>(m)]; }
  [[nodiscard]] std::uint64_t breaches() const noexcept { return breaches_; }

  // Cross-venue legs (L4) over the host link: the delayed model sends the
  // other venue's legs to `send` (live) or waits for recorded results (replay).
  void enable_remote(model::Venue local, std::function<void(const RemoteLeg&)> send);
  [[nodiscard]] bool remote_enabled() const noexcept { return remote_; }
  risk::Exposure& exposure() noexcept { return exposure_; }

 protected:
  void on_event(const detect::Event& ev) override;
  void on_trade(const io::ReplayEvent& ev) override;
  void on_resolve(const io::ReplayEvent& ev) override;
  void advance_to(std::int64_t t) override;
  void on_leg_result(const io::ReplayEvent& ev) override;
  void on_remote_mode(model::Venue local) override;
  void on_peer_snapshot(const io::ReplayEvent& ev) override;
  [[nodiscard]] bool due(std::int64_t t) const override;

 private:
  Modes modes_;
  risk::Kill kill_;
  risk::Risk risk_;
  model::Ledger instant_ledger_, half_ledger_;
  std::unique_ptr<PaperSim> sims_[3];
  std::map<std::string, std::size_t> block_index_;
  std::uint64_t portfolio_seq_ = 0, breaches_ = 0, in_flight_skips_ = 0;
  std::map<std::string, std::uint64_t> breach_by_reason_;
  bool remote_ = false;
  risk::Exposure exposure_;
};

}  // namespace cmb::exec
