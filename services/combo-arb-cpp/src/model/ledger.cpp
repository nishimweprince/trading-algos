#include "cmb/model/ledger.hpp"

#include <algorithm>

namespace cmb::model {

void Ledger::on_display(const std::string& token, Side side, int key, double displayed) {
  const auto it = entries_.find({token, side, key});
  if (it == entries_.end()) return;
  Entry& e = it->second;
  e.avail = std::min(displayed, std::max(0.0, e.avail + displayed - e.displayed));
  e.displayed = displayed;
  if (e.avail >= displayed - 1e-9) entries_.erase(it);  // fully replenished
}

double Ledger::available(const std::string& token, Side side, int key, double displayed) const {
  const auto it = entries_.find({token, side, key});
  if (it == entries_.end()) return displayed;
  return std::min(displayed, it->second.avail);
}

void Ledger::consume(const std::string& token, Side side, int key, double qty, double displayed) {
  auto [it, inserted] = entries_.try_emplace({token, side, key}, Entry{displayed, displayed});
  Entry& e = it->second;
  if (!inserted) e.avail = std::min(e.avail, displayed);
  e.avail = std::max(0.0, e.avail - qty);
}

}  // namespace cmb::model
