"""Prompts. PLAN §6.6 asks for the paper's App. B.2.2 prompts verbatim; arxiv.org
was not reachable when this was written, so these are our own, built on the same
rules (strict logical relations, quoted evidence, abstain when unsure). Replace
them with the paper's text once available and record the change in CHANGELOG.
"""
from __future__ import annotations

from .catalog import Contract

PROPOSER = """You compare two prediction-market contracts, A and B, each with its question and full resolution rules.
Decide whether a LOGICAL relation holds in EVERY world the rules allow, including cancellations, postponements, ties,
early closes and resolution-source differences:
- implies: whenever one resolves YES the other must resolve YES (give the direction);
- exclusive: they can never both resolve YES;
- equivalent: they always resolve the same way.
Probable or typical relations do not count. If any allowed world breaks the relation, answer verdict "none".
Quote evidence ONLY as exact substrings copied from the questions or rules. Abstaining (verdict "none") is always allowed."""

AUDITOR = """You audit a claimed relation between two prediction-market contracts, A and B, by reading their questions and
full resolution rules yourself. Decide independently which strict relation, if any, holds in EVERY world the rules allow
(implies with a direction, exclusive, equivalent). Check dates, times and timezones, resolution sources, units,
thresholds and their tie handling, cancellation/void rules and early close. If you answer "none", give a concrete
counterexample world in `counterexample`. Quote evidence only as exact substrings of the texts."""


def pair_text(a: Contract, b: Contract) -> str:
    return (f"Contract A ({a.id})\nQuestion: {a.question}\nRules: {a.rules}\n\n"
            f"Contract B ({b.id})\nQuestion: {b.question}\nRules: {b.rules}\n")


def counterexample_question(kind: str, direction: str) -> str:
    if kind == "implies":
        x, y = ("A", "B") if direction == "a_implies_b" else ("B", "A")
        return f"What is the probability that a world allowed by these rules has {x} resolve YES and {y} resolve NO?"
    if kind == "exclusive":
        return "What is the probability that a world allowed by these rules has both A and B resolve YES?"
    return "What is the probability that a world allowed by these rules has A and B resolve differently?"
