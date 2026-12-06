# pk-endgame pre-registration

Rules and tests are written down before the data that tests them exists. A
change to any rule below starts a new epoch; results are read per epoch.

## Epoch 1: baseline (2026-11-24 17:51 → 2026-11-25 ~11:30 UTC, Contabo, paper)

The first rule set (README at the time): model edge ≥ 4¢ after fee, asks
0.05–0.97, Chainlink-only model, ≥ 55 opening ticks. Result: 57 settled,
+2.42¢/share, s.e. 5.77, t 0.42, +$13.14. Our TWAP matched Polymarket in
251 of 252 windows.

What it taught, read from the per-second log (`eg_sec`) after the fact. These
findings are why epoch 2 exists; they are **not** evidence for epoch 2:

- In the last 15 s the winning side has no sellers in ~98% of seconds; 55 of
  57 entries fired 45–61 s before the close.
- Larger model edges did worse (45–61 s: edge ≥ 4¢ +4.9¢/share, ≥ 15¢
  −2.3¢): big disagreements with the book were model error.
- The model was overconfident outside the last 30 s; its sd fitted best ×1.5
  there (log-loss 0.108 → 0.099 at 30–61 s, 0.206 → 0.185 at 61–91 s), and
  ×1.0–1.25 inside it.
- Favourites (asks 0.70–0.97) lost 5–10¢/share; asks 0.30–0.50 made +16¢
  (t 1.75, n 30). Small samples.
- 91 windows were lost to < 55 opening ticks; 99.6% agreement says averaging
  the ticks that arrive is safe.

## Epoch 2 (registered 2026-11-25, before deployment)

**Rules** (all `PK_EG_*`, defaults in the code):

| | |
|---|---|
| Model sd ×1.5 while more than 30 s remain; ×1.0 inside the last 30 s | `SD_MULT_EARLY` 1.5, `SD_MULT_FROM_S` 30 |
| Model edge after fee between 4¢ and 12¢ (inclusive) | `MIN_EDGE` 0.04, `MAX_EDGE` 0.12 |
| Asks 0.05–0.70 | `MIN_PX`, `MAX_PX` 0.70 |
| ≥ 45 of 60 opening Chainlink seconds | `MIN_OPEN_TICKS` 45 |
| **Kalshi must agree:** Kalshi's mid for the same side (same window, BRTI 60 s averages) minus the Polymarket ask minus the fee ≥ 0; Kalshi book ≤ 3 s old with spread ≤ 0.05 | `KALSHI_FILTER` yes, `KALSHI_MIN_MARGIN` 0, `KALSHI_MAX_AGE_MS` 3000, `KALSHI_MAX_SPREAD` 0.05 |
| Unchanged: entries 60–2 s before the close, 10 shares, FAK at ask + 1¢ capped at 2¢ net edge, 250 ms paper latency, $50 open cost, −$15/day halt | |

**Primary test (H1), read once after ≥ 150 settled epoch-2 positions over ≥ 3
days including US hours:** net ¢/share after fees > 0 with window-clustered
t ≥ 2. Pass → candidate for live on the dedicated VM (not Contabo: France is
blocked). Fail → no live; the epoch-2 `eg_sec` log decides what to try next.

**Secondary reads (descriptive, not gates):** the same rule without the Kalshi
filter, scored from `eg_sec` on the same seconds (does Kalshi help?); fill
rate and shares kept after the delay; agreement of our TWAP with Polymarket
(must stay ≥ 99%); P&L by ask band and by seconds left.

**Not allowed mid-epoch:** changing any rule above, excluding coins, or
choosing a start time after seeing results. A code fix that changes no
decision (logging, page) does not start an epoch.

### Epoch 2 log, 2026-11-25

- 12:45 UTC review (6 settled, −$6.06; not a test read): 8 of 9 entries
  bought a side the model rated under 50% (asks 0.07–0.40); over every
  contested second Polymarket's own mid out-forecast the model and Kalshi
  (log-loss 30–61 s: market 0.408, Kalshi 0.421, model 0.457).
