#include <arpa/inet.h>
#include <netinet/in.h>
#include <sys/socket.h>
#include <unistd.h>

#include <atomic>
#include <filesystem>
#include <fstream>
#include <sstream>

#include "check.hpp"
#include "cmb/exec/leg_policy.hpp"
#include "cmb/exec/paper_replay.hpp"
#include "cmb/exec/paper_sim.hpp"
#include "cmb/io/status_http.hpp"
#include "cmb/risk/kill.hpp"
#include "cmb/risk/limits.hpp"

using namespace cmb;
using namespace cmb::exec;
using cmb::test::require;
using cmb::test::require_eq;
using cmb::test::require_near;
using detect::Dir;

namespace {
constexpr std::int64_t S = 1'000'000'000;
rel::WorldSet two_way() {
  rel::WorldSet w(2);
  w.add({1, 0});
  w.add({0, 1});
  w.normalize();
  return w;
}
std::string tmpdir(const std::string& name) {
  const auto p = std::filesystem::temp_directory_path() / name;
  std::filesystem::remove_all(p);
  std::filesystem::create_directories(p);
  return p.string();
}
std::string http(int port, const std::string& request) {
  const int fd = ::socket(AF_INET, SOCK_STREAM, 0);
  sockaddr_in a{};
  a.sin_family = AF_INET;
  a.sin_port = htons(static_cast<std::uint16_t>(port));
  a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
  if (::connect(fd, reinterpret_cast<sockaddr*>(&a), sizeof a) != 0) {
    ::close(fd);
    return "";
  }
  ::send(fd, request.data(), request.size(), 0);
  std::string out;
  char buf[1024];
  ssize_t n;
  while ((n = ::recv(fd, buf, sizeof buf, 0)) > 0) out.append(buf, static_cast<std::size_t>(n));
  ::close(fd);
  return out;
}
std::string replay_fixture(const std::string& text, Config cfg, std::string* summary = nullptr,
                           bool* killed = nullptr) {
  const std::string path = tmpdir("cmb-exec-replay") + "/j.jsonl";
  io::Journal journal;
  std::string error;
  require(journal.open_file(path, error), error);
  PaperReplay replay(cfg, &journal);
  std::istringstream in(text);
  require(replay.run(in, error), error);
  if (summary) *summary = replay.summary_json();
  if (killed) *killed = replay.kill().active();
  journal.flush(true);
  std::ifstream f(path);
  std::stringstream s;
  s << f.rdbuf();
  return s.str();
}
}  // namespace

CMB_TEST(modes_refuse_live) {
  Config c;
  Modes m;
  std::string error;
  require(load_modes(c, m, error), "all paper by default");
  require(m.of(rel::Layer::L2, model::Venue::K) == Mode::paper, "paper");
  c.set("CMB_MODE_L1_K", "live");
  require(!load_modes(c, m, error) && error.find("CMB_MODE_L1_K") != std::string::npos, "live refused");
  bool threw = false;
  try {
    PaperReplay r(c, nullptr);
  } catch (const std::runtime_error&) {
    threw = true;
  }
  require(threw, "PaperReplay refuses a live mode");
}

CMB_TEST(leg_policy_split_and_residual) {
  // Sell both of a 2-way partition, 10 each at 0.55 / 0.50; only 6 of leg 1 filled.
  std::vector<LegState> legs = {{0, Dir::sell, 10, 6, 6 * 0.55, 0.55, 0.01}, {1, Dir::sell, 10, 10, 5.0, 0.50, 0.01}};
  const Split s = split(legs);
  require_near(s.hedged, 0.6, 1e-12, "hedged fraction");
  require(s.broken(), "broken");
  require_near(s.residual[1], 4, 1e-12, "4 of leg 2 uncovered");
  // Residual: short 4 of member 1 for 4 × 0.50 = 2.00; worst world pays 4.
  require_near(residual_worst(two_way(), legs, s), 2.0 - 4.0, 1e-12, "worst −2");
  LegPolicyConfig cfg;
  cfg.hold_ok = true;
  cfg.residual_hold_usd = 1.0;
  require(decide_residual(-2.0, cfg) == ResidualAction::unwind, "over the hold limit");
  require(decide_residual(-0.5, cfg) == ResidualAction::hold, "under it, holding allowed");
  cfg.hold_ok = false;
  require(decide_residual(-0.5, cfg) == ResidualAction::unwind, "holding not allowed");
  require(decide_residual(0.1, cfg) == ResidualAction::hold, "a residual that can't lose is kept");
  // Unwind: buy back 4 at ≤ 0.50 + 2.00/4 → 1.00 capped at 0.99.
  const auto u = unwind_orders(legs, s, cfg);
  require(u.size() == 1 && u[0].dir == Dir::buy && u[0].qty == 4, "buy back the short");
  require_near(u[0].limit, 0.99, 1e-12, "limit from unwind_max_loss");
}

