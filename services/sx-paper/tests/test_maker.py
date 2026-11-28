import pytest

from sx_paper.maker import (
    MakerParams,
    min_quote,
    quote_for,
    still_valid,
    sx_maker_percentage_odds,
    to_ladder_up,
)
from sx_paper.units import maker_hedge_edge


def test_min_quote_locks_exactly_theta():
    for ask, fee in ((0.52, 0.0), (0.30, 0.02), (0.85, 0.05)):
        q = min_quote(ask, 0.005, fee)
        assert maker_hedge_edge(q, ask, fee) == pytest.approx(0.005)


def test_ladder_rounds_up():
    assert to_ladder_up(0.52001) == pytest.approx(0.52125)
    assert to_ladder_up(0.52125) == pytest.approx(0.52125)


def test_maker_order_frame():
    # Offering X to takers at 0.55 = maker betting not-X at 45%.
    assert sx_maker_percentage_odds(0.55) == "45000000000000000000"


def test_quote_joins_best_and_caps_size():
    p = MakerParams()
    qt = quote_for(0.50, 1000, best_sx_q=0.53, p=p, now=0.0)
    assert qt.q == pytest.approx(0.53)
    assert qt.size_usdc == pytest.approx(100.0)


def test_floor_above_best_sx_rests_behind_at_floor():
    # Hedge floor beats the current SX best: we rest at our floor (no fill until others leave).
    qt = quote_for(0.52, 1000, best_sx_q=0.52, p=MakerParams(), now=0.0)
    assert qt.q == pytest.approx(to_ladder_up(min_quote(0.52, 0.005, 0.0)))
    assert qt.q > 0.52


def test_no_quote_on_thin_pm():
    assert quote_for(0.50, 5, best_sx_q=0.55, p=MakerParams(), now=0.0) is None


def test_cancel_when_pm_ask_rises():
    p = MakerParams()
    qt = quote_for(0.50, 1000, best_sx_q=None, p=p, now=0.0)
    assert still_valid(qt, 0.50, p)
    assert not still_valid(qt, 0.53, p)