- ~13:00 UTC: spot recording added (Coinbase, Binance, and a spot-adjusted
  copy of the model in `eg_sec` and decisions). **Data only: no rule reads
  it, so epoch 2 continues.** Its purpose is the go/no-go for the strategy:
  if a spot-aware model cannot beat Polymarket's mid on log-loss, the
  endgame has no edge to sell.

## Epoch 3 shadow rules (registered 2026-11-27, before deployment)

Epoch 3's traded rule is epoch 2's, unchanged (record-only paper halt, frozen-book
gates). The 2026-11-27 review (75 settled, +0.5¢/share, t 0.13) suggested four
single-setting changes. They are added as **shadow rules**: journaled, never
traded, and they do not start an epoch.

| Shadow | The one change | Why (from the 11-27 review, not a test) |
|---|---|---|
| `edge9` | `MIN_EDGE` 0.09 | ≥ 9¢ edges +10.3¢ (n 32), < 6¢ −5.3¢ (n 54) |
| `fav40` | `MIN_PX` 0.40 | asks ≥ 0.40 +14.5¢ (n 24); the model overrated cheaper sides |
| `sd11` | `SD_MULT_EARLY` 1.1 | the cheap-side overrating looks like an sd too wide early; refit's best 0–30 s mult was 1.1 |
| `spread10` | bid–ask spread of the side bought ≤ 0.10 (no bid = too wide) | spreads > 10¢ −9.3¢ (n 16) |

Each shadow fires at most once per coin-window, on the same evaluations,
freshness gates and Kalshi filter as the traded rule, and fills on paper against
the book 250 ms later (so fill selection is measured too). Shadows never count
toward open cost, P&L or the halt.

**Read once, at the epoch-3 H1 read** (≥ 150 settled traded positions over
≥ 3 days): for each shadow, its own settled net ¢/share after fees with
window-clustered t, counting only shadow entries made after deployment. A
shadow is a candidate for the next epoch's traded rule only if its net > 0 with
t ≥ 2 **and** it beats the traded rule over the same period. Four shadows are
read, so a lone t ≈ 2 is weak evidence: prefer the one with the largest t and
re-test it as epoch 4's traded rule before anything goes live.

**Not changed:** HYPE stays in (excluding coins mid-epoch is not allowed);
the Chainlink reconnect churn is an operations fix, not a rule.

## KG-1: the Kalshi-lead rule (registered 2026-11-28, before deployment)

A second rule beside the endgame rule, paper only, its own positions and P&L
(never in the endgame rule's open cost, P&L, halt or H1 read). It copies the
pattern found on Polymarket US (pk-pmus epochs 6–7): Kalshi's book moves first
and the Polymarket US ask follows within ~2 s, so a 2 s exit paid
(+1.8¢/share, t 4.2, one day) while holding to settlement did not.

| | |
|---|---|
| From 60 s after the open to 60 s before the close | `KG_AFTER_OPEN_S` 60, `KG_BEFORE_CLOSE_S` 60 |
| Kalshi's mid for the side − Polymarket ask − taker fee in 5–15¢ | `KG_MIN_EDGE` 0.05, `KG_MAX_EDGE` 0.15 |
| Kalshi book ≤ 3 s old, spread ≤ 3¢; asks 0.05–0.95; Polymarket socket and book fresh (2 s / 10 s) | `KG_KALSHI_MAX_SPREAD` 0.03, `KG_MIN_PX`, `KG_MAX_PX` |
| Evaluated on every Kalshi book change, Polymarket book change and clock step | |
| Once per coin-window, 10 shares, FAK at ask + 1¢ capped at 1¢ net edge, paper fill 250 ms later | `KG_SHARES`, `KG_MIN_NET_EDGE`, `PAPER_LATENCY_MS` |
| **Exit:** sell into the bids 2 s after the fill (any unsold remainder held to settlement) | `KG_EXIT_MS` 2000 |
| Scored beside it, same fills: holding to settlement; exits at 1, 5, 10 s | `KG_PROBE_MS` |

**Primary read (KG-1), once, after ≥ 300 settled Kalshi-lead fills over ≥ 3
days:** the 2 s exit's net ¢/share after both fees > 0 with window-clustered
t ≥ 2. Pass → candidate for live on a host that may trade Polymarket (not
Contabo: France is blocked), at the paper latency measured there. Fail → stop.

**Differences from Polymarket US, stated before the data:** Polymarket
settles on the Chainlink TWAP, Kalshi on BRTI, so Kalshi is a fair value for a
near-identical but different contract; holding carries that basis, a 2 s exit
mostly does not. Polymarket's books arrive by WebSocket (Polymarket US's were
polled), so the lag to catch may be shorter. The paper latency is 250 ms
(pk-pmus showed fill rates halve from 25 to 150 ms), so fills here may be
optimistic or pessimistic; the fill rate is reported.

