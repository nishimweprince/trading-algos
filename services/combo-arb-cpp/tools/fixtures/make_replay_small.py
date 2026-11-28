"""Writes tests/fixtures/replay_small.jsonl: a hand-built recording for the
replay tests (one soccer match, one negRisk group, scripted windows).

    python3 tools/fixtures/make_replay_small.py > tests/fixtures/replay_small.jsonl
"""
import json

S = 1_000_000_000
T0 = 1_795_867_200 * S  # 2026-11-28T12:00:00Z
END_MATCH = "2026-11-29T20:00:00Z"
END_GROUP = "2026-12-31T12:00:00Z"
CANCEL = "If the match is cancelled with no make-up, this market resolves 50-50."


def mkt(cid, q, typ, yes, no, outcomes=("Yes", "No"), line=None, event="E1", title="NZ vs. Japan", end=END_MATCH, **kw):
    m = {
        "conditionId": cid, "question": q, "description": kw.pop("rules", CANCEL),
        "clobTokenIds": json.dumps([yes, no]), "outcomes": json.dumps(list(outcomes)), "orderMinSize": 5,
        "orderPriceMinTickSize": 0.01, "endDate": end, "secondsDelay": kw.pop("delay", 1),
        "events": [{"id": event, "title": title}],
    }
    if typ:
        m["sportsMarketType"] = typ
    if line is not None:
        m["line"] = line
    m.update(kw)
    return m


markets = [
    mkt("ex02", "Exact Score: NZ 0 - 2 Japan?", "soccer_exact_score", "t-ex02", "n-ex02"),
    mkt("o25", "NZ vs. Japan: O/U 2.5", "totals", "t-o25", "n-o25", ("Over", "Under"), 2.5),
    mkt("o35", "NZ vs. Japan: O/U 3.5", "totals", "t-o35", "n-o35", ("Over", "Under"), 3.5),
    mkt("mlh", "Will NZ win on 2026-11-29?", "moneyline", "t-mlh", "n-mlh", rules=CANCEL),
    mkt("mld", "Will NZ vs. Japan end in a draw?", "moneyline", "t-mld", "n-mld", rules=CANCEL),
    mkt("mla", "Will Japan win on 2026-11-29?", "moneyline", "t-mla", "n-mla", rules=CANCEL),
]
group_rules = "Resolves YES if this candidate wins. Exactly one market in this group resolves YES."
for k, name in enumerate(["Alpha", "Beta", "Gamma"]):
    markets.append(mkt(f"g{k}", f"Will {name} win the award?", None, f"t-g{k}", f"n-g{k}", event="G1",
                       title="Award winner", end=END_GROUP, rules=group_rules, negRisk=True,
                       negRiskMarketID="0xG1", groupItemTitle=name, delay=0, feeType="culture_fees",
                       feeRate=0.02))

out = [{"type": "gamma", "data": {"data": markets}}, {"type": "build"}]


def book(t, key, bid, ask, depth=200):
    return {"type": "book", "t": t, "exch": t, "venue": "P", "key": key,
            "bids": [[bid, depth], [round(bid - 0.01, 2), depth]],
            "asks": [[ask, depth], [round(ask + 0.01, 2), depth]]}


def level(t, key, side, px, size):
    return {"type": "level", "t": t, "exch": t, "venue": "P", "key": key, "side": side, "px": px, "size": size}


t = 1 * S
for key, bid, ask in [("ex02", 0.08, 0.10), ("o25", 0.55, 0.57), ("o35", 0.30, 0.32), ("mlh", 0.20, 0.22),
                      ("mld", 0.27, 0.29), ("mla", 0.50, 0.52), ("g0", 0.30, 0.33), ("g1", 0.30, 0.33),
                      ("g2", 0.30, 0.33)]:
    out.append(book(t, key, bid, ask))

# 2 s: Over 3.5 re-quotes above the Over 2.5 ask (implication window: O3.5 ⇒ O2.5).
out.append(book(2 * S, "o35", 0.62, 0.64))
out.append({"type": "trade", "t": 2 * S + 400_000_000, "venue": "P", "key": "o25", "px": 0.57, "size": 20,
            "side": "buy"})
# 3 s: it goes away.
out.append(book(3 * S, "o35", 0.30, 0.32))
# 4 s: the award group re-quotes with bids summing above 1 (basket sale window).
out.append(book(4 * S, "g0", 0.38, 0.41, 100))
out.append(book(4 * S, "g1", 0.36, 0.39, 100))
out.append(book(4 * S, "g2", 0.35, 0.38, 100))
# 5 s: the venue reports a different best for g2: book invalid, window closes.
out.append({"type": "best", "t": 5 * S, "venue": "P", "key": "g2", "bid": 0.31, "ask": 0.38})
# Settlement: 1-1 draw.
for key, v in [("ex02", 0), ("o25", 0), ("o35", 0), ("mlh", 0), ("mld", 1), ("mla", 0)]:
    out.append({"type": "resolve", "t": 90 * S, "venue": "P", "key": key, "value": v})
for key, v in [("g0", 1), ("g1", 0), ("g2", 0)]:
    out.append({"type": "resolve", "t": 91 * S, "venue": "P", "key": key, "value": v})

for o in out:
    if "t" in o:
        o["t"] += T0
    if "exch" in o:
        o["exch"] += T0
    print(json.dumps(o, separators=(",", ":")))
