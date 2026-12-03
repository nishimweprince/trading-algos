"""Map an SX Bet outcome to the Polymarket token that pays in exactly the same states.

Only contracts whose settlement provably matches are mapped:
- SX type 1 (soccer 1X2 binary, 90 min): "Team" / "Not Team" / "Tie" / "Not Tie"
  <-> Polymarket "Will Team win on <date>?" / "... end in a draw?" Yes/No (90 min).
- SX 226 (12 incl. OT) and 52 outside soccer (no draw) <-> Polymarket two-team moneyline.
- SX 342 / 3 spreads and 28 / 2 totals, HALF-POINT lines only (no push, no quarter
  split) <-> Polymarket spreads / totals at the same line.
Anything else is left unmapped. False omission is safe; a false match is not.
"""

from __future__ import annotations

import re
import unicodedata
from dataclasses import dataclass

from .poly import game_markets

SOCCER = 5

# SX leagueLabel -> Polymarket series id (Gamma /sports). Unlisted leagues stay unmapped.
SX_LEAGUE_TO_PM_SERIES: dict[str, int] = {
    "NBA": 10345,
    "NHL": 10346,
    "NFL": 12185,
    "NCAAF": 12756,
    "NCAA": 10470,  # men's college basketball (Polymarket cbb)
    "WNCAA": 10471,
    "English Premier League": 10188,
    "La Liga": 10193,
    "Serie A": 10203,
    "Ligue 1": 10195,
    "German Bundesliga": 10194,
    "German Bundesliga 2": 10670,
    "Champions League_UEFA": 10204,
    "Europa League_UEFA": 10209,
    "Major League Soccer": 10189,
    "Eredivisie": 10286,
    "Portugal Primeira Liga": 10330,
    "Liga MX": 10290,
    "Copa Libertadores": 10289,
    "Jupiler League": 12351,
    "Swiss Super League": 12319,
    "Super Lig": 10292,
    "Campeonato Brasileiro": 10359,
    "Brasileiro Serie B": 10973,
    "Liga Profesional": 10312,
    "Russian Premier League": 10313,
    "Super League Greece": 12356,
    "Superliga": 10363,
    "Allsvenskan": 11637,
    "Eliteserien": 10362,
    "Ekstraklasa Poland": 12320,
    "Serie B": 10676,
    "Japan J-League": 10360,
    "K1-League": 10444,
    "Premiership": 10674,
    "Primera A": 10964,
    "Coppa Italia": 10287,
    # European-day soccer with SX in-play markets (owner, 2026-12-03): B only trades in play
    "FA Cup England": 10314,  # Polymarket efa
    "The Championship": 10355,  # EFL Championship, Polymarket elc
    "Copa Del Rey": 10316,  # Polymarket cdr
    "Women's World Cup": 11846,  # SX lists the UEFA qualifiers here (Polymarket wwcquefa)
}

# Sport of each mapped SX league label (labels repeat across sports, e.g. "Premiership").
SX_LEAGUE_SPORT = {
    "NBA": 1,
    "NCAA": 1,
    "WNCAA": 1,
    "NHL": 2,
    "NFL": 8,
    "NCAAF": 8,
}  # others: soccer (5)

_STOP = {
    "fc",
    "cf",
    "sc",
    "ac",
    "afc",
    "cd",
    "ca",
    "sk",
    "fk",
    "the",
    "club",
    "de",
    "of",
    "and",
    "university",
    "w",
    "sp",
    "rj",
}


def _tokens(name: str) -> set[str]:
    s = unicodedata.normalize("NFKD", name).encode("ascii", "ignore").decode().lower()
    s = re.sub(r"[^a-z0-9 ]+", " ", s)
    return {w for w in s.split() if w not in _STOP and len(w) > 1}


# Words many team names share. In strict mode (live trading) a match must rest on at least
# one token outside this set: "Tarleton St" vs "Grambling St" and "Texas Southern" vs
# "Southern Miss" scored 0.5 on "st" / "southern" alone and mapped the wrong game
# (window 6, L21064873, a fake +14-42c edge).
GENERIC = {
    "st", "state", "saint", "san", "santa", "southern", "northern", "eastern", "western",
    "north", "south", "east", "west", "central", "city", "united", "utd", "tech", "college",
    "new", "real", "sporting", "athletic", "atletico", "inter", "union", "town", "county",
    "rovers", "wanderers", "albion", "athletico", "dynamo", "dinamo", "olympique", "racing",
    "deportivo", "lions", "bulls", "miami", "texas", "carolina", "florida", "georgia",
    "kentucky", "michigan", "ohio", "illinois", "indiana", "louisiana", "mississippi",
    "tennessee", "virginia", "washington", "kansas", "oklahoma", "arizona", "colorado",
    "nevada", "utah", "oregon", "iowa", "missouri", "alabama", "arkansas", "california",
    "connecticut", "maryland", "massachusetts", "minnesota", "nebraska", "wisconsin",
    "york", "los", "las", "la", "le", "el", "al", "us", "ud", "sd", "fc", "am",
}


