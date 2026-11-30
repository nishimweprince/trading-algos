import pytest

from sx_paper.units import maker_hedge_edge, pm_taker_fee, sx_prob, sx_usdc, taker_arb_edge


def test_sx_scaling():
    assert sx_prob("52500000000000000000") == pytest.approx(0.525)
    assert sx_usdc("100000000") == 100.0


@pytest.mark.parametrize(
    "p,fee",
    [
        (0.5, 0.0125),
        (0.3, 0.0105),
        (0.7, 0.0105),
        (0.1, 0.0045),
        (0.9, 0.0045),
        (0.01, 0.000495),
        (0.99, 0.000495),
        (0.25, 0.009375),
        (0.6, 0.012),
        (0.45, 0.012375),
    ],
)
def test_pm_fee_hand_worked(p, fee):
    assert pm_taker_fee(p) == pytest.approx(fee)


def test_spec_hurdle_two_pm_legs_at_50c_is_2_5c():
    assert 2 * pm_taker_fee(0.5) == pytest.approx(0.025)


def test_maker_edge_no_sx_fee():
    # SX taker paid 0.55 for X; PM ask for X is 0.52: lock 3c less PM fee.
    e = maker_hedge_edge(0.55, 0.52, sx_maker_rate=0.0)
    assert e == pytest.approx(0.03 - 0.05 * 0.52 * 0.48)


def test_maker_edge_sx_fee_on_profit_t():
    # Our SX leg is not-X at 0.45; if it wins, profit 0.55 is charged 2%.
    e = maker_hedge_edge(0.55, 0.52, sx_maker_rate=0.02)
    assert e == pytest.approx(0.03 - 0.05 * 0.52 * 0.48 - 0.02 * 0.55)


def test_maker_payoff_is_worst_case_over_states():
    t, a, r = 0.40, 0.36, 0.05
    cost = (1 - t) + a + pm_taker_fee(a)
    x_happens = 1.0 - cost  # PM leg pays, SX leg lost
    not_x = (1.0 - r * t) - cost  # SX leg pays, fee on profit t
    assert maker_hedge_edge(t, a, r) == pytest.approx(min(x_happens, not_x))


def test_taker_arb_edge_worst_case():
    t, a_not, r = 0.45, 0.50, 0.03
    cost = t + a_not + pm_taker_fee(a_not)
    x_happens = (1 - r * (1 - t)) - cost
    not_x = 1.0 - cost
    assert taker_arb_edge(t, a_not, r) == pytest.approx(min(x_happens, not_x))
