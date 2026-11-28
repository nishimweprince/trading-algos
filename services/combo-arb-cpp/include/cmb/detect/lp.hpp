#pragma once

#include <cstdint>
#include <vector>

// The one place cmb talks to HiGHS. Row-wise sparse model, maximize.
namespace cmb::detect {

inline constexpr double kInfinity = 1e30;

struct LpModel {
  std::vector<double> cost;   // objective (maximized)
  std::vector<double> lower;  // column bounds
  std::vector<double> upper;
  std::vector<bool> integer;  // empty = all continuous
  std::vector<double> row_lower;
  std::vector<double> row_upper;
  std::vector<int> row_start{0};
  std::vector<int> index;
  std::vector<double> value;

  int add_col(double c, double lo, double hi, bool is_int = false);
  void add_row(const std::vector<std::pair<int, double>>& coef, double lo, double hi);
  [[nodiscard]] int cols() const noexcept { return static_cast<int>(cost.size()); }
  [[nodiscard]] int rows() const noexcept { return static_cast<int>(row_lower.size()); }
};

enum class LpStatus : std::uint8_t { optimal, infeasible, time_limit, error };

struct LpResult {
  LpStatus status = LpStatus::error;
  double objective = 0;
  std::vector<double> x;
};

// time_limit_s ≤ 0: none. A MILP stopped by the time limit returns its best
// feasible point with status time_limit (x empty if none).
LpResult solve(const LpModel& model, double time_limit_s = 0);

}  // namespace cmb::detect
