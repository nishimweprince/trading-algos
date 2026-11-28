import pytest

from sx_paper.detector import Detector, Outcome
from sx_paper.guarantee import Contract

H, A = Contract("ml", side="home"), Contract("ml", side="away")


def o(key, venue, c, ask, size=500, delay=0.0):
    return Outcome(key, venue, c, ask, size, taker_delay_s=delay)


def test_synthetic_3c_gap_detected_and_sized():
    d = Detector("basketball")
    c = d.scan([o("pm:h", "pm", H, 0.485, 300), o("pm:a", "pm", A, 0.485, 200)])
    assert len(c) == 1
    assert c[0].g_per_share == pytest.approx(0.03 - 2 * 0.05 * 0.485 * 0.515)
    assert c[0].qty == 200


def test_2c_gap_at_50c_rejected_on_fees():
    d = Detector("basketball")
    assert d.scan([o("pm:h", "pm", H, 0.49), o("pm:a", "pm", A, 0.49)]) == []


def test_cross_venue_and_ladder_found_together():
    d = Detector("basketball", min_g_on_capital=0.0)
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
    d = Detector("soccer", min_g_on_capital=0.0)
    outs = [
        o("pm:h", "pm", Contract("win", side="home"), 0.40),
        o("sx:d", "sx", Contract("draw"), 0.26),
        o("pm:a", "pm", Contract("win", side="away"), 0.30),
    ]
    c = d.scan(outs)
    assert any(len(x.legs) == 3 for x in c)


def test_leg_order_puts_delayed_sx_first():
    d = Detector("basketball")
    c = d.scan([o("sx:h", "sx", H, 0.46, 900, delay=4.0), o("pm:a", "pm", A, 0.50, 100)])[0]
    assert d.leg_order(c)[0].key == "sx:h"
