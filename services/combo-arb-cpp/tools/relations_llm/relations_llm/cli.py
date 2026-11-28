"""cmb-relations-llm: pilot or full run (PLAN §6.6, M8).

    cmb-relations-llm --env tools.env --catalog current-poly.jsonl current-kalshi.jsonl \\
        --out relations_llm.jsonl [--pilot 1000]

Env: OPENAI_API_KEY; CMB_LLM_PROPOSER, CMB_LLM_AUDITOR_A, CMB_LLM_AUDITOR_B (two
different frontier models; the account's choice at M8); optional JEV_API_KEY,
JEV_MODEL, JEV_VETO_P; CMB_LLM_PRICE_IN / _OUT in USD per 1M tokens (cost report).
Keys come from the env file only and are never written anywhere.
"""
from __future__ import annotations

import argparse
import json
import os
import sys
from pathlib import Path

from . import candidates, catalog, pipeline, providers


def _env_file(path: str | None) -> dict[str, str]:
    env = dict(os.environ)
    if path:
        for line in Path(path).read_text().splitlines():
            line = line.strip()
            if line and not line.startswith("#") and "=" in line:
                k, v = line.split("=", 1)
                env[k.strip().removeprefix("export ").strip()] = v.strip().strip('"').strip("'")
    return env


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(prog="cmb-relations-llm")
    ap.add_argument("--env")
    ap.add_argument("--catalog", nargs="+", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--pilot", type=int, default=0, help="stop after N candidate pairs")
    a = ap.parse_args(argv)
    env = _env_file(a.env)
    key = env.get("OPENAI_API_KEY")
    names = [env.get(k) for k in ("CMB_LLM_PROPOSER", "CMB_LLM_AUDITOR_A", "CMB_LLM_AUDITOR_B")]
    if not key or not all(names):
        print("need OPENAI_API_KEY, CMB_LLM_PROPOSER, CMB_LLM_AUDITOR_A, CMB_LLM_AUDITOR_B", file=sys.stderr)
        return 2
    if names[1] == names[2]:
        print("the two auditors must be different models", file=sys.stderr)
        return 2
    proposer, aud_a, aud_b = (providers.OpenAIModel(n, key, reasoning=env.get("CMB_LLM_REASONING")) for n in names)
    veto = providers.JevVeto(env["JEV_API_KEY"], env.get("JEV_MODEL", "")) if env.get("JEV_API_KEY") else None
    contracts = catalog.load([Path(p) for p in a.catalog])
    pairs = candidates.pairs(contracts)
    if a.pilot:
        pairs = pairs[: a.pilot]
    st = pipeline.Stats()
    kept = pipeline.run(pairs, proposer, aud_a, aud_b, veto, float(env.get("JEV_VETO_P", "0.02")), st)
    tmp = Path(a.out + ".tmp")
    tmp.write_text("".join(json.dumps(r, separators=(",", ":")) + "\n" for r in kept))
    tmp.replace(a.out)
    price_in, price_out = float(env.get("CMB_LLM_PRICE_IN", "0")), float(env.get("CMB_LLM_PRICE_OUT", "0"))
    cost = sum(m.usage.input_tokens * price_in + m.usage.output_tokens * price_out for m in (proposer, aud_a, aud_b)) / 1e6
    print(json.dumps({
        "contracts": len(contracts), "pairs": st.pairs, "prechecked_out": st.prechecked_out, "proposed": st.proposed,
        "agreed": st.agreed, "vetoed": st.vetoed, "bad_evidence": st.bad_evidence, "kept": st.kept,
        "confirmation_rate": round(st.kept / st.proposed, 4) if st.proposed else 0,
        "cost_usd": round(cost, 2), "cost_per_kept_usd": round(cost / st.kept, 3) if st.kept else None,
        "reasons": st.reasons}, indent=1))
    return 0


if __name__ == "__main__":
    sys.exit(main())
