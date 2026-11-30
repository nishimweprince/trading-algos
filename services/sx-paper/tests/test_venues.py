"""Venue parsers against real responses saved on 2026-11-29 (tests/fixtures)."""

import json
from pathlib import Path

import pytest

from sx_paper.guarantee import Contract
from sx_paper.venues import kalshi, matchbook, pmus, smarkets
from sx_paper.venues.base import VenueMarket
from sx_paper.venues.catalog import Catalog

FX = Path(__file__).parent / "fixtures"


def load(name):
    return json.loads((FX / name).read_text())


def test_kalshi_game_spread_total_parse():
    k = load("kalshi_markets.json")
    g = kalshi.parse_market(k["KXNBAGAME"][0], "basketball", "GAME")
    assert [vm.key.split(":")[1] for vm in g] == ["yes", "no"]
    assert g[0].team1 == "Orlando" and g[0].team2 == "Dallas"
    assert g[0].contract == Contract("win", side="home") and g[1].contract.neg
    sp = kalshi.parse_market(k["KXNBASPREAD"][0], "basketball", "SPREAD")[0]
    assert sp.contract == Contract(
        "spread", side="home", line=-7.5
    )  # Philadelphia wins by over 7.5
    tot = kalshi.parse_market(k["KXNBATOTAL"][0], "basketball", "TOTAL")[0]
    assert tot.contract == Contract("total", line=249.5, over=True)
    tie = kalshi.parse_market(k["KXEPLGAME"][0], "soccer", "GAME")[0]
    assert tie.contract == Contract("draw")
    assert all(vm.cancel_pay is None and not vm.tradable for vm in g)


def test_kalshi_no_side_is_one_minus_yes_bid():
    m = load("kalshi_markets.json")["KXNBAGAME"][0]
    q = kalshi.quotes(m, now=1.0)
    yes, no = q[f"{m['ticker']}:yes"], q[f"{m['ticker']}:no"]
    assert yes.ask == pytest.approx(float(m["yes_ask_dollars"]))
    assert no.ask == pytest.approx(1 - float(m["yes_bid_dollars"]))
    assert no.ask_size == pytest.approx(float(m["yes_bid_size_fp"]))


def test_kalshi_soccer_spread_and_total_titles():
    k = load("kalshi_markets.json")
    assert any(kalshi.parse_market(m, "soccer", "SPREAD") for m in k["KXEPLSPREAD"])
    assert any(kalshi.parse_market(m, "soccer", "TOTAL") for m in k["KXEPLTOTAL"])


def test_matchbook_parse_and_back_lay_prices():
    evs = load("matchbook_events.json")["events"]
    vms = [vm for e in evs for vm in matchbook.parse_event(e)]
    kinds = {vm.contract.kind for vm in vms}
    assert {"win", "draw", "ml", "total", "spread"} <= kinds
    assert all(vm.cancel_pay == "refund" and vm.tradable for vm in vms)
    # Back at 2.1: buy at 1/2.1. Lay at 1.9 on the other runner: not-X at 1 - 1/1.9.
    e = next(e for e in evs if e["name"].startswith("Brown Bears"))
    q = matchbook.event_quotes(e, now=1.0)
    ml = next(m for m in e["markets"] if m["market-type"] == "money_line")
    by_name = {r["name"]: r for r in ml["runners"]}
    af = by_name["Air Force Falcons"]
    back = max(p["decimal-odds"] for p in af["prices"] if p["side"] == "back")
    assert q[f"{af['id']}:back"].ask == pytest.approx(1 / back)
    bb = by_name["Brown Bears"]
    lay = min(p["decimal-odds"] for p in bb["prices"] if p["side"] == "lay")
    assert q[f"{bb['id']}:lay"].ask == pytest.approx(1 - 1 / lay)


def test_matchbook_rejects_whole_and_quarter_lines():
    r = {"name": "Liverpool -1.0", "handicap": -1.0}
    assert matchbook.runner_contract("handicap", r, "Liverpool", "Everton", "soccer") is None
    r = {"name": "Liverpool -1.5", "handicap": -1.5}
    assert matchbook.runner_contract("handicap", r, "Liverpool", "Everton", "soccer") == Contract(
        "spread", side="home", line=-1.5
    )


