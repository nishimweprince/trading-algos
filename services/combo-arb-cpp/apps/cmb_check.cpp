// cmb_check: pre-flight for a host (deploy.sh runs it before swapping binaries).
//
//   cmb_check --env /etc/cmb-poly.env [--offline]
//
// Checks: modes are paper; state, journal, recording and catalog dirs are
// writable; the Kalshi key loads (when this host keeps Kalshi books); the link
// secret is set when the link is; chrony offset ≤ 250 ms; free disk; and, unless
// --offline, the venue endpoints answer (Gamma keyset honours updatedAt order,
// Kalshi exchange/status) and the link peer accepts TCP. Exit 0 only if all pass.
#include <arpa/inet.h>
#include <netinet/in.h>
#include <sys/socket.h>
#include <sys/statvfs.h>
#include <unistd.h>

#include <cmath>
#include <cstdio>
#include <filesystem>
#include <iostream>
#include <string>

#include "cmb/common/config.hpp"
#include "cmb/common/crypto.hpp"
#include "cmb/common/http.hpp"
#include "cmb/common/json.hpp"
#include "cmb/exec/executor.hpp"
#include "cmb/io/catalog_store.hpp"

namespace {
int failures = 0;
void report(bool ok, const std::string& what, const std::string& detail = "") {
  std::printf("%s  %s%s%s\n", ok ? "ok  " : "FAIL", what.c_str(), detail.empty() ? "" : " — ", detail.c_str());
  if (!ok) ++failures;
}
bool writable(const std::string& dir) {
  std::error_code ec;
  std::filesystem::create_directories(dir, ec);
  return ::access(dir.c_str(), W_OK) == 0;
}
}  // namespace

int main(int argc, char** argv) {
  std::string env_path;
  bool offline = false;
  for (int i = 1; i < argc; ++i) {
    const std::string a = argv[i];
    if (a == "--env" && i + 1 < argc) env_path = argv[++i];
    if (a == "--offline") offline = true;
  }
  cmb::Config cfg;
  std::string error;
  if (env_path.empty() || !cfg.load_file(env_path, error)) {
    std::cerr << "usage: cmb_check --env FILE [--offline]  (" << error << ")\n";
    return 2;
  }
  cmb::exec::Modes modes;
  report(cmb::exec::load_modes(cfg, modes, error), "modes are paper", error);
  const std::string state = cfg.str("CMB_STATE_DIR", "/var/lib/cmb");
  for (const auto& [name, dir] : std::vector<std::pair<std::string, std::string>>{
           {"state dir", state},
           {"catalog dir", cfg.str("CMB_CATALOG_DIR", state + "/catalog")},
           {"journal dir", cfg.str("CMB_JOURNAL_DIR", state + "/journal")},
           {"recording dir", cfg.str("CMB_RECORD_DIR", state + "/recordings")}})
    report(writable(dir), name + " writable", dir);
  if (::access((state + "/KILL").c_str(), F_OK) == 0) report(false, "no KILL file", state + "/KILL is present");
  const std::string venues = cfg.str("CMB_VENUES", "P");
  if (venues.find('K') != std::string::npos) {
    std::string pem;
    cmb::crypto::KalshiSigner signer;
    const bool ok = cmb::io::read_file(cfg.str("KALSHI_PRIVATE_KEY_PATH"), pem) &&
                    signer.load_pem(cfg.str("KALSHI_API_KEY_ID"), pem, error);
    report(ok, "Kalshi key loads", ok ? (signer.is_ed25519() ? "ed25519" : "rsa") : error);
  }
  const bool link = cfg.has("CMB_LINK_PEER") || cfg.has("CMB_LINK_LISTEN");
  if (link) report(cfg.str("CMB_LINK_SECRET").size() >= 16, "link secret set (≥ 16 chars)");
  if (FILE* p = ::popen("chronyc -c tracking 2>/dev/null", "r")) {
    char buf[512] = {0};
    const bool got = std::fgets(buf, sizeof buf, p) != nullptr;
    ::pclose(p);
    double off = -1;
    if (got) {
      std::string s(buf);
      int field = 0;
      std::size_t at = 0;
      while (field < 4 && (at = s.find(',', at)) != std::string::npos) {
        ++at;
        ++field;
      }
      if (field == 4) off = std::abs(std::atof(s.c_str() + at));
    }
    report(off >= 0 && off <= 0.25, "clock offset ≤ 250 ms (chrony)", off < 0 ? "chronyc unavailable" : std::to_string(off) + " s");
  }
  struct statvfs vfs {};
  if (::statvfs(state.c_str(), &vfs) == 0) {
    const double gb = static_cast<double>(vfs.f_bavail) * static_cast<double>(vfs.f_frsize) / 1e9;
    report(gb >= static_cast<double>(cfg.integer("CMB_RECORD_MAX_GB", 40)) / 4, "free disk", std::to_string(static_cast<int>(gb)) + " GB");
  }
  if (!offline) {
    if (venues.find('P') != std::string::npos) {
      cmb::http::Client gamma(cfg.str("POLY_GAMMA_URL", "https://gamma-api.polymarket.com"), "cmb-check/0.1", 15'000);
      const auto r = gamma.get("/markets/keyset?closed=false&limit=5&order=updatedAt&ascending=false", "");
      bool ordered = false;
      cmb::json::Document d;
      if (r.ok() && d.parse(r.body)) {
        std::string prev = "~";
        ordered = d.root()["markets"].size() > 1;
        for (const auto m : d.root()["markets"]) {
          const std::string u = m["updatedAt"].string();
          ordered = ordered && u <= prev;
          prev = u;
        }
      }
      report(r.ok(), "Gamma reachable", std::to_string(r.status) + " " + r.error);
      report(ordered, "Gamma keyset ordered by updatedAt (incremental pulls)");
    }
    if (venues.find('K') != std::string::npos) {
      cmb::http::Client k(cfg.str("KALSHI_REST_URL", "https://api.elections.kalshi.com/trade-api/v2"), "cmb-check/0.1", 15'000);
      const auto r = k.get("/exchange/status", "");
      report(r.ok() && r.body.find("exchange_active") != std::string::npos, "Kalshi reachable", std::to_string(r.status));
    }
    if (cfg.has("CMB_LINK_PEER")) {
      const std::string peer = cfg.str("CMB_LINK_PEER");
      const auto c = peer.rfind(':');
      sockaddr_in a{};
      a.sin_family = AF_INET;
      a.sin_port = htons(static_cast<std::uint16_t>(std::atoi(peer.c_str() + c + 1)));
      const int fd = ::socket(AF_INET, SOCK_STREAM, 0);
      timeval tv{3, 0};
      ::setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof tv);
      const bool ok = c != std::string::npos && inet_pton(AF_INET, peer.substr(0, c).c_str(), &a.sin_addr) == 1 &&
                      ::connect(fd, reinterpret_cast<sockaddr*>(&a), sizeof a) == 0;
      ::close(fd);
      report(ok, "link peer accepts TCP", peer + (ok ? "" : " (WireGuard up? cmb-kalshi running?)"));
    }
  }
  std::printf("%s\n", failures == 0 ? "all checks passed" : (std::to_string(failures) + " check(s) failed").c_str());
  return failures == 0 ? 0 : 1;
}
