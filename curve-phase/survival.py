"""Train an entry-time migration-survival score and replay a chronological holdout."""
import argparse
import csv
import json
import math
import random
import statistics
import subprocess
from pathlib import Path

from study import SOL, metrics

FEATURES = ("progress", "net10", "net30", "sell_share30", "buyers120",
            "age_s", "peak_gap", "peak_age_s", "top10", "creator_sold")
LOG_FEATURES = {"net10", "net30", "buyers120", "age_s", "peak_age_s"}


def load(path):
    with path.open(newline="") as handle:
        return {row["mint"]: row for row in csv.DictReader(handle)}


def run_replay(args, name, start, stop, allowlist=None):
    ledger = args.output / f"{name}-fills.csv"
    signals = args.output / f"{name}-signals.csv"
    cmd = [str(args.binary.resolve()), "--events", str(args.events), "--mode", "b",
           "--start", str(start), "--stop-entries", str(stop), "--latency-slots",
           str(args.latency_slots), "--signal-output", str(signals), "--output", str(ledger)]
    if allowlist is not None:
        cmd += ["--signal-allowlist", str(allowlist)]
    result = subprocess.run(cmd, text=True, capture_output=True)
    if result.returncode:
        raise RuntimeError(result.stderr.strip())
    fills, candidates = load(ledger), load(signals)
    if any(row["signal_ts"] != candidates[mint]["signal_ts"] for mint, row in fills.items()):
        raise ValueError("unexpected shift in entry-signal timing")
    summary = dict(item.split("=", 1) for item in result.stdout.split())
    print(name, result.stdout.strip(), flush=True)
    return fills, candidates, summary


def transform(row, features):
    values = [float(row[key]) for key in features]
    return [math.copysign(math.log1p(abs(v)), v) if key in LOG_FEATURES else v
            for key, v in zip(features, values)]


def sigmoid(logit):
    return 1 / (1 + math.exp(-max(-35, min(35, logit))))


def fit(signals, labels, features):
    inputs = [transform(signals[mint], features) for mint in labels]
    mean = [statistics.mean(column) for column in zip(*inputs)]
    scale = [max(statistics.pstdev(column), 1e-9) for column in zip(*inputs)]
    xs = [[(v - m) / s for v, m, s in zip(row, mean, scale)] + [1.0] for row in inputs]
    weights = [0.0] * (len(features) + 1)
    for _ in range(400):
        gradient = [0.0] * len(weights)
        for x, y in zip(xs, labels.values()):
            error = sigmoid(sum(w * v for w, v in zip(weights, x))) - y
            for i, value in enumerate(x):
                gradient[i] += error * value
        weights = [w - 0.15 * (g / len(xs) + (0.10 * w if i < len(features) else 0))
                   for i, (w, g) in enumerate(zip(weights, gradient))]
    return {"features": features, "mean": mean, "scale": scale, "weights": weights}


def score(model, row):
    values = transform(row, model["features"])
    inputs = [(v - m) / s for v, m, s in zip(values, model["mean"], model["scale"])]
    return sigmoid(sum(w * v for w, v in zip(model["weights"], inputs)) + model["weights"][-1])


def quality(scores, labels):
    positives = [scores[m] for m, y in labels.items() if y]
    negatives = [scores[m] for m, y in labels.items() if not y]
    pairs = len(positives) * len(negatives)
    auc = sum((p > n) + 0.5 * (p == n) for p in positives for n in negatives) / pairs if pairs else None
    return {"auc": auc, "brier": statistics.mean((scores[m] - y) ** 2 for m, y in labels.items())}


def quantify(fills, summary):
    closed = [row for row in fills.values() if row["exit_ts"]]
    pool = sum(row["exit_venue"] == "pool" for row in closed)
    return {**metrics(closed), "pool_exits": pool, "pool_exit_rate": pool / len(closed) if closed else None,
            "signals": int(summary["signals"]), "fills": len(fills),
            "open": int(summary["open"]), "drawdown_pct": float(summary["drawdown_pct"]),
            "equity_change_sol": round(float(summary["cash_sol"]) + float(summary["mark_sol"]) - 20, 9)}


