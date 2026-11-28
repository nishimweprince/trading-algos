"""Catalog files written by cmb_catalog (replay format) into flat contract records.

Rules hashes use the same FNV-1a 64 as the C++ side (model::fnv1a64), over the
same text (Polymarket description; Kalshi rules_primary + "\\n" + rules_secondary),
so the loader can drop relations whose rules changed after the audit.
"""
from __future__ import annotations

import gzip
import json
from dataclasses import dataclass, field
from datetime import datetime
from pathlib import Path


def fnv1a64(text: str) -> int:
    h = 1469598103934665603
    for b in text.encode("utf-8"):
        h ^= b
        h = (h * 1099511628211) & 0xFFFFFFFFFFFFFFFF
    return h


def _unix(s: str | None) -> int:
    if not s:
        return 0
    try:
        return int(datetime.fromisoformat(s.replace("Z", "+00:00").replace(" ", "T")).timestamp())
    except ValueError:
        return 0


@dataclass
class Contract:
    venue: str  # "P" | "K"
    key: str
    question: str
    rules: str
    event_id: str = ""
    group_id: str = ""
    start: int = 0  # Polymarket startDate (creation)
    end: int = 0
    extra: dict = field(default_factory=dict)

    @property
    def id(self) -> str:
        return f"{self.venue}:{self.key}"

    @property
    def rules_hash(self) -> int:
        return fnv1a64(self.rules)


def _lines(path: Path):
    opener = gzip.open if path.suffix == ".gz" else open
    with opener(path, "rt", encoding="utf-8") as f:
        for line in f:
            if line.strip():
                yield json.loads(line)


def load(paths: list[Path]) -> list[Contract]:
    out: dict[str, Contract] = {}
    for p in paths:
        for rec in _lines(Path(p)):
            t = rec.get("type")
            if t == "gamma":
                d = rec["data"]
                markets = d if isinstance(d, list) else d.get("markets") or d.get("data") or []
                for m in markets:
                    if m.get("closed") or not m.get("conditionId"):
                        continue
                    ev = (m.get("events") or [{}])[0]
                    c = Contract("P", m["conditionId"], m.get("question") or "", m.get("description") or "",
                                 event_id=str(ev.get("id", "")), group_id=m.get("negRiskMarketID") or "" if m.get("negRisk") else "",
                                 start=_unix(m.get("startDate")), end=_unix(m.get("endDate")))
                    out[c.id] = c
            elif t in ("kalshi_events", "kalshi_event"):
                d = rec["data"]
                events = d.get("events") if "events" in d else [d.get("event", d)]
                for ev in events:
                    for m in ev.get("markets", []):
                        if m.get("status") not in (None, "active", "open"):
                            continue
                        rules = (m.get("rules_primary") or "") + "\n" + (m.get("rules_secondary") or "")
                        c = Contract("K", m["ticker"], m.get("title") or "", rules, event_id=ev.get("event_ticker", ""),
                                     group_id=ev.get("event_ticker", "") if ev.get("mutually_exclusive") else "",
                                     end=_unix(m.get("close_time")))
                        out[c.id] = c
    return list(out.values())
