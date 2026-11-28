#include <Highs.h>

#include "check.hpp"
#include "cmb/common/clock.hpp"
#include "cmb/common/json.hpp"

using namespace cmb;
using cmb::test::require;
using cmb::test::require_eq;
using cmb::test::require_near;

CMB_TEST(json_parses_nested) {
  const std::string text = R"({"a":[1,"2.5",{"b":true}],"s":"x\"y"})";
  json::Document doc;
  require(doc.parse(text), "parse");
  const auto root = doc.root();
  require_eq(root["a"].size(), std::size_t{3}, "array size");
  require_near(root["a"].at(1).number_or(0), 2.5, 1e-12, "string number");
  require(root["a"].at(2)["b"].boolean_or(false), "nested bool");
  require_eq(root["s"].string(), std::string("x\"y"), "unescape");
}

CMB_TEST(manual_clock_advances) {
  ManualClock clock(5);
  clock.advance(10);
  require_eq(clock.now_ns(), std::int64_t{15}, "advance");
  require(mono_ns() > 0, "mono");
}

// HiGHS links and solves: max x + y s.t. x + 2y <= 4, 3x + y <= 6, x,y >= 0 → (1.6, 1.2), 2.8.
CMB_TEST(highs_solves_small_lp) {
  Highs highs;
  highs.setOptionValue("output_flag", false);
  HighsLp lp;
  lp.num_col_ = 2;
  lp.num_row_ = 2;
  lp.sense_ = ObjSense::kMaximize;
  lp.col_cost_ = {1.0, 1.0};
  lp.col_lower_ = {0.0, 0.0};
  lp.col_upper_ = {kHighsInf, kHighsInf};
  lp.row_lower_ = {-kHighsInf, -kHighsInf};
  lp.row_upper_ = {4.0, 6.0};
  lp.a_matrix_.format_ = MatrixFormat::kRowwise;
  lp.a_matrix_.start_ = {0, 2, 4};
  lp.a_matrix_.index_ = {0, 1, 0, 1};
  lp.a_matrix_.value_ = {1.0, 2.0, 3.0, 1.0};
  require(highs.passModel(lp) == HighsStatus::kOk, "pass");
  require(highs.run() == HighsStatus::kOk, "run");
  require(highs.getModelStatus() == HighsModelStatus::kOptimal, "optimal");
  require_near(highs.getInfo().objective_function_value, 2.8, 1e-7, "objective");
  require_near(highs.getSolution().col_value[0], 1.6, 1e-7, "x");
}
