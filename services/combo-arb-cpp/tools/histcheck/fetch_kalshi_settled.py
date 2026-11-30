#!/usr/bin/env python3
"""Settled Kalshi events for the historical check (cmb_histcheck).

Takes the series behind the current catalog's game and ladder markets, pulls
each one's recently settled events from the public API, and writes:
  <out>/settled-kalshi.jsonl  catalog lines (markets marked active so the
                              catalog loader keeps them)
  <out>/results.jsonl         {"id": "K:TICKER", "value": 0|0.5|1|fair price}

  python3 -I fetch_kalshi_settled.py --catalog current-kalshi.jsonl --out DIR [--per-series 100]
"""
import argparse, json, os, re, time, urllib.parse, urllib.request

API = "https://api.elections.kalshi.com/trade-api/v2"
GAME = re.compile(r"^\d{2}[A-Z]{3}\d{2}")


def get(path, params):
    url = API + path + "?" + urllib.parse.urlencode(params)
    for attempt in range(5):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": "cmb-histcheck/0.1"})
            with urllib.request.urlopen(req, timeout=30) as r:
                return json.load(r)
        except Exception as e:  # 429 / transient
            time.sleep(1.5 * (attempt + 1))
            err = e
    raise err


def series_of(catalog):
    """Series whose events are games (date-coded) or ladders (greater/less strikes)."""
    out = set()
    with open(catalog) as f:
        for line in f:
            try:
                r = json.loads(line)
            except ValueError:
                continue
            for e in (r.get("data") or {}).get("events", []):
                s = e.get("series_ticker", "")
                suffix = e.get("event_ticker", "")[len(s) + 1:]
                ladder = any(m.get("strike_type") in ("greater", "less") for m in e.get("markets", []))
                if GAME.match(suffix) or ladder:
                    out.add(s)
    return sorted(out)


def value_of(m):
    res = (m.get("result") or "").lower()
    sv = m.get("settlement_value_dollars") or m.get("settlement_value")
    if sv is not None:
        try:
            v = float(sv)
            if m.get("settlement_value") is not None and m.get("settlement_value_dollars") is None:
                v /= 100.0  # cents
            return round(v, 4)
        except (TypeError, ValueError):
            pass
    if res == "yes":
        return 1.0
    if res == "no":
        return 0.0
    return None


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--catalog", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--per-series", type=int, default=100)
    ap.add_argument("--max-series", type=int, default=0)
    a = ap.parse_args()
    os.makedirs(a.out, exist_ok=True)
    series = series_of(a.catalog)
    if a.max_series:
        series = series[: a.max_series]
    print(f"{len(series)} series", flush=True)
    n_ev = n_mk = 0
    with open(os.path.join(a.out, "settled-kalshi.jsonl"), "w") as cat, open(os.path.join(a.out, "results.jsonl"), "w") as res:
        for i, s in enumerate(series):
            try:
                d = get("/events", {"series_ticker": s, "status": "settled", "with_nested_markets": "true",
                                     "limit": a.per_series})
            except Exception as e:
                print(f"  {s}: {type(e).__name__}", flush=True)
                continue
            evs = []
            for e in d.get("events", []):
                ms = []
                for m in e.get("markets", []):
                    v = value_of(m)
                    if v is None:
                        continue
                    res.write(json.dumps({"id": "K:" + m["ticker"], "value": v}) + "\n")
                    m = dict(m)
                    m["status"] = "active"
                    ms.append(m)
                if ms:
                    e = dict(e)
                    e["markets"] = ms
                    evs.append(e)
                    n_mk += len(ms)
            if evs:
                n_ev += len(evs)
                cat.write(json.dumps({"type": "kalshi_events", "fee_mults": {}, "data": {"events": evs}}) + "\n")
            if i % 50 == 0:
                print(f"  {i}/{len(series)} series, {n_ev} events, {n_mk} markets", flush=True)
            time.sleep(0.08)
    print(f"done: {n_ev} events, {n_mk} settled markets", flush=True)


if __name__ == "__main__":
    main()