CMB_TEST(leg_policy_retry_keeps_breakeven) {
  // Guaranteed payoff of selling both is −10 (one pays); cash so far 6×0.55 + 10×0.50 = 8.3.
  // Retrying 4 of leg 1 at 0.55 − k·0.01 must keep 8.3 + 4·px − 10 ≥ 0 → px ≥ 0.425.
  std::vector<LegState> legs = {{0, Dir::sell, 10, 6, 3.3, 0.55, 0.01}, {1, Dir::sell, 10, 10, 5.0, 0.50, 0.01}};
  LegPolicyConfig cfg;
  cfg.retry_slippage_ticks = 3;
  auto r = retry_orders(two_way(), legs, cfg, nullptr, nullptr);
  require(r.size() == 1 && r[0].leg == 0 && r[0].qty == 4, "retry the missing 4");
  require_near(r[0].limit, 0.52, 1e-12, "3 ticks worse is still above breakeven");
  cfg.retry_slippage_ticks = 20;  // 0.35 would lose: stepped back to 0.43
  r = retry_orders(two_way(), legs, cfg, nullptr, nullptr);
  require_near(r.at(0).limit, 0.43, 1e-12, "largest slippage that keeps ≥ 0");
}

CMB_TEST(risk_limits) {
  risk::Kill kill;
  risk::Limits lim;
  risk::Risk r(lim, &kill);
  const std::int64_t t = 100 * S;
  using V = risk::Verdict;
  require(r.check(rel::Layer::L1, model::Venue::P, 20, 1, t) == V::ok, "ok");
  require(r.check(rel::Layer::L1, model::Venue::P, 26, 1, t) == V::portfolio_cap, "portfolio cap $25");
  for (int i = 0; i < 4; ++i) r.on_open(rel::Layer::L1, model::Venue::P, 25, 1, t);
  require(r.check(rel::Layer::L1, model::Venue::P, 1, 1, t) == V::layer_cap, "L1 at $100");
  require(r.check(rel::Layer::L2, model::Venue::P, 1, 1, t) == V::ok, "L2 separate");
  require(r.check(rel::Layer::L1, model::Venue::K, 1, 1, t) == V::ok, "venues separate");
  r.on_release(rel::Layer::L1, model::Venue::P, 100, 1);
  require(r.check(rel::Layer::L2, model::Venue::P, 25, 60, t) == V::ok, "long lock ok under 20%");
  r.on_open(rel::Layer::L2, model::Venue::P, 25, 60, t);
  r.on_open(rel::Layer::L2, model::Venue::P, 25, 60, t);
  require(r.check(rel::Layer::L2, model::Venue::P, 1, 60, t) == V::long_lock, "long-lock budget $50");
  r.on_realized(rel::Layer::L3a, model::Venue::P, -25, t);
  require(r.check(rel::Layer::L3a, model::Venue::P, 1, 1, t) == V::layer_paused, "$25 pauses the layer");
  require(!kill.active(), "not killed yet");
  r.on_realized(rel::Layer::L2, model::Venue::P, -25, t);
  require(kill.active() && r.check(rel::Layer::L2, model::Venue::P, 1, 1, t) == V::killed, "$50 kills");
  // Next UTC day: losses and pauses reset (the kill does not).
  require(r.check(rel::Layer::L3a, model::Venue::P, 1, 1, t + 86400 * S) == V::killed, "kill persists");
}

