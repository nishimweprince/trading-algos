"""Model providers behind one small interface (propose, audit, veto), swappable by config.

OpenAI is called over its REST Responses API with a strict json_schema (the
shape callisto uses through the SDK); stdlib only. Jev (TypeSafe System One)
is called as services/deriv-jev/jev.py does: a structured `state`, named
questions of type `noul`, median of 3. Jev can only veto (PLAN §6.6).
"""
from __future__ import annotations

import json
import statistics
import time
import urllib.error
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass, field
from typing import Protocol

from .catalog import Contract
from . import prompts

RELATION_SCHEMA = {
    "type": "object",
    "additionalProperties": False,
    "properties": {
        "verdict": {"type": "string", "enum": ["relation", "none"]},
        "relation_type": {"type": "string", "enum": ["implies", "exclusive", "equivalent", "none"]},
        "direction": {"type": "string", "enum": ["a_implies_b", "b_implies_a", "symmetric", "none"]},
        "evidence": {"type": "array", "items": {"type": "string"}},
        "counterexample": {"type": "string"},
        "rationale": {"type": "string"},
    },
    "required": ["verdict", "relation_type", "direction", "evidence", "counterexample", "rationale"],
}


@dataclass
class Usage:
    calls: int = 0
    input_tokens: int = 0
    output_tokens: int = 0


class Model(Protocol):
    name: str
    usage: Usage

    def ask(self, instructions: str, content: str) -> dict | None: ...


@dataclass
class OpenAIModel:
    name: str
    api_key: str
    url: str = "https://api.openai.com/v1/responses"
    reasoning: str | None = None
    timeout: float = 120
    usage: Usage = field(default_factory=Usage)

    def ask(self, instructions: str, content: str) -> dict | None:
        body = {
            "model": self.name,
            "store": False,
            "instructions": instructions,
            "input": [{"role": "user", "content": content}],
            "text": {"format": {"type": "json_schema", "name": "relation", "schema": RELATION_SCHEMA, "strict": True}},
        }
        if self.reasoning and self.name.startswith(("gpt-5", "o")):
            body["reasoning"] = {"effort": self.reasoning}
        else:
            body["temperature"] = 0
        req = urllib.request.Request(self.url, data=json.dumps(body).encode(),
                                     headers={"Authorization": f"Bearer {self.api_key}",
                                              "Content-Type": "application/json"})
        for attempt in range(4):
            try:
                with urllib.request.urlopen(req, timeout=self.timeout) as r:
                    d = json.loads(r.read())
                self.usage.calls += 1
                u = d.get("usage") or {}
                self.usage.input_tokens += int(u.get("input_tokens", 0))
                self.usage.output_tokens += int(u.get("output_tokens", 0))
                text = d.get("output_text") or "".join(
                    c.get("text", "") for o in d.get("output", []) for c in o.get("content", []) or []
                    if c.get("type") == "output_text")
                return json.loads(text)
            except urllib.error.HTTPError as e:
                if e.code in (400, 401, 403, 404):
                    raise
                time.sleep(2 ** attempt)
            except (urllib.error.URLError, TimeoutError, json.JSONDecodeError):
                time.sleep(2 ** attempt)
        return None


def propose(model: Model, a: Contract, b: Contract) -> dict | None:
    return model.ask(prompts.PROPOSER, prompts.pair_text(a, b))


def audit(model: Model, a: Contract, b: Contract) -> dict | None:
    # The auditor sees the contracts only: never the proposer's rationale or the other auditor.
    return model.ask(prompts.AUDITOR, prompts.pair_text(a, b))


class Veto(Protocol):
    def probability(self, state: dict, question: str) -> float | None: ...


@dataclass
class JevVeto:
    api_key: str
    model: str
    url: str = "https://api.typesafe.ai/v1/systemone"
    calls: int = 3

    def _ask(self, state: dict, question: str) -> float | None:
        body = json.dumps({"model": self.model, "state": state,
                           "questions": {"counterexample": {"type": "noul", "instructions": question}}}).encode()
        req = urllib.request.Request(self.url, data=body, headers={"Authorization": f"Bearer {self.api_key}",
                                                                   "Content-Type": "application/json"})
        for i in range(3):
            try:
                with urllib.request.urlopen(req, timeout=20) as r:
                    return float(json.loads(r.read())["answers"]["counterexample"]["noul"])
            except urllib.error.HTTPError as e:
                if e.code in (400, 401, 403):
                    return None
            except Exception:  # noqa: BLE001 — never raises, as jev.py
                pass
            time.sleep(1 + i)
        return None

    def probability(self, state: dict, question: str) -> float | None:
        with ThreadPoolExecutor(self.calls) as ex:
            ps = [p for p in ex.map(lambda _: self._ask(state, question), range(self.calls)) if p is not None]
        return statistics.median(ps) if ps else None
