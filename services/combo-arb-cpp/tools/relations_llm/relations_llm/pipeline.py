"""Propose → two independent audits → optional Jev veto → evidence and hash checks (PLAN §6.6).

A relation is kept only if the proposer proposes it, BOTH auditors independently
return the same type and direction, every evidence string is a verbatim
substring, and (when configured) Jev's median counterexample probability is at
most JEV_VETO_P. A veto can only remove relations (Type II, Prop. 4).
"""
from __future__ import annotations

import time
from dataclasses import dataclass, field

from . import providers
from .catalog import Contract
from .checks import evidence_ok, precheck
from .prompts import counterexample_question


@dataclass
class Stats:
    pairs: int = 0
    prechecked_out: int = 0
    proposed: int = 0
    audited: int = 0
    agreed: int = 0
    vetoed: int = 0
    bad_evidence: int = 0
    kept: int = 0
    reasons: dict[str, int] = field(default_factory=dict)

    def note(self, why: str) -> None:
        self.reasons[why] = self.reasons.get(why, 0) + 1


def _norm(d: dict | None) -> tuple[str, str] | None:
    if not d or d.get("verdict") != "relation" or d.get("relation_type") in (None, "none"):
        return None
    t = d["relation_type"]
    direction = "symmetric" if t in ("exclusive", "equivalent") else d.get("direction", "none")
    if t == "implies" and direction not in ("a_implies_b", "b_implies_a"):
        return None
    return t, direction


def run(pairs: list[tuple[Contract, Contract, float]], proposer: providers.Model, auditor_a: providers.Model,
        auditor_b: providers.Model, veto: providers.Veto | None = None, veto_p: float = 0.02,
        stats: Stats | None = None) -> list[dict]:
    st = stats or Stats()
    out = []
    for a, b, score in pairs:
        st.pairs += 1
        why = precheck(a, b)
        if why:
            st.prechecked_out += 1
            st.note("precheck: " + why.split(" ")[0] + " " + why.split(" ")[1])
            continue
        proposal = providers.propose(proposer, a, b)
        rel = _norm(proposal)
        if rel is None:
            st.note("proposer abstained")
            continue
        st.proposed += 1
        audits = [providers.audit(m, a, b) for m in (auditor_a, auditor_b)]
        st.audited += 1
        if any(_norm(x) != rel for x in audits):
            st.note("auditors disagree")
            continue
        st.agreed += 1
        evidence = list(proposal.get("evidence", [])) + [e for x in audits for e in x.get("evidence", [])]
        if not evidence_ok(evidence, a, b):
            st.bad_evidence += 1
            st.note("evidence not verbatim")
            continue
        kind, direction = rel
        if veto is not None:
            state = {"contract_a": {"question": a.question, "rules": a.rules},
                     "contract_b": {"question": b.question, "rules": b.rules}}
            p = veto.probability(state, counterexample_question(kind, direction))
            if p is not None and p > veto_p:
                st.vetoed += 1
                st.note("jev veto")
                continue
        first, second = (a, b) if direction != "b_implies_a" else (b, a)
        out.append({
            "layer": "L3b",
            "type": kind,
            "members": [[first.venue, first.key], [second.venue, second.key]],
            "rules_hashes": [str(first.rules_hash), str(second.rules_hash)],
            "evidence": evidence[:6],
            "models": [proposer.name, auditor_a.name, auditor_b.name],
            "score": round(score, 4),
            "audited_at": int(time.time()),
        })
        st.kept += 1
    return out