CMB_TEST(risk_rate_and_unwinds) {
  risk::Kill kill;
  risk::Risk r(risk::Limits{}, &kill);
  for (int i = 0; i < 30; ++i) r.on_open(rel::Layer::L1, model::Venue::K, 0.1, 1, S + i);
  require(r.check(rel::Layer::L1, model::Venue::K, 0.1, 1, 2 * S) == risk::Verdict::rate, "30 per minute");
  require(r.check(rel::Layer::L1, model::Venue::K, 0.1, 1, 62 * S) == risk::Verdict::ok, "a minute later");
  r.on_bad_unwind(0);
  r.on_bad_unwind(3000 * S);
  r.on_bad_unwind(3601 * S);  // the first has aged out
  require(!kill.active(), "2 within the hour");
  r.on_bad_unwind(3700 * S);
  require(kill.active(), "3 within an hour kill");
  risk::Kill k2;
  risk::Risk r2(risk::Limits{}, &k2);
  r2.on_residual(11);
  require(r2.check(rel::Layer::L1, model::Venue::P, 1, 1, S) == risk::Verdict::residual_cap, "residual $10");
}

CMB_TEST(kill_persists_across_restart) {
  const std::string dir = tmpdir("cmb-kill-test");
  {
    risk::Kill k(dir);
    require(!k.active(), "fresh");
    k.engage("test reason");
    k.engage("second reason ignored");
  }
  risk::Kill again(dir);
  require(again.active(), "survives a restart");
  require_eq(again.reason(), std::string("test reason"), "first reason kept");
  again.clear_by_hand();
  require(!risk::Kill(dir).active(), "cleared by hand");
}

