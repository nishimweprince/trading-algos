#include "cmb/app/live.hpp"

#include <spawn.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#include <algorithm>
#include <cmath>
#include <cstdio>
#include <filesystem>
#include <fstream>
#include <sstream>

#include "cmb/common/clock.hpp"
#include "cmb/common/log.hpp"
#include "cmb/common/net.hpp"
#include "cmb/io/catalog_store.hpp"
#include "cmb/venue/catalog_fetch.hpp"

extern char** environ;

namespace cmb::app {

namespace fs = std::filesystem;

struct LiveApp::Feed {
  enum class Kind : std::uint8_t { poly, kalshi };
  Kind kind = Kind::poly;
  std::shared_ptr<ws::Client> ws;
  std::vector<std::string> tokens;  // Polymarket: this socket's YES tokens (sorted)
  std::set<std::string> resnap;      // Polymarket: tokens waiting for a fresh snapshot
  std::vector<std::string> resub;    // unsubscribed last tick, subscribed again this one
  bool connected = false, connecting = false, initial_sent = false;
  int attempt = 0;
  std::int64_t last_ping_ns = 0;
};

namespace {
std::int64_t now_wall() { return SystemClock{}.now_ns(); }

std::int64_t mtime_of(const std::string& path) {
  struct stat st {};
  return ::stat(path.c_str(), &st) == 0 ? static_cast<std::int64_t>(st.st_mtime) : 0;
}
}  // namespace

LiveApp::LiveApp(Config config) : cfg_(std::move(config)) {
  venues_ = cfg_.str("CMB_VENUES", "P");
  layers_ = cfg_.str("CMB_LAYERS", "L1,L2");
  state_dir_ = cfg_.str("CMB_STATE_DIR", "/var/lib/cmb");
  catalog_dir_ = cfg_.str("CMB_CATALOG_DIR", state_dir_ + "/catalog");
}

LiveApp::~LiveApp() { shutdown(); }

void LiveApp::alert(const std::string& message) {
  // One per kind of message per 10 min (the alert script also rate-limits). The log line too:
  // housekeeping raises "feed gap" every second per dead feed (32,404 lines in 10 min, 2026-11-29).
  const std::string kind = message.substr(0, message.find(':'));
  const std::int64_t now = mono_ns();
  if (auto it = alert_last_.find(kind); it != alert_last_.end() && now - it->second < 600 * kNsPerSec) return;
  alert_last_[kind] = now;
  log::warn("ALERT " + message);
  const std::string cmd = cfg_.str("CMB_ALERT_CMD");
  if (cmd.empty()) return;
  // Fire and forget; the child is reaped in housekeeping.
  const std::string text = "[cmb " + venues_ + "] " + message;
  char* argv[] = {const_cast<char*>(cmd.c_str()), const_cast<char*>(text.c_str()), nullptr};
  pid_t pid = 0;
  if (posix_spawn(&pid, cmd.c_str(), nullptr, nullptr, argv, environ) != 0) log::warn("alert command failed: " + cmd);
}

bool LiveApp::start(std::string& error) {
  started_ns_ = now_wall();
  std::error_code ec;
  fs::create_directories(state_dir_, ec);
  engine_ = std::make_unique<exec::PaperReplay>(cfg_, &journal_);  // throws on a live mode
  engine_->set_layers(layers_);
  engine_->set_l3b_file(cfg_.str("CMB_L3B_FILE"));
  if (const auto aliases = cfg_.str("CMB_TEAM_ALIASES"); !aliases.empty()) {
    rel::TeamAliases al;
    if (!rel::load_team_aliases(aliases, al, error)) return false;
    engine_->set_team_aliases(std::move(al));
  }
  if (!journal_.open_daily(cfg_.str("CMB_JOURNAL_DIR", state_dir_ + "/journal"), "cmb-" + venues_, error)) {
    fs::create_directories(cfg_.str("CMB_JOURNAL_DIR", state_dir_ + "/journal"), ec);
    if (!journal_.open_daily(cfg_.str("CMB_JOURNAL_DIR", state_dir_ + "/journal"), "cmb-" + venues_, error)) return false;
  }
  const std::string rec = cfg_.str("CMB_RECORD_DIR", state_dir_ + "/recordings");
  io::RecorderLimits lim;
  lim.max_bytes = static_cast<std::uint64_t>(cfg_.integer("CMB_RECORD_MAX_GB", 40)) << 30;
  lim.max_age_s = cfg_.integer("CMB_RECORD_MAX_HOURS", 48) * 3600;
  if (!recorder_.open(rec, rec + "/keep", "rec-" + venues_, lim, error)) return false;
  // Kalshi key: required on the Kalshi host, optional for cmb-poly's mirror.
  if (venues_.find('K') != std::string::npos) {
    const std::string key_path = cfg_.str("KALSHI_PRIVATE_KEY_PATH");
    std::string pem;
    if (key_path.empty() || !io::read_file(key_path, pem) ||
        !kalshi_signer_.load_pem(cfg_.str("KALSHI_API_KEY_ID"), pem, error)) {
      if (venues_ == "K") {
        error = "Kalshi key: " + (error.empty() ? "KALSHI_PRIVATE_KEY_PATH unreadable" : error);
        return false;
      }
      log::warn("no Kalshi key: the Kalshi mirror is off");
      venues_ = "P";
    }
  }
  load_and_build(true);
  if (engine_->detector().blocks().empty()) log::warn("no blocks built (catalog empty?)");
  const int port = static_cast<int>(cfg_.integer("CMB_STATUS_PORT", 0));
  if (port > 0 && status_.start(port, [this](const std::string& why) {
        loop_.post([this, why] { engine_->kill().engage(why); });
      }) < 0) {
    error = "status port " + std::to_string(port) + " unavailable";
    return false;
  }
  resubscribe();
  loop_.every(10 * kNsPerMs, [this] { tick_at(now_wall()); });
  loop_.every(kNsPerSec, [this] { housekeeping(); });
  loop_.every(60 * kNsPerSec, [this] {
    check_clock();
    check_cpu();
    recorder_.prune(now_wall());
    prune_snapshots();
    load_and_build(false);  // reloads only if a catalog file changed
  });
  return true;
}

void LiveApp::load_and_build(bool initial) {
  std::vector<std::string> paths;
  if (venues_.find('P') != std::string::npos) paths.push_back(catalog_dir_ + "/current-poly.jsonl");
  if (venues_.find('K') != std::string::npos) paths.push_back(catalog_dir_ + "/current-kalshi.jsonl");
  bool changed = initial;
  for (const auto& p : paths) {
    const auto m = mtime_of(p);
    if (catalog_mtime_[p] != m) changed = true;
    catalog_mtime_[p] = m;
  }
  if (!changed || building_.exchange(true)) return;
  // A snapshot per build, hard-linked (catalog files are replaced by rename),
  // so every recording names the exact catalog it ran on.
  std::vector<std::string> snaps;
  const std::string stamp = std::to_string(now_wall() / kNsPerSec);
  for (const auto& p : paths) {
    const std::string snap = catalog_dir_ + "/snap-" + stamp + "-" + fs::path(p).stem().string() + ".jsonl";
    std::error_code ec;
    fs::create_hard_link(p, snap, ec);
    if (ec) fs::copy_file(p, snap, fs::copy_options::overwrite_existing, ec);
    if (!ec) snaps.push_back(snap);
  }
  snaps_in_use_.insert(snaps_in_use_.end(), snaps.begin(), snaps.end());
  auto job = [this, snaps] {
    std::vector<model::Contract> cs;
    std::string error;
    for (const auto& s : snaps)
      if (!io::load_catalog(s, cs, error)) log::warn(error);
    rel::TeamAliases al;
    if (const auto a = cfg_.str("CMB_TEAM_ALIASES"); !a.empty()) rel::load_team_aliases(a, al, error);
    auto blocks = io::Replay::build_blocks(cs, al, layers_, cfg_.str("CMB_L3B_FILE"));
    std::vector<std::string> header;
    for (std::size_t i = 0; i < snaps.size(); ++i) {
      std::string l = "{\"type\":\"catalog_file\",\"reset\":" + std::string(i == 0 ? "true" : "false") + ",\"path\":";
      json::append_string(l, snaps[i]);
      header.push_back(l + "}");
    }
    header.push_back("{\"type\":\"build\"}");
    auto shared = std::make_shared<std::tuple<std::vector<model::Contract>, std::vector<rel::Block>, std::vector<std::string>>>(
        std::move(cs), std::move(blocks), std::move(header));
    loop_.post([this, shared, snaps] {
      install(std::move(std::get<0>(*shared)), std::move(std::get<1>(*shared)), std::move(std::get<2>(*shared)));
      snaps_in_use_ = snaps;  // the build before this one is now only the recordings' to keep
      building_ = false;
    });
  };
  if (initial) {
    job();
    loop_.run_once(0);  // install now, before the feeds start
  } else {
    builder_.submit(job);
  }
}

void LiveApp::install(std::vector<model::Contract> contracts, std::vector<rel::Block> blocks,
                      std::vector<std::string> header) {
  // The recording gets the same lines a replay needs to rebuild identically.
  const std::int64_t now = now_wall();
  for (const auto& l : header) recorder_.write(l, now);
  recorder_.set_header(header);
  poly_parser_.set_universe(contracts);
  engine_->install(std::move(contracts), std::move(blocks));
  log::info("blocks installed: " + std::to_string(engine_->detector().blocks().size()));
  resubscribe();
}

void LiveApp::resubscribe() {
  // The universe: members of the installed blocks.
  std::set<std::string> tokens;
  std::set<std::string> tickers;
  for (const auto& b : engine_->detector().blocks())
    for (const auto& m : b.members) {
      const auto* c = engine_->detector().contract(m);
      if (!c) continue;
      if (m.venue == model::Venue::P && venues_.find('P') != std::string::npos && !c->yes_token.empty())
        tokens.insert(c->yes_token);
      if (m.venue == model::Venue::K && venues_.find('K') != std::string::npos) tickers.insert(m.key);
    }
  poly_tokens_.assign(tokens.begin(), tokens.end());
  kalshi_tickers_ = std::move(tickers);
  // Polymarket: 500 tokens a socket; diff each socket's set.
  std::vector<std::vector<std::string>> chunks;
  for (std::size_t i = 0; i < poly_tokens_.size(); i += venue::kPolyTokensPerSocket)
    chunks.emplace_back(poly_tokens_.begin() + static_cast<std::ptrdiff_t>(i),
                        poly_tokens_.begin() + static_cast<std::ptrdiff_t>(std::min(poly_tokens_.size(), i + venue::kPolyTokensPerSocket)));
  std::size_t poly_i = 0;
  for (std::size_t f = 0; f < feeds_.size(); ++f) {
    auto& feed = *feeds_[f];
    if (feed.kind != Feed::Kind::poly) continue;
    std::vector<std::string> want = poly_i < chunks.size() ? chunks[poly_i] : std::vector<std::string>{};
    ++poly_i;
    if (feed.connected && feed.ws) {
      std::vector<std::string> add, del;
      std::set_difference(want.begin(), want.end(), feed.tokens.begin(), feed.tokens.end(), std::back_inserter(add));
      std::set_difference(feed.tokens.begin(), feed.tokens.end(), want.begin(), want.end(), std::back_inserter(del));
      if (!add.empty()) feed.ws->send_text(venue::poly_subscribe(add, false));
      if (!del.empty()) feed.ws->send_text(venue::poly_unsubscribe(del));
    }
    feed.tokens = want;
  }
  for (; poly_i < chunks.size(); ++poly_i) {
    auto feed = std::make_unique<Feed>();
    feed->kind = Feed::Kind::poly;
    feed->tokens = chunks[poly_i];
    feeds_.push_back(std::move(feed));
    feed_status_.push_back({"poly-" + std::to_string(poly_i), false, 0, 0, 0, ""});
    connect(feeds_.size() - 1);
  }
  if (venues_.find('K') != std::string::npos && kalshi_signer_.loaded() && cfg_.flag("CMB_FEEDS", true)) {
    auto it = std::find_if(feeds_.begin(), feeds_.end(), [](const auto& f) { return f->kind == Feed::Kind::kalshi; });
    if (it == feeds_.end()) {
      auto feed = std::make_unique<Feed>();
      feed->kind = Feed::Kind::kalshi;
      feeds_.push_back(std::move(feed));
      feed_status_.push_back({"kalshi", false, 0, 0, 0, ""});
      connect(feeds_.size() - 1);
    } else if ((*it)->connected) {
      for (auto& m : kalshi_session_.sync(kalshi_tickers_)) (*it)->ws->send_text(m);
    }
  }
}

void LiveApp::connect(std::size_t index) {
  auto& feed = *feeds_[index];
  if (!cfg_.flag("CMB_FEEDS", true)) return;  // tests and dry runs inject frames instead
  if (feed.connecting || feed.connected) return;
  if (feed.kind == Feed::Kind::poly && feed.tokens.empty()) return;
  feed.connecting = true;
  const bool kalshi = feed.kind == Feed::Kind::kalshi;
  const std::string url_text = kalshi ? cfg_.str("KALSHI_WS_URL", "wss://api.elections.kalshi.com/trade-api/ws/v2")
                                      : cfg_.str("POLY_WS_URL", "wss://ws-subscriptions-clob.polymarket.com/ws/market");
  connector_.submit([this, index, kalshi, url_text] {
    auto ws = std::make_shared<ws::Client>();
    net::Url url;
    std::string error;
    bool ok = net::parse_url(url_text, url);
    if (ok) {
      std::string headers;
      if (kalshi) headers = kalshi_signer_.headers(now_wall() / kNsPerMs, "GET", url.path) + "\r\n";
      ok = ws->connect(url, headers, error);
    }
    loop_.post([this, index, ws, ok, error] {
      auto& f = *feeds_[index];
      f.connecting = false;
      auto& st = feed_status_[index];
      if (!ok) {
        st.last_error = error;
        ++f.attempt;
        loop_.after(backoff_ns(f.attempt), [this, index] { connect(index); });
        return;
      }
      f.ws = ws;
      f.connected = true;
      f.attempt = 0;
      st.connected = true;
      st.last_rx_ns = now_wall();
      loop_.add(ws->fd(), [this, index] { on_readable(index); }, [ws] { return ws->pending(); });
      if (f.kind == Feed::Kind::poly) {
        ws->send_text(venue::poly_subscribe(f.tokens, true));
      } else {
        kalshi_session_.reset();
        for (auto& m : kalshi_session_.sync(kalshi_tickers_)) ws->send_text(m);
        ws->send_text(kalshi_session_.lifecycle_subscribe());
      }
      log::info("feed up: " + st.name);
    });
  });
}

void LiveApp::drop(std::size_t index, const std::string& why) {
  auto& f = *feeds_[index];
  auto& st = feed_status_[index];
  if (f.ws) {
    loop_.remove(f.ws->fd());
    f.ws->close();
    f.ws.reset();
  }
  f.connected = false;
  f.resnap.clear();  // the reconnect subscribes every token with a fresh snapshot
  f.resub.clear();
  st.connected = false;
  st.last_error = why;
  ++st.reconnects;
  log::warn("feed down: " + st.name + ": " + why);
  // Its books are stale from now on: invalidate them (windows close on sweep).
  if (f.kind == Feed::Kind::poly) {
    std::set<std::string> mine(f.tokens.begin(), f.tokens.end());
    for (const auto& c : engine_->catalog())
      if (c.id.venue == model::Venue::P && mine.count(c.yes_token)) engine_->detector().book(c.id).invalidate();
  } else {
    for (const auto& t : kalshi_tickers_) engine_->detector().book({model::Venue::K, t}).invalidate();
  }
  ++f.attempt;
  loop_.after(backoff_ns(f.attempt), [this, index] { connect(index); });
}

void LiveApp::on_readable(std::size_t index) {
  auto& f = *feeds_[index];
  if (!f.ws) return;
  std::vector<io::ReplayEvent> events;
  bool gap = false;
  std::string why;
  const bool alive = f.ws->poll([&](std::string_view m) {
    const std::int64_t recv = now_wall();
    ++feed_status_[index].frames;
    feed_status_[index].last_rx_ns = recv;
    if (f.kind == Feed::Kind::poly) {
      poly_parser_.parse(m, recv, events);
    } else {
      json::Document doc;
      if (!doc.parse(m)) return;
      std::vector<std::string> send;
      const auto verdict = kalshi_session_.on_frame(doc.root(), send);
      for (auto& s : send) f.ws->send_text(s);
      if (verdict != venue::KalshiSession::Verdict::ok) {
        gap = true;
        why = kalshi_session_.last_error;
        return;
      }
      venue::parse_kalshi(doc.root(), recv, events);
    }
  });
  apply_events(events);
  if (gap) {
    drop(index, why);  // a seq gap: resubscribe from snapshots
    return;
  }
  if (!alive) drop(index, "closed");
  for (const auto& cond : poly_parser_.take_new_markets()) {
    (void)cond;
    // The in-process pull holds the whole catalog (~3 GB at 123k markets): off where
    // memory is short, and the timer's pulls pick listings up instead.
    if (!cfg_.flag("CMB_POLY_NEW_MARKET_PULL", true)) break;
    if (new_market_due_ns_ == 0) new_market_due_ns_ = mono_ns() + 30 * kNsPerSec;  // batch listings for 30 s
  }
}

void LiveApp::apply_events(std::vector<io::ReplayEvent>& events) {
  std::string error;
  for (const auto& e : events) {
    recorder_.write(io::replay_line(e), e.t);
    if (!engine_->apply(e, error)) log::warn(error);
  }
}

void LiveApp::inject_poly(std::string_view frame, std::int64_t recv_ns) {
  std::vector<io::ReplayEvent> events;
  poly_parser_.parse(frame, recv_ns, events);
  apply_events(events);
}

void LiveApp::inject_kalshi(std::string_view frame, std::int64_t recv_ns) {
  json::Document doc;
  if (!doc.parse(frame)) return;
  std::vector<io::ReplayEvent> events;
  venue::parse_kalshi(doc.root(), recv_ns, events);
  apply_events(events);
}

void LiveApp::apply_external(const io::ReplayEvent& ev) {
  std::vector<io::ReplayEvent> one{ev};
  apply_events(one);
}

void LiveApp::tick_at(std::int64_t now) {
  if (engine_->tick(now)) recorder_.write("{\"type\":\"tick\",\"t\":" + std::to_string(now) + "}", now);
}

void LiveApp::flush_outputs() {
  journal_.flush(true);
  recorder_.close();
}

// Books a disagreement invalidated stay empty until the venue sends a new "book",
// which on a quiet market may be hours. Unsubscribing and subscribing the token
// again makes the venue send one now. Rate-limited per socket. The two go a tick
// (1 s) apart: sent back to back, only ~25% of tokens got a new book (Hetzner
// 2026-11-30, 143 of 574), the rest stayed invalid.
void LiveApp::resnapshot() {
  for (const auto& id : engine_->resnap) {
    if (id.venue != model::Venue::P) continue;
    const auto* c = engine_->detector().contract(id);
    if (!c || c->yes_token.empty()) continue;
    for (auto& f : feeds_)
      if (f->kind == Feed::Kind::poly && std::binary_search(f->tokens.begin(), f->tokens.end(), c->yes_token)) {
        f->resnap.insert(c->yes_token);
        break;
      }
  }
  engine_->resnap.clear();
  const auto per_s = static_cast<std::size_t>(std::max<std::int64_t>(0, cfg_.integer("CMB_POLY_RESNAP_PER_S", 50)));
  for (auto& f : feeds_) {
    if (f->kind != Feed::Kind::poly || !f->connected || !f->ws) continue;
    if (!f->resub.empty()) {
      f->ws->send_text(venue::poly_subscribe(f->resub, false));
      resnaps_sent_ += f->resub.size();
      f->resub.clear();
    }
    if (f->resnap.empty()) continue;
    std::vector<std::string> batch;
    for (auto it = f->resnap.begin(); it != f->resnap.end() && batch.size() < per_s;) {
      batch.push_back(*it);
      it = f->resnap.erase(it);
    }
    if (batch.empty()) continue;
    f->ws->send_text(venue::poly_unsubscribe(batch));
    f->resub = std::move(batch);
  }
}

void LiveApp::housekeeping() {
  while (::waitpid(-1, nullptr, WNOHANG) > 0) {
  }
  const std::int64_t now = now_wall();
  const std::int64_t silence = cfg_.integer("CMB_POLY_SILENCE_MS", 30'000) * kNsPerMs;
  for (std::size_t i = 0; i < feeds_.size(); ++i) {
    auto& f = *feeds_[i];
    auto& st = feed_status_[i];
    if (!f.connected) {
      if (st.last_rx_ns > 0 && now - st.last_rx_ns > 60 * kNsPerSec) alert("feed gap: " + st.name + " down > 60 s");
      continue;
    }
    const std::int64_t ping_every = f.kind == Feed::Kind::poly ? 10 * kNsPerSec : 20 * kNsPerSec;
    if (now - f.last_ping_ns > ping_every) {
      if (f.kind == Feed::Kind::poly) f.ws->send_text("PING");
      else f.ws->send_ping();
      f.last_ping_ns = now;
    }
    if (now - st.last_rx_ns > (f.kind == Feed::Kind::poly ? silence : 60 * kNsPerSec)) drop(i, "silent");
  }
  if (new_market_due_ns_ && mono_ns() > new_market_due_ns_ && venues_.find('P') != std::string::npos) {
    new_market_due_ns_ = 0;
    // New listings: an incremental pull now, instead of waiting for the timer.
    builder_.submit([this] {
      std::string state, error;
      venue::PolyPullOptions o;
      json::Document doc;
      if (io::read_file(catalog_dir_ + "/state-poly.json", state) && doc.parse(state))
        o.since_updated_at = doc.root()["max_updated_at"].string();
      if (o.since_updated_at.empty()) return;  // the timer's full pull comes first
      o.incremental = true;
      http::Client gamma(cfg_.str("POLY_GAMMA_URL", "https://gamma-api.polymarket.com"), "cmb-poly/0.1", 30'000);
      const auto pull = venue::pull_polymarket(gamma, o);
      if (pull.ok && !pull.pages.empty()) io::write_catalog(catalog_dir_, "poly", pull, true, error);
    });
  }
  resnapshot();
  if (engine_->kill().active() && !kill_was_active_) alert("KILL: " + engine_->kill().reason());
  kill_was_active_ = engine_->kill().active();
  engine_->kill().reload();  // a KILL file written by hand takes effect
  journal_.flush(true);
  recorder_.flush();
  status_.publish(status_json());
}

void LiveApp::prune_snapshots() {
  const std::string rec = cfg_.str("CMB_RECORD_DIR", state_dir_ + "/recordings");
  const auto max = static_cast<std::uint64_t>(cfg_.integer("CMB_SNAP_MAX_GB", 10)) << 30;
  const auto r = io::prune_snapshots(catalog_dir_, rec, rec + "/keep", snaps_in_use_, max);
  if (r.removed) log::info("catalog snapshots pruned: " + std::to_string(r.removed) + ", " + std::to_string(r.freed >> 20) + " MB");
}

void LiveApp::check_clock() {
  // chronyc -c tracking: field 5 is the system time offset in seconds.
  FILE* p = ::popen("chronyc -c tracking 2>/dev/null", "r");
  if (!p) return;
  char buf[512] = {0};
  const bool got = std::fgets(buf, sizeof buf, p) != nullptr;
  ::pclose(p);
  if (!got) return;
  std::vector<std::string> fields;
  std::stringstream ss(buf);
  std::string x;
  while (std::getline(ss, x, ',')) fields.push_back(x);
  if (fields.size() < 5) return;
  const double offset = std::abs(std::atof(fields[4].c_str()));
  if (offset > 0.25) engine_->kill().engage("clock skew " + std::to_string(offset) + " s > 250 ms");
}

void LiveApp::check_cpu() {
  // The unit's cgroup: throttling for most of a minute, five minutes running,
  // steps the subscription ramp back one layer (PLAN §12.3).
  std::ifstream cg("/proc/self/cgroup");
  std::string line, path;
  while (std::getline(cg, line))
    if (line.rfind("0::", 0) == 0) path = line.substr(3);
  std::ifstream stat("/sys/fs/cgroup" + path + "/cpu.stat");
  std::uint64_t throttled = 0;
  std::string key;
  std::uint64_t value = 0;
  while (stat >> key >> value)
    if (key == "throttled_usec") throttled = value;
  const std::uint64_t delta = throttled - std::min(throttled, throttled_usec_);
  throttled_usec_ = throttled;
  throttled_minutes_ = delta > 30'000'000 ? throttled_minutes_ + 1 : 0;
  if (throttled_minutes_ >= 5) {
    throttled_minutes_ = 0;
    const auto comma = layers_.rfind(',');
    if (comma == std::string::npos) {
      alert("CPU cap: throttled 5 min at the lowest ramp level (" + layers_ + ")");
      return;
    }
    alert("CPU cap: throttled 5 min, stepping the ramp back from " + layers_);
    layers_ = layers_.substr(0, comma);
    engine_->set_layers(layers_);
  engine_->set_l3b_file(cfg_.str("CMB_L3B_FILE"));
    catalog_mtime_.clear();  // forces the rebuild with fewer layers
    load_and_build(false);
  }
}

std::string LiveApp::status_json() {
  const std::int64_t now = now_wall();
  // Walk the books directly: a find_book per catalog contract (145k string-keyed lookups a
  // second) was close to half the main thread's work on 2026-11-29.
  std::size_t books = 0, valid = 0;
  for (const auto& [id, b] : engine_->detector().books()) {
    ++books;
    valid += b.quote().valid;
  }
  std::string feeds = "[";
  for (std::size_t i = 0; i < feed_status_.size(); ++i) {
    const auto& f = feed_status_[i];
    if (i) feeds += ',';
    feeds += "{\"name\":";
    json::append_string(feeds, f.name);
    feeds += ",\"connected\":" + std::string(f.connected ? "true" : "false") + ",\"frames\":" + std::to_string(f.frames) +
             ",\"reconnects\":" + std::to_string(f.reconnects) +
             ",\"rx_age_ms\":" + std::to_string(f.last_rx_ns ? (now - f.last_rx_ns) / kNsPerMs : -1) + ",\"error\":";
    json::append_string(feeds, f.last_error);
    feeds += "}";
  }
  feeds += "]";
  const auto& lat = engine_->latency();
  std::string out = "{\"venues\":\"" + venues_ + "\",\"layers\":\"" + layers_ +
                    "\",\"uptime_s\":" + std::to_string((now - started_ns_) / kNsPerSec) +
                    ",\"blocks\":" + std::to_string(engine_->detector().blocks().size()) +
                    ",\"subscribed_tokens\":" + std::to_string(poly_tokens_.size()) +
                    ",\"subscribed_tickers\":" + std::to_string(kalshi_tickers_.size()) + ",\"books\":" +
                    std::to_string(books) + ",\"books_valid\":" + std::to_string(valid) +
                    ",\"book_agree\":" + std::to_string(engine_->book_agree) +
                    ",\"book_unchecked\":" + std::to_string(engine_->book_unchecked) +
                    ",\"book_repaired\":" + std::to_string(engine_->book_repaired) +
                    ",\"resnaps\":" + std::to_string(resnaps_sent_) +
                    ",\"book_disagree\":" + std::to_string(engine_->book_disagree) +
                    ",\"readiness\":" + engine_->detector().readiness_json(now_wall()) +
                    ",\"eval_us\":{\"p50\":" + io::fmt(lat.percentile_us(0.5)) + ",\"p99\":" +
                    io::fmt(lat.percentile_us(0.99)) + ",\"max\":" + io::fmt(lat.max_us()) + "},\"feeds\":" + feeds +
                    ",\"recorder_lines\":" + std::to_string(recorder_.lines()) + ",\"paper\":" + engine_->summary_json();
  if (extra_status) out += "," + extra_status();
  return out + "}";
}

void LiveApp::run(const std::atomic<bool>& stop) { loop_.run(stop); }

void LiveApp::shutdown() {
  for (auto& f : feeds_)
    if (f && f->ws) f->ws->close();
  status_.stop();
  journal_.flush(true);
  recorder_.close();
}

}  // namespace cmb::app
