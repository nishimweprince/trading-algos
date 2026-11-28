#include "cmb/detect/sizing.hpp"

#include <algorithm>
#include <cmath>

#include "cmb/detect/lp.hpp"
#include "cmb/model/fees.hpp"

namespace cmb::detect {

using model::Side;

std::string ledger_token(const model::Contract& c) {
  return c.id.venue == model::Venue::P && !c.yes_token.empty() ? c.yes_token : c.id.str();
}

namespace {
Side book_side(Dir d) { return d == Dir::buy ? Side::ask : Side::bid; }

double level_unit_value(const model::Contract& c, Dir d, double px, double qty) {
  // Cash per unit: buy pays px + fee; sell receives px − fee.
  const double fee = model::fee_per_unit(c, px, qty);
  return d == Dir::buy ? -(px + fee) : (px - fee);
}
double level_unit_capital(const model::Contract& c, Dir d, double px, double qty) {
  const double fee = model::fee_per_unit(c, px, qty);
  return d == Dir::buy ? px + fee : (1.0 - px) + fee;
}
}  // namespace

Sized evaluate_legs(const SizingInput& in, std::vector<Leg> legs) {
  Sized out;
  const int n = in.worlds->members();
  std::vector<double> buy(static_cast<std::size_t>(n), 0.0), sell(static_cast<std::size_t>(n), 0.0);
  double latest_end = 0;
  for (auto& leg : legs) {
    const auto& c = *in.members[static_cast<std::size_t>(leg.member)];
    const auto& book = *in.books[static_cast<std::size_t>(leg.member)];
    double left = leg.qty, filled = 0, notional = 0, fees = 0, capital = 0;
    for (const auto& lvl : book.levels(book_side(leg.dir))) {
      if (left <= 1e-9) break;
      const double avail = in.ledger ? in.ledger->available(leg.token, book_side(leg.dir), lvl.key, lvl.size) : lvl.size;
      const double q = std::min(left, avail);
      if (q <= 0) continue;
      const double px = lvl.px();
      const double fee = c.id.venue == model::Venue::K ? model::kalshi_order_fee(c.kalshi_fee_mult, q, px)
                                                       : model::poly_fee_per_share(c.fee_rate, px, c.fee_exponent) * q;
      notional += px * q;
      fees += fee;
      capital += (leg.dir == Dir::buy ? px * q : (1.0 - px) * q) + fee;
      leg.limit_px = px;
      filled += q;
      left -= q;
    }
    leg.qty = filled;
    if (filled <= 0) continue;
    leg.avg_px = notional / filled;
    leg.fees = fees;
    leg.capital = capital;
    out.cash += leg.dir == Dir::buy ? -(notional + fees) : (notional - fees);
    out.capital += capital;
    (leg.dir == Dir::buy ? buy : sell)[static_cast<std::size_t>(leg.member)] += filled;
    latest_end = std::max(latest_end, static_cast<double>(c.end_unix));
    out.legs.push_back(leg);
  }
  if (out.legs.empty()) return out;
  out.worst_payoff = worst_payoff(*in.worlds, buy, sell);
  out.profit = out.worst_payoff + out.cash;
  out.roc = out.capital > 0 ? out.profit / out.capital : 0;
  out.lock_days = std::max(1.0, (latest_end - static_cast<double>(in.now_unix)) / 86400.0);
  out.roc_week = out.roc / (out.lock_days / 7.0);
  return out;
}

Sized size_portfolio(const SizingInput& in, const Caps& caps) {
  const auto& dir = *in.direction;
  const int n = in.worlds->members();
  LpModel m;
  struct Col {
    int member;
    Dir d;
    int col;
    double px;
  };
  std::vector<Col> cols;
  std::vector<std::vector<int>> by_member(static_cast<std::size_t>(n));
  std::vector<std::pair<int, double>> portfolio_cap;
  for (int i = 0; i < n; ++i) {
    const auto ii = static_cast<std::size_t>(i);
    if (dir.buy[ii] <= 0 && dir.sell[ii] <= 0) continue;
    const Dir d = dir.buy[ii] > 0 ? Dir::buy : Dir::sell;
    const auto& c = *in.members[ii];
    const auto& book = *in.books[ii];
    const std::string token = ledger_token(c);
    std::vector<std::pair<int, double>> leg_cap;
    int taken = 0;
    for (const auto& lvl : book.levels(book_side(d))) {
      if (taken++ >= caps.max_levels) break;
      const double avail = in.ledger ? in.ledger->available(token, book_side(d), lvl.key, lvl.size) : lvl.size;
      if (avail <= 0) continue;
      const double px = lvl.px();
      const double nominal = model::nominal_qty(c);
      const int col = m.add_col(level_unit_value(c, d, px, nominal), 0.0, avail);
      cols.push_back({i, d, col, px});
      by_member[ii].push_back(col);
      const double cap_unit = level_unit_capital(c, d, px, nominal);
      leg_cap.emplace_back(col, cap_unit);
      portfolio_cap.emplace_back(col, cap_unit);
    }
    if (!leg_cap.empty()) m.add_row(leg_cap, -kInfinity, caps.leg_usd);
  }
  if (cols.empty()) return {};
  const int eta = m.add_col(1.0, -kInfinity, kInfinity);
  for (std::size_t w = 0; w < in.worlds->size(); ++w) {
    std::vector<std::pair<int, double>> row;
    for (const auto& c : cols) {
      const double z = in.worlds->at(w, c.member);
      const double coef = c.d == Dir::buy ? (z == rel::kFree ? 0.0 : z) : -(z == rel::kFree ? 1.0 : z);
      row.emplace_back(c.col, coef);
    }
    row.emplace_back(eta, -1.0);
    m.add_row(row, 0.0, kInfinity);
  }
  m.add_row(portfolio_cap, -kInfinity, std::min(caps.portfolio_usd, caps.capital_left_usd));
  const LpResult r = solve(m);
  if (r.x.empty() || r.objective <= 0) return {};

  // Round each leg down to whole units; drop legs under the minimum size, then
  // re-evaluate exactly (a dropped leg that breaks the hedge shows up here).
  std::vector<Leg> legs;
  for (int i = 0; i < n; ++i) {
    const auto ii = static_cast<std::size_t>(i);
    if (by_member[ii].empty()) continue;
    double q = 0;
    for (const int col : by_member[ii]) q += r.x[static_cast<std::size_t>(col)];
    q = std::floor(q + 1e-7);
    const auto& c = *in.members[ii];
    if (q < c.min_size) continue;
    Leg leg;
    leg.member = i;
    leg.id = c.id;
    leg.token = ledger_token(c);
    leg.dir = dir.buy[ii] > 0 ? Dir::buy : Dir::sell;
    leg.qty = q;
    legs.push_back(std::move(leg));
  }
  return evaluate_legs(in, std::move(legs));
}

}  // namespace cmb::detect