CMB_TEST(paper_sim_timing_and_depth) {
  model::Contract a, b;
  a.id = {model::Venue::P, "a"};
  b.id = {model::Venue::P, "b"};
  a.seconds_delay = 1;  // 1 s hold
  b.seconds_delay = 1;
  a.min_size = b.min_size = 1;
  detect::Detector d;
  d.add_contracts({a, b});
  for (const auto* c : {&a, &b}) {
    auto& bk = d.book(c->id);
    bk.begin_snapshot(S, S);
    bk.set(model::Side::bid, model::px_key(0.55), 10, S, S);
  }
  LegSet set;
  set.portfolio_id = "p1";
  set.window_id = "w1";
  set.layer = rel::Layer::L1;
  detect::Leg l1, l2;
  l1.member = 0;
  l1.id = a.id;
  l1.token = a.id.str();
  l1.dir = Dir::sell;
  l1.qty = 10;
  l1.limit_px = 0.55;
  l2 = l1;
  l2.member = 1;
  l2.id = b.id;
  l2.token = b.id.str();
  set.legs = {l1, l2};
  PaperConfig pc;
  model::Ledger ledger, half;
  PaperSim delayed(FillModel::delayed, pc, d, &ledger, nullptr, nullptr);
  PaperSim d50(FillModel::delayed50, pc, d, &half, nullptr, nullptr);
  PaperSim instant(FillModel::instant, pc, d, nullptr, nullptr, nullptr);
  const auto w = two_way();
  delayed.submit(set, w, {&a, &b}, 2 * S);
  d50.submit(set, w, {&a, &b}, 2 * S);
  instant.submit(set, w, {&a, &b}, 2 * S);
  require_eq(instant.stats(rel::Layer::L1).full, std::uint64_t{1}, "instant fills at t0");
  delayed.advance(2 * S + 1'004'000'000);
  require_eq(delayed.pending_orders(), std::size_t{2}, "not before t0 + 5 ms + 1 s");
  delayed.advance(2 * S + 1'006'000'000);
  require_eq(delayed.stats(rel::Layer::L1).full, std::uint64_t{1}, "both legs at t_m");
  require_near(ledger.available(a.id.str(), model::Side::bid, model::px_key(0.55), 10), 0, 1e-12, "ledger consumed");
  d50.finish(20 * S);
  // Half of 10 shown → 5 + 5; the retry sees half of the 5 left → 2 + 2. Even, so hedged at 7/10.
  require_eq(d50.stats(rel::Layer::L1).broken, std::uint64_t{0}, "evenly short is not broken");
  require_eq(d50.stats(rel::Layer::L1).partial, std::uint64_t{1}, "partial, after one retry");
  require_eq(d50.stats(rel::Layer::L1).full, std::uint64_t{0}, "not full");
  // Settle: member a wins → shorts pay 10; cash 0.55 × 20.
  delayed.on_resolve(a.id, 1, 30 * S);
  delayed.on_resolve(b.id, 0, 30 * S);
  require_near(delayed.stats(rel::Layer::L1).pnl, 11 - 10, 1e-9, "pnl");
  require_eq(delayed.stats(rel::Layer::L1).tripwires, std::uint64_t{0}, "no tripwire");
}

CMB_TEST(paper_replay_end_to_end) {
  std::string summary;
  bool killed = true;
  const std::string text = cmb::test::read_fixture("replay_small.jsonl");
  const std::string j1 = replay_fixture(text, Config{}, &summary, &killed);
  require(!killed, "no kill");
  // The L2 window closed during the 1 s hold: delayed broke a leg and unwound,
  // instant kept the full guarantee. That gap is what the gate measures.
  require(summary.find("\"delayed\":{\"L1\":{\"portfolios\":1,\"full\":1,\"partial\":0") != std::string::npos, "L1 delayed full");
  require(summary.find("\"L2\":{\"portfolios\":1,\"full\":0,\"partial\":0,\"broken\":1,\"held\":0,\"unwound\":1") != std::string::npos,
          "L2 delayed broken and unwound");
  require(summary.find("\"instant\":{\"L1\":{\"portfolios\":1,\"full\":1,\"partial\":0,\"broken\":0") != std::string::npos,
          "instant full");
  // Every record carries the common tags.
  std::istringstream lines(j1);
  std::string line;
  int records = 0;
  while (std::getline(lines, line)) {
    ++records;
    for (const char* tag : {"\"layer\":", "\"mode\":", "\"fill_model\":", "\"window_id\":", "\"portfolio_id\":"})
      require(line.find(tag) != std::string::npos, std::string("tag missing: ") + tag + " in " + line);
  }
  require(records > 20, "journal has the execution trail");
  require(j1.find("\"ev\":\"leg_broken\"") != std::string::npos && j1.find("\"ev\":\"settle\"") != std::string::npos,
          "broken legs and settlements journaled");
  const std::string j2 = replay_fixture(text, Config{});
  require(j1 == j2, "paper replay deterministic");
}

// PLAN §13 M6: a false relation injected in replay trips the wire. The award
// group is "exactly one", but both g0 and g1 resolve YES here.
CMB_TEST(tripwire_on_false_relation) {
  std::string text = cmb::test::read_fixture("replay_small.jsonl");
  const std::string from = "\"key\":\"g1\",\"value\":0";
  const auto at = text.find(from);
  require(at != std::string::npos, "fixture has g1's resolution");
  text.replace(at, from.size(), "\"key\":\"g1\",\"value\":1");
  std::string summary;
  bool killed = false;
  const std::string j = replay_fixture(text, Config{}, &summary, &killed);
  require(j.find("\"tripwire\":true") != std::string::npos, "settle flags the tripwire");
  require(killed, "tripwire kills");
  require(summary.find("\"tripwires\":1") != std::string::npos, "counted");
}

CMB_TEST(kill_blocks_new_entries_in_replay) {
  const std::string dir = tmpdir("cmb-kill-replay");
  {
    risk::Kill k(dir);
    k.engage("set by test before start");
  }
  Config c;
  c.set("CMB_STATE_DIR", dir);
  std::string summary;
  const std::string j = replay_fixture(cmb::test::read_fixture("replay_small.jsonl"), c, &summary);
  require(j.find("\"ev\":\"risk_breach\"") != std::string::npos && j.find("\"reason\":\"killed\"") != std::string::npos,
          "acts refused while killed");
  require(j.find("\"ev\":\"exec_submit\"") == std::string::npos, "nothing submitted");
  require(j.find("\"ev\":\"window_act\"") != std::string::npos, "detection keeps running");
}

CMB_TEST(status_server_loopback) {
  io::StatusServer server;
  std::atomic<int> kills{0};
  const int port = server.start(0, [&](const std::string&) { ++kills; });
  require(port > 0, "bound");
  server.publish("{\"ok\":1}");
  const std::string r = http(port, "GET /status HTTP/1.1\r\nHost: x\r\n\r\n");
  require(r.find("200 OK") != std::string::npos && r.find("{\"ok\":1}") != std::string::npos, "status JSON");
  require(http(port, "GET /nope HTTP/1.1\r\n\r\n").find("404") != std::string::npos, "404");
  require(http(port, "POST /kill HTTP/1.1\r\n\r\n").find("\"kill\":true") != std::string::npos && kills == 1, "kill");
  server.stop();
}

// A disagreement invalidates the book once and queues one re-snapshot; checks
// against the invalid book are not counted until a new snapshot arrives.
CMB_TEST(book_disagreement_queues_one_resnapshot) {
  Config cfg;
  PaperReplay r(cfg, nullptr);
  model::Contract c;
  c.id = {model::Venue::P, "m"};
  c.yes_token = "y";
  r.add_catalog({c});
  std::string error;
  io::ReplayEvent book;
  book.type = "book";
  book.t = book.exch = 1'000;
  book.id = c.id;
  book.bids = {{model::px_key(0.40), 10}};
  book.asks = {{model::px_key(0.60), 10}};
  require(r.apply(book, error), error);
  io::ReplayEvent best;
  best.type = "best";
  best.t = best.exch = 2'000;
  best.id = c.id;
  best.bid = 0.40;
  best.ask = 0.60;
  require(r.apply(best, error), error);
  require(r.book_agree == 1 && r.resnap.empty(), "agreement");
  best.ask = 0.59;
  require(r.apply(best, error), error);
  require(r.apply(best, error), error);
  require(r.apply(best, error), error);
  require_eq(r.book_disagree, std::uint64_t{1}, "one disagreement");
  require_eq(r.book_unchecked, std::uint64_t{2}, "later checks on the invalid book not counted");
  require_eq(r.resnap.size(), std::size_t{1}, "one re-snapshot queued");
  require(r.apply(book, error), error);  // the fresh snapshot
  best.ask = 0.60;
  require(r.apply(best, error), error);
  require_eq(r.book_agree, std::uint64_t{2}, "checked again after the snapshot");
}

// Our book holds a better level than the venue's reported best (a level the
// venue no longer counts): it is trimmed and the book stays valid.
CMB_TEST(book_stale_better_level_is_trimmed) {
  Config cfg;
  PaperReplay r(cfg, nullptr);
  model::Contract c;
  c.id = {model::Venue::P, "m"};
  c.yes_token = "y";
  r.add_catalog({c});
  std::string error;
  io::ReplayEvent book;
  book.type = "book";
  book.t = book.exch = 1'000;
  book.id = c.id;
  book.bids = {{model::px_key(0.40), 10}};
  book.asks = {{model::px_key(0.58), 5}, {model::px_key(0.60), 10}};
  require(r.apply(book, error), error);
  io::ReplayEvent best;
  best.type = "best";
  best.t = best.exch = 2'000;
  best.id = c.id;
  best.bid = 0.40;
  best.ask = 0.60;
  require(r.apply(best, error), error);
  require(r.book_repaired == 1 && r.book_disagree == 0 && r.resnap.empty(), "repaired, not invalidated");
  require(r.detector().book(c.id).has_snapshot(), "book still valid");
  require(r.detector().book(c.id).size_at(model::Side::ask, model::px_key(0.58)) == 0, "stale 0.58 ask dropped");
  require(r.apply(best, error), error);
  require_eq(r.book_agree, std::uint64_t{1}, "agrees after the trim");
}