def test_pmus_nba_long_short_and_epl_three_way():
    nba = load("pmus_nba_events.json")["events"][0]
    vms = pmus.parse_event(nba, "basketball")
    assert {vm.key.rsplit(":", 1)[1] for vm in vms} == {"long", "short"}
    assert {vm.contract.side for vm in vms} == {"home", "away"}
    assert all(vm.cancel_pay == 0.5 and vm.fee_rate == pytest.approx(0.11) for vm in vms)
    epl = pmus.parse_event(load("pmus_epl_events.json")["events"][0], "soccer")
    kinds = sorted((vm.contract.kind, vm.contract.neg) for vm in epl)
    assert kinds.count(("draw", False)) == 1 and kinds.count(("win", False)) == 2


def test_pmus_book_short_side():
    b = load("pmus_book.json")
    slug = b["marketData"]["marketSlug"]
    q = pmus.book_quotes(slug, b, now=1.0)
    bid = float(b["marketData"]["bids"][0]["px"]["value"])
    assert q[f"{slug}:short"].ask == pytest.approx(1 - bid)


def test_smarkets_parse_and_bps_prices():
    s = load("smarkets.json")
    vms = smarkets.parse(s["event"], s["markets"], s["contracts"])
    assert {vm.contract.kind for vm in vms} >= {"ml"}
    assert all(vm.venue == "smarkets" for vm in vms)
    q = smarkets.quotes(s["quotes"], now=1.0)
    cid, book = next(iter(s["quotes"].items()))
    if book.get("offers"):
        assert q[cid].ask == pytest.approx(min(o["price"] for o in book["offers"]) / 10_000)


def _vm(venue, t1, t2, start, c, key):
    return VenueMarket(
        venue=venue,
        sport="basketball",
        team1=t1,
        team2=t2,
        start=start,
        contract=c,
        key=key,
        ref=key,
        label=key,
    )


def test_catalog_orients_sides_and_tolerates_kalshi_time():
    cat = Catalog()
    g, c = cat.add(
        _vm("pm", "Orlando Magic", "Washington Wizards", 1000.0, Contract("ml", side="home"), "a")
    )
    # Matchbook lists it the other way round: its "home" (team1) is the Wizards.
    g2, c2 = cat.add(
        _vm(
            "matchbook",
            "Washington Wizards",
            "Orlando Magic",
            1500.0,
            Contract("ml", side="home"),
            "b",
        )
    )
    assert g2 is g and c2 == Contract("ml", side="away")
    # Kalshi: occurrence ~3 h later, "win" normalised to "ml" in basketball.
    g3, c3 = cat.add(
        _vm("kalshi", "Orlando", "Washington", 1000.0 + 3 * 3600, Contract("win", side="home"), "c")
    )
    assert g3 is g and c3 == Contract("ml", side="home")
    g4, _ = cat.add(
        _vm(
            "pm",
            "Orlando Magic",
            "Washington Wizards",
            1000.0 + 86400,
            Contract("ml", side="home"),
            "d",
        )
    )
    assert g4 is not g


def test_matchbook_first_half_and_suspended_markets_are_dropped():
    e = {
        "id": 1,
        "name": "A United at B City",
        "sport-id": 15,
        "status": "open",
        "start": "2026-11-28T21:40:00.000Z",
        "markets": [
            {
                "name": "1st Half Total",
                "market-type": "total",
                "status": "open",
                "runners": [
                    {
                        "id": 11,
                        "name": "OVER 0.5",
                        "handicap": 0.5,
                        "status": "open",
                        "prices": [{"side": "back", "decimal-odds": 2.9, "available-amount": 39.0}],
                    }
                ],
            },
            {
                "name": "Total",
                "market-type": "total",
                "status": "suspended",
                "live": True,
                "runners": [
                    {
                        "id": 12,
                        "name": "OVER 0.5",
                        "handicap": 0.5,
                        "status": "suspended",
                        "prices": [{"side": "back", "decimal-odds": 1.2, "available-amount": 50.0}],
                    }
                ],
            },
        ],
    }
    assert matchbook.parse_event(e) == []  # 1st-half excluded, full-game suspended at discovery
    q = matchbook.event_quotes(e, now=1.0)
    assert "11:back" not in q and q["12:back"].ask is None


def test_matchbook_requests_back_lay_prices():
    """Without exchange-type=back-lay the API can answer in binary mode (win/lose sides)."""
    import asyncio

    import httpx

    seen = []

    def handler(req):
        seen.append(dict(req.url.params))
        return httpx.Response(200, json={"events": [], "total": 0})

    async def go():
        async with httpx.AsyncClient(transport=httpx.MockTransport(handler)) as http:
            await matchbook.Matchbook()._events(http, ids="1")

    asyncio.run(go())
    assert seen and seen[0]["exchange-type"] == "back-lay"
    assert seen[0]["include-prices"] == "true"
