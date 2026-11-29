import pytest

from sx_paper.executor import EpisodeLeg, SimExecutor, Venue, run_episode, walk

PM = Venue("pm", rtt_s=0.03, taker_delay_s=0.0)
SX_LIVE = Venue("sx", rtt_s=0.05, taker_delay_s=4.0)


class Book:
    """Asks/bids that change at given times."""

    def __init__(self, asks, bids):
        self._asks, self._bids = asks, bids

    def _at(self, table, key, ts):
        rows = [lv for t0, lv in table.get(key, []) if t0 <= ts]
        return rows[-1] if rows else []

    def asks(self, key, ts):
        return self._at(self._asks, key, ts)

    def exit_bids(self, key, ts):
        return self._at(self._bids, key, ts)


def test_walk_alpha_and_limit():
    lv = [(0.50, 100), (0.51, 100), (0.53, 100)]
    got, avg = walk(lv, limit=0.51, qty=150, alpha=0.5)
    assert got == pytest.approx(100)
    assert avg == pytest.approx(0.505)


def test_sx_leg_fills_against_book_at_end_of_delay():
    # The gap is gone 4 s later: the SX taker leg arrives to a worse book and misses.
    book = Book({"sx:X": [(0.0, [(0.47, 500)]), (2.0, [(0.52, 500)])]}, {})
    ex = SimExecutor(book, alpha=1.0)
    f = ex.take("sx:X", SX_LIVE, limit=0.47, qty=100, t_send=0.0)
    assert f.qty == 0 and f.t_fill == pytest.approx(4.052)


def test_forced_leg2_miss_retries_then_unwinds_and_logs_loss():
    book = Book(
        asks={"pm:A": [(0.0, [(0.47, 1000)])], "pm:B": [(0.0, [(0.60, 1000)])]},
        bids={"pm:A": [(0.0, [(0.45, 1000)])]},
    )
    ex = SimExecutor(book, alpha=1.0)
    legs = [
        EpisodeLeg("pm:A", PM, limit=0.47, retry_limit=0.47),
        EpisodeLeg("pm:B", PM, limit=0.49, retry_limit=0.52),  # B moved to 0.60: miss, retry miss
    ]
    r = run_episode(ex, legs, qty=100, t0=0.0)
    assert r.leg_break and r.matched_qty == 0
    assert len([f for f in r.fills if f.key == "pm:B"]) == 2  # first try + one retry
    assert r.unwind_pnl == pytest.approx(100 * (0.45 - 0.47))


def test_full_fill_no_break():
    book = Book({"pm:A": [(0.0, [(0.47, 1000)])], "pm:B": [(0.0, [(0.49, 1000)])]}, {})
    r = run_episode(
        SimExecutor(book, alpha=0.5),
        [EpisodeLeg("pm:A", PM, 0.47, 0.47), EpisodeLeg("pm:B", PM, 0.49, 0.5)],
        100,
        0.0,
    )
    assert not r.leg_break and r.matched_qty == pytest.approx(100)


def test_sx_book_frames_and_versions():
    from sx_paper.sx_book import SxBook

    b = SxBook("0xabc")
    snap = {
        "version": "5",
        "outcomeOne": [],
        "outcomeTwo": [
            {
                "percentageOdds": "45000000000000000000",
                "size": "45000000",
                "newestOrderCreatedAtMs": 1,
            }
        ],
    }
    assert b.apply(snap, "m1")
    assert not b.apply(snap, "m1")  # duplicate delivery
    assert not b.apply({**snap, "version": "4"}, "m2")  # older version
    ((px, shares),) = b.taker_asks(outcome_one=True)
    assert px == pytest.approx(0.55) and shares == pytest.approx(
        100.0
    )  # $45 at 45% backs 100 shares
