import json
from pathlib import Path

from relations_llm import candidates, catalog, checks, jev_trial, pipeline, providers
from relations_llm.catalog import Contract, fnv1a64


class Fake:
    def __init__(self, name, answer):
        self.name, self.answer, self.usage, self.seen = name, answer, providers.Usage(), []

    def ask(self, instructions, content):
        self.seen.append(content)
        self.usage.calls += 1
        return self.answer(content) if callable(self.answer) else self.answer


class FakeVeto:
    def __init__(self, p):
        self.p = p

    def probability(self, state, question):
        return self.p


A = Contract("P", "a", "Will Alpha win the 2026 Lindqvist Prize?", "Resolves Yes if Alpha is named winner of the 2026 "
             "Lindqvist Prize by the committee. Resolution source: the committee's announcement.")
B = Contract("P", "b", "Will a Nordic author win the 2026 Lindqvist Prize?", "Resolves Yes if the winner of the 2026 "
             "Lindqvist Prize is an author from a Nordic country. Resolution source: the committee's announcement.")


def rel(kind="implies", direction="a_implies_b", evidence=("Alpha is named winner",)):
    return {"verdict": "relation", "relation_type": kind, "direction": direction, "evidence": list(evidence),
            "counterexample": "", "rationale": "secret proposer reasoning"}


def test_fnv_matches_cpp():
    # Values printed by the C++ model::fnv1a64 for the same strings (UTF-8 included).
    assert fnv1a64("") == 1469598103934665603
    assert fnv1a64("a") == 4953267810257967366
    assert fnv1a64("Resolves Yes — Kōfu ↑ 120,000\nline2") == 12039963978228505557


def test_agreement_kept_and_auditors_blind():
    p, a1, a2 = Fake("p", rel()), Fake("x", rel()), Fake("y", rel())
    st = pipeline.Stats()
    out = pipeline.run([(A, B, 0.9)], p, a1, a2, stats=st)
    assert st.kept == 1 and out[0]["type"] == "implies"
    assert out[0]["members"] == [["P", "a"], ["P", "b"]]
    assert out[0]["rules_hashes"] == [str(A.rules_hash), str(B.rules_hash)]
    # Auditors never see the proposer's rationale.
    assert all("secret proposer reasoning" not in c for c in a1.seen + a2.seen)


def test_disagreement_dropped():
    st = pipeline.Stats()
    out = pipeline.run([(A, B, 0.9)], Fake("p", rel()), Fake("x", rel()), Fake("y", rel(direction="b_implies_a")), stats=st)
    assert out == [] and st.reasons.get("auditors disagree") == 1


def test_direction_flips_members():
    out = pipeline.run([(A, B, 0.9)], Fake("p", rel(direction="b_implies_a")), Fake("x", rel(direction="b_implies_a")),
                       Fake("y", rel(direction="b_implies_a")))
    assert out[0]["members"] == [["P", "b"], ["P", "a"]]


def test_evidence_must_be_verbatim():
    st = pipeline.Stats()
    out = pipeline.run([(A, B, 0.9)], Fake("p", rel(evidence=["made-up quote not in text"])), Fake("x", rel()),
                       Fake("y", rel()), stats=st)
    assert out == [] and st.bad_evidence == 1


def test_veto_removes_only():
    assert pipeline.run([(A, B, 0.9)], Fake("p", rel()), Fake("x", rel()), Fake("y", rel()), FakeVeto(0.3)) == []
    assert len(pipeline.run([(A, B, 0.9)], Fake("p", rel()), Fake("x", rel()), Fake("y", rel()), FakeVeto(0.01))) == 1


def test_abstain_and_precheck_cost_nothing():
    p = Fake("p", {"verdict": "none", "relation_type": "none", "direction": "none", "evidence": [],
                   "counterexample": "", "rationale": ""})
    a1 = Fake("x", rel())
    assert pipeline.run([(A, B, 0.9)], p, a1, Fake("y", rel())) == [] and a1.usage.calls == 0
    btc = Contract("P", "c", "Will Bitcoin hit $100k?", "Binance BTC/USDT 1 minute candle High, ET.")
    eth = Contract("P", "d", "Will Ethereum hit $5k?", "Binance ETH/USDT 1 minute candle High, ET.")
    p2 = Fake("p", rel())
    st = pipeline.Stats()
    pipeline.run([(btc, eth, 0.9)], p2, Fake("x", rel()), Fake("y", rel()), stats=st)
    assert st.prechecked_out == 1 and p2.usage.calls == 0


def test_prechecks():
    k = Contract("K", "k", "Bitcoin above 50k at 4pm?", "CF Benchmarks BRTI at 4 PM EST.")
    p = Contract("P", "p", "Will Bitcoin hit $50k?", "Binance BTC/USDT candle, 11:59 PM ET.")
    assert "sources" in checks.precheck(k, p)
    u = Contract("P", "u", "Will BTC dominance hit 70%?", "TradingView BTC.D High.")
    assert checks.precheck(p, u) is not None
    assert checks.evidence_ok(["Alpha is named winner"], A, B)
    assert not checks.evidence_ok(["short"], A, B)


def test_candidates_pairs_and_exclusions():
    cs = [A, B, Contract("P", "z", "Will it rain in Lagos tomorrow?", "NOAA."),
          Contract("P", "g1", "Will Beta win the 2026 Lindqvist Prize?", "x", group_id="G"),
          Contract("P", "g2", "Will Gamma win the 2026 Lindqvist Prize?", "y", group_id="G")]
    cs += [Contract("P", f"f{i}", f"Filler market number {i} about weather", "x") for i in range(200)]
    ps = candidates.pairs(cs, min_score=0.05, max_df=0.05)
    ids = {(a.key, b.key) for a, b, _ in ps}
    assert ("a", "b") in ids or ("b", "a") in ids
    assert ("g1", "g2") not in ids and ("g2", "g1") not in ids  # same negRisk group: L1's


def test_catalog_load(tmp_path: Path):
    f = tmp_path / "c.jsonl"
    f.write_text(json.dumps({"type": "gamma", "data": {"markets": [
        {"conditionId": "0x1", "question": "Q", "description": "R", "negRisk": True, "negRiskMarketID": "G",
         "events": [{"id": "E"}], "endDate": "2026-12-31T00:00:00Z"}]}}) + "\n" + json.dumps(
        {"type": "kalshi_events", "fee_mults": {}, "data": {"events": [{"event_ticker": "EV", "mutually_exclusive": True,
         "markets": [{"ticker": "KX", "title": "T", "rules_primary": "a", "rules_secondary": "b", "status": "active"}]}]}}) + "\n")
    cs = {c.id: c for c in catalog.load([f])}
    assert cs["P:0x1"].group_id == "G" and cs["P:0x1"].end > 0
    assert cs["K:KX"].rules == "a\nb" and cs["K:KX"].group_id == "EV"


def test_jev_trial_rule():
    assert jev_trial.decide([False] * 199 + [True], [True] * 170 + [False] * 30)["keep_jev"]
    assert not jev_trial.decide([True] * 20 + [False] * 180, [True] * 200)["keep_jev"]
    assert not jev_trial.decide([False] * 200, [True] * 150 + [False] * 50)["keep_jev"]
