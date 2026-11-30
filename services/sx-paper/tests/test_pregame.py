import argparse
import gzip
import json
import time
import zlib

from sx_paper.probe.pregame import THETA, Follower, GzTail, Ledger

T0 = 1_796_000_000.0  # window start
GAME = T0 + 3600.0


def iso(ts: float) -> str:
    return time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime(ts)) + f".{int(ts * 1000) % 1000:03d}Z"


def hour(ts: float) -> str:
    return time.strftime("%Y%m%dT%H", time.gmtime(ts))


def bet(tid: str, bt: float, t: float, stake: float = 100.0, one: bool = True) -> dict:
    return {
        "tradeId": tid,
        "marketHash": "0xm",
        "isBettingOutcomeOne": one,
        "betTime": iso(bt),
        "gameTime": iso(GAME),
        "weightedAverageOdds": str(int(round(t * 1e20))),
        "totalStake": str(int(stake * 1e6)),
        "outcomeLabel": "Home",
        "t_rx": int((bt + 2) * 1e9),
    }


def top(ts: float, bb: float, ba: float, k: int = 0) -> dict:
    return {"t": int(ts * 1e9), "s": None, "k": k, "bb": bb, "bs": 100.0, "ba": ba, "as": 100.0}


def write_run(d, tape, tops) -> None:
    stamp = time.strftime("%Y%m%dT%H%M%S", time.gmtime(T0))
    (d / f"map-{stamp}.json").write_text(
        json.dumps(
            [
                {
                    "marketHash": "0xm",
                    "outcome_one": True,
                    "token_x": "TOKX",
                    "token_not_x": "TOKN",
                    "league": "Serie A",
                    "sportId": 5,
                    "gameTime": GAME,
                    "eventId": "E1",
                    "type": 1,
                    "delay_s": 1.0,
                }
            ]
        )
    )
    (d / "tokens.jsonl").write_text(json.dumps({"i": 0, "k": "TOKX"}) + "\n")
    for name, rows, key in (("sx_tape", tape, "t_rx"), ("pm_top", tops, "t")):
        by: dict = {}
        for r in rows:
            by.setdefault(hour(r[key] / 1e9), []).append(r)
        for h, rs in by.items():
            with gzip.open(d / f"{name}-{h}.jsonl.gz", "at", compresslevel=1) as f:
                for r in rs:
                    f.write(json.dumps(r) + "\n")


def args(d, registered=T0, end=T0 + 7 * 86400):
    return argparse.Namespace(run_dir=str(d), registered=registered, end=end)


def test_quote_rule_and_clv(tmp_path):
    tops = [top(T0 + 300, 0.49, 0.50), top(T0 + 900, 0.47, 0.48), top(GAME - 30, 0.46, 0.47)]
    tops.append(top(GAME + 5, 0.30, 0.31))  # after kick-off: must not be the close
    tape = [
        bet("up", T0 + 600, 0.505),  # mid 0.495 -> gap +1.0¢ -> up
        bet("below", T0 + 610, 0.497),  # gap +0.2¢ -> below θ
        bet("guard", T0 + 620, 0.60),  # gap +10.5¢ -> mapping guard
        bet("other", T0 + 1000, 0.50, one=False),  # unmapped outcome
    ]
    write_run(tmp_path, tape, tops)
    f = Follower(args(tmp_path))
    f.step()
    by = {r["tradeId"]: r for r in f.L.rows}
    assert set(by) == {"up", "below", "guard"}
    assert by["up"]["why"] == "up" and by["up"]["quote_ok"]
    assert by["below"]["why"] == "below_theta"
    assert by["guard"]["why"] == "guard"
    # close = mid at game time = (0.46 + 0.47) / 2, not the post-kick-off book
    assert abs(by["up"]["close"] - 0.465) < 1e-9
    assert abs(by["up"]["clv"] - (0.505 - 0.465)) < 1e-9
    assert abs(by["up"]["mark60"] - (0.505 - 0.495)) < 1e-9
    g = f.L.gate()
    assert g["fills"] == 1 and abs(g["profit"] - 0.04 * (100 / 0.505) * 0.25) < 1e-9
    assert f.L.counts["unmapped"] == 1


