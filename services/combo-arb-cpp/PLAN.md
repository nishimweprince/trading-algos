# combo-arb-cpp (`cmb`): implementation plan

Combinatorial arbitrage across logically related prediction-market contracts on
**Polymarket (international)** and **Kalshi**. It is built on Shi & Zhai,
*Combinatorial Arbitrage in Prediction Markets*, arXiv 2610.23517v4 (25 Oct 2026),
and written as a standalone C++20 application.

Status (2026-11-28): **ready for paper deployment** on Contabo and Hetzner
(M0–M8 built offline; live order code deferred). See §16 and §17 for what
exists, what changed, and what remains.

---

## 0. Decisions so far

| Topic | Decision |
|---|---|
| Venues | Polymarket international (CLOB on Polygon) and Kalshi. Polymarket US is out of scope. |
| Relations | Within each venue (groups, sports score grid, parsed thresholds, LLM-found) **and** cross-venue (Polymarket ↔ Kalshi same or nested contracts). |
| Market classes | Everything: sports, crypto, finance, politics, culture, weather. Long-dated futures are traded too, under a separate capital-lock budget (§9.3). |
| Polymarket side | **Paper only, on Contabo** (FR is geoblocked: `{"blocked":true,"country":"FR"}`). It moves to an unblocked **Dublin** host once the promotion gate in §11 passes. |
| Kalshi side | Runs on **Hetzner Ashburn** for latency. **Paper from day one**, like Polymarket: within-Kalshi and cross-venue portfolios are simulated against Hetzner's live Kalshi books. Each layer goes live only after passing the §11 gate. |
| Language | C++20 for everything that runs live. The LLM relation tool is an offline Python tool whose only output is a file (§6.6). |
| LLM provider | OpenAI as proposer and both auditors. Jev (TypeSafe System One) is trialled at M8 as a veto-only check; it can reject a relation but never admit one (§6.6). |
| Rollout | Both venues: record → paper → PREREG gate → live at the §9.1 caps (Polymarket on Dublin, Kalshi on Hetzner). |
| Caps | §9.1 values confirmed by the owner (2026-11-28). |

Every mode is a per-layer, per-venue config flag, so a layer that passes the gate
goes live without a rebuild.

---

## 1. The paper: what we take, what we change

### 1.1 Taken as is
- **Coherence test.** Prices allow arbitrage iff they lie outside M = conv(Φ), the
  convex hull of the admissible payoff vectors. The guaranteed profit is the ℓ1
  distance (Props. 1–2).
- **Order-book version (Prop. 3).** An executable arbitrage exists iff no coherent
  price fits inside every fee-adjusted [bid, ask]. Sizing comes from the convex,
  piecewise-linear cost K(y) over full depth.
- **Detector.** Maximin over the admissible set. The MASTER step is an LP (MILP with
  the leg cap); the ORACLE is a worst-case payoff over Φ. For small blocks we
  enumerate Φ once per constraint set and cache it (paper App. B.3).
- **Layers kept apart.** Venue-asserted, venue-derived and semantic-inferred
  relations each form their own constraint system, so a bad relation in one layer
  cannot create a false guarantee in another (§4.1, App. B.3).
- **False omission is safe (Prop. 4).** Dropping a valid relation only hides
  opportunities. Admitting an invalid one can lose money. So a relation is admitted
  only on strong evidence.
- **Measurement.** Windows, first take versus accumulated take, a shared
  liquidity ledger (no reuse of consumed depth), settlement checks, and robustness
  to re-posted depth, partial participation and delay.

### 1.2 Changed or added
| Paper | `cmb` |
|---|---|
| Offline replay of 6 weeks | Live detection on WebSocket feeds. The paper says the detector "should be possible to adapt … we do not assess real-time performance". That is our main engineering risk (§13). |
| Polymarket only | Polymarket + Kalshi, plus a fourth, **cross-venue** layer (L4). |
| Binary settlement assumed; void windows excluded | Void and cancelled outcomes are modelled as explicit worlds with 0.5 or rule-defined payoffs (§6.7). The detector must guarantee across them. |
| Execution is instant at displayed quotes (baseline) | A delayed fill model uses the venue hold: Polymarket `secondsDelay` (1 s on most sports), about 210 ms elsewhere (our pk-polymaker measurement), and Kalshi about 225 ms (pk epoch 14). §8.4 |
| Legs always fill together | Partial and broken legs are first-class, with retry, unwind and hold policies (§8.3). |
| Ideal arbitrageur takes all depth | Hard caps per leg, window, day and layer (§9). |

### 1.3 What the paper's numbers imply for us
- The first-take profit of $1.10M over 125k executed windows is about **$9 per window**.
  The median window guarantees 0.5% on capital; the profit-weighted median is
  6.5–10%. **Only the fat tail matters**, so the detector needs a minimum edge per
  dollar (§7.6), not just "> 0".
- **47% of executed windows last under 0.3 s.** That speed tier is out of reach from
  Contabo or Dublin with a 1 s sports hold. We target the slower windows: 32% of
  venue-asserted, 44% of venue-derived and 62% of semantic-inferred windows last ≥ 10 s.
- **Delay.** At 1 s, 54% of orders fill in full, 79% of profit is kept, and 22% of
  orders lose. Expect sports results near that line, not at the baseline.
- **Competition.** The ten busiest wallets take 78% of the windows where some trader
  traded every leg. LLM-found relations had the fewest takers (4.2% of their windows).
  That layer is where we are least crowded.

---

## 2. Facts measured on 2026-11-28 (re-measure in M1)

| Fact | Value | How |
|---|---|---|
| Contabo geoblock | `blocked: true, country FR`, read-only | `polymarket.com/api/geoblock` |
| Contabo → Polymarket CLOB | connect 27 ms, TLS 83 ms | curl `/time` |
| Contabo → Kalshi API | connect 24 ms (edge), cold TTFB 225 ms | curl `exchange/status` ×6, median |
| Hetzner ASH → Kalshi API | connect 2.7 ms, cold TTFB 34 ms | same |
| Hetzner ↔ Contabo | 94 ms RTT | ping |
| Polymarket open markets accepting orders | **152,587** | Gamma `/markets/keyset` (offset paging stops at 2,000) |
| Negative-risk groups | 4,819, median 6 members | `negRiskMarketID` |
| Typed sports markets | ~104k: exact score 25k, spreads 12k, totals 11k, team totals 7.9k, corners ~14k, moneyline 5.5k, first-half lines 6k, halftime result 2k, player G+A 1.9k | `sportsMarketType` |
| Order hold (`secondsDelay`) | 1 s on ~102k markets, 3 s on 434, 0 or none on the rest | Gamma field |
| Fee types | `sports_fees_v3` 124k, politics 7.6k, crypto 5.4k, culture 4k, finance 2.7k, weather 2.7k, … | `feeType`; rates via CLOB `/fee-rate?token_id=` (returned 403 without a User-Agent) |
| Minimum order / tick | `orderMinSize` 5 shares; tick 0.01 or 0.001 | Gamma |
| Kalshi grouping | events carry `mutually_exclusive`, `collateral_return_type` | `/events` |
| Contabo load | 6 vCPU, 11 GB, **load avg ~7**; runs MT5 ×3, ic-m8 (live money), deriv paper ×4 | `uptime`, systemd |
| Hetzner load | 2 vCPU, 7 GB, load ~0.1; runs pk-pmus (1–2% CPU) | same |

