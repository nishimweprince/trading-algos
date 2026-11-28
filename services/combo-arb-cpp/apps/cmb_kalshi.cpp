// cmb-kalshi: the paper app on its host (PLAN §3, §10). Feeds → recorder → the
// same engine cmb_replay runs; journal, status page and kill switch. Paper
// only: a live mode in the env file is refused at start.
//
//   cmb_kalshi --env /etc/cmb-kalshi.env
#include <atomic>
#include <cstdlib>
#include <iostream>
#include <stdexcept>
#include <string>

#include "cmb/app/live.hpp"
#include "cmb/common/log.hpp"
#include "cmb/common/platform.hpp"
#include "cmb/app/link.hpp"

int main(int argc, char** argv) {
  std::string env_path;
  for (int i = 1; i + 1 < argc; ++i)
    if (std::string(argv[i]) == "--env") env_path = argv[i + 1];
  if (env_path.empty()) {
    std::cerr << "usage: cmb_kalshi --env /etc/cmb-kalshi.env\n";
    return 2;
  }
  cmb::Config cfg;
  std::string error;
  if (!cfg.load_file(env_path, error)) {
    std::cerr << error << '\n';
    return 2;
  }
  if (!cfg.has("CMB_VENUES")) cfg.set("CMB_VENUES", "K");
  std::atomic<bool> stop{false};
  cmb::platform::install_stop_handler(stop);
  try {
    cmb::app::LiveApp app(cfg);
    if (!app.start(error)) {
      std::cerr << "start: " << error << '\n';
      return 1;
    }
    cmb::app::LinkEndpoint link(cfg, app, cmb::app::LinkEndpoint::Role::server);
    if (!link.start(error)) {
      std::cerr << "link: " << error << '\n';
      return 1;
    }
    cmb::log::info("cmb-kalshi running");
    app.run(stop);
    link.stop();
    app.shutdown();
  } catch (const std::exception& e) {
    std::cerr << e.what() << '\n';
    return 2;
  }
  return 0;
}