def test_registration_cut(tmp_path):
    tops = [top(T0 + 300, 0.49, 0.50), top(T0 + 1500, 0.49, 0.50)]
    tops += [top(GAME - 30, 0.46, 0.47), top(GAME + 5, 0.3, 0.31)]
    tape = [bet("early", T0 + 600, 0.51), bet("late", T0 + 1800, 0.51)]
    write_run(tmp_path, tape, tops)
    f = Follower(args(tmp_path, registered=T0 + 1200))
    f.step()
    assert {r["tradeId"]: r["counted"] for r in f.L.rows} == {"early": False, "late": True}
    assert f.L.gate()["fills"] == 1
    sens = {x["theta_c"]: x["fills"] for x in f.L.sensitivity()}
    assert sens[100 * THETA] == 2  # exploratory table sees both


def test_in_play_and_wide_spread_skipped(tmp_path):
    tops = [top(T0 + 5, 0.45, 0.50), top(GAME + 5, 0.3, 0.31), top(GAME + 200, 0.3, 0.31)]
    tape = [bet("wide", T0 + 600, 0.52), bet("inplay", GAME + 100, 0.40)]
    write_run(tmp_path, tape, tops)
    f = Follower(args(tmp_path))
    f.step()
    assert [r["tradeId"] for r in f.L.rows] == ["wide"]
    assert f.L.rows[0]["why"] == "wide"
    assert f.L.counts["pregame_bets"] == 1


def test_follow_appended_rows(tmp_path):
    tops = [top(T0 + 5, 0.49, 0.50)]
    write_run(tmp_path, [bet("a", T0 + 600, 0.51)], tops)
    f = Follower(args(tmp_path))
    f.step()
    assert f.L.rows == [] and f.L.counts["pending"] == 1  # waiting for kick-off
    write_run(tmp_path, [], [top(GAME - 10, 0.48, 0.49), top(GAME + 1, 0.2, 0.21)])
    f.step()
    assert len(f.L.rows) == 1 and abs(f.L.rows[0]["clv"] - (0.51 - 0.485)) < 1e-9


def test_gztail_partial_flush_and_members(tmp_path):
    p = tmp_path / "x.jsonl.gz"
    raw = open(p, "wb")
    c = zlib.compressobj(1, zlib.DEFLATED, 31)
    raw.write(c.compress(b'{"a":1}\n{"a":'))
    raw.write(c.flush(zlib.Z_SYNC_FLUSH))
    raw.flush()
    t = GzTail(str(p))
    assert t.lines() == [b'{"a":1}']
    raw.write(c.compress(b"2}\n") + c.flush())
    c2 = zlib.compressobj(1, zlib.DEFLATED, 31)  # a reopened file: second gzip member
    raw.write(c2.compress(b'{"a":3}\n') + c2.flush())
    raw.close()
    assert t.lines() == [b'{"a":2}', b'{"a":3}']
    assert t.lines() == []


def test_ledger_sensitivity_no_rule_row():
    L = Ledger(T0, T0, T0 + 1)
    assert L.sensitivity()[-1]["theta_c"] is None


def test_combined_page_injects_card_into_probe_page():
    from sx_paper.probe.pregame_ui import PAGE, combined
    from sx_paper.probe.ui import PAGE as PROBE

    out = combined(PROBE)
    assert out.count('id="pg-card"') == 1 and "pgRefresh" in out
    assert out.index('id="pg-card"') < out.index('id="results"')  # first card
    assert combined("<html>no anchor</html>") == "<html>no anchor</html>"
    assert '"/api/pregame"' in PAGE