Contabo is already saturated, and its **ic-m8 process trades real money**. `cmb-poly`
must run under a CPU and memory cgroup cap and lower priority (§12.3). If it cannot
keep up within that cap, we shrink the subscribed universe, not ic-m8's share.

---

## 3. Topology

### 3.1 Hosts by phase
```
PHASE P (paper Polymarket; now)

  Contabo FR (89.117.53.76)                    Hetzner ASH (5.161.209.186)
  ┌──────────────────────────────┐   WG link   ┌──────────────────────────────┐
  │ cmb-poly   (PAPER)           │◄──94 ms────►│ cmb-kalshi (PAPER)           │
  │  Poly WS books (read-only)   │    RTT      │  Kalshi WS books, fill sim   │
  │  Kalshi WS books (mirror)    │             │  within-Kalshi detector      │
  │  within-Poly + cross-venue   │             │  cross-venue leg listener    │
  │  detectors, Poly fill sim    │             │  (PAPER in phase P)          │
  │  cmb-catalog (Poly)          │             │  cmb-catalog (Kalshi)        │
  └──────────────────────────────┘             └──────────────────────────────┘

PHASE L (after the §11 gate, per layer): cmb-poly moves to Dublin (LIVE) and
cmb-kalshi flips to LIVE in place on Hetzner; Contabo optionally keeps a record-only
shadow for comparison.
```

### 3.2 Why this split
- Kalshi's origin is in us-east-1. Ashburn saves about 80–90 ms per Kalshi order and
  sees Kalshi books sooner than any European host. Within-Kalshi trading lives
  entirely on Hetzner.
- Polymarket international blocks US IPs, so the Polymarket side must stay in Europe.
- For cross-venue trades the Polymarket hold (210 ms–1 s) and Kalshi's ~225 ms
  dominate the 45 ms one-way trip across the Atlantic. The decision is made where
  the slowest leg is (Polymarket side), and Hetzner executes the Kalshi leg.

### 3.3 Cross-venue execution flow
1. The cross-venue detector runs in `cmb-poly`. It sees Polymarket books first-hand
   and Kalshi books through its own Kalshi WS mirror (edge-served, ~45 ms staler
   than Hetzner).
2. On a window, it fires the **Polymarket leg(s) first**, because they are held longest.
3. It sends a `LegRequest{portfolio_id, ticker, side, qty, limit_px, valid_until}` to
   Hetzner over the link.
4. `cmb-kalshi` **re-checks the limit against its own fresher book** and fires an IOC
   only if the limit is still met. It replies with `LegResult`.
5. Broken-leg policy (§8.3) runs in `cmb-poly`, using `LegResult` and Polymarket fills.

A variant to test in replay: wait for the Polymarket fill before sending the Kalshi
leg. This removes the "Kalshi filled, Polymarket did not" case. The cost is the
Polymarket hold plus about 45 ms of extra Kalshi price drift. Choose per layer from
paper data.

**In phase P**, every leg is simulated: Polymarket in `cmb-poly`'s fill sim, and
Kalshi in `cmb-kalshi`'s sim using Hetzner's book at the time the request arrives.
Later, cross-venue goes live only when **both** venues' layers have passed. A real
order on one venue against a paper leg on the other would be a real one-legged
position.

---

## 4. Repository layout

```
services/combo-arb-cpp/
  PLAN.md  README.md  RUNBOOK.md  PREREG.md  CHANGELOG.md
  CMakeLists.txt  CMakePresets.json        # release, debug, asan; HiGHS via FetchContent
  config/  cmb-poly.example.env  cmb-kalshi.example.env
  include/cmb/
    common/   json.hpp net.hpp http.hpp ws.hpp crypto.hpp eip712.hpp clock.hpp log.hpp
    venue/    poly_catalog.hpp poly_feed.hpp poly_orders.hpp poly_ctf.hpp
              kalshi_catalog.hpp kalshi_feed.hpp kalshi_orders.hpp
    model/    contract.hpp book.hpp fees.hpp ledger.hpp
    rel/      relation.hpp compile.hpp components.hpp
              l1_groups.hpp l2_sports.hpp l3_parsers.hpp l3_llm_load.hpp l4_cross.hpp
              worlds.hpp            # void/cancel worlds (§6.7)
    detect/   block.hpp enumerate.hpp master.hpp sizing.hpp window.hpp
    exec/     executor.hpp paper_sim.hpp live_poly.hpp live_kalshi.hpp leg_policy.hpp
              mint_inventory.hpp
    risk/     limits.hpp kill.hpp exposure.hpp
    io/       journal.hpp recorder.hpp status_http.hpp link.hpp
  src/ (mirrors include/)
  apps/ cmb_poly.cpp  cmb_kalshi.cpp  cmb_catalog.cpp  cmb_replay.cpp  cmb_check.cpp
  tests/ unit + golden fixtures (paper examples, §14) + replay fixtures
  tools/
    relations_llm/   (Python, uv)  propose → audit ×2 → relations_llm.jsonl
    review/          (Python)      daily report, PREREG evaluation, settlement audit
  deploy/ systemd units, deploy.sh (git bundle → host build), wireguard notes
```

Code reused (forked into `common/` and `venue/`, not linked) from `services/pk-maker-cpp`:
`json`, `net`, `http`, `ws`, `crypto` (RSA-PSS for Kalshi, secp256k1 and keccak for
Polymarket), `eip712`, `presign`, the Kalshi `orderbook_delta` session (`KalshiSession`,
seq-gap handling), and the Polymarket market-channel parser (`book`, `price_change`,
`market_resolved`). That covers about 5.6k lines of tested code. New dependency:
**HiGHS** (MIT) for LP/MILP.

---

## 5. Data model

- **ContractId**: `{venue: P|K, key}`. The key is the Polymarket `conditionId` (with
  YES and NO `clobTokenIds`) or the Kalshi `ticker`. Everything is held in
  **YES-equivalent units** (paper §2.1): a NO bid at b is a YES ask at 1 − b.
- **Contract**: venue fields (question, rules text, end date, `negRiskMarketID`,
  `sportsMarketType`, `line`, `secondsDelay`, `feeType` and rate, tick, min size,
  Kalshi `strike_type`/`floor_strike`/`cap_strike`, series fee params, settlement
  sources, `can_close_early`) and a hash of the rules text at retrieval.
- **Book**: price ladder per side (tick-indexed array, as in pkm `book.hpp`), the
  exchange timestamp, our receive time, and a validity flag (§7.1 quote check).
- **Relation**: `{id, layer, type, members[], params, evidence, admitted_at,
  rules_hashes[], status: active|suspended|excised}`. It compiles to rows of F z ≤ g,
  or to a world rule (§6.7).
- **Component**: contracts joined by relations within one layer; the unit of
  detection (paper Fig. 4).
- **Active block**: the quoted contracts of a component plus the relations in force
  now (paper §5.1).
- **Window**: `{id, layer, block, opened_at, closed_at, opening portfolio, π at open,
  executions[]}`.
- **Execution**: per-leg orders, fills per level, fees, cash, capital, guaranteed
  profit, mode (paper/live), and the fill model used.
