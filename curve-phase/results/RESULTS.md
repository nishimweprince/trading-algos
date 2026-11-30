# Curve-Phase Momentum: results (2026-10-15 pumpdata.fun sample)

**Verdict: KILL.** Every Playbook B variant loses about 4% per trade. Neither model (Playbook A proxy, migration survival) predicts better than chance, and Playbook A barely trades at its intended threshold.

Holdout is 12:00–23:50 UTC. Each scenario starts with 20 SOL; sizing is 0.5% of equity, capped at 0.2 SOL.

| Scenario | Fills | P&L (SOL) | Mean return | Win rate | Profit factor |
|---|---:|---:|---:|---:|---:|
| B, 1-slot latency | 145 | −0.549 | −3.83% | 29.7% | 0.59 |
| B, 2-slot | 141 | −0.560 | −4.02% | 31.9% | 0.57 |
| B, 4-slot | 134 | −0.428 | −3.22% | 27.6% | 0.65 |
| B-progress (no flow or time filter) | 144 | −0.537 | −3.80% | 32.9% | 0.59 |
| B, BOOST 1 s | 141 | −0.693 | −4.99% | 34.0% | 0.46 |
| B, BOOST 60 s | 141 | −0.566 | −4.06% | 31.9% | 0.57 |
| B, 0.0005 SOL network fee | 141 | −0.558 | −4.00% | 31.2% | 0.56 |
| B, ≥25 buyers | 137 | −0.583 | −4.31% | 31.4% | 0.53 |
| A-proxy p ≥ 0.55 (1/2/4-slot) | 1–2 | −0.013 to +0.004 | — | — | too few |

The A-proxy holdout AUC is 0.58 (Brier 0.0928 vs 0.0931 for a constant rate). Losses grow as the threshold is lowered: p ≥ 0.25 loses −0.10 SOL over 16 fills, p ≥ 0.13 loses −0.25 SOL over 82, and the ungated proxy loses −1.00 SOL over 144.

The migration-survival filter scores AUC 0.51 on the holdout (progress and flow alone: 0.57). It accepts 1 of 198 B signals, and that one trade loses 91%.

Detail is in `2026-10-15/` (`metrics.json`, `playbook-a-diagnostics.json`, `migration-survival.json` and the HTML report). This agrees with earlier pump.fun verdicts: the pump-desk curve-in idea failed its replay at −12.9%, and Phase 1 found no capturable edge.