**Not allowed before the read:** changing any value above or excluding coins.

## Epoch 4: spot-driven model, Kalshi-hedged paper P&L, sizing study (registered 2026-12-02, before deployment)

**Why a new epoch.** Polymarket moved its Chainlink prices off the public RTDS
socket on 2026-11-30 13:49Z; the endgame rule has made no decisions since. Its
replacement (PolyBolt) needs a Chainlink Data Streams key, and by the owner's
choice the bot uses no Chainlink feed at all. The model's price is now **exchange
spot**: the Coinbase mid, or when Coinbase is more than 3 s old the Binance mid
scaled by a running Coinbase/Binance ratio (EWMA 0.01, updated while both are
fresh). A second with no frame for the coin carries the last quote (≤ 60 s,
while its venue is still sending frames); added 2026-12-02 17:24Z after the
first window on the Buffalo host, before any endgame decision, because quiet
coins (BNB, DOGE, HYPE, XRP) missed the 45-of-60 opening seconds. Everything else in the model (60 s averages, σ, sd floor and multiplier)
reads this series as it read Chainlink's. Polymarket still settles on Chainlink:
how often the spot averages agree with Polymarket's outcome
(`eg_resolution.agree`; RTDS Chainlink was 99.7%) is reported as the basis risk.
The bot also moves from Contabo (France) to a Dublin host. Different price,
different host: epoch 3 is closed as a baseline (endgame 173 settled,
+1.87¢/share, t 0.64; spread10 +4.25¢, t 1.11).

**Rules unchanged.** The endgame rule, the four shadow rules and `kg` keep every
value above. KG-1 was read on 2026-12-02 at 1,132 settled: the 2 s exit lost
1.03¢/share (t −5.3), **FAIL**. By the owner's choice `kg` keeps running
unchanged, as data for the study below only; no new claim is made for it.

**Hedged P&L (new, paper).** Each paper fill of the endgame rule and of the four
shadow rules buys the opposite side on Kalshi, on Kalshi's book at the fill,
level by level while each share locks ≥ 1¢ after both fees (Kalshi
0.07·p(1 − p), rounded up to the cent); an Up position takes Kalshi Yes bids as
No at 1 − bid. The position's P&L is the Polymarket leg plus the Kalshi leg,
which settles on Kalshi's own result; a window waits up to 30 min after the
close for it, then settles the Kalshi leg on Polymarket's (`kalshi_fallback`).
Open cost and the daily halt include the Kalshi leg. Polymarket-only P&L is
journaled beside it (`pnl_pm`). There is no Kalshi order path: live mode refuses
`PK_EG_HEDGE=yes`. `kg` (exit-based P&L) is not hedged.

