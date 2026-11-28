"""Candidate pairs by IDF-weighted word and bigram overlap (paper App. B.2.1).

Per contract: up to 8 cross-event and 3 same-event partners. Pairs inside one
venue group (negRisk / Kalshi mutually exclusive: L1 already covers them) and
pairs whose trading windows don't overlap are excluded. Groups of 3–12 are
left for a later version: v1 proposes pairs only.
"""
from __future__ import annotations

import math
import re
from collections import defaultdict

from .catalog import Contract

_STOP = set("""a an the of in on at by for to and or is be will will? does do than this that with from vs vs. before after
during as it its yes no what who which when how""".split())
_TOKEN = re.compile(r"[a-z0-9$%][a-z0-9$%.,'-]*")


def tokens(text: str) -> list[str]:
    words = [w.strip(".,'?-") for w in _TOKEN.findall(text.lower())]
    words = [w for w in words if w and w not in _STOP]
    return words + [f"{a} {b}" for a, b in zip(words, words[1:])]


def pairs(contracts: list[Contract], cross_event: int = 8, same_event: int = 3, min_score: float = 0.25,
          max_df: float = 0.02) -> list[tuple[Contract, Contract, float]]:
    n = len(contracts)
    toks = [set(tokens(c.question)) for c in contracts]
    df: dict[str, int] = defaultdict(int)
    for ts in toks:
        for t in ts:
            df[t] += 1
    # Terms in more than max_df of contracts carry no signal and blow up the index.
    idf = {t: math.log(n / d) for t, d in df.items() if d / n <= max_df and d > 1}
    index: dict[str, list[int]] = defaultdict(list)
    for i, ts in enumerate(toks):
        for t in ts:
            if t in idf:
                index[t].append(i)
    norm = [math.sqrt(sum(idf.get(t, 0) ** 2 for t in ts)) or 1.0 for ts in toks]
    seen: set[tuple[int, int]] = set()
    out = []
    for i, ci in enumerate(contracts):
        scores: dict[int, float] = defaultdict(float)
        for t in toks[i]:
            w = idf.get(t)
            if w is None:
                continue
            for j in index[t]:
                if j != i:
                    scores[j] += w * w
        ranked = sorted(((s / (norm[i] * norm[j]), j) for j, s in scores.items()), reverse=True)
        took = {"cross": 0, "same": 0}
        for score, j in ranked:
            if score < min_score:
                break
            cj = contracts[j]
            if ci.group_id and ci.group_id == cj.group_id:
                continue  # L1's
            if ci.end and cj.end and (min(ci.end, cj.end) < max(ci.start, cj.start)):
                continue  # windows don't overlap
            kind = "same" if ci.event_id and ci.event_id == cj.event_id else "cross"
            if took[kind] >= (same_event if kind == "same" else cross_event):
                continue
            took[kind] += 1
            key = (min(i, j), max(i, j))
            if key in seen:
                continue
            seen.add(key)
            out.append((contracts[key[0]], contracts[key[1]], score))
    return out