def name_score(a: str, b: str, strict: bool = False) -> float:
    """Share of the shorter name's tokens found in the other (prefix match >= 4 chars counts).

    strict: 0 unless at least one matched token is not in GENERIC, whenever either name has
    a non-generic token ("Texas Southern" vs "Southern Miss" matches only on "southern").
    """
    ta, tb = _tokens(a), _tokens(b)
    if not ta or not tb:
        return 0.0
    hit, hit_specific = 0, 0
    small, big = (ta, tb) if len(ta) <= len(tb) else (tb, ta)
    for w in small:
        if w in big or (
            len(w) >= 4 and any(x.startswith(w) or w.startswith(x) for x in big if len(x) >= 4)
        ):
            hit += 1
            hit_specific += w not in GENERIC
    if strict and hit_specific == 0 and any(w not in GENERIC for w in ta | tb):
        return 0.0
    return hit / len(small)


MIN_SCORE = 0.5


@dataclass(frozen=True)
class SxLeg:
    kind: str  # "ml" | "win" | "draw" | "spread" | "total"
    team: str | None = None
    neg: bool = False  # soccer "Not Team" / "Not Tie"
    line: float | None = None
    over: bool | None = None


_SPREAD = re.compile(r"^(.*\S)\s+([+-]?\d+(?:\.\d+)?)$")
_TOTAL = re.compile(r"^(Over|Under)\s+(\d+(?:\.\d+)?)$")


def _half(x: float) -> bool:
    return abs((abs(x) % 1.0) - 0.5) < 1e-9


def parse_sx(trade: dict) -> SxLeg | None:
    """The bought outcome of a tape row as a payoff description, or None if unsupported."""
    t, sport, label = (
        trade.get("type"),
        trade.get("sportId"),
        (trade.get("outcomeLabel") or "").strip(),
    )
    if trade.get("isParlay") or not label:
        return None
    if t == 1:
        neg = label.startswith("Not ")
        base = label[4:] if neg else label
        if base.lower() in ("tie", "draw"):
            return SxLeg("draw", neg=neg)
        return SxLeg("win", team=base, neg=neg)
    if t == 226 or (t == 52 and sport != SOCCER):
        return SxLeg("ml", team=label)
    if t in (342, 3):
        m = _SPREAD.match(label)
        if not m or not _half(float(m.group(2))):
            return None
        return SxLeg("spread", team=m.group(1), line=float(m.group(2)))
    if t in (28, 2):
        m = _TOTAL.match(label)
        if not m or not _half(float(m.group(2))):
            return None
        return SxLeg("total", over=m.group(1) == "Over", line=float(m.group(2)))
    return None


def _title_teams(title: str) -> tuple[str, str] | None:
    base = title.split(" - ")[0]
    parts = re.split(r"\s+vs\.?\s+", base)
    return (parts[0], parts[1]) if len(parts) == 2 else None


@dataclass
class PmGame:
    teams: tuple[str, str]
    start: float
    markets: list[dict]


def group_games(events: list[dict], parse_ts) -> list[PmGame]:
    """Merge a game's Gamma events ("A vs. B", "A vs. B - More Markets", ...) into one."""
    games: dict[tuple[str, str], PmGame] = {}
    for e in events:
        teams = _title_teams(e.get("title", ""))
        if not teams or not e.get("startTime"):
            continue
        start = parse_ts(e["startTime"])
        key = (teams[0] + "|" + teams[1], e["startTime"])
        g = games.setdefault(key, PmGame(teams, start, []))
        g.markets += game_markets(e)
    return list(games.values())


def find_game(
    sx_team1: str,
    sx_team2: str,
    game_time: float,
    games: list[PmGame],
    max_dt_s: float = 2700,
    strict: bool = False,
) -> PmGame | None:
    """The PM game whose teams both match and whose start is within max_dt_s.

    None if there is no such game or the best match is a tie. strict (live trading): each
    team must match on a non-generic token (see GENERIC).
    """
    best, best_s, tie = None, 0.0, False
    for g in games:
        if abs(g.start - game_time) > max_dt_s:
            continue
        a, b = g.teams
        s1 = min(name_score(sx_team1, a, strict), name_score(sx_team2, b, strict))
        s2 = min(name_score(sx_team1, b, strict), name_score(sx_team2, a, strict))
        s = max(s1, s2)
        if s < MIN_SCORE:
            continue
        if s > best_s:
            best, best_s, tie = g, s, False
        elif s == best_s:
            tie = True
    return None if tie else best


