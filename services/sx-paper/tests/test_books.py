from sx_paper.books.recorder import Versions, as_dict, book_row, levels


def test_levels_from_verified_snapshot_shape():
    rows = [
        {
            "percentageOdds": "11625000000000000000",
            "size": "208420000",
            "newestOrderCreatedAtMs": 7,
        },
        {"percentageOdds": "85125000000000000000", "size": "1529210000"},
    ]
    assert levels(rows) == [[0.11625, 208.42, 7], [0.85125, 1529.21, None]]


def test_versions_apply_strictly_newer_as_strings():
    v = Versions()
    assert v.apply("m", "000001800034786610")
    assert not v.apply("m", "000001800034786610")  # duplicate delivery
    assert not v.apply("m", "000001800034786609")  # older
    assert v.apply("m", "000001800034786611")
    v.drop(["m"])
    assert v.apply("m", "000000000000000001")  # fresh after the event left


def test_book_row_and_decoding():
    data = {
        "marketHash": "0xab",
        "eventId": "L1",
        "version": "5",
        "outcomeOne": [{"percentageOdds": "50000000000000000000", "size": "1000000"}],
        "outcomeTwo": [],
    }
    assert as_dict(b'{"a": 1}') == {"a": 1} and as_dict("[1]") is None
    r = book_row("p", "L1", data, True, 1, {"publishedAt": "9"})
    assert r["mh"] == "0xab" and r["o1"] == [[0.5, 1.0, None]] and r["pt"] == "9" and r["ok"]


def test_delta_rows_replay_to_full_books():
    import random

    from sx_paper.books.recorder import DeltaWriter, replay_levels

    rng = random.Random(3)
    w = DeltaWriter()
    truth, written = [], []
    book = {}
    for i in range(400):
        for _ in range(rng.randint(1, 3)):
            p = round(rng.choice(range(1, 99)) / 100, 2)
            if rng.random() < 0.3:
                book.pop(p, None)
            else:
                book[p] = [p, round(rng.uniform(1, 500), 2), i]
        o1 = sorted(book.values(), key=lambda x: -x[0])
        ok = rng.random() > 0.05
        row = {
            "t": i,
            "k": "p",
            "ev": "L",
            "mh": "m",
            "v": str(i),
            "ok": ok,
            "pt": None,
            "o1": o1,
            "o2": [],
        }
        hour = "h1" if i < 200 else "h2"
        written.append(w.encode(row, hour))
        truth.append(o1)
    assert sum("d1" in r for r in written) > 300  # mostly deltas
    assert "o1" in written[200]  # keyframe at the hour change
    for (_r, o1, _), full in zip(replay_levels(written), truth, strict=True):
        assert o1 == full


def test_merge_catalog_drops_quiet_leagues_keeps_failed_ones():
    from sx_paper.books.recorder import merge_catalog

    prev = {"L1": {"league": "NBA"}, "L2": {"league": "EPL"}}
    # every league answered, nothing in the window: everything is dropped
    assert merge_catalog({}, set(), prev) == {}
    # EPL's request failed: its live game stays subscribed, NBA's finished game goes
    assert merge_catalog({}, {"EPL"}, prev) == {"L2": {"league": "EPL"}}
    new = {"L3": {"league": "NBA"}}
    assert merge_catalog(new, {"EPL"}, prev) == {"L3": {"league": "NBA"}, "L2": {"league": "EPL"}}