- **Ledger**: depth consumed per (token, side, price), using the paper's rule:
  `R_avail = max(0, R_prev + O_t − O_{t−})` (App. B.4), shared across windows and layers.

---

## 6. Relation building (`cmb-catalog`)

Runs at start-up and every **15 min** for incremental listings, with a full rebuild
every 3 h. New listings are picked up within ~30 s from Polymarket's `new_market`
WS messages and Kalshi's lifecycle channel, then added to the next incremental build.
Output: `relations/<layer>.jsonl` plus `components.bin`, swapped in atomically.
Relation ids stay stable across rebuilds.

### 6.1 Catalog fetchers
- **Polymarket**: Gamma `/markets/keyset?closed=false&limit=500&after_cursor=…`
  (~9 min for a full pull; incremental runs use `updatedAt`), events for grouping,
  CLOB `/fee-rate` per token (with a UA header; cached by `feeType`).
- **Kalshi**: `/series` (fee type and multiplier, category), `/events` with nested
  markets (`mutually_exclusive`, `collateral_return_type`, strike fields, rules
  primary/secondary, `settlement_sources`), paged with cursor.
- Raw responses are stored under `catalog/raw/YYYYMMDD/` (zstd), and a digest of the
  rules text is stored per contract. If the rules hash changes, every relation
  touching that contract is **suspended** until it is re-admitted.

### 6.2 L1: venue-asserted groups
- **Polymarket negRisk groups.** At most one YES (Σz ≤ 1) holds always.
  **Exhaustiveness (Σz = 1) is added only after the group's rules are read**: it must
  have an "Other"/fallback member, or rules saying exactly one resolves YES. Groups
  with `negRiskOther`, "none of the above" wording, or unclear rules keep ≤ 1 only
  (paper fn. 9: 748 of 20,866 groups). The check is a deterministic rule-text
  classifier plus a reviewed allow-list. LLM audit is optional (§6.6), and a human
  spot-checks a sample before go-live.
- **Kalshi mutually exclusive events.** `mutually_exclusive: true` gives Σz ≤ 1.
  Exhaustive only when the rules or structure guarantee one winner (e.g. range
  buckets covering the whole line, with ±∞ end buckets).
- **Trades licensed**: sell basket when Σ b̃ > 1 (any quoted members); buy basket when
  Σ ã < 1 (exhaustive groups only, every member quoted). Paper Table B.1.

### 6.3 L2: venue-derived sports (score-state mapping)
A **per-match state space** is built only from the variables that match's markets
reference:
- Final score (H, A), each in 0..9 plus an overflow bucket "≥10".
- First-half score (H1, A1) when first-half or halftime markets exist; the second
  half follows as (H − H1, A − A1), with H1 ≤ H and A1 ≤ A.
- Corners (CH, CA) as an **independent** pair of variables, never tied to goals.
- The state count is the product of ranges after constraints, capped at 20k per
  match. If a match exceeds the cap, the least-used variable is dropped, together
  with every market that needs it. That is a Type II omission, which is safe.

Each `sportsMarketType` maps to a payoff function on the state:
- `moneyline` (home, draw, away), `spreads` (team, line), `totals`, `first_half_*`,
  `soccer_exact_score`, `soccer_team_totals`, `soccer_halftime_result`, corners
  variants, BTTS.
- Player props such as `soccer_player_goals_plus_assists` need player-level state.
  **Excluded in v1.**
- **Overflow rule**: in the "≥10" bucket a market's payoff is free (either 0 or 1)
  unless it is determined there (e.g. Over 2.5 = 1). That keeps the grid conservative.
- **Who is home** comes from the event (title, teams, `gameStartTime`). A market whose
  team cannot be identified unambiguously is excluded.

Relations come from comparing payoff columns across the state space: exclusion,
partition, implication and conjunction (paper Table 2), reduced to a minimal row
set. Unlike the paper, **detection uses the state grid itself** to enumerate Φ:
Φ = { (payoff_i(s))_i : s ∈ states } ∪ void worlds. This is exact, and tighter than
the compiled rows. The paper notes that its compiled set "can include payoff vectors
that no score state produces".

**Kalshi sports** use the same machinery. Each series is mapped from its ticker
family (game winner, spread, total, team totals, props) using the strike fields and
rules text. Each family needs a fixture test before it is enabled.

Sports classes beyond soccer are enabled by family as their mapping is tested:
- **American football, basketball, hockey, baseball:** final score plus OT/SO
  handling for the totals and moneyline definitions.
- **Tennis:** sets and games.
- **Cricket:** v1 covers toss and winner only.

### 6.4 L3a: parsed relations (deterministic)
- **Threshold ladders** on one underlying, measurement time and source. Polymarket
  question text ("above $X on <date, time>", "hit (HIGH) $X by <date>", "dip to $X")
  and Kalshi strike fields (`strike_type` greater/less/between with
  `floor_strike`/`cap_strike`) give implications; `between` buckets give partitions.
- **Temporal nesting**: "hits X by D1" ⇒ "hits X by D2" when D1 ≤ D2; "on day D" ⇒
  "in month containing D" when the measurement definitions match (paper §4.2).
- **Season ladders**: NFL win totals, yardage and TD thresholds, points thresholds
  ("≥ k wins" ⇒ "≥ k−1 wins"), and "most X" groups (partition only if L1 confirms).
- Every parser must match **underlying, measured quantity, unit, source, timezone and
  cutoff exactly**. Any mismatch means no relation. This is the class the paper had
  to excise ex post (six bad exhaustiveness relations), so **parsers never emit
  equality or exhaustiveness without an explicit rule-text proof**.

### 6.5 L4: cross-venue (Polymarket ↔ Kalshi)
- **Candidate pairing**: same event (sports by league, teams and start time ±3 h;
  crypto and finance by underlying and threshold; politics by office and election).
  Text similarity (the IDF-weighted overlap of paper App. B.2.1) is used for
  everything else.
- **Relation types**: equivalent (z_P = z_K), implication (thresholds and dates),
  exclusive.
- **Rule-difference check**. Each of these must match, or the relation is downgraded:
  - **Resolution source**: Kalshi `settlement_sources` versus Polymarket
    `resolutionSource` and UMA. The paper's crypto example settles on different
    indices. pk-pmus saw a 1-in-288 XRP disagreement even with the same index family.
  - **Timing**: cutoff time and timezone.
  - **Overtime and extra time**: inclusion rules.
  - **Postponement and cancellation**: Polymarket often goes 50-50 or keeps the market
    open; Kalshi has its own rules.
  - **Early close**: Kalshi `can_close_early`.
  - **Rounding** and the treatment of ties at exactly the threshold.

  If a rule differs on something that can actually happen, the relation becomes an
  **implication in the safe direction or is dropped**, never kept as equivalence.
  §6.7 handles the cancellation world.
- **Admission**: deterministic rules for sports, crypto and finance; otherwise the LLM
  tool with dual audit (§6.6). **L4 starts with sports moneyline and totals and crypto
  thresholds only.**

### 6.6 L3b: LLM-found relations (offline Python tool, `tools/relations_llm/`)
- **Candidates**: IDF-weighted word and bigram overlap within topic groups. Keep up to
  8 cross-event and 3 same-event candidates per contract, plus groups of 3–12
  contracts (paper App. B.2.1). Exclude pairs inside the same negRisk group and pairs
  with no overlapping trading time.
