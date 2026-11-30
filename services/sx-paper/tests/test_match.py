from sx_paper.match import PmGame, SxLeg, find_game, map_leg, name_score, parse_sx


def mk(smt, outcomes, tokens, line=None, group="", question=""):
    return {
        "type": smt,
        "line": line,
        "outcomes": outcomes,
        "tokens": tokens,
        "group": group,
        "question": question,
        "delay_s": 0.0,
        "condition_id": "c",
    }


NBA = PmGame(
    ("Bulls", "Hornets"),
    1000.0,
    [
        mk("moneyline", ["Bulls", "Hornets"], ["tB", "tH"]),
        mk("spreads", ["Hornets", "Bulls"], ["sH", "sB"], line=-2.5),
        mk("totals", ["Over", "Under"], ["o", "u"], line=227.5),
    ],
)

SOCCER = PmGame(
    ("Le Havre AC", "RC Strasbourg Alsace"),
    1000.0,
    [
        mk(
            "moneyline",
            ["Yes", "No"],
            ["hY", "hN"],
            group="Le Havre AC",
            question="Will Le Havre AC win on 2026-11-28?",
        ),
        mk(
            "moneyline",
            ["Yes", "No"],
            ["dY", "dN"],
            group="Draw (Le Havre AC vs. RC Strasbourg Alsace)",
            question="... end in a draw?",
        ),
        mk(
            "moneyline",
            ["Yes", "No"],
            ["sY", "sN"],
            group="RC Strasbourg Alsace",
            question="Will RC Strasbourg Alsace win on 2026-11-28?",
        ),
        mk("spreads", ["Le Havre AC", "RC Strasbourg Alsace"], ["h15", "s15"], line=-1.5),
        mk("totals", ["Over", "Under"], ["o25", "u25"], line=2.5),
    ],
)


def row(t, label, sport=1, team1="", team2=""):
    return {
        "type": t,
        "outcomeLabel": label,
        "sportId": sport,
        "isParlay": False,
        "teamOneName": team1,
        "teamTwoName": team2,
    }


def test_names():
    assert name_score("Chicago Bulls", "Bulls") == 1.0
    assert name_score("Strasbourg", "RC Strasbourg Alsace") == 1.0
    assert name_score("Paris Saint Germain", "Paris Saint-Germain FC") == 1.0
    assert name_score("Chicago Bulls", "Hornets") == 0.0


def test_parse_rejects_push_and_quarter_lines():
    assert parse_sx(row(342, "Orlando Magic -3.5")) == SxLeg(
        "spread", team="Orlando Magic", line=-3.5
    )
    assert parse_sx(row(3, "Nice -1", sport=5)) is None
    assert parse_sx(row(3, "Fortuna Sittard +0.25", sport=5)) is None
    assert parse_sx(row(2, "Under 3.0", sport=5)) is None
    assert parse_sx(row(28, "Under 212.5")) == SxLeg("total", over=False, line=212.5)
    assert parse_sx(row(52, "Strasbourg", sport=5)) is None  # soccer "12" is not a PM contract
    assert parse_sx({**row(226, "X"), "isParlay": True}) is None


def test_nba_moneyline_spread_total():
    assert map_leg(SxLeg("ml", team="Charlotte Hornets"), NBA).token_x == "tH"
    m = map_leg(SxLeg("spread", team="Charlotte Hornets", line=-2.5), NBA)
    assert (m.token_x, m.token_not_x) == ("sH", "sB")
    m = map_leg(SxLeg("spread", team="Chicago Bulls", line=2.5), NBA)
    assert (m.token_x, m.token_not_x) == ("sB", "sH")
    assert map_leg(SxLeg("spread", team="Chicago Bulls", line=-2.5), NBA) is None
    assert map_leg(SxLeg("total", over=False, line=227.5), NBA).token_x == "u"
    assert map_leg(SxLeg("total", over=True, line=226.5), NBA) is None


def test_soccer_1x2_binaries():
    assert map_leg(SxLeg("win", team="Strasbourg"), SOCCER).token_x == "sY"
    m = map_leg(SxLeg("win", team="Le Havre", neg=True), SOCCER)
    assert (m.token_x, m.token_not_x) == ("hN", "hY")
    assert map_leg(SxLeg("draw"), SOCCER).token_x == "dY"
    assert map_leg(SxLeg("draw", neg=True), SOCCER).token_x == "dN"
    assert map_leg(SxLeg("spread", team="Strasbourg", line=1.5), SOCCER).token_x == "s15"


def test_find_game_time_and_teams():
    assert find_game("Chicago Bulls", "Charlotte Hornets", 1500.0, [NBA]) is NBA
    assert find_game("Charlotte Hornets", "Chicago Bulls", 1500.0, [NBA]) is NBA
    assert find_game("Chicago Bulls", "Charlotte Hornets", 1000.0 + 4000, [NBA]) is None
    assert find_game("Chicago Bulls", "Boston Celtics", 1000.0, [NBA]) is None
