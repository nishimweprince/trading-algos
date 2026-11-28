import pytest

from sx_paper.detector import Detector, Outcome
from sx_paper.guarantee import Contract

H, A = Contract("ml", side="home"), Contract("ml", side="away")


def o(key, venue, c, ask, size=500, delay=0.0):
    return Outcome(key, venue, c, ask, size, taker_delay_s=delay)


def test_synthetic_3c_gap_detected_and_sized():
    d = Detector("basketball", include_cancel=False)
    c = d.scan([o("pm:h", "pm", H, 0.485, 300), o("pm:a", "pm", A, 0.485, 200)])
    assert len(c) == 1
    assert c[0].g_per_share == pytest.approx(0.03 - 2 * 0.05 * 0.485 * 0.515)
    assert c[0].qty == 200


def test_2c_gap_at_50c_rejected_on_fees():
    d = Detector("basketball", include_cancel=False)
    assert d.scan([o("pm:h", "pm", H, 0.49), o("pm:a", "pm", A, 0.49)]) == []


def test_cross_venue_and_ladder_found_together():
    d = Detector("basketball", min_g_on_capital=0.0, include_cancel=False)
    outs = [
        o("sx:h", "sx", H, 0.46, delay=4.0),
        o("pm:a", "pm", A, 0.50),
        o("sx:o220", "sx", Contract("total", line=220.5, over=True), 0.50),
        o("sx:u224", "sx", Contract("total", line=224.5, over=False), 0.47),
    ]
    keys = {tuple(sorted(x.key for x in c.legs)) for c in d.scan(outs)}
    assert ("pm:a", "sx:h") in keys
    assert ("sx:o220", "sx:u224") in keys


def test_soccer_1x2_triple():
    d = Detector("soccer", min_g_on_capital=0.0, include_cancel=False)
    outs = [
        o("pm:h", "pm", Contract("win", side="home"), 0.40),
        o("sx:d", "sx", Contract("draw"), 0.26),
        o("pm:a", "pm", Contract("win", side="away"), 0.30),
    ]
    c = d.scan(outs)
    assert any(len(x.legs) == 3 for x in c)


def test_leg_order_puts_delayed_sx_first():
    d = Detector("basketball", include_cancel=False)
    c = d.scan([o("sx:h", "sx", H, 0.46, 900, delay=4.0), o("pm:a", "pm", A, 0.50, 100)])[0]
    assert d.leg_order(c)[0].key == "sx:h"


def test_cancel_state_rejects_sx_refund_vs_pm_5050_cheap_leg():
    # Played-game G is positive, but if the game is cancelled SX refunds 0.30 and PM pays 0.5
    # on a 0.66 leg: 0.80 back on ~0.97 spent.
    outs = [
        Outcome("sx:h", "sx", H, 0.30, 500),
        Outcome("pm:a", "pm", A, 0.66, 500, cancel_pay=0.5),
    ]
    assert Detector("basketball", min_g_on_capital=0.0).scan(outs) == []
    c = Detector("basketball", min_g_on_capital=0.0, include_cancel=False).scan(outs)
    assert c and c[0].g_play > 0


def test_tradable_flag_and_venues():
    outs = [
        Outcome(
            "kalshi:h",
            "kalshi",
            H,
            0.45,
            300,
            fee_rate=0.07,
            fee_kind="pm",
            cancel_pay=0.5,
            tradable=False,
        ),
        Outcome("pm:a", "pm", A, 0.50, 300, cancel_pay=0.5),
    ]
    c = Detector("basketball", min_g_on_capital=0.0).scan(outs)[0]
    assert not c.tradable and c.venues == ("kalshi", "pm")


def test_prefilter_keeps_g_aligned_with_the_right_pair():
    # Expensive outcomes first so the cost prefilter drops pairs and shifts indices.
    outs = [
        o("pm:x1", "pm", Contract("total", line=230.5, over=True), 0.80),
        o("pm:x2", "pm", Contract("total", line=210.5, over=False), 0.85),
        o("pm:h", "pm", H, 0.45, 300),
        o("pm:a", "pm", A, 0.45, 200),
    ]
    c = Detector("basketball", min_g_on_capital=0.0, include_cancel=False).scan(outs)
    assert len(c) == 1 and {x.key for x in c[0].legs} == {"pm:h", "pm:a"}
    assert c[0].g_per_share == pytest.approx(0.10 - 2 * 0.05 * 0.45 * 0.55)


def test_compressed_grid_matches_full_grid_on_random_games():
    import random

    from sx_paper.guarantee import Contract as C

    rnd = random.Random(7)
    for sport in ("basketball", "football"):
        for _ in range(40):
            outs = []
            base = rnd.choice([44, 210, 150])
            for k in range(rnd.randint(3, 9)):
                kind = rnd.choice(["ml", "spread", "total", "win"])
                side = rnd.choice(["home", "away"])
                if kind == "spread":
                    c = C(
                        "spread",
                        side=side,
                        line=rnd.choice([-1, 1]) * (rnd.randint(0, 15) + 0.5),
                        neg=rnd.random() < 0.3,
                    )
                elif kind == "total":
                    c = C("total", line=base + rnd.randint(-20, 20) + 0.5, over=rnd.random() < 0.5)
                elif kind == "win" and sport == "football":
                    c = C("win", side=side)
                else:
                    c = C("ml", side=side, void_on_tie=sport == "football" and rnd.random() < 0.5)
                outs.append(
                    Outcome(
                        f"x{k}",
                        rnd.choice(["pm", "sx", "matchbook"]),
                        c,
                        round(rnd.uniform(0.05, 0.6), 3),
                        100,
                    )
                )
            full = Detector(sport, min_g_on_capital=-10, compress=False).scan(outs)
            fast = Detector(sport, min_g_on_capital=-10, compress=True).scan(outs)

            def key(cs):
                return sorted(
                    (tuple(sorted(o.key for o in c.legs)), round(c.g_per_share, 9)) for c in cs
                )

            assert key(full) == key(fast)
