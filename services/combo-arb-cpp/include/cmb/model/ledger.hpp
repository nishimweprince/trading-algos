#pragma once

#include <map>
#include <string>
#include <tuple>

#include "cmb/model/book.hpp"

// The shared liquidity ledger (paper App. B.4, PLAN §5): depth we consumed at a
// (token, side, price) stays consumed until the venue shows new depth there.
//   R_avail = max(0, R_prev + O_t − O_{t−})
// where O is the displayed size. One ledger is shared by every window and layer,
// so the same depth is never counted twice.
namespace cmb::model {

class Ledger final {
 public:
  // The venue now shows `displayed` at the level.
  void on_display(const std::string& token, Side side, int key, double displayed);
  // Depth we may still take at the level, given what is displayed.
  [[nodiscard]] double available(const std::string& token, Side side, int key, double displayed) const;
  // We took `qty` at the level (simulated or real).
  void consume(const std::string& token, Side side, int key, double qty, double displayed);
  [[nodiscard]] std::size_t tracked() const noexcept { return entries_.size(); }
  void clear() noexcept { entries_.clear(); }

 private:
  struct Entry {
    double avail = 0;
    double displayed = 0;
  };
  using Key = std::tuple<std::string, Side, int>;
  std::map<Key, Entry> entries_;
};

}  // namespace cmb::model
