#include "cmb/exec/executor.hpp"

namespace cmb::exec {

bool load_modes(const Config& c, Modes& out, std::string& error) {
  for (int l = 0; l < rel::kLayers; ++l) {
    for (const char v : {'P', 'K'}) {
      const std::string key =
          "CMB_MODE_" + std::string(rel::layer_name(static_cast<rel::Layer>(l))) + "_" + std::string(1, v);
      const std::string value = c.str(key, "paper");
      if (value != "paper") {
        error = key + "=" + value + ": this build has no live backend (paper only)";
        return false;
      }
      out.mode[l][v == 'P' ? 0 : 1] = Mode::paper;
    }
  }
  return true;
}

}  // namespace cmb::exec
