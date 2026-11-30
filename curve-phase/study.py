"""Run the holdout comparisons and write reproducible trade ledgers and metrics."""
import argparse
import csv
import json
import statistics
import subprocess
from pathlib import Path

SCENARIOS = [
    ("a-proxy", 1, 300, 100_000, 0),
    ("a-proxy", 2, 300, 100_000, 0),
    ("a-proxy", 4, 300, 100_000, 0),
    ("b", 1, 300, 100_000, 0),
    ("b", 2, 300, 100_000, 0),
    ("b", 4, 300, 100_000, 0),
    ("b-progress", 2, 300, 100_000, 0),
    ("b", 2, 1, 100_000, 0),
    ("b", 2, 60, 100_000, 0),
    ("b", 2, 300, 500_000, 0),
    ("b", 2, 300, 100_000, 25),
]
SOL = 1_000_000_000


def metrics(rows):
    returns = [int(row["pnl"]) / int(row["cost"]) for row in rows]
    pnl = [int(row["pnl"]) / SOL for row in rows]
    loss = -sum(min(0, x) for x in pnl)
    return {
        "closed": len(rows),
        "pnl_sol": sum(pnl),
        "expectancy_sol": statistics.mean(pnl) if pnl else None,
        "mean_return_pct": 100 * statistics.mean(returns) if pnl else None,
        "median_return_pct": 100 * statistics.median(returns) if pnl else None,
        "win_rate_pct": 100 * sum(x > 0 for x in pnl) / len(pnl) if pnl else None,
        "profit_factor": sum(max(0, x) for x in pnl) / loss if loss else None,
        "mean_hold_s": statistics.mean(int(r["exit_ts"]) - int(r["entry_ts"]) for r in rows) if pnl else None,
        "median_entry_drift_bps": statistics.median(float(r["entry_drift_bps"]) for r in rows) if pnl else None,
        "exit_quote_delta_sol": sum(int(r["exit_quote_delta_lamports"]) for r in rows) / SOL,
        "worst_return_pct": 100 * min(returns) if pnl else None,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("events", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--start", default=1792065600, type=int)
    parser.add_argument("--stop-entries", default=1792108200, type=int)
    args = parser.parse_args()
    args.output.mkdir(parents=True)
    results = []
    for mode, slots, expiry, fee, breadth in SCENARIOS:
        name = f"{mode}-{slots}-{expiry}-{fee}"
        if breadth:
            name += f"-breadth{breadth}"
        ledger = args.output / f"{name}.csv"
        process = subprocess.run([
            str(args.binary.resolve()), "--events", str(args.events), "--output", str(ledger),
            "--mode", mode, "--latency-slots", str(slots), "--boost-seconds", str(expiry),
            "--network-fee", str(fee), "--start", str(args.start),
            "--stop-entries", str(args.stop_entries),
            "--b-min-buyers", str(breadth),
        ], text=True, capture_output=True)
        if process.returncode:
            raise RuntimeError(f"{name} failed: {process.stderr.strip()}")
        summary = dict(part.split("=", 1) for part in process.stdout.split())
        with ledger.open(newline="") as handle:
            all_fills = list(csv.DictReader(handle))
        closed = [row for row in all_fills if row["exit_ts"]]
        open_rows = [row for row in all_fills if not row["exit_ts"]]
        if len(all_fills) != int(summary["fills"]) or len(open_rows) != int(summary["open"]):
            raise ValueError(f"{name} inconsistent fill ledger")
        results.append({
            "scenario": name, "mode": mode, "latency_slots": slots, "boost_seconds": expiry,
            "network_fee_lamports": fee, "b_min_buyers": breadth,
            "signals": int(summary["signals"]), "fills": int(summary["fills"]),
            "rejected": int(summary["rejected"]), "pending": int(summary["pending"]),
            "open": len(open_rows), "drawdown_pct": float(summary["drawdown_pct"]),
            "cash_change_sol": round(float(summary["cash_sol"]) - 20, 9),
            "inventory_mark_sol": float(summary["mark_sol"]),
            "fill_rate_pct": 100 * int(summary["fills"]) / max(1, int(summary["signals"])),
            **metrics(closed),
            "exits_on_curve": metrics([row for row in closed if row["exit_venue"] == "curve"]),
            "exits_on_pool": metrics([row for row in closed if row["exit_venue"] == "pool"]),
            "exit_reasons": {reason: sum(row["reason"] == reason for row in closed)
                             for reason in sorted({row["reason"] for row in closed})},
        })
        (args.output / f"{name}.log").write_text(process.stderr + process.stdout)
        print(name, results[-1]["closed"], round(results[-1]["pnl_sol"], 6), flush=True)
    (args.output / "metrics.json").write_text(json.dumps(results, indent=2, allow_nan=False) + "\n")


if __name__ == "__main__":
    main()
