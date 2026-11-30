import random

from sx_paper.probe.live import compact_shards
from sx_paper.probe.report import Series, merge_windows, windowed_series


def test_compact_shards_retires_mostly_dead_shards():
    shards = [["a", "b", "c", "d"], ["e", "f"], [], ["g", "h", "i"]]
    live = {"a", "b", "c", "e", "g"}
    retire, keep = compact_shards(shards, live)
    # shard 0: 3/4 live, kept; shard 1: 1/2 live, kept (not below half); shard 3: 1/3 live
    assert retire == [3]
    assert keep == ["g"]


def test_compact_shards_all_dead():
    retire, keep = compact_shards([["x", "y"]], set())
    assert retire == [0] and keep == []


def test_merge_windows():
    assert merge_windows([(5, 9), (1, 3), (2, 6), (20, 30)]) == ([1, 20], [9, 30])


def test_windowed_series_matches_full_series_inside_windows():
    rng = random.Random(7)
    full: dict = {}
    rows = []
    for k in ("a", "b"):
        t = 0
        s = Series()
        for _ in range(3000):
            t += rng.choice((1, 2, 5, 50, 400))  # bursts and long quiet gaps
            tup = (t, rng.random(), rng.random(), 1.0, 1.0)
            s.t.append(t)
            s.rows.append(tup)
            rows.append((k, t, tup))
        full[k] = s
    rows.sort(key=lambda r: r[1])  # interleaved, as in pm_top files
    need = {}
    for k in full:
        end = full[k].t[-1]
        need[k] = [(lo, lo + rng.randint(0, 300)) for lo in rng.sample(range(-100, end + 500), 60)]
    ws = {k: merge_windows(v) for k, v in need.items()}
    lean = windowed_series(iter(rows), ws)
    kept = sum(len(s.rows) for s in lean.values())
    assert kept < sum(len(s.rows) for s in full.values())
    for k, wins in need.items():
        for lo, hi in wins:
            for q in range(lo, hi + 1, 7):
                got = lean[k].at(q) if k in lean else None
                assert got == full[k].at(q), (k, q)


def test_gate_requires_clustered_t_and_positive_weighted_mean():
    from sx_paper.probe.report import gate

    good = [
        {"edge_real": 0.009 + 0.002 * (i % 3), "shares": 10.0, "eventId": f"e{i % 60}"}
        for i in range(320)
    ]
    assert gate(good)["pass"]
    # one huge losing fill drags the share-weighted mean below 0; per-fill mean stays high
    bad = good + [{"edge_real": -0.5, "shares": 1e5, "eventId": "e0"}]
    g = gate(bad)
    assert g["mean"] > 0.5 and g["mean_w"] < 0 and not g["pass"]
