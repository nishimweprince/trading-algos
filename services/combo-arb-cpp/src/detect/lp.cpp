#include "cmb/detect/lp.hpp"

#include <Highs.h>

namespace cmb::detect {

int LpModel::add_col(double c, double lo, double hi, bool is_int) {
  cost.push_back(c);
  lower.push_back(lo);
  upper.push_back(hi);
  if (is_int || !integer.empty()) {
    integer.resize(cost.size() - 1, false);
    integer.push_back(is_int);
  }
  return static_cast<int>(cost.size()) - 1;
}

void LpModel::add_row(const std::vector<std::pair<int, double>>& coef, double lo, double hi) {
  for (const auto& [i, v] : coef) {
    if (v == 0.0) continue;
    index.push_back(i);
    value.push_back(v);
  }
  row_start.push_back(static_cast<int>(index.size()));
  row_lower.push_back(lo);
  row_upper.push_back(hi);
}

LpResult solve(const LpModel& m, double time_limit_s) {
  LpResult out;
  // One instance per thread, cleared per solve: a fresh Highs costs ~150 µs of
  // set-up on a model this small, a reused one ~25 µs.
  thread_local Highs highs;
  thread_local bool configured = false;
  if (!configured) {
    highs.setOptionValue("output_flag", false);
    configured = true;
  }
  highs.clearModel();
  highs.setOptionValue("time_limit", time_limit_s > 0 ? time_limit_s : kHighsInf);
  HighsLp lp;
  lp.num_col_ = m.cols();
  lp.num_row_ = m.rows();
  lp.sense_ = ObjSense::kMaximize;
  lp.col_cost_ = m.cost;
  auto inf = [](double v) { return v >= kInfinity ? kHighsInf : (v <= -kInfinity ? -kHighsInf : v); };
  for (const double v : m.lower) lp.col_lower_.push_back(inf(v));
  for (const double v : m.upper) lp.col_upper_.push_back(inf(v));
  for (const double v : m.row_lower) lp.row_lower_.push_back(inf(v));
  for (const double v : m.row_upper) lp.row_upper_.push_back(inf(v));
  lp.a_matrix_.format_ = MatrixFormat::kRowwise;
  lp.a_matrix_.start_ = m.row_start;
  lp.a_matrix_.index_ = m.index;
  lp.a_matrix_.value_ = m.value;
  bool mip = false;
  if (!m.integer.empty()) {
    lp.integrality_.resize(static_cast<std::size_t>(m.cols()), HighsVarType::kContinuous);
    for (std::size_t i = 0; i < m.integer.size(); ++i)
      if (m.integer[i]) {
        lp.integrality_[i] = HighsVarType::kInteger;
        mip = true;
      }
    if (!mip) lp.integrality_.clear();
  }
  // Presolve costs more than it saves on these tiny LPs; the MILP keeps it.
  highs.setOptionValue("presolve", mip ? "on" : "off");
  if (highs.passModel(std::move(lp)) != HighsStatus::kOk) return out;
  if (highs.run() == HighsStatus::kError) return out;
  const auto status = highs.getModelStatus();
  if (status == HighsModelStatus::kInfeasible) {
    out.status = LpStatus::infeasible;
    return out;
  }
  const bool timed = status == HighsModelStatus::kTimeLimit;
  if (status != HighsModelStatus::kOptimal && !timed) return out;
  const auto& sol = highs.getSolution();
  if (!sol.value_valid) {
    out.status = timed ? LpStatus::time_limit : LpStatus::error;
    return out;
  }
  out.x = sol.col_value;
  out.objective = highs.getInfo().objective_function_value;
  out.status = timed ? LpStatus::time_limit : LpStatus::optimal;
  return out;
}

}  // namespace cmb::detect
