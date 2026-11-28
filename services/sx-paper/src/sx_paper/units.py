"""SX Bet and Polymarket units and fee formulas.

SX Bet (docs.sx.bet, V3):
- `percentageOdds` / `weightedAverageOdds` = implied probability x 1e20, in the
  frame of whoever placed that order. On the public tape it is the TAKER's price
  for the outcome the taker bought (stake / return == odds; checked 2026-11-28).
- Stakes are USDC base units, 6 decimals.
- Fees are per account and charged on PROFIT of a winning leg at settlement
  (`makerPayoutFee`, `takerPayoutFee` from GET /user/fees-v3). Losing and void
  legs pay nothing. A share bought at price a that wins pays 1 - r * (1 - a).

Polymarket (international CLOB): taker fee per share = r * p * (1 - p); makers pay
nothing. r = 0.05 on sports (fee-and-rebate change, November 2026).
"""

from __future__ import annotations

ODDS_SCALE = 10**20
USDC_SCALE = 10**6
PM_SPORTS_TAKER_RATE = 0.05


def sx_prob(raw: str | int) -> float:
    return int(raw) / ODDS_SCALE


def sx_usdc(raw: str | int) -> float:
    return int(raw) / USDC_SCALE


def pm_taker_fee(p: float, rate: float = PM_SPORTS_TAKER_RATE) -> float:
    """Polymarket taker fee per share at price p."""
    return rate * p * (1.0 - p)


def sx_payout_fee(price: float, rate: float) -> float:
    """SX fee per share on a leg bought at `price`, charged only if it wins."""
    return rate * (1.0 - price)


def maker_hedge_edge(
    t: float, pm_ask_x: float, sx_maker_rate: float, pm_rate: float = PM_SPORTS_TAKER_RATE
) -> float:
    """Guaranteed edge per share for an SX maker hedged on Polymarket.

    An SX taker bought outcome X at price t, so the maker (us) holds not-X at 1 - t.
    We hedge by taking X on Polymarket at its ask. One leg pays $1 in every outcome.
    - X happens: PM leg pays 1 (no SX fee: our SX leg lost).
    - not-X happens: SX leg pays 1 - r_sx * t (fee on profit t).
    Worst case: t - ask - pm_fee - r_sx * t.
    """
    return t - pm_ask_x - pm_taker_fee(pm_ask_x, pm_rate) - sx_payout_fee(1.0 - t, sx_maker_rate)


def taker_arb_edge(
    t: float, pm_ask_not_x: float, sx_taker_rate: float, pm_rate: float = PM_SPORTS_TAKER_RATE
) -> float:
    """Guaranteed edge per share for taking X on SX at t and not-X on Polymarket.

    - X happens: SX leg pays 1 - r_sx * (1 - t).
    - not-X happens: PM leg pays 1.
    Worst case: 1 - t - ask(not-X) - pm_fee - r_sx * (1 - t).
    """
    return (
        1.0
        - t
        - pm_ask_not_x
        - pm_taker_fee(pm_ask_not_x, pm_rate)
        - sx_payout_fee(t, sx_taker_rate)
    )
