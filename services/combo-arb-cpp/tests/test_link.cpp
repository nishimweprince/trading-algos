#include <arpa/inet.h>
#include <netinet/in.h>
#include <openssl/evp.h>
#include <openssl/pem.h>
#include <sys/socket.h>
#include <unistd.h>

#include <filesystem>
#include <fstream>
#include <set>
#include <sstream>

#include "check.hpp"
#include "cmb/app/link.hpp"
#include "cmb/app/live.hpp"
#include "cmb/common/clock.hpp"

using namespace cmb;
using cmb::test::require;
using cmb::test::require_eq;

namespace fs = std::filesystem;

namespace {
std::int64_t wall_ns() { return SystemClock{}.now_ns(); }

std::string ed25519_pem() {
  EVP_PKEY* key = EVP_PKEY_Q_keygen(nullptr, nullptr, "ED25519");
  BIO* bio = BIO_new(BIO_s_mem());
  PEM_write_bio_PrivateKey(bio, key, nullptr, nullptr, 0, nullptr, nullptr);
  char* data = nullptr;
  const long n = BIO_get_mem_data(bio, &data);
  std::string out(data, static_cast<std::size_t>(n));
  BIO_free(bio);
  EVP_PKEY_free(key);
  return out;
}

int free_port() {
  const int fd = ::socket(AF_INET, SOCK_STREAM, 0);
  sockaddr_in a{};
  a.sin_family = AF_INET;
  a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
  ::bind(fd, reinterpret_cast<sockaddr*>(&a), sizeof a);
  socklen_t len = sizeof a;
  ::getsockname(fd, reinterpret_cast<sockaddr*>(&a), &len);
  ::close(fd);
  return ntohs(a.sin_port);
}

// One soccer fixture on both venues. Kalshi rules here state deterministic
// cancellation outcomes (the hypothetical under which L4 can guarantee), so
// the link's cross-venue path is exercised end to end.
void write_catalogs(const std::string& dir) {
  fs::create_directories(dir + "/catalog");
  const std::string poly_rules =
      "If Everton FC wins, this market will resolve to \\\"Yes\\\". If the game is canceled, this market will resolve "
      "to \\\"No\\\". This market refers only to the outcome within the first 90 minutes of regular play plus stoppage "
      "time.";
  const std::string draw_rules =
      "If the game ends in a draw, this market will resolve to \\\"Yes\\\". If the game is canceled, this market will "
      "resolve to \\\"Yes\\\". This market refers only to the outcome within the first 90 minutes of regular play plus "
      "stoppage time.";
  auto pm = [&](const char* id, const char* q, const char* item, const std::string& rules, int k) {
    return std::string("{\"conditionId\":\"") + id + "\",\"question\":\"" + q + "\",\"groupItemTitle\":\"" + item +
           "\",\"description\":\"" + rules + "\",\"clobTokenIds\":\"[\\\"tp" + std::to_string(k) + "\\\",\\\"np" +
           std::to_string(k) + "\\\"]\",\"outcomes\":\"[\\\"Yes\\\",\\\"No\\\"]\",\"sportsMarketType\":\"moneyline\","
           "\"gameStartTime\":\"2026-11-29 12:00:00+00\",\"endDate\":\"2026-11-30T00:00:00Z\",\"orderMinSize\":5,"
           "\"orderPriceMinTickSize\":0.01,\"secondsDelay\":0,\"events\":[{\"id\":\"PE\",\"title\":\"Everton FC vs. Liverpool FC\"}]}";
  };
  {
    std::ofstream f(dir + "/catalog/current-poly.jsonl");
    f << "{\"type\":\"gamma\",\"data\":{\"markets\":[" << pm("pe", "Will Everton FC win on 2026-11-29?", "Everton FC", poly_rules, 1)
      << "," << pm("pd", "Will Everton FC vs. Liverpool FC end in a draw?", "Draw", draw_rules, 2) << ","
      << pm("pl", "Will Liverpool FC win on 2026-11-29?", "Liverpool FC", poly_rules, 3) << "]}}\n";
  }
  auto km = [](const char* t, const char* item, const char* res) {
    return std::string("{\"ticker\":\"") + t + "\",\"yes_sub_title\":\"" + item + "\",\"status\":\"active\"," +
           "\"expected_expiration_time\":\"2026-11-29T15:00:00Z\",\"close_time\":\"2026-12-01T12:00:00Z\"," +
           "\"rules_primary\":\"Resolves Yes for " + item + " in the EPL soccer game after 90 minutes plus stoppage time "
           "(does not include extra time or penalties).\",\"rules_secondary\":\"If the game is cancelled, the market "
           "will resolve to \\\"" + res + "\\\".\"}";
  };
  {
    std::ofstream f(dir + "/catalog/current-kalshi.jsonl");
    f << "{\"type\":\"kalshi_events\",\"fee_mults\":{\"KXEPLGAME\":0.07},\"data\":{\"events\":[{\"event_ticker\":\"EV1\","
      << "\"series_ticker\":\"KXEPLGAME\",\"title\":\"Everton vs Liverpool\",\"mutually_exclusive\":true,\"markets\":["
      << km("ke", "Everton", "No") << "," << km("kt", "Tie", "Yes") << "," << km("kl", "Liverpool", "No") << "]}]}}\n";
  }
}

Config base(const std::string& dir, const std::string& key_path) {
  Config c;
  c.set("CMB_STATE_DIR", dir);
  c.set("CMB_FEEDS", "off");
  c.set("CMB_LAYERS", "L4");
  c.set("KALSHI_API_KEY_ID", "test-key");
  c.set("KALSHI_PRIVATE_KEY_PATH", key_path);
  c.set("CMB_LINK_SECRET", "a-shared-secret-of-32-characters!");
  c.set("CMB_MIN_EDGE_USD", "0.10");
  return c;
}

std::string poly_book(const char* token, double bid, double ask, std::int64_t ns) {
  std::ostringstream o;
  o << R"({"event_type":"book","market":"m","asset_id":")" << token << R"(","timestamp":")" << ns / 1'000'000
    << R"(","bids":[{"price":")" << bid << R"(","size":"300"}],"asks":[{"price":")" << ask << R"(","size":"300"}]})";
  return o.str();
}
std::string kalshi_book(const char* ticker, double yes_bid, double yes_ask) {
  std::ostringstream o;
  o << R"({"type":"orderbook_snapshot","msg":{"market_ticker":")" << ticker << R"(","yes_dollars_fp":[[")" << yes_bid
    << R"(","300.00"]],"no_dollars_fp":[[")" << (1.0 - yes_ask) << R"(","300.00"]]}})";
  return o.str();
}
}  // namespace

