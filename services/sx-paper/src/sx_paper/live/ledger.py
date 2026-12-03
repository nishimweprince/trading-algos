"""SQLite ledger (WAL) of the live trader: orders, fills (positions), hedges, log.

One database per mode (live / shadow) so shadow never mixes into live P&L. Positions that are
not settled are reloaded at start, so capital at risk survives a restart.
"""

from __future__ import annotations

import json
import sqlite3
import time
from dataclasses import asdict, dataclass, field

from ..units import pm_taker_fee

SCHEMA = """
CREATE TABLE IF NOT EXISTS orders (
  id TEXT PRIMARY KEY, client_id TEXT, mh TEXT, x_one INTEGER, strat TEXT, event TEXT,
  q REAL, stake REAL, posted REAL, ended REAL, status TEXT, reason TEXT, digest_ok INTEGER);
CREATE TABLE IF NOT EXISTS fills (
  id TEXT PRIMARY KEY, ts REAL, strat TEXT, data TEXT);
CREATE TABLE IF NOT EXISTS hedges (
  ts REAL, fill_id TEXT, token TEXT, want REAL, got REAL, avg REAL, lim REAL,
  status TEXT, err TEXT, ms REAL);
CREATE TABLE IF NOT EXISTS log (ts REAL, kind TEXT, msg TEXT);
"""


@dataclass
class Position:
    """One SX fill of one of our maker orders (we sold X to a taker at q)."""

    id: str
    order_id: str
    strat: str  # "B" | "C"
    mh: str
    x_one: bool  # X (what the taker bought) is SX outcome one
    event: str
    league: str
    label: str
    token_x: str
    game_time: float
    q: float  # taker's price for X
    shares: float  # N: taker shares; our SX stake = N * (1 - q)
    stake: float
    ts: float
    status: str = "MATCHED"
    hedged: float = 0.0  # shares of X bought on Polymarket
    hedge_cost: float = 0.0  # USDC paid (fee on top, see hedge_fee)
    hedge_fee: float = 0.0
    hedge_state: str = ""  # "", hedging, hedged, partial, unhedged, n/a
    ask_at_fill: float | None = None
    mid_at_fill: float | None = None
    close_mid: float | None = None
    settled: bool = False
    failed: bool = False
    settle_pnl: float | None = None
    shadow: bool = False
    notes: list[str] = field(default_factory=list)

    def unhedged_shares(self) -> float:
        return 0.0 if self.strat != "B" else max(0.0, self.shares - self.hedged)

    def unhedged_risk(self) -> float:
        return self.unhedged_shares() * (1.0 - self.q)

    def excess_shares(self) -> float:
        """B: Polymarket shares of X bought beyond the SX fill (a plain long X position)."""
        return 0.0 if self.strat != "B" else max(0.0, self.hedged - self.shares)

    def locked(self) -> float:
        """B: profit locked on the matched shares (q - price - PM fee per share). Shares
        hedged beyond the fill carry their share of cost and fee into mark(), not here."""
        if self.strat != "B" or self.hedged <= 0:
            return 0.0
        h = min(self.hedged, self.shares)
        frac = h / self.hedged
        return h * self.q - (self.hedge_cost + self.hedge_fee) * frac

    def mark(self, mid_x: float | None) -> float:
        """Marked P&L: locked part + unhedged shares (short X at q) and over-hedged shares
        (long X at their cost) at Polymarket's mid of X."""
        if self.settled and self.settle_pnl is not None:
            return self.settle_pnl
        un = self.unhedged_shares() if self.strat == "B" else self.shares
        m = 0.0 if mid_x is None else un * (self.q - mid_x)
        ex = self.excess_shares()
        if ex > 0:
            cost_ex = (self.hedge_cost + self.hedge_fee) * ex / self.hedged
            m += (ex * mid_x if mid_x is not None else 0.0) - cost_ex
        return self.locked() + m

    def clv(self) -> float | None:
        return None if self.close_mid is None else self.q - self.close_mid


def hedge_fee(shares: float, avg: float) -> float:
    return shares * pm_taker_fee(avg)


class Ledger:
    def __init__(self, path: str) -> None:
        self.db = sqlite3.connect(path, isolation_level=None, check_same_thread=False)
        self.db.execute("PRAGMA journal_mode=WAL")
        self.db.execute("PRAGMA synchronous=NORMAL")
        self.db.executescript(SCHEMA)

    def order(self, o, status: str, reason: str = "") -> None:
        self.db.execute(
            "INSERT INTO orders VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET "
            "status=excluded.status, reason=excluded.reason, ended=excluded.ended",
            (
                o.id,
                o.client_id,
                o.mh,
                int(o.x_one),
                o.strat,
                o.event,
                o.q,
                o.stake,
                o.posted,
                time.time() if status != "ACTIVE" else None,
                status,
                reason,
                None if o.digest_ok is None else int(o.digest_ok),
            ),
        )

    def fill(self, p: Position) -> None:
        self.db.execute(
            "INSERT INTO fills VALUES (?,?,?,?) ON CONFLICT(id) DO UPDATE SET data=excluded.data",
            (p.id, p.ts, p.strat, json.dumps(asdict(p))),
        )

    def hedge(self, fill_id, token, want, got, avg, lim, status, err, ms) -> None:
        self.db.execute(
            "INSERT INTO hedges VALUES (?,?,?,?,?,?,?,?,?,?)",
            (time.time(), fill_id, token, want, got, avg, lim, status, err, ms),
        )

    def log(self, kind: str, msg: str) -> None:
        self.db.execute("INSERT INTO log VALUES (?,?,?)", (time.time(), kind, msg))

    def positions(self, since: float = 0.0) -> list[Position]:
        out = []
        for (data,) in self.db.execute(
            "SELECT data FROM fills WHERE ts >= ? ORDER BY ts", (since,)
        ):
            d = json.loads(data)
            out.append(Position(**d))
        return out
