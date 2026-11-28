"""The M8 Jev trial (PLAN §6.6): keep the veto only if it rejects ≥ 80% of a
known-false set and < 5% of an audited-and-hand-checked true set (200 each).

    python -m relations_llm.jev_trial --env tools.env --catalog … --true true.jsonl --false false.jsonl
"""
from __future__ import annotations

import argparse
import json
from pathlib import Path

from . import catalog, providers
from .cli import _env_file
from .prompts import counterexample_question


def vetoed(veto: providers.Veto, rel: dict, by_id: dict[str, catalog.Contract], p_max: float) -> bool | None:
    a, b = (by_id.get(f"{v}:{k}") for v, k in rel["members"])
    if a is None or b is None:
        return None
    state = {"contract_a": {"question": a.question, "rules": a.rules}, "contract_b": {"question": b.question, "rules": b.rules}}
    p = veto.probability(state, counterexample_question(rel["type"], "a_implies_b"))
    return None if p is None else p > p_max


def decide(true_vetoed: list[bool], false_vetoed: list[bool]) -> dict:
    tv = sum(true_vetoed) / len(true_vetoed) if true_vetoed else 1.0
    fv = sum(false_vetoed) / len(false_vetoed) if false_vetoed else 0.0
    return {"true_vetoed": round(tv, 4), "false_vetoed": round(fv, 4), "keep_jev": fv >= 0.80 and tv < 0.05}


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--env")
    ap.add_argument("--catalog", nargs="+", required=True)
    ap.add_argument("--true", required=True)
    ap.add_argument("--false", required=True)
    a = ap.parse_args(argv)
    env = _env_file(a.env)
    veto = providers.JevVeto(env["JEV_API_KEY"], env.get("JEV_MODEL", ""))
    by_id = {c.id: c for c in catalog.load([Path(p) for p in a.catalog])}
    p_max = float(env.get("JEV_VETO_P", "0.02"))
    res = {}
    for name in ("true", "false"):
        rels = [json.loads(line) for line in Path(getattr(a, name)).read_text().splitlines() if line.strip()]
        res[name] = [v for v in (vetoed(veto, r, by_id, p_max) for r in rels) if v is not None]
    print(json.dumps(decide(res["true"], res["false"]), indent=1))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
