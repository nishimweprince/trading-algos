"""Hand-computed G for one case per relation type (spec: tests before the first shadow night)."""

import pytest

from sx_paper.guarantee import Contract, Leg, guaranteed_profit
from sx_paper.units import pm_taker_fee

HOME_ML = Contract("ml", side="home")
AWAY_ML = Contract("ml", side="away")


def test_complement_cross_venue():
    # Home on SX at 0.47, away on PM at 0.49 (+ PM fee): one pays $1 in every state.
    legs = [Leg("sx", HOME_ML, 0.47), Leg("pm", AWAY_ML, 0.49)]
    g, _ = guaranteed_profit(legs, "basketball")
    assert g == pytest.approx(1 - 0.47 - 0.49 - pm_taker_fee(0.49))


def test_3c_gap_detected_2c_gap_at_50c_rejected_on_fees():
    three = [Leg("pm", HOME_ML, 0.485), Leg("pm", AWAY_ML, 0.485)]
    assert guaranteed_profit(three, "basketball")[0] > 0  # 3c gap beats 2 x 1.25c fees
    two = [Leg("pm", HOME_ML, 0.49), Leg("pm", AWAY_ML, 0.49)]
    assert guaranteed_profit(two, "basketball")[0] < 0  # 2c gap < 2.5c fees


def test_totals_ladder_violation():
    # Buy Over 220.5 at 0.50 and Under 224.5 at 0.48: every total pays >= $1 (both if 221-224).
    legs = [
        Leg("sx", Contract("total", line=220.5, over=True), 0.50),
        Leg("sx", Contract("total", line=224.5, over=False), 0.48),
    ]
    g, worst = guaranteed_profit(legs, "basketball")
    assert g == pytest.approx(1 - 0.98)
    assert not (221 <= sum(worst) <= 224)


def test_middle_over_one_dollar_is_not_guaranteed():
    legs = [
        Leg("sx", Contract("total", line=220.5, over=True), 0.52),
        Leg("sx", Contract("total", line=224.5, over=False), 0.50),
    ]
    assert guaranteed_profit(legs, "basketball")[0] == pytest.approx(-0.02)


def test_spread_implies_win():
    # Home -6.5 bid 0.40 > home ML ask 0.38: buy ML, sell -6.5 (= buy away +6.5 at 0.60).
    legs = [
        Leg("sx", HOME_ML, 0.38),
        Leg("sx", Contract("spread", side="away", line=6.5), 0.60),
    ]
    g, _ = guaranteed_profit(legs, "basketball")
    assert g == pytest.approx(0.02)


def test_1x2_partition():
    legs = [
        Leg("pm", Contract("win", side="home"), 0.40),
        Leg("pm", Contract("draw"), 0.27),
        Leg("pm", Contract("win", side="away"), 0.30),
    ]
    g, _ = guaranteed_profit(legs, "soccer")
    fees = pm_taker_fee(0.40) + pm_taker_fee(0.27) + pm_taker_fee(0.30)
    assert g == pytest.approx(1 - 0.97 - fees)


def test_not_team_equals_draw_or_away():
    # SX "Not Home" at 0.58 vs PM home Yes at 0.40: complement.
    legs = [
        Leg("sx", Contract("win", side="home", neg=True), 0.58),
        Leg("pm", Contract("win", side="home"), 0.40),
    ]
    g, _ = guaranteed_profit(legs, "soccer")
    assert g == pytest.approx(1 - 0.98 - pm_taker_fee(0.40))


def test_sx_fee_on_profit_only():
    legs = [Leg("sx", HOME_ML, 0.47, fee_rate=0.05), Leg("pm", AWAY_ML, 0.49)]
    g, _ = guaranteed_profit(legs, "basketball")
    sx_wins = 1 - 0.05 * 0.53
    assert g == pytest.approx(min(sx_wins, 1.0) - 0.47 - 0.49 - pm_taker_fee(0.49))


def test_nfl_tie_voids_sx_12():
    legs = [
        Leg("sx", Contract("ml", side="home", void_on_tie=True), 0.47),
        Leg("sx", Contract("ml", side="away", void_on_tie=True), 0.50),
    ]
    g, _ = guaranteed_profit(legs, "football")
    assert g == pytest.approx(0.0)  # a tie refunds both legs: 0.97 back on 0.97, no profit


def test_fee_kinds_kalshi_pm_style_matchbook_profit():
    from sx_paper.guarantee import FEE_PM, FEE_PROFIT

    k = Leg("kalshi", HOME_ML, 0.47, fee_rate=0.07, fee_kind=FEE_PM)
    m = Leg("matchbook", AWAY_ML, 0.49, fee_rate=0.02, fee_kind=FEE_PROFIT)
    g, _ = guaranteed_profit([k, m], "basketball")
    kalshi_cost = 0.47 + 0.07 * 0.47 * 0.53
    assert g == pytest.approx(min(1.0, 1 - 0.02 * 0.51) - kalshi_cost - 0.49)


def test_cancel_state_refund_vs_5050():
    # SX refunds a cancelled game; Polymarket resolves it 50-50.
    legs = [Leg("sx", HOME_ML, 0.47), Leg("pm", AWAY_ML, 0.49, cancel_pay=0.5)]
    g_play, _ = guaranteed_profit(legs, "basketball")
    g, worst = guaranteed_profit(legs, "basketball", include_cancel=True)
    cost = 0.47 + 0.49 + pm_taker_fee(0.49)
    assert g_play == pytest.approx(1 - cost)
    assert g == pytest.approx(min(1 - cost, 0.47 + 0.5 - cost))
    assert worst == (-1, -1)


def test_unknown_cancel_rule_counts_zero():
    legs = [
        Leg("kalshi", HOME_ML, 0.40, fee_rate=0.07, fee_kind="pm", cancel_pay=None),
        Leg("sx", AWAY_ML, 0.50),
    ]
    g, worst = guaranteed_profit(legs, "basketball", include_cancel=True)
    assert worst == (-1, -1) and g < 0