**The study (counterfactual, never traded).** Every decision of every
strategy is also sized by the nine pk-pmus rules (flat 10; tiers 10/20/30 at
edge < 8 / 8–11 / ≥ 11¢; quarter, tenth, shrunk and near-side Kelly, calibrated
Kelly; $5 flat; $5 × 1/2/3 by return per dollar), $1,000 bankroll, Kelly caps
$50 a trade / $100 a window, the rest $20 / $50, filled on paper against the
book 250 ms after the decision up to the strategy's limit. Each rule's fill is
hedged as above twice: on Kalshi's book **at the decision** and **at the fill**.

**Reads, once, after ≥ 150 settled endgame positions over ≥ 3 days:**
1. Endgame rule (H1): **hedged** net ¢/share > 0, window-clustered t ≥ 2.
   Polymarket-only P&L and the spot-vs-Polymarket agreement are reported beside it.
2. Hedge: hedged worst drawdown below the Polymarket-only one; the study's
   decision-time hedge is reported beside the fill-time one but cannot pass
   alone (it assumes both orders go out at once and only one may fill).
3. Sizing: reported per rule (P&L, return on risk, worst drawdown, P&L ÷ DD);
   descriptive only, no pass/fail.

**Not allowed before the read:** changing any value above, excluding coins,
or reading a hedge result per coin.

## Epoch 5: Dublin, simulated order path, Kalshi lead at kelly_c (registered 2026-12-03, before deployment)

**Host.** Azure North Europe (Dublin), `20.234.122.108`. Polymarket's geoblock
flags IE on the website only. The CLOB API trades from Dublin, so `PK_EG_GEO_ALLOW=IE`.
Buffalo keeps running epoch 4 (fixed 250 ms) as the comparison.

**Fill model (`PK_EG_EXEC=sim`).** A paper fill lands at
decision + sign + round trip + taker hold, against the book then. That book is
read on a 5 ms timer, not the 100 ms clock.
- *sign*: the running p50 of signing each decision's real FAK order with the
  wallet (the order is never sent).
- *round trip*: the running p50 of post-only probes (30 ticks under the bid,
  minimum size, ≤ $1, cancelled at once) on a warm HTTP/2 connection, one every 15 s.
- *taker hold*: 200 ms fixed (`PK_EG_TAKER_HOLD_MS`), from the October Dublin FAK
  acks (190–225 ms). Probes can't measure it; the owner chose this over real FAK canaries.

Each decision journals the components (`lat`). Each Kalshi-lead decision is
also filled at the old fixed 250 ms (`kg_ref_fill`).

**The Kalshi-lead rule's traded size is `kelly_c`** (`PK_EG_KG_SIZE`). The
owner chose it. Caps: $50 a trade, $100 a window, $1,000 bankroll. Open cost cap
`PK_EG_KG_MAX_OPEN_COST_USD=300`. A decision sized under 5 shares is gated
`size_min`. Exits sell the traded size into the bids, so they pay their real depth.
The study's flat rule stays 10 shares; every other rule is still computed beside it.
Every other rule value is epoch 4's.

**Read, once, at 300 settled Kalshi-lead fills:**
1. Primary: the traded 2 s exit's dollar P&L > 0, window-clustered t ≥ 2,
   worst drawdown < $300.
2. Reported beside it, not able to pass alone: the 10 s exit, holding, each
   study rule hedged at the fill, and the sim vs fixed-250 ms fill rate on the
   same decisions.
3. The endgame rule keeps epoch 4's H1 read on this host's sample.

**Kill conditions (any one stops the run and is reported):** any probe fill
(`eg_probe_fill`); probe cancel errors > 1%; geoblock check failing.

**Not allowed before the read:** changing the hold, the size rule, the caps,
or any epoch 4 value; excluding coins or hours.

### Epoch 5 amendment, 2026-12-03 ~14:00 UTC: `ask3` shadow (exploratory)