def _pick(team: str, names: list[str]) -> int | None:
    s = [name_score(team, n) for n in names]
    i = max(range(len(s)), key=s.__getitem__)
    if s[i] < MIN_SCORE or s.count(s[i]) > 1:
        return None
    return i


@dataclass(frozen=True)
class Mapped:
    token_x: str  # PM token paying when the SX outcome pays
    token_not_x: str  # its complement
    pm_type: str
    delay_s: float  # Polymarket taker hold on this market


def map_leg(leg: SxLeg, game: PmGame) -> Mapped | None:
    ms = game.markets
    if leg.kind == "ml":
        for m in ms:
            if m["type"] == "moneyline" and "Yes" not in m["outcomes"]:
                i = _pick(leg.team, m["outcomes"])
                if i is not None:
                    return Mapped(m["tokens"][i], m["tokens"][1 - i], "moneyline", m["delay_s"])
        return None
    if leg.kind in ("win", "draw"):
        cands = [m for m in ms if m["type"] == "moneyline" and m["outcomes"] == ["Yes", "No"]]
        if leg.kind == "draw":
            hit = [
                m for m in cands if m["group"].startswith("Draw") or "draw" in m["question"].lower()
            ]
        else:
            named = [
                m
                for m in cands
                if not (m["group"].startswith("Draw") or "draw" in m["question"].lower())
            ]
            i = _pick(leg.team, [m["group"] or m["question"] for m in named]) if named else None
            hit = [named[i]] if i is not None else []
        if len(hit) != 1:
            return None
        m = hit[0]
        yes, no = m["tokens"]
        return (
            Mapped(no, yes, "moneyline", m["delay_s"])
            if leg.neg
            else Mapped(yes, no, "moneyline", m["delay_s"])
        )
    if leg.kind == "spread":
        for m in ms:
            if m["type"] != "spreads" or m["line"] is None:
                continue
            o0, o1 = m["outcomes"]
            if abs(m["line"] - leg.line) < 1e-9 and name_score(
                leg.team, o0
            ) >= MIN_SCORE > name_score(leg.team, o1):
                return Mapped(m["tokens"][0], m["tokens"][1], "spreads", m["delay_s"])
            if abs(m["line"] + leg.line) < 1e-9 and name_score(
                leg.team, o1
            ) >= MIN_SCORE > name_score(leg.team, o0):
                return Mapped(m["tokens"][1], m["tokens"][0], "spreads", m["delay_s"])
        return None
    if leg.kind == "total":
        for m in ms:
            if m["type"] == "totals" and m["line"] is not None and abs(m["line"] - leg.line) < 1e-9:
                if m["outcomes"] == ["Over", "Under"]:
                    i = 0 if leg.over else 1
                    return Mapped(m["tokens"][i], m["tokens"][1 - i], "totals", m["delay_s"])
        return None
    return None


def map_sx_market(
    market: dict, games: list[PmGame], strict: bool = False, max_dt_s: float = 2700
) -> list[dict]:
    """Both outcomes of an SX market object (GET /markets/active) mapped to Polymarket.

    Returns 0-2 rows {marketHash, outcome_one, token_x, token_not_x, pm_type, delay_s}.
    strict / max_dt_s: the live trader's tighter game match (the probe keeps the defaults).
    """
    gt = market.get("gameTime")
    if gt is None:
        return []
    game = find_game(
        market.get("teamOneName", ""),
        market.get("teamTwoName", ""),
        float(gt),
        games,
        max_dt_s=max_dt_s,
        strict=strict,
    )
    if not game:
        return []
    out = []
    for one, label in ((True, market.get("outcomeOneName")), (False, market.get("outcomeTwoName"))):
        leg = parse_sx(
            {
                "type": market.get("type"),
                "sportId": market.get("sportId"),
                "outcomeLabel": label,
                "isParlay": False,
            }
        )
        m = map_leg(leg, game) if leg else None
        if m:
            out.append(
                {
                    "marketHash": market["marketHash"],
                    "outcome_one": one,
                    "label": label,
                    **m.__dict__,
                }
            )
    return out
