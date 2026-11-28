"""Cross-venue game catalog: one canonical game per real fixture, every venue's outcomes on it.

Matching: same sport, both team names match (match.name_score >= 0.5, either order), and
start times within the larger of the two venues' tolerances. Kalshi only publishes an
occurrence time near the end of the game, so its tolerance is wide (8 h).

Canonical orientation: team_a / team_b come from the first venue that listed the game;
"home" in a canonical Contract means team_a. A venue that lists the teams the other way
round has its contract sides swapped.

Contract normalisation: in sports without ties (basketball, hockey) "win" == "ml".
"""

from __future__ import annotations

import itertools
from dataclasses import dataclass, field, replace

from ..guarantee import Contract
from ..match import MIN_SCORE, name_score
from .base import VenueMarket

START_TOL_S = {"kalshi": 8 * 3600}
DEFAULT_TOL_S = 2700
NO_TIES = {"basketball", "hockey"}


def tol(venue: str) -> float:
    return START_TOL_S.get(venue, DEFAULT_TOL_S)


def normalise(c: Contract, sport: str) -> Contract:
    if sport in NO_TIES and c.kind == "win":
        return replace(c, kind="ml")
    return c


def swap(c: Contract) -> Contract:
    if c.side is None:
        return c
    return replace(c, side="away" if c.side == "home" else "home")


@dataclass
class Game:
    gid: int
    sport: str
    team_a: str
    team_b: str
    start: float
    start_venue: str
    # (venue, key) -> (market, canonical contract)
    outcomes: dict[tuple[str, str], tuple[VenueMarket, Contract]] = field(default_factory=dict)

    @property
    def venues(self) -> set[str]:
        return {v for v, _ in self.outcomes}

    def label(self) -> str:
        return f"{self.team_a} vs {self.team_b}"


class Catalog:
    def __init__(self) -> None:
        self.games: dict[int, Game] = {}
        self._ids = itertools.count(1)
        self.by_key: dict[tuple[str, str], int] = {}

    def _orient(self, g: Game, t1: str, t2: str) -> bool | None:
        """True if (t1, t2) == (a, b), False if swapped, None if not this game."""
        same = min(name_score(t1, g.team_a), name_score(t2, g.team_b))
        rev = min(name_score(t1, g.team_b), name_score(t2, g.team_a))
        if max(same, rev) < MIN_SCORE or same == rev:
            return None
        return same > rev

    def find(
        self, sport: str, t1: str, t2: str, start: float, venue: str
    ) -> tuple[Game, bool] | None:
        best = None
        for g in self.games.values():
            if g.sport != sport or abs(g.start - start) > max(tol(venue), tol(g.start_venue)):
                continue
            o = self._orient(g, t1, t2)
            if o is None:
                continue
            d = abs(g.start - start)
            if best is None or d < best[2]:
                best = (g, o, d)
        return (best[0], best[1]) if best else None

    def add(self, vm: VenueMarket) -> tuple[Game, Contract]:
        hit = self.find(vm.sport, vm.team1, vm.team2, vm.start, vm.venue)
        if hit:
            g, same = hit
            # Prefer an exact kickoff over Kalshi's occurrence time.
            if g.start_venue in START_TOL_S and vm.venue not in START_TOL_S:
                g.start, g.start_venue = vm.start, vm.venue
        else:
            g = Game(next(self._ids), vm.sport, vm.team1, vm.team2, vm.start, vm.venue)
            self.games[g.gid] = g
            same = True
        c = normalise(vm.contract if same else swap(vm.contract), vm.sport)
        g.outcomes[(vm.venue, vm.key)] = (vm, c)
        self.by_key[(vm.venue, vm.key)] = g.gid
        return g, c

    def prune(self, before: float) -> None:
        """Drop games that started before `before` (seconds)."""
        for gid in [gid for gid, g in self.games.items() if g.start < before]:
            for k in self.games[gid].outcomes:
                self.by_key.pop(k, None)
            del self.games[gid]