Added after 42 decisions, once 23 misses (all the ask past the limit at
arrival) were seen, so it is **exploratory, not pre-registered**. Every kg
decision also places a paper-only shadow order of the same size at the ask
+ 3¢, capped to keep ≥ 2¢ of edge after the fee, with the same arrival,
exits and settlement (`kg_shadow_*` records). It does not change the traded
order, the open-cost cap or the 300-fill read above. Reported beside it: the
shadow's fill rate, and its 2 s exit and hold P&L both on all its fills and
on the fills from decisions the traded order missed. Adopting it would be
a rule change and a new epoch with its own pre-registered read.

## Epoch 6: Kalshi lead LIVE, hedged on Kalshi, held to settlement (registered 2026-12-03, before going live)

Owner's call: test the Kalshi-lead rule with real money at small size, hedged
on Kalshi from the first trade. Same host (Dublin), same decision rule as
epoch 5; stats reset (epoch 5 archived).

- **Entry:** the kg decision unchanged; a real FAK buy on Polymarket at the
  ask + 1¢ (capped at the kg net edge).
- **Size:** `kelly_cal`, seeded with Buffalo's kg fit (n 196, β ≈ 0.81; the
  Dublin epoch 5 fit, n 21, was negative and would size every trade at 0),
  then capped so both legs cost at most **$5** (Polymarket's 5-share minimum
  makes most trades 5–5.3 shares). Total open cost ≤ **$25**.
- **Hedge:** right after the fill, an IOC on Kalshi for the opposite side,
  level by level while each contract locks ≥ 1¢ after both fees (the study's
  hedge at the fill); what does not lock stays unhedged.
- **Exit:** none: both legs held to settlement (Polymarket redeems itself,
  Kalshi settles on its own outcome). The 1/2/5/10 s exits stay paper.
- **Stops:** entries halt for the UTC day once settled live P&L ≤ −$10; any
  Kalshi order error, or 3 Polymarket order errors in a row, halts until
  cleared by hand.

**Primary read at 100 settled live trades:** total P&L (both legs, fees)
> 0 with window-clustered t ≥ 2. Also reported: hedge fill ratio
(contracts got / wanted), the realized lock vs the planned lock, Polymarket
fill rate vs epoch 5's simulated rate, and Chainlink/BRTI disagreements.

**Kill conditions:** a hedge that buys the wrong side or more than the
Polymarket fill; P&L worse than −$25 cumulative; any order the caps should
have refused.

## Epoch 5 read (2026-12-05, once, at 544 settled Kalshi-lead fills)

Data 2026-12-03 12:30Z → 2026-12-05 21:30Z, 1,319 decisions, 550 sim fills
(42%; the fixed-250 ms reference filled 548), kelly_c, avg $14.2 a trade.

1. **Primary: PASS.** The traded 2 s exit made **+$448.49, window-clustered
   t 8.58, worst drawdown −$12.61** (+2.47¢/share). Every exit sold in full;
   none was held to settlement.
2. Beside it: 1 s +$48.50 (t 0.95); 5 s +$555.06 (t 8.25, DD −$14.44);
   10 s +$538.56 (t 7.11); holding +$1,595 (t 3.46, DD −$253, per share
   +21.3¢ / +7.0¢ / +1.8¢ by day); study kelly_c hedged at the fill +$591
   (t 4.02, DD −$82). The bid against the entry price: +1.6¢ at 1 s,
   +3.2¢ at 2 s, ≈ +3.9¢ at 5–10 s.
3. The endgame rule and its four shadows: no study cell beyond chance
   (1 of 54 at t ≥ 2). The `ask3` shadow on the traded order's misses:
   +$12 at 5 s (t 0.36), nothing.

Found after the fact (so **not** evidence, and the reason epoch 7 is a new read):
BTC/ETH/SOL/XRP +$547.53 at 5 s (t 8.94, n 362); BNB/DOGE/HYPE +$7.53
(t 0.33, n 182). The 5 s exit at a 1¢/share haircut: +$373 (t 5.72); at 2¢:
+$192 (t 3.00). Every UTC day and 4 h block was positive at 5 s.
The paper exit sells at the bid the moment it is due: no sell latency, no
wait for the bought shares to be credited, and our own orders never move
the book.

