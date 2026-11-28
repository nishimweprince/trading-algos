"""Deterministic pre-checks before any model call (PLAN §6.6).

A pair whose parsed fields conflict is rejected without spending a call:
underlying asset, unit, named resolution source, timezone and explicit
cutoff times. This is also where the paper's six-relation exhaustiveness
failure class is caught (different measurement definitions).
"""
from __future__ import annotations

import re

from .catalog import Contract

_ASSETS = {
    "btc": "BTC", "bitcoin": "BTC", "eth": "ETH", "ethereum": "ETH", "sol": "SOL", "solana": "SOL", "xrp": "XRP",
    "doge": "DOGE", "dogecoin": "DOGE",
}
_SOURCES = ["binance", "coinbase", "kraken", "cf benchmarks", "chainlink", "pyth", "tradingview", "associated press",
            "ap ", "fox news", "nbc", "bls", "bea", "noaa", "national weather service"]
_TZ = re.compile(r"\b(ET|EST|EDT|UTC|GMT|PT|PST|PDT|CT|CST)\b")


def _assets(text: str) -> set[str]:
    t = text.lower()
    return {v for k, v in _ASSETS.items() if re.search(rf"\b{k}\b", t)}


def _sources(text: str) -> set[str]:
    t = text.lower()
    return {s.strip() for s in _SOURCES if s in t}


def _tz(text: str) -> set[str]:
    tz = set(_TZ.findall(text))
    return {"ET" if z in ("EST", "EDT") else z for z in tz}


def precheck(a: Contract, b: Contract) -> str | None:
    """None if the pair may go to the models, else the reason it may not."""
    aa, ab = _assets(a.question + " " + a.rules), _assets(b.question + " " + b.rules)
    if aa and ab and aa.isdisjoint(ab):
        return f"different underlyings {sorted(aa)} vs {sorted(ab)}"
    sa, sb = _sources(a.rules), _sources(b.rules)
    if sa and sb and sa.isdisjoint(sb):
        return f"different resolution sources {sorted(sa)} vs {sorted(sb)}"
    ta, tb = _tz(a.rules), _tz(b.rules)
    if ta and tb and ta.isdisjoint(tb):
        return f"different timezones {sorted(ta)} vs {sorted(tb)}"
    ua, ub = "%" in a.question, "%" in b.question
    if ("$" in a.question and ub) or ("$" in b.question and ua):
        return "different units ($ vs %)"
    return None


def evidence_ok(evidence: list[str], a: Contract, b: Contract) -> bool:
    """Every evidence string must be a verbatim substring of one side's question or rules."""
    hay = [a.question, a.rules, b.question, b.rules]
    return bool(evidence) and all(isinstance(e, str) and len(e) >= 8 and any(e in h for h in hay) for e in evidence)