def hourly_comparison(baseline, filtered, start, stop):
    groups = [[0, 0] for _ in range((stop - start + 3599) // 3600)]
    for i, fills in enumerate((baseline, filtered)):
        for row in fills.values():
            if row["pnl"]:
                hour = (int(row["signal_ts"]) - start) // 3600
                groups[hour][i] += int(row["pnl"])
    rng = random.Random(20261015)
    deltas = sorted(sum(after - before for before, after in rng.choices(groups, k=len(groups))) / SOL
                    for _ in range(4000))
    return {"pnl_sol_by_hour": [[value / SOL for value in group] for group in groups],
            "resampled_delta_sol_95pct": [deltas[100], deltas[3899]]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("events", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--train-start", default=1792022400, type=int)
    parser.add_argument("--test-start", default=1792065600, type=int)
    parser.add_argument("--stop", default=1792108200, type=int)
    parser.add_argument("--latency-slots", default=2, type=int)
    args = parser.parse_args()
    train_stop = args.test_start - 900
    if not args.train_start < train_stop < args.stop or args.stop <= args.test_start:
        parser.error("choose ordered training and holdout windows with a 15-minute embargo")
    args.output.mkdir(parents=True)
    train, train_signals, _ = run_replay(args, "train", args.train_start, train_stop)
    # Only outcomes fully resolved before the validation boundary can train the model.
    resolved = {m: row for m, row in train.items()
                if row["exit_ts"] and int(row["exit_ts"]) < args.test_start}
    labels = {m: row["exit_venue"] == "pool" for m, row in resolved.items()}
    pool_pnl = [int(row["pnl"]) for row in resolved.values() if row["exit_venue"] == "pool"]
    curve_pnl = [int(row["pnl"]) for row in resolved.values() if row["exit_venue"] == "curve"]
    if not pool_pnl or not curve_pnl:
        raise ValueError("training requires both exit venues")
    pool_mean, curve_mean = statistics.mean(pool_pnl), statistics.mean(curve_pnl)
    if not pool_mean > 0 > curve_mean:
        raise ValueError("training P&L must straddle zero for the break-even gate")
    threshold = -curve_mean / (pool_mean - curve_mean)
    model = fit(train_signals, labels, FEATURES)
    control = fit(train_signals, labels, ("progress", "net30"))

    baseline, signals, baseline_summary = run_replay(args, "holdout-baseline", args.test_start, args.stop)
    if train_signals.keys() & signals.keys():
        raise ValueError("training and holdout mint sets overlap")
    holdout_labels = {m: row["exit_venue"] == "pool" for m, row in baseline.items() if row["exit_ts"]}
    scores = {m: score(model, row) for m, row in signals.items()}
    reference_scores = {m: score(control, row) for m, row in signals.items()}
    selected = [m for m, probability in scores.items() if probability >= threshold]
    allowlist = args.output / "holdout-allowlist.txt"
    allowlist.write_text("".join(f"{m}\n" for m in selected))
    filtered, filtered_signals, filtered_summary = run_replay(
        args, "holdout-filtered", args.test_start, args.stop, allowlist)
    if any(filtered_signals[m] != signals[m] for m in filtered):
        raise ValueError("filtered replay entered a signal outside the frozen feature set")
    diagnostics = {}
    for name, fitted, predictions in (("full", model, scores), ("control", control, reference_scores)):
        # Freeze the lower bound for the top quartile using resolved training fills.
        quartile = statistics.quantiles(
            [score(fitted, train_signals[m]) for m in labels], n=4, method="inclusive")[2]
        diagnostic_allowlist = args.output / f"{name}-quartile-allowlist.txt"
        diagnostic_allowlist.write_text("".join(
            f"{mint}\n" for mint, p in predictions.items() if p >= quartile))
        diagnostic_fills, diagnostic_signals, diagnostic_summary = run_replay(
            args, f"holdout-{name}-quartile", args.test_start, args.stop, diagnostic_allowlist)
        if any(diagnostic_signals[m] != signals[m] for m in diagnostic_fills):
            raise ValueError("diagnostic replay entered a signal outside the frozen feature set")
        diagnostics[name] = {"threshold": quartile, **quantify(diagnostic_fills, diagnostic_summary)}
    with (args.output / "holdout-scores.csv").open("w", newline="") as handle:
        writer = csv.writer(handle)
        writer.writerow(("mint", "signal_ts", "probability", "selected", "baseline_exit_venue", "filtered_pnl"))
        for mint, probability in scores.items():
            writer.writerow((mint, signals[mint]["signal_ts"], probability, probability >= threshold,
                             baseline.get(mint, {}).get("exit_venue", ""), filtered.get(mint, {}).get("pnl", "")))

    result = {
        "train_start": args.train_start, "train_stop_entries": train_stop,
        "holdout_start": args.test_start, "holdout_stop_entries": args.stop,
        "latency_slots": args.latency_slots,
        "train_fills": len(train), "train_resolved_before_cutoff": len(labels),
        "train_pool_exits": sum(labels.values()), "train_pool_mean_sol": pool_mean / SOL,
        "train_curve_mean_sol": curve_mean / SOL, "break_even_threshold": threshold,
        "holdout_mean_probability_on_baseline_closed": statistics.mean(scores[m] for m in holdout_labels),
        "holdout_predictive_quality": {
            "survival_model": quality(scores, holdout_labels),
            "progress_and_flow": quality(reference_scores, holdout_labels),
            "constant_training_rate": quality(dict.fromkeys(scores, statistics.mean(labels.values())), holdout_labels),
        },
        "baseline": quantify(baseline, baseline_summary),
        "filtered": quantify(filtered, filtered_summary),
        "training_top_quartile_diagnostics": diagnostics,
        "holdout_hourly_comparison": hourly_comparison(baseline, filtered, args.test_start, args.stop),
        "model": model,
    }
    (args.output / "summary.json").write_text(json.dumps(result, indent=2, allow_nan=False) + "\n")


if __name__ == "__main__":
    main()