## Epoch 7: Kalshi lead LIVE, sold into the bids 5 s after the fill, unhedged (DRAFT, 2026-12-05; registered when the owner approves it, before going live)

Epoch 6 (hedged on Kalshi, held to settlement) never traded: its Kalshi key
was never registered. Epoch 7 replaces it. Same host (Dublin), same
decision rule as epoch 5, stats reset (epoch 5 archived).

**Rules (each a change from epoch 5, named):**
- **Entry:** the kg decision unchanged; a real FAK buy on Polymarket at the
  ask + 1¢ (capped at the kg net edge), as epoch 6.
- **Exit (changed: 2 s paper → 5 s live):** 5,000 ms after the fill, a real
  FAK sell of the whole fill, 3 ticks under the best bid and never under the
  entry price less 10¢ (`PK_EG_KG_EXIT_TICKS=3`, `PK_EG_KG_EXIT_MAX_LOSS=0.10`).
  A sell refused because the shares are not credited yet is retried every
  0.5 s at the wallet's balance; a partial fill or a bid under the floor is
  retried as it stands; all for at most 10 s (`PK_EG_KG_EXIT_RETRY_MS`). What
  stays unsold (or is under the venue's minimum) is held to settlement and
  Polymarket redeems it. 1, 2 and 10 s exits stay paper beside it.
- **Coins (changed):** BTC, ETH, SOL, XRP (`PK_EG_KG_ASSETS`). Chosen from
  the epoch 5 data above.
- **Hedge (changed):** none (`PK_EG_KG_HEDGE=no`).
- **Size, phase A:** kelly_c, each trade capped at **$5** at its limit
  (Polymarket's 5-share minimum still applies); open cost ≤ **$25**.
- **Stops:** entries halt for the UTC day once realized live P&L ≤ **−$10**
  (an exit's sale is booked when it sells, a held remainder at settlement);
  3 Polymarket order errors in a row (entries or exits; a credit wait or a
  floor refusal is not an error) halt until cleared by hand.

**Phase A read, once, at 150 settled live trades** (≈ 1 day at epoch 5's
rate on these coins; epoch 5 scaled to $5 trades gives t ≈ 5.9 at 0¢ and
≈ 4.7 at 1¢/share slippage):
1. **Primary:** live P&L (sale proceeds, held remainder at settlement, both
   fees) > 0 with window-clustered t ≥ 2.
2. **Slippage:** the mean of live exit average − the paper 5 s exit average
   on the same positions (`kg_live_exit.slip`) ≥ −1.0¢/share.
Both pass → phase B. Reported beside them: live entry fill rate vs epoch 5's
42%, entry price vs the decision's ask, exit tries and credit waits, the share
of shares held to settlement, and the paper 2 s exit on the same fills.

**Phase B (only after phase A passes; changes only the three caps):**
`PK_EG_KG_TRADE_USD=50`, `PK_EG_KG_MAX_OPEN_COST_USD=150`,
`PK_EG_KG_DAY_LOSS_USD=50`; kelly_c then trades about $14 on average (epoch 5).
Read at 300 more settled trades: P&L > 0, t ≥ 2, and the ¢/share no worse
than phase A's by more than 1¢ (size must not eat the edge).

**Kill conditions (any one stops the run and is reported):** cumulative live
P&L ≤ −$25 in phase A (−$150 in B); a sell for more shares than were bought,
or a sell with no fill behind it; any order the caps should have refused;
more than 10% of trades with over 20% of their shares held to settlement (the
exit path is broken); geoblock check failing.

**Bookkeeping, allowed before the read:** if the first fills show the entry
fee taken in shares (the wallet holds fewer shares than the ledger), the
ledger's entry fee is corrected to match the wallet. Every trade is
journaled with `held_after`, so the read can be recomputed either way.

**Not allowed before the read:** changing the exit delay, ticks, floor or
retry, the coins, the size rule or the caps, or excluding hours.

## SL-1: the spot-lead shadow (registered 2026-12-06, before deployment; paper only)

**Why.** Live epoch-7 Kalshi-lead entries mostly miss ("no match"): by the
time Kalshi's update reaches Dublin and our FAK lands, Polymarket's makers
have pulled the stale ask. Both venues' makers reprice off spot, so spot is
the upstream signal.

**Rule (`sl`, never live, outside the open-cost cap and the epoch 7 read).**
On every spot frame, from 60 s after the open to 60 s before the close, once
per coin-window:
- anchor: the window's Kalshi book when it last changed (≤ 5 s ago,
  `PK_EG_SL_MAX_REF_AGE_MS=5000`), its mid, and the spot mids then;
- move: ln(now / anchor) on Binance (bookTicker) when fresh then and now,
  else Coinbase; the quote now ≤ 1 s old (`PK_EG_SL_MAX_SPOT_AGE_MS=1000`);
- shift = p_up(s_ref·e^move) − p_up(s_ref) from the endgame model (its σ,
  strike and sd floor); fires only with |shift| ≥ 0.02 (`PK_EG_SL_MIN_SHIFT`);
- fair = clamp(Kalshi mid + shift); buy the side whose ask is 5–15¢ under
  fair after the fee (the kg edges and price range), 10 shares flat, a limit
  as the kg rule's; paper fill at the kg arrival; exits at 1, 2, 5 and 10 s
  and holding to settlement, as the kg rule's (`sl_*` records).

**Read, once, at 300 settled sl fills.**
- Primary: the 5 s exit's P&L > 0 with window-clustered t ≥ 2.
- Secondary (reported, not gating): its fill rate against the kg rule's
  (paper and live) over the same period; the share of sl decisions that came
  before a kg decision on the same coin-window and side, and by how long;
  per-share P&L against kg's 5 s paper exit; how far Kalshi's mid and the
  side's ask had followed the shift at 1, 2, 5 and 10 s.
- These parameters are frozen for the read. Passing it allows a
  pre-registration of a live trial, nothing more.

## Epoch 7 amendment: spot-lead LIVE (owner-directed, 2026-12-06, before the SL-1 read)

The owner put the spot-lead rule live before SL-1's 300-fill read (90 settled
then: 5 s exit +1.88¢/share t 2.35; BTC/ETH/SOL/XRP +3.75¢ t 3.66, others
negative), beside the live Kalshi-lead rule, knowing paper fills ran ~6×
optimistic for kg (6% live vs ~40% paper).

**Rule.** SL-1's decision, unchanged (the move on `PK_EG_SL_VENUES`, default
Binance then Kraken then Coinbase), plus a real FAK at the same limit:
`floor2($5 / limit)` shares (≥ 5), all seven coins, never hedged, sold into the
bids 5 s after the fill like the kg rule (3 ticks under the bid, floor entry −
10¢, retried 10 s; what is left is held). Kraken joins as a third spot venue
(its move journaled on every decision; the trigger venue order unchanged).

**Caps, its own.** $5 a trade (`PK_EG_SL_TRADE_USD`), $25 open
(`PK_EG_SL_MAX_OPEN_COST_USD`), −$10 a UTC day (`PK_EG_SL_DAY_LOSS_USD`, stops
the spot lead only). Polymarket order errors (3 in a row) stop both rules
(sticky, `ACK` clears).

**Read, once, at 150 settled live sl trades.** P&L > 0 with window-clustered
t ≥ 2, and mean exit slip ≥ −1¢/share. Reported beside it: the live fill rate
against the paper twin's on the same decisions. SL-1 continues on the paper
twins. Failing the read, or two −$10 days in a row, ends it.

## The weekly re-fit

`eg_refit.py` fits the sd multiplier per seconds-left band from the latest
`eg_sec` log, weekly (systemd timer), and writes `refit.json`. It **reports**
only. Adopting a new multiplier is a rule change: it starts a new epoch.