CMB_TEST(link_framing_and_hello) {
  std::string buf = app::link_frame("{\"a\":1}") + app::link_frame("{\"b\":2}");
  std::string partial = buf.substr(0, 13);  // frame 1 is 4 + 7 bytes; 2 bytes of frame 2
  std::vector<std::string> out;
  require(app::link_unframe(partial, out) && out.size() == 1 && out[0] == "{\"a\":1}", "first frame, rest waits");
  partial += buf.substr(13);
  require(app::link_unframe(partial, out) && out.size() == 2 && partial.empty(), "second after the rest arrives");
  std::string huge = std::string("\x7f\xff\xff\xff", 4);
  require(!app::link_unframe(huge, out), "oversized length refused");
  const std::string secret = "a-shared-secret-of-32-characters!";
  std::set<std::string> seen;
  std::string why;
  json::Document d;
  const std::int64_t now = 1'795'867'200;
  const std::string h1 = app::link_hello("contabo", now, "0123456789abcdef", secret);
  require(d.parse(h1), "hello json");
  const bool good = app::link_verify_hello(d.root(), now + 3, secret, seen, why);
  require(good, "good hello refused: " + why);
  require(!app::link_verify_hello(d.root(), now + 3, secret, seen, why) && why == "nonce replayed", "replay refused");
  const std::string h2 = app::link_hello("contabo", now, "fedcba9876543210", "wrong-secret-xxxxxxxxxxxx");
  require(d.parse(h2), "json");
  require(!app::link_verify_hello(d.root(), now, secret, seen, why) && why == "bad mac", "bad mac refused");
  const std::string h3 = app::link_hello("contabo", now - 120, "aaaaaaaaaaaaaaaa", secret);
  require(d.parse(h3), "json");
  require(!app::link_verify_hello(d.root(), now, secret, seen, why) && why.find("30 s") != std::string::npos, "stale hello");
}