- **Providers (owner's choice, 2026-11-28): OpenAI first, with Jev considered.** The
  tool talks to models through one small interface (`propose`, `audit`, `veto`), so
  providers can be swapped by config.
- **Proposer (OpenAI)**: a cheaper OpenAI model. It gets the paper's prompts
  (App. B.2.2) verbatim and returns `{relation_type, evidence (exact substrings),
  rationale}`. Abstaining is allowed. Called with structured JSON output and
  temperature 0.
- **Two auditors (OpenAI)**: two different OpenAI frontier models. The paper's own
  OpenAI auditors (GPT-5.6 Sol, GPT-6 Astra) are the first candidates; check what the
  account can use at M8. Each auditor runs **separately with no view of the other or
  of the proposer's rationale**. It re-reads rules and dates, must state a concrete
  counterexample world if it rejects, and returns type, direction and evidence. A
  relation is kept only if **both** agree on type and direction.
  - **Independence caveat**: the paper used auditors from two vendors. Two models from
    one vendor are more likely to make the same mistake. Compensations:
    - (1) the deterministic checks below;
    - (2) the Jev veto, if it works;
    - (3) a larger hand spot-check at M8: 100 relations instead of 50, with 0 invalid
      required;
    - (4) an L3b cap of $50 open capital until it has 60 settled days with no tripwire.
- **Jev (TypeSafe System One): useful only as a veto, never to admit a relation.**
  - **What Jev is**, from our `services/deriv-jev/jev.py` use: you send a structured
    `state` and named `questions`. Jev returns a calibrated **probability** per
    question (`noul`). Answers vary between calls, so we take the median of 3.
  - **Why it can't admit**: admitting a relation needs certainty that it holds in
    *every* allowed world, with quoted evidence. A probability that something is
    "likely" is not that, and Jev returns no evidence strings.
  - **How it can help**: for each relation both auditors accept, ask Jev about the
    counterexample. For an implication A ⇒ B: "What is the probability that a world
    allowed by these rules has A resolve YES and B resolve NO?" Exclusion and
    partition get the same form of question. The state is both contracts' question,
    rules text, dates and sources.
  - **Rule**: if the median p is above `JEV_VETO_P` (default 0.02), the relation is
    **rejected** and logged for review. A veto can only remove relations, which is
    Type II and safe by Prop. 4. So Jev can lower risk but never add any.
  - **Trial at M8**:
    - Run Jev on 200 audited-and-hand-checked relations, plus 200 known-false
      relations (the paper's rejected-proposal patterns and our own excised ones).
    - Keep it in the pipeline only if it vetoes ≥ 80% of the false set and < 5% of
      the true set.
    - Otherwise drop it and keep OpenAI-only with the compensations above.
    - Request and response formats follow `deriv-jev/jev.py`. Confirm against the
      TypeSafe docs at M8; question types beyond `noul` are unverified.
- **Deterministic checks before any model call**: same underlying, unit, source,
  timezone and cutoff fields where they can be parsed. A pair whose parsed fields
  conflict is rejected without a model call. That saves cost and catches the paper's
  six-relation exhaustiveness failure class.
- Every evidence string is checked to be a verbatim substring, and the rules hashes
  are recorded. A rules change voids the relation (§6.1).
- **Budget**: run a 1,000-pair pilot first to measure cost per confirmed relation and
  the confirmation rate (paper: 42.7% pairwise, 4.9% multivariate), then size the
  full run. Keys: `OPENAI_API_KEY`, and `JEV_API_KEY` (the same key deriv-jev uses).
  Both are read from the tool's env file, never committed.
- Output: `relations_llm.jsonl`, loaded by `cmb-catalog` as its own layer (L3b), with
  its own kill switch. It is never merged with L3a or L1, as in the paper.

### 6.7 Void and cancel worlds (beyond the paper)
The paper assumes binary settlement. Our venues do not guarantee it:
- **Polymarket sports**: a cancelled game with no make-up resolves 50-50 (moneyline),
  or the rules may say e.g. "Draw" resolves YES (paper §4.2).
- **Polymarket UMA**: disputes can delay or flip a resolution; early resolution
  happens (the paper's MrBeast refund case).
- **Kalshi**: early close, and rule-specific settlement values.

Each component therefore adds explicit **extra worlds**: for every cancellation or
void scenario its rules allow, each member pays its rule-defined value (0, 0.5,
"last fair price" → **free in [0,1]**, so worst case). Φ becomes a set of payoff
vectors in [0,1]^I rather than {0,1}^I. The LP is unchanged, and guarantees now hold
in those worlds too. This removes some arbitrages the paper would count, mainly
cross-venue ones. That is the point.

### 6.8 Relation admission checks
- Every relation is reduced and validated: no contradiction within a component
  (Φ ≠ ∅); every relation must hold on all enumerated worlds.
- **Historical consistency check**: before admission, replay settled history where it
  exists (resolved siblings, past seasons). A relation that a past resolution
  violates is rejected.
- **Live tripwire**: once any settled position contradicts its relation (realized
  payoff below guaranteed), every relation in that portfolio is **suspended**, the
  layer's new entries pause, and an alert fires (§9.4).

---

## 7. Detector (`detect/`)

### 7.1 Book integrity (paper App. B.4)
- Initialize from a snapshot and apply price-level updates in exchange-timestamp
  order. All messages sharing a timestamp are applied before evaluation.
- After each batch, compare our best quotes with the venue's reported best (Polymarket
  `best_bid_ask` and `price_change` best fields; Kalshi seq contiguity). If they
  disagree, the book is invalid and excluded until a snapshot or agreement restores
  it. Gaps are counted (the paper's 97.2% agreement is the benchmark).
- Books older than `CMB_MAX_BOOK_AGE_MS` (default 30 s with no message) are marked
  stale. A stale book can't open a window.

### 7.2 Triggers
- A best-quote change on any contract re-evaluates the active blocks that contain it.
  Depth changes affect sizing only (§7.5).
- Coalesce per block: at most one evaluation per block per event-loop turn, so bursts
  don't queue.
- Each evaluation's inputs are hashed. If the hash is unchanged, the cached result is
  reused, including when fees or quantities are unchanged (paper App. B.4).

### 7.3 Solving one active block
- **L1 groups**: closed form, Σ b̃ (sell) or Σ ã (buy). O(n), no solver.
- **General block** (≤ 16 contracts for L3, ≤ 48 for L2 using the state grid, ≤ 32 for L1):
  - Φ for the block (state-grid projection for L2; constraint DFS enumeration for
    L3 and L4, ≤ 2^16) is enumerated and **cached per (block, constraint set)**, and
    deduplicated.
  - MASTER at best quotes: maximize η − Σ (b̃ or ã)·y subject to z·y ≥ η ∀ z ∈ Φ_block,
    with y split into buy and sell parts at fee-adjusted best prices and |y| ≤ 1.
    This is an LP in HiGHS, warm-started from the previous basis for that block.
  - **5-leg cap**: binary xᵢ with −xᵢ ≤ yᵢ ≤ xᵢ and Σxᵢ ≤ 5 make it a MILP. Shortcut:
    solve the LP first; if its support is ≤ 5, it is optimal. Otherwise run the MILP
    with a time limit (`CMB_MILP_MS`, default 5 ms). Basket sales in L1 are exempt
    (paper §5.1).
  - Positive π opens or extends a window; π ≤ ε closes it.
- Blocks above the caps are recorded and skipped (paper App. B.3).
- **Self-check in debug builds**: on small blocks, compare against brute force over
  all 2^|I| vectors.

### 7.4 Fees (all prices fee-adjusted before the solve)
- **Polymarket taker**: fee per share = r · p · (1 − p), with r from `/fee-rate` per
  token, cached by `feeType` and refreshed hourly. A buy at a pays a + fee; a sell at
  b receives b − fee. The paper used fee-adjusted prices the same way.
- **Kalshi taker**: ceil-to-cent of `mult × C × P × (1 − P)` per order, using the
  series fee type and multiplier. The rounding is per order, so the fee is computed on
  the actual order size during sizing. Detection at best quotes uses the per-contract
  rate at a nominal size (`CMB_K_NOMINAL`, default 10).
- **Minting and conversion** (Polymarket negRisk split, convert, merge): protocol fee 0
  (paper fn. 17); Polygon gas is booked from a measured per-transaction cost.

### 7.5 Sizing against full depth (Prop. 3, App. A.2)
- Fix the legs and directions from §7.3, then solve the LP over the full ladders:
  per-level quantity variables, each bounded by **ledger-available depth** at that
  level, maximizing min over worlds of y·z − K(y). Same HiGHS model, more columns.
- Then apply **caps** (§9) as extra bounds, **minimum order sizes** (Polymarket 5
  shares; Kalshi 1 contract) and **ticks**.
- Round down to integer shares and re-check that the guarantee is still above the
  threshold after rounding.

### 7.6 Window rules and thresholds
- Window open: π_best > 0 at best quotes (as in the paper). Recorded always; this is
  the detection count.
- **Act** only if, after sizing:
  - guaranteed profit ≥ `CMB_MIN_EDGE_USD` (default $0.25);
  - guaranteed return on capital ≥ `CMB_MIN_ROC` (default 1.5%, given the paper's
    median of 0.5%);
  - guaranteed return per week of lock (§9.3) ≥ `CMB_MIN_ROC_WEEK`.
- **Delay-adjusted act rule**: the edge must survive the layer's expected price drift
  over the venue hold. That haircut is estimated from paper data, starting at 0 and
  frozen in PREREG.
- Window close: first evaluation with π ≤ 0, or a member book invalid or stale.
- The journal records the window open, every re-evaluation summary (rate-limited), the
  close, and each execution.

---

## 8. Execution (`exec/`)

### 8.1 One executor interface, three backends
`submit(LegSet) → LegResults`, implemented by:
- `paper_sim`: every venue and layer in phase P;
- `live_kalshi`: Hetzner, phase L;
- `live_poly`: Dublin, phase L.

Mode is set **per layer and per venue** (`CMB_MODE_L1_P=paper`,
`CMB_MODE_L1_K=paper`, …); all default to `paper`.

The live order code (§8.2) is still built and tested in phase P: against Kalshi's
demo environment, and with signed-but-unsent Polymarket orders checked byte-for-byte
against pkm's known-good signer. Going live is then a config flip, not new code.

### 8.2 Order mechanics
- **Polymarket**: EIP-712 signed limit orders through the CLOB, type **FAK** (fill
  what's there, cancel the rest; FOK for all-or-none legs). Several legs go in **one
  batch `POST /orders`** request, which carries up to 15 orders (to verify in M5). An
  order to "sell YES" that we don't hold is placed as **buy NO** at 1 − limit, or
  comes from minted inventory (§8.5). Orders are pre-signed per likely price where
  useful (pkm `presign`).
- **Kalshi**: REST `POST /portfolio/orders` with `time_in_force=immediate_or_cancel`
  and a limit price, or the **batched create** endpoint for multi-leg Kalshi
  portfolios (to verify). "Sell YES" means buy NO at 1 − price. Positions net, so
  buying NO against held YES closes it; the executor must track this so capital and
  exposure are right. Use a persistent HTTP/2 or keep-alive connection, kept warm with
  a ping every 20 s.
- **Fills**: Polymarket user channel; Kalshi `fill` WS channel. REST reconcile every 30 s.

### 8.3 Leg policy (the main risk)
Order of legs:
- **Within one venue:** all legs in one batch.
- **Cross-venue:** the Polymarket leg first (§3.3).
- **Mixed hold times within Polymarket:** all legs at once, since they share the hold
  regime of their market type.

When legs fill unevenly, the **residual** is the filled position that is no longer
covered by the other legs. Then:
1. **Retry** the unfilled legs once at a limit that keeps the whole portfolio at a
   guaranteed profit ≥ 0 (breakeven).
2. If the retry fails, compute the **residual's worst case** over Φ:
   - if the residual loses less than `CMB_RESIDUAL_HOLD_USD` in the worst world and
     the layer allows holding, **hold to resolution** and log it as unhedged;
   - otherwise **unwind** with IOC against the book within a max-loss limit;
   - whatever cannot unwind is held and flagged.
3. Every broken leg is journaled with its realized cost, which counts in P&L and
   in the gate (§11).

Per-layer settings: `retry_slippage_ticks`, `hold_ok`, `unwind_max_loss`. Starting
values are conservative and get tuned from paper data before the gate is frozen.

### 8.4 Paper fill model (`paper_sim`), used for the gate
For each order sent at decision time t₀:
- **Arrival** t_a = t₀ + L_net, where L_net is the **assumed live-host** one-way time.
  For Dublin → CLOB this is set from a measurement (to take from the Dublin box in M5;
  initial 5 ms). For Kalshi from Hetzner it is the measured warm RTT/2.
- **Match time** t_m = t_a + H, where H is the venue hold:
  - Polymarket: `secondsDelay` if set, else measured default 210 ms;
  - Kalshi: measured taker delay ~225 ms (pk epoch 14).
- **Fill** against the **recorded book at t_m** (exchange time), less the ledger, at
  our limit price; partial fills are allowed (FAK). Unfilled legs go through the §8.3
  policy with the same model. Unwind orders are simulated the same way at their own
  t₀, t_a and t_m.
- Three P&L variants are reported, so the gap is visible:
  - **instant**: book at t₀ (the paper's baseline);
  - **delayed**: the model above, which is **the gate metric**;
  - **delayed-50**: delayed, taking only 50% of available depth per level (paper
    robustness check 2).
- **Calibration** (no live orders in phase P):
  - **trade-tape check**: for each simulated fill, did public trades print at or
    through our price inside [t_a, t_m + 1 s]? Polymarket's on-chain `OrderFilled`
    and market-channel trades; Kalshi's `trade` channel. A fill with no such print
    counts as suspect and is reported per layer;
  - **hold check**: the Polymarket hold and Kalshi taker delay are re-measured
    monthly from the same tapes (time from a book change to the trade that clears it);
  - **first live week**: when a layer goes live, every live fill is compared with
    what `paper_sim` predicted for the same order. If the bias is outside tolerance,
    the layer returns to paper.

### 8.5 Polymarket negRisk mint inventory (phase L; simulated in P)
- Selling an overpriced group needs YES tokens of every member. Either:
  - (a) buy NO legs and **convert** on-chain (cash back immediately, paper App. A.5); or
  - (b) keep a **pre-minted basket inventory**: split USDC → YES+NO on one member,
    convert NO → YES on all others, through NegRiskAdapter on Polygon.
- With (b), the sell is pure order placement, with no chain step in the critical path.
  Merge leftover inventory back to USDC daily or when it is over target.
- **Inventory targets per group** come from how often the group opened windows in
  paper data. Capital tied up in inventory counts toward the cap.
- Phase P simulates both paths, (a) with measured Polygon transaction latency, to
  choose the default.

### 8.6 Kalshi collateral return
Mutually exclusive events with `collateral_return_type` set may return collateral on
offsetting NO positions. That lowers basket capital like the Polymarket conversion.
Model it as a capital reduction **only after confirming the mechanism on a real
position** in M5.

---

## 9. Risk (`risk/`)

### 9.1 Hard limits (env; starting values to confirm)
Confirmed by the owner on 2026-11-28. Paper uses the same values, so paper P&L scales
honestly to live.

| Limit | Value (per venue) |
|---|---|
| Max $ per leg | $5 |
| Max $ per portfolio | $25 |
| Max open capital, venue | $250 |
| Max open capital per layer | L1 $100, L2 $100, L3 $50, L4 $50 (L4 only once both venues pass) |
| Daily realized loss stop | $25 → layer pause; $50 → kill (paper: enforced in the sim too) |
| Max unhedged residual (§8.3) | $10 total |
| Max windows acted per minute | 30 |

### 9.2 Kill switch
- File-based and persistent (a pkm-style `KILL` file in the state dir) plus an HTTP
  endpoint on 127.0.0.1. Kill cancels resting orders, stops new entries and keeps the
  feeds and journal running. It survives restarts until cleared by hand.
- **Automatic kill on**: the daily loss stop; a ledger/venue position mismatch after
  reconcile; ≥ 3 broken-leg unwinds above `unwind_max_loss` in 1 h; clock skew
  > 250 ms (chrony check); the link down while cross-venue positions are being
  opened; a settled loss on a guaranteed portfolio (§6.8).

### 9.3 Capital lock (for "everything" including futures)
- Each portfolio's lock time runs from entry to the **latest** leg's end date (for
  sold L1 baskets with conversion, 1 day; paper §5.2).
- Return per week of lock is used in the act rule (§7.6).
- A separate **long-lock budget** (default 20% of capital) covers portfolios locking
  > 30 days. Futures never take the whole book.

### 9.4 Exposure across hosts
`cmb-kalshi` and `cmb-poly` exchange position snapshots every 5 s over the link. Each
enforces combined limits. If the link is down, each side falls back to its own
venue-only limits, and cross-venue entries stop.

---

## 10. I/O, journal, status

### 10.1 Feeds
- **Polymarket market channel** (`wss://ws-subscriptions-clob.polymarket.com/ws/market`):
  up to **500 tokens per connection**. Subscribe the YES token only: the book is the
  same economic book (paper §2.1); verify on a sample in M3. Universe =
  contracts in components with ≥ 2 members or with an L4 pair.
  - **Ramp**: L1 groups → L2 soccer → other L2 → L3 → L4. At each step, measure CPU,
    message rate and evaluation latency against the §12.3 cap.
  - Rough scale: ~152k markets ≈ 305 connections if everything is on. The paper's
    rate was ~20k messages per second averaged over all of Polymarket.
- **Kalshi** `orderbook_delta` (authenticated, RSA-PSS), multiple sids, seq-checked;
  plus `fill`, `market_lifecycle_v2` (listings, closes, settlements) and `ticker` as a
  cross-check.
- Each new listing joins a subscription within 30 s.

### 10.2 Recorder (for replay and calibration)
- Raw WS frames are stored zstd-compressed, per connection, with receive timestamps,
  in a ring of **48 h capped at 40 GB** on Contabo (161 GB free) and 20 GB on Hetzner.
- **Permanent store**: full-depth snapshots of every block with an open window, from
  60 s before opening to 60 s after closing, kept for good. These feed `cmb_replay`
  and the gate audit.

### 10.3 Journal (JSONL, one file per day, fsync every second)
Events: `catalog_build`, `relation_admit/suspend/excise`, `book_invalid/valid`,
`window_open/update/close`, `exec_submit/ack/fill/cancel`, `leg_broken`, `unwind`,
`mint/merge/convert`, `settle`, `risk_breach`, `kill`, `lat` (decision→ack timings),
`link_up/down`, `heartbeat`. Every record carries `layer`, `mode`, `fill_model`,
`window_id` and `portfolio_id`.

### 10.4 Status pages (127.0.0.1, reached through the existing cloudflared tunnels)
- `cmb-poly` on Contabo `:8096`, `cmb-kalshi` on Hetzner `:8097`.
- Each page shows: books healthy and invalid; windows today by layer; acted and paper
  P&L (instant, delayed, delayed-50); broken legs; capital locked by horizon;
  relations by status; and evaluation latency p50, p99 and max.

### 10.5 Alerts
Kill, daily loss stop, relation tripwire, feed gap > 60 s, link down > 30 s, and the
CPU cap being hit on Contabo. Sent through the repo's existing alert path
(pkm-alert.sh style).

---

## 11. Review and the promotion gate (PREREG)

`PREREG.md` is written and committed **before the first paper day counts**. Numbers
below are proposals, to be frozen at M6.

**Per layer and venue** (L1-P, L2-P, L3a-P, L3b-P, L1-K, L2-K, L3a-K, L3b-K, L4),
measured on the paper runs (Contabo for Polymarket, Hetzner for Kalshi):
- **G1 sample**: ≥ 14 calendar days **and** ≥ 300 settled acted portfolios in the layer.
- **G2 edge**: net P&L at resolution under the **delayed** model, after fees, broken
  legs and unwinds, is > 0 with **t ≥ 2**. Standard errors are clustered by event,
  since windows on one match are not independent.
- **G3 capital efficiency**: delayed return ≥ **0.5% per week** on peak capital
  (the paper's ideal was 3.5%).
- **G4 integrity**: **zero** settled portfolios with a realized payoff below their
  guarantee, apart from broken legs. Any such case is a relation bug: excise and
  restart that layer's count.
- **G5 realism**:
  - suspect fills (no public trade at or through our price, §8.4) are ≤ 30% of
    simulated fills, and G2 still holds with them removed;
  - ≥ 20% of the layer's acted windows show an actual on-chain taker trading in our
    direction within the hold window, which shows the prices were reachable (paper §5.4);
  - book agreement with venue-reported best quotes is ≥ 97% (Polymarket) and Kalshi
    seq gaps are handled with no unrecovered book.
- **G6 delayed-50**: still > 0. Not required to reach t ≥ 2.

A layer that passes goes live at the §9.1 caps: Polymarket layers on Dublin, Kalshi
layers in place on Hetzner. L4 needs both venues' passes plus its own. A layer that fails
stays paper or is dropped. No retuning and re-testing on the same days: a changed rule
starts a new epoch with a fresh count, as in pk-pmus.

Once live, each layer is held to the same G2/G4 standard with real money. At each
14-day review, a live layer under t ≥ 2 that is losing goes back to paper.

Daily report (`tools/review/daily.py`): windows found and acted by layer, the three
P&L lines, broken legs, capital and lock, top relations by profit, relations
suspended, and the speed distribution (window duration versus our decision→match time).

---

## 12. Deploy and operations

### 12.1 Build
CMake presets (`release` with `-O3 -march=x86-64-v3`; `debug`; `asan`). HiGHS through
FetchContent (pinned tag); OpenSSL 3 (system). On-host build from a git bundle, as in
pk-pmus and pkm (no GitHub needed on hosts). `deploy/deploy.sh <host>` builds, runs
`cmb_check` (config, keys, clock, endpoints) and swaps the binary. The previous
binary is kept as `.prev` for rollback.

### 12.2 Services
- Contabo:
  - `cmb-poly.service` (paper);
  - `cmb-catalog-poly.timer` (incremental every 15 min, full every 3 h).
- Hetzner:
  - `cmb-kalshi.service` (live);
  - `cmb-catalog-kalshi.timer`.
- **Link**: WireGuard between Contabo and Hetzner (later Dublin and Hetzner). One
  TCP stream of length-prefixed JSON messages: `LegRequest`, `LegResult`,
  `PositionSnapshot`, `Heartbeat`, `Kill`.
- Env files: `/etc/cmb-poly.env`, `/etc/cmb-kalshi.env` (mode 600). Keys live there,
  never in the repo.
- Phase P needs no Polymarket wallet and no Kalshi funds: a read-only Kalshi key is
  enough for the authenticated WebSocket. Order code is exercised against Kalshi's
  demo environment (separate demo key).

### 12.3 Protecting Contabo's live workloads
`cmb-poly.service` runs with `CPUQuota=150%`, `MemoryMax=3G`, `Nice=10`,
`IOSchedulingClass=idle`, and `CPUAffinity` set away from the cores mt5-ic and ic-m8
use (measure them first). If the cap binds for more than 5 min, an alert fires and
the subscription ramp (§10.1) steps back one layer. ic-m8 is never starved.

### 12.4 Phase L move (after the gate)
1. Provision or reuse the Dublin host (34.244.47.208, where pkm still runs starved and
   would be stopped).
2. Check `geoblock` = not blocked; set up the Polymarket wallet with L2 API creds
   (pkm flow).
3. Run `cmb-poly` there in **paper mode for 48 h** next to Contabo; the two must agree.
4. Flip the passing layers to live at §9.1 caps.
5. Fund the mint inventory (§8.5).
6. Bring the link to Hetzner up from Dublin.
7. Kalshi layers that passed: fund the Kalshi account, add a trading-permission key
   to `/etc/cmb-kalshi.env`, and flip their mode to `live` (restart only).

---

## 13. Milestones

| # | Deliverable | Done when |
|---|---|---|
| M0 | Skeleton: CMake + presets, `common/` and `venue/` forked from pkm, HiGHS building, CI-style `ctest` | builds on laptop, Contabo and Hetzner; pkm-derived tests pass |
| M1 | `cmb-catalog` fetchers (Polymarket keyset, fee-rate; Kalshi series, events, markets), raw store, catalog report | full Polymarket and Kalshi pulls; report of counts by class, group sizes, holds, fee rates; re-measured §2 table |
| M2 | Relations L1 (both venues) and L2 soccer (Polymarket first), components, worlds (§6.7), admission checks | golden tests pass (§14); historical consistency check over 30 days of resolved soccer finds 0 violations |
| M3 | Feeds, books, quote integrity, recorder; Polymarket on Contabo under the cgroup cap; Kalshi on Hetzner | 24 h run: Polymarket agreement ≥ 97%; Kalshi 0 unhandled seq gaps; CPU within cap with L1+L2 soccer subscribed |
| M4 | Detector (L1 closed form, block LP/MILP, sizing, ledger, windows), `cmb_replay` | replay of the M3 recording is deterministic; brute-force cross-check on ≥ 10k blocks has zero mismatches; evaluation p99 < 2 ms per block |
| M5 | Executors: `paper_sim` (both venues), `live_kalshi` and `live_poly` (built and tested, off), leg policy, risk, kill, journal, status pages, link | both venues paper on L1 and L2 soccer; live order code passes on Kalshi demo and the Polymarket signing check; kill tested end to end; first trade-tape calibration report |
| M6 | L3a parsers (Polymarket text, Kalshi strikes), other L2 sports families; **PREREG frozen** | parser golden tests; tripwire tested by injecting a false relation in replay |
| M7 | L4 cross-venue (sports moneyline and totals, crypto thresholds) plus rule-difference check; cross-venue paper through the link | 7 days of L4 paper windows recorded; rule-diff rejects logged with reasons |
| M8 | `relations_llm` tool (OpenAI proposer + two OpenAI auditors), Jev veto trial, pilot of 1k pairs → full run → L3b layer loaded | dual-audit agreement stats; Jev trial decided by its rule (§6.6); spot-check of 100 admitted relations by hand finds 0 invalid |
| M9 | Mint/convert path (simulated with measured Polygon latency), Kalshi collateral-return check, daily review and gate scripts | gate evaluation runs daily from the journal |
| M10 | Phase L for passing layers (§12.4): Polymarket to Dublin, Kalshi flipped in place | 48 h of Dublin/Contabo paper agreement, then live at caps |

Rough effort: M0–M5 about 3 weeks; M6–M9 about 2–3 weeks. The paper gate then needs
≥ 14 days of data per layer, so the earliest Dublin go-live is about 5–6 weeks out.

---

## 14. Testing

- **Unit**: fee formulas (Polymarket r·p(1−p); Kalshi per-order ceiling), book apply
  and integrity, ledger rule (paper's 100 → 130 example), Φ enumeration, LP/MILP
  answers, sizing rounding, leg policy decisions, kill persistence.
- **Golden fixtures from the paper** (fees off unless the paper gives fee-adjusted values):
  - Fig. 1(a) NZ 0–2 vs Over 2.5: ℓ1 = 0.1220, licensed trade "sell both";
  - Fig. 1(b) Over 3.5 vs Over 2.5: ℓ1 = 0.1479;
  - Fig. A.1(a) GAIS/Draw/FCN partition: ℓ1 = 0.1761;
  - Fig. A.1(b) BTTS conjunction: ℓ1 = 0.2865; 32 shares → $9.17;
  - App. A.5 Algeria–Austria: sell side Σ b = 1.04 (1.0222 fee-adjusted, 68 baskets →
    $1.51); buy side Σ a = 0.91 (0.9285 fee-adjusted, 136 shares → $9.72).
- **Score-grid tests**: every `sportsMarketType` payoff function on hand-built states,
  including the overflow bucket and void worlds.
- **Replay**: recorded sessions with known windows; determinism (same input gives a
  byte-identical journal).
- **Fault injection**: dropped WS frames, seq gaps, stale books, link drop during a
  cross-venue entry, partial fills, Kalshi 429/5xx, clock skew.
- **Shadow comparison**: in phase L, Contabo record-only and Dublin must report the
  same windows (± timing).

---

## 15. Risks and open questions

1. **Speed tier.** Most of the paper's windows close in under 0.3 s, and sports holds
   orders 1 s. Our edge, if any, is in the slower windows and harder relations (L3,
   L4). The gate decides.
2. **Contabo capacity.** A full-universe Polymarket feed may not fit the cgroup cap
   beside MT5 and ic-m8. The fallback is to subscribe fewer layers. If even L1 + L2
   soccer doesn't fit, use a cheap dedicated EU VM for paper (any EU country that
   isn't blocked also removes the later Dublin move).
3. **Relation errors** are the catastrophic failure ("pennies in front of a
   steamroller"). The defences are: layers kept apart, conservative parsers,
   void worlds, dual audit, rules-hash suspension, a historical check and the live
   tripwire.
4. **Cross-venue resolution mismatch** (seen 1/288 on XRP in pk-pmus). L4 starts
   narrow, and its rule-diff check fails closed.
5. **Paper realism**: re-posted depth (paper check 1), competition during the hold, and
   our own price impact. With no live orders on either venue in phase P, there is
   nothing live to calibrate against. That is why the gate uses the delayed model,
   with delayed-50, the trade-tape check (§8.4) and a first live week that can send a
   layer back to paper.
6. **Capital lock** on futures and politics: the long-lock budget and return per week
   of lock.
7. **Venue changes**: fee schedule changes (Polymarket raised sports fees mid-sample in
   the paper), `secondsDelay` changes, API changes. Fees and holds are re-read hourly,
   and their changes are journaled.
8. **Open questions for the owner**:
   - Which OpenAI models the account can use for the M8 auditors, and the LLM budget.
   - Kalshi demo key for M5 order-code tests.
   - Dublin host: reuse 34.244.47.208 or provision new, at M10.
   - Kalshi trading key and funding, at M10 (only for layers that pass).

---

## 16. Build status (2026-11-28)

| Milestone | State |
|---|---|
| M0 | **Done, offline core.** CMake presets, HiGHS v1.11.0, `ctest`. Only `json` was forked from pkm so far. `net`, `http`, `ws`, `crypto`, `eip712`, `presign` and the feed sessions come with M1/M3/M5-live, where they are used. |
| M1 | **Parsing only.** Gamma pages and Kalshi events into `Contract`, tested on fixtures. The HTTP fetchers, raw store and catalog report are not built. |
| M2 | **L1 (both venues) and L2 soccer built**, with void worlds and admission checks (Φ ≠ ∅, rows hold, historical check, rules-hash suspension). Open: the 30-day historical check over resolved soccer needs M1 data. |
| M3 | Not started (feeds, recorder, cgroup cap). |
| M4 | **Done offline.** Detector, sizing, ledger, windows, `cmb_replay`. The 10k-block cross-check gives 0 mismatches. Replay is byte-identical across runs. Latency below. |
| M5 | **Paper side done.** `paper_sim` (instant, delayed, delayed-50, trade-tape check), leg policy, risk, kill, journal and status. Not built: `live_kalshi`, `live_poly`, the link, Kalshi demo tests, and the Polymarket signing check. |
| M6 | Partly: the tripwire is tested by injecting a false relation in replay. L3a parsers are not started. |
| M7–M10 | Not started. |

**Changes from this plan, made while building:**
- **Book storage.** Sorted vectors per side, not pkm's fixed 10,001-slot
  arrays (about 160 KB per book, around 24 GB at 152k markets).
- **FREE payoffs.** "Free in [0,1]" (§6.7) is stored as a marker, not expanded
  into 2^k worlds. The LP uses 0 for a long position and 1 for a short one,
  which is exact at the optimum.
- **Void worlds** are added when any member's rules mention cancellation or
  postponement. Members whose rules say 50-50 pay 0.5; every other member is
  FREE. A component whose members don't all state the 50-50 rule therefore
  loses guarantees on contracts with unstated cancellation rules. This is
  intended.
- **5-leg cap.** Before the MILP, a restricted LP on the five heaviest LP legs.
  Any positive result there is a valid capped arbitrage.
- **One portfolio per window** in flight, so depth isn't taken twice during the
  hold.
- **Evenly short fills** (every leg filled to the same fraction) are retried
  once and counted as partial, not broken.
- **Polymarket outcomes.** Totals markets have `["Over","Under"]` outcomes, and
  token 0 is Over. Markets with team-name outcomes are excluded from L2 in v1.

**Latency** (`cmb-bench`, release, uniform-random quotes, in the dev
container):
- LP-only p99: 71 µs (L1 group of 12), 121 µs (L2 match of 24 markets), 74 µs
  (L3 chain of 8).
- With the 5-leg cap, L2 p50 is 152 µs but p99 is 5.2 ms. About 1% of
  random-quote cases still fall back to the MILP, which is bounded by
  `CMB_MILP_MS`. Re-measure on recorded books in M3: real books are mostly
  coherent, so the MILP path should be rarer.

**Pending inputs:**
- The paper's numeric examples (§14 golden fixtures). arxiv.org was not
  reachable from the build environment, so the golden tests use hand-computed
  cases with the same relation shapes. Add the paper's quotes once available.
- `sportsMarketType` names other than those in §2 (first-half, BTTS, corners)
  are guesses. Unknown types are excluded. Confirm them in M1.

**Next:** M1 fetchers and the M3 feeds and recorder, which make `cmb_replay`
run on real recordings. Then M5-live order code against Kalshi demo.

---

## 17. Round 2 (2026-11-28): paper deployment

Built, and measured against the live public APIs from the build session:

| Area | State |
|---|---|
| M1 | `cmb_catalog` full and incremental. Polymarket: 147,530 open markets (1,476 keyset pages of 100, about 8 min), 4,569 negRisk groups (median 6), holds of 1 s on 96k markets. Kalshi: 20,778 events / 192,515 markets in 39 s. Fees come from Gamma `feeSchedule` (no `/fee-rate` calls) and Kalshi `fee_multiplier`. |
| M2 | L2 on the real catalog: 3,799 matches and 71.9k members, 0 inadmissible. No-result, awarded-result and abandonment worlds are read from each market's rules (Polymarket team-win markets resolve "No" on cancellation and Draw resolves "Yes", not 50-50). |
| M3 | Polymarket market channel (from captured frames) and Kalshi WS; recorder; LiveApp; ramp and CPU step-back. Live and replay journals are byte-identical. |
| M5 | The link: HMAC hello, heartbeats, snapshots gating L4, cross-venue legs filled on the peer's book, kill propagation. `live_poly` and `live_kalshi` are still deferred. |
| M6 | L3a: 56,942 relations in 14,364 blocks on the real catalog (transitive reduction). The tripwire is tested. |
| M7 | L4 soccer: 196 fixture pairs, 176 blocks. **No guaranteed cross-venue position exists under Kalshi's fair-price cancellation and abandonment rule**, even at extreme prices, so the layer runs dark and says why. Crypto pairs are rejected because the indices differ. |
| M8 | The `relations_llm` tool and the L3b loader. A real pilot needs the owner's OpenAI key and model choice. |

Still open:
- Kalshi `trade` and `market_lifecycle_v2` field names (verify on Hetzner with
  a key).
- Groups of 3–12 in the LLM candidates.
- Team-name moneylines.
- The paper's prompt text and numeric examples (arxiv.org was unreachable).
- The review and PREREG scripts (M9), then phase L (M10).
