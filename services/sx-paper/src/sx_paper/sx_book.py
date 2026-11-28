"""SX Bet order book state (orderbook_v3 channel). Needs an API key to subscribe.

Rules from docs.sx.bet (realtime-reliability, book-versioning):
- Delivery is at-least-once: dedupe on ctx.tags.messageId.
- Each orderbook_v3:{marketHash} publication is the FULL aggregated book; apply it
  only if its version is strictly greater than the one held.
- Seed from GET /orderbook-v3/snapshot/market after subscribing (same shape).
- Levels are in the MAKER frame: a maker level on outcome one at p is what a taker
  of outcome TWO pays (1 - p). `taker_asks` converts.

Field names in `_levels` ("percentageOdds", "totalSize") are UNVERIFIED until the
first keyed snapshot; check them against a real response in M1.

Connection (TODO M1, needs SX_API_KEY): Centrifugo client at
wss://realtime.sx.bet/connection/websocket with a token from
GET /user/realtime-token-v3/api-key (x-sx-api-key header, 30 req/min).
"""

from __future__ import annotations

from dataclasses import dataclass, field

from .units import sx_prob, sx_usdc


@dataclass
class SxBook:
    market_hash: str
    version: str = ""
    # maker levels: implied prob for the maker's outcome -> USDC the maker risks
    makers_on_one: dict[float, float] = field(default_factory=dict)
    makers_on_two: dict[float, float] = field(default_factory=dict)
    _seen: set[str] = field(default_factory=set)

    def apply(self, data: dict, message_id: str | None = None) -> bool:
        """Apply a snapshot/publication. Returns False if duplicate or not newer."""
        if message_id is not None:
            if message_id in self._seen:
                return False
            self._seen.add(message_id)
            if len(self._seen) > 10_000:
                self._seen.clear()
        v = str(data.get("version", ""))
        if self.version and not _newer(v, self.version):
            return False
        self.version = v
        self.makers_on_one = _levels(data.get("outcomeOne", []))
        self.makers_on_two = _levels(data.get("outcomeTwo", []))
        return True

    def taker_asks(self, outcome_one: bool) -> list[tuple[float, float]]:
        """[(taker price, shares)] best first, for a taker buying outcome one (or two).

        A maker betting outcome TWO at p2 with stake m is matched by takers of outcome
        one paying 1 - p2 per share. For N shares the taker stakes N(1 - p2) and the
        maker N * p2, so the level holds N = m / p2 shares.
        """
        makers = self.makers_on_two if outcome_one else self.makers_on_one
        rows = [(1.0 - p, m / p) for p, m in makers.items() if 0 < p < 1 and m > 0]
        return sorted(rows)


def _levels(rows) -> dict[float, float]:
    out: dict[float, float] = {}
    for r in rows:
        p = sx_prob(r["percentageOdds"]) if isinstance(r, dict) else sx_prob(r[0])
        m = sx_usdc(r["totalSize"] if isinstance(r, dict) else r[1])
        out[p] = out.get(p, 0.0) + m
    return out


def _newer(a: str, b: str) -> bool:
    """Versions compare as integers when numeric, else lexically (docs: 'strictly greater')."""
    if a.isdigit() and b.isdigit():
        return int(a) > int(b)
    return a > b