// Two apps in one process over a loopback link: hello, snapshots, a real L4
// cross-venue act whose Kalshi leg is filled by the server's book, a bad
// hello refused, and kill propagation.
CMB_TEST(link_end_to_end_cross_venue_leg) {
  const auto root = fs::temp_directory_path() / "cmb-link-e2e";
  fs::remove_all(root);
  const std::string cdir = (root / "client").string(), sdir = (root / "server").string();
  write_catalogs(cdir);
  write_catalogs(sdir);
  const std::string key = (root / "kalshi.pem").string();
  {
    std::ofstream f(key);
    f << ed25519_pem();
  }
  const int port = free_port();
  Config sc = base(sdir, key);
  sc.set("CMB_VENUES", "K");
  sc.set("CMB_LINK_LISTEN", "127.0.0.1:" + std::to_string(port));
  sc.set("CMB_HOST_TAG", "hetzner");
  Config cc = base(cdir, key);
  cc.set("CMB_VENUES", "P,K");
  cc.set("CMB_LINK_PEER", "127.0.0.1:" + std::to_string(port));
  cc.set("CMB_HOST_TAG", "contabo");
  std::string error;
  app::LiveApp server(sc), client(cc);
  require(server.start(error), "server: " + error);
  require(client.start(error), "client: " + error);
  require(!client.engine().detector().blocks().empty(), "L4 block on the client");
  app::LinkEndpoint sl(sc, server, app::LinkEndpoint::Role::server);
  require(sl.start(error), error);
  // A bad hello first: refused and closed.
  {
    const int fd = ::socket(AF_INET, SOCK_STREAM, 0);
    sockaddr_in a{};
    a.sin_family = AF_INET;
    a.sin_port = htons(static_cast<std::uint16_t>(port));
    a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    require(::connect(fd, reinterpret_cast<sockaddr*>(&a), sizeof a) == 0, "raw connect");
    const std::string bad = app::link_frame(app::link_hello("mallory", wall_ns() / 1'000'000'000, "0011223344556677", "not-the-secret-at-all!!"));
    ::send(fd, bad.data(), bad.size(), 0);
    for (int i = 0; i < 20 && sl.rejected_hellos == 0; ++i) server.loop().run_once(5);
    ::close(fd);
  }
  require_eq(sl.rejected_hellos, std::uint64_t{1}, "bad mac refused");
  app::LinkEndpoint cl(cc, client, app::LinkEndpoint::Role::client);
  require(cl.start(error), error);
  auto pump = [&](std::int64_t ms) {
    const std::int64_t until = mono_ns() + ms * 1'000'000;
    while (mono_ns() < until) {
      server.loop().run_once(1);
      client.loop().run_once(1);
    }
  };
  pump(1300);  // hello both ways, then heartbeats and the first snapshots
  require(cl.up() && sl.up(), "link up both ways");
  require(client.engine().exposure().cross_venue_allowed(wall_ns()), "peer snapshot received");
  // Books: Polymarket bids Everton at 0.45; Kalshi offers it at 0.38 (both the
  // client's mirror and the server's own book).
  const std::int64_t t = wall_ns();
  client.inject_poly(poly_book("tp1", 0.45, 0.47, t), t);
  client.inject_poly(poly_book("tp2", 0.25, 0.28, t), t);
  client.inject_poly(poly_book("tp3", 0.25, 0.28, t), t);
  for (auto* app : {&client, &server}) {
    app->inject_kalshi(kalshi_book("ke", 0.36, 0.38), t);
    app->inject_kalshi(kalshi_book("kt", 0.25, 0.29), t);
    app->inject_kalshi(kalshi_book("kl", 0.25, 0.29), t);
  }
  pump(900);  // detection, the Polymarket hold (210 ms), the Kalshi hold on the server (225 ms)
  const auto& st = client.engine().sim(exec::FillModel::delayed).stats(rel::Layer::L4);
  require(client.engine().detector().stats().acts >= 1, "L4 acted");
  require(sl.requests >= 1 && cl.results >= 1, "leg request answered over the link");
  require(st.portfolios >= 1 && st.full >= 1, "cross-venue portfolio filled on both venues");
  // Kill on the server reaches the client.
  server.engine().kill().engage("test kill on hetzner");
  pump(1200);
  require(client.engine().kill().active() && client.engine().kill().reason().find("peer:") == 0, "kill propagated");
  cl.stop();
  sl.stop();
}
