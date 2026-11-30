# sx-paper: plan

SX Bet paper trading with Polymarket (international) as the second venue. Two strategies,
kept in separate ledgers:

- **A. Guaranteed-at-entry scanner**: the in-play hedging spec (Nov 28, 2026). Legs whose
  worst-case payoff over every final score beats their cost after fees.
- **B. Maker-hedge (new edge)**: rest quotes on SX and hedge each fill at once on
  Polymarket. It is **not guaranteed at entry**, because the hedge price is known only
  after the fill. It is therefore a separate study with its own pre-registered gate (M0,
  M5) and never counts toward A's P&L.

Only `sx_paper.live` (§2.7, `sxp-live`) signs or sends orders; everything else is
read-only. Status: 2026-11-30, live trader built (§2.7). 2026-11-28: Probe built; history
screen run; live recorder validated on a 45-minute sample. Scanner core (guarantee,
detector, executor) built and tested offline.

---

## 1. Facts measured on 2026-11-28

| Fact | Value | Source |
|---|---|---|
| SX in-play taker delay | NBA 4 s, NHL 5 s, NFL 3 s, EPL / UCL 6 s, La Liga / Serie A / Ligue 1 6 s, MLB 5 s; sport defaults 8 s (soccer 10 s, tennis 5 s); pregame 0 | `GET /metadata/obv3` → `bettingDelay` |
| What the delay does | Only orders that take liquidity wait. They match against the book as it stands when the delay ends, and cancelling during the wait does not stop the match | docs.sx.bet/developers/betting-delays |
| SX fees | Per account, charged on the **profit** of a winning leg (`makerPayoutFee`, `takerPayoutFee`); losing and void legs pay nothing | `GET /user/fees-v3` with the owner's read-only key, 2026-11-29: **maker 0**, taker 0.01, parlay maker/taker 0.05, refund 0 |
| SX units | Odds = implied probability × 1e20 in the order placer's frame; USDC has 6 decimals; ladder step 0.125%; min order 1 USDC | metadata, docs |
| SX public data | Only `/metadata/obv3`, `/trades-v3/public` (taker-side tape), `/markets/active`, `/leagues`. Order book and best odds need a key | auth matrix |
| SX tape timing | `betTime` is the **fill** time: tape lag is 2.9 s pregame vs 3.2 s in-play, against an 8 s median delay | probe smoke run, 9 bets |
| SX traffic (24 h to Sat 21:00 UTC) | 7,721 single bets, $1.54M ($64k/h), 13% in-play by $; stake p50 $33, p90 $424 | history screen |
| Biggest SX books | NCAAF spreads $283k/day, NCAAF ML $103k, NCAAF totals $98k, Ligue 1 1X2 $97k, NBA spreads $64k, La Liga 1X2 $59k, NBA totals $56k, NHL ML $51k | history screen |
| Mapped to Polymarket | 60% of SX $ (half-point lines, OT-matched types, team + start time) | history screen |
| Polymarket order hold | NBA 0 s; soccer 1 s (`secondsDelay`) | Gamma |
| Polymarket Gamma | `/events` with limit > 50 is served gzip-only | Gamma error text |

## 2. Probe (M0): maker or taker?

### 2.1 History screen (public data, Polymarket price per minute as fair)

`t` is the SX taker's price and `m` is Polymarket's last per-minute price.
Upper-bound profit assumes 100% capture.

| Phase | Bets | Median t − m | p10 / p90 | Maker ≥ 0.5¢ (h = 1¢, fee 0) | Taker ≥ 0.5¢ (h = 1¢, fee 0) |
|---|---|---|---|---|---|
| Pregame | 4,136 | +0.38¢ | −0.9 / +1.3¢ | 48 bets (1%), $179/day | 47 bets (1%), $242/day |
| In-play | 234 | +0.50¢ | −1.1 / +3.4¢ | 39 bets (17%), $354/day | 8 bets (3%), $27/day |

Reading:
- Pregame SX prices sit within about 1¢ of Polymarket. Neither side clears fees often.
- In-play is skewed toward the maker: SX takers pay above Polymarket in 17% of
  in-play bets, against 3% the other way. That fits makers pricing for the delay. It may
  also be an artefact of per-minute Polymarket prices going stale after a score. Only the
  live recorder can tell these apart.
- At a 2% SX maker fee most of the pregame edge disappears. The account's real fee
  decides the pregame case.

### 2.2 Live recorder (sub-second)

`sxp-probe-live` records the SX tape and Polymarket best bid and ask for every SX market
that maps. `sxp-probe-report` scores the recording. Maker rule:

- **Quote up:** the quote is up at fill time T only if
  `t − ask_x(T − react) − pm_fee − r_sx·t ≥ θ`. Otherwise we would have cancelled
  inside the taker's delay.
- **Realized:** the same edge with `ask_x(T + react + pm_delay)`.
- Markouts are taken at +5, +30 and +60 s.

### 2.3 PRE-REGISTERED GATE (fixed 2026-11-28, before any multi-day data)

Primary test, on one continuous VM recording of at least 7 days, with these parameters
fixed in advance: react 250 ms, θ 0.5¢, capture 25%, `--sx-maker-fee` = the account's
real `makerPayoutFee` (0 until a key exists; the gate must be re-run with the real
value before M5).

- **PASS** requires all four:
  - at least 300 quote-up fills
  - across at least 50 distinct SX events
  - a mean realized edge of at least +0.50¢ per share
  - t ≥ 2.0
- **Secondary (reported, not gating):** the same numbers by phase (pregame or in-play)
  and by class (soccer, basketball, football, hockey); depth-ok share; cancelled-fill
  edge; markouts.
- **On PASS:** build M5 (maker paper on the real SX book) before A's executor.
- **On FAIL:** drop B, record the verdict, and continue A alone.
- A run that changes parameters after seeing the data is void and must restart the clock.
- **Window log.** The first window ran 2026-11-28 21:43Z on the pre-restyle build. It was
  restarted (owner's decision, 2026-11-29) to ship the restyled page in one redeploy. The
  second window ran from 2026-11-28 22:41:04Z (build `b4ba9339`). It was restarted again at
  the owner's request to ship the green/red page tones. The current window started
  **2026-11-28 23:18:46Z** (build `e8f6fec9`); the probe code is frozen until
  **2026-12-05 23:18Z**. Scoring parameters and the gate are unchanged throughout. With
  sx-paper-venues on the same core, the probe's Polymarket frame lag stayed at p50 44 ms /
  p99 409 ms (baseline 43 / 493 ms).

- **Window 4 ended early.** The window that started 2026-11-28 23:18:46Z was OOM-killed at
  the unit's 2 GB cap at **2026-11-29 15:53:02Z, after 16.6 h**. systemd restarted the probe
  at 15:53:13Z into `live-20261129T1553Z` on the same leaking build; that run is void and
  was stopped for the fix. Cause: httpx Response cycles (Response ↔ BoundAsyncStream) sit
  in Python 3.14's old GC generation, so every SX tape page stayed resident (652 dead
  Responses, 163 MB after 30 min; one `gc.collect()` freed them in 63 ms). Window 4 is a
  **pilot** (§2.4) and does not count toward the gate.

### 2.3a AMENDMENTS (fixed 2026-11-29, before window 5 started)

These were written after the window-4 pilot was scored. The primary gate is unchanged.
The two added conditions only tighten it, and the pilot would already pass both, so
neither was chosen to rescue a result.

1. **Fee value settled.** The account's `makerPayoutFee` is **0** (read 2026-11-29). The
   gate runs with `--sx-maker-fee 0` as the real value. Re-read `fees-v3` on the gate day.
   If the value has changed, also run the gate with the new value. Both runs must PASS.
2. **Two added PASS conditions** (all six must hold):
   - an event-clustered t ≥ 2.0 (one mean per SX event, t over events), since fills
     within a game are correlated
   - a share-weighted mean realized edge > 0¢/sh, since the per-fill mean gives a
     $5 bet the same weight as a $500 one
   Both are printed by `sxp-probe-report`.
3. **Continuity.** The 7 days must come from one process with no restarts. Any restart
   (crash, OOM, deploy, host reboot) restarts the clock from the new run's start, with no
   stitching of segments. The status page now shows RSS (cap 2 GB) and GC time, so a
   leak is visible before it kills the run.
4. **Code changes in window 5's build** (`sxp-probe-live`, `sxp-probe-report`). None of
   them touch scoring (`score.py` is unchanged):
   - a full `gc.collect()` every 30 s
   - retirement of Polymarket shards whose tokens mostly left the catalog
   - pruning of mapping rows over 24 h past the catalog window
   - a report that keeps only the book rows around each scored instant; it is
     byte-identical to the old report on window 1 (277/277 bets)
5. **Window log after the amendments.**
   - Window 5 ran from 2026-11-29 16:36:15Z on build `06daab13` (`live-20261129T1636Z`).
     It was restarted after 19 minutes: its Python heap was flat, but glibc held freed
     memory and RSS rose 3.5 MB/min (one `malloc_trim` took it from 225 to 109 MB). The
     30 s GC tick now also trims. The restart also deployed `sxp-books`, a separate unit.
   - **Window 6** started **2026-11-29 16:55:48Z** on build `2c6faa54`
     (`live-20261129T1655Z`). Fees recorded at start: maker 0, taker 0.01. It was closed
     early at 2026-11-30 13:22:33Z by the §2.3b redeploy and is a pilot (§2.5), not a gate run.

### 2.3b AMENDMENT: θ = 1¢ (fixed 2026-11-30, owner's decision, before window 7 started)

**This replaces θ 0.5¢ in §2.3.** Everything else in §2.3 and §2.3a stands. That covers
react 250 ms, capture 25%, the fee rule, continuity, and all six PASS conditions: at least
300 quote-up fills, at least 50 events, mean ≥ +0.50¢/sh, t ≥ 2, event-clustered t ≥ 2,
and share-weighted mean > 0.

- **Why.** A thin edge at quote time is mostly a stale quote. The big losses are
  Polymarket jumps between the cancel point (T − 250 ms) and the hedge, for example an NFL
  fill whose ask went 0.44 → 0.87 (−41.7¢). Raising θ to 1¢ improved both recorded
  windows (table below, mismatched game excluded). It also roughly halves the losing
  fills and removes the −40¢ tail.
- **Chosen after seeing data.** θ 1¢ was picked after scoring the window-4 pilot and
  the first 20.4 h of window 6. Neither may count toward the 1¢ gate. The 1¢ gate runs
  only on **window 7**, which starts at the redeploy, with the same 7-day continuity rule.
- **Secondary (reported, not gating):** the same window scored at θ 0.5¢.
- **Rejected in the same exploratory pass:** pausing quotes for N s after a Polymarket
  move of x¢ (N 2/5/10 s, x 1–5¢). Every variant lowered mean and t, because the
  worst losers had a flat Polymarket before the cancel point, and takers come when
  prices move. Raising θ for NFL only looked better in window 6, but that rests on one
  fill, and the pilot had no NFL to check it against. It was not adopted.
- **Code change:** only the default θ, now 0.01, in `Params`, `sxp-probe-live` and
  `sxp-probe-report`. The scoring formula is unchanged.

| Window (exploratory) | θ | Quote-up | Events | Mean ¢/sh | t | Event t | Losing fills | Worst |
|---|---|---|---|---|---|---|---|---|
| Window 4 pilot (16.6 h) | 0.5¢ | 282 | 82 | +0.89 | 3.95 | 4.9 | 42 | −43.4¢ |
| Window 4 pilot (16.6 h) | **1¢** | 174 | 67 | **+1.36** | **5.36** | 3.8 | 22 | −14.8¢ |
| Window 6, first 20.4 h | 0.5¢ | 202 | 59 | +1.27 | 4.42 | 2.6 | 22 | −41.7¢ |
| Window 6, first 20.4 h | **1¢** | 128 | 47 | **+1.95** | **6.70** | 5.7 | 9 | −8.6¢ |

Window log for the 1¢ gate:
- **Window 7 (current)** started **2026-11-30 13:22:33Z** on build `5b43b596`
  (`live-20261130T1322Z`). It is frozen until **2026-12-07 13:22Z** and is scored with
  `sxp-probe-report` (default θ 1¢) and the six conditions.

### 2.4 Window-4 pilot (16.6 h, 2026-11-28 23:18Z to 2026-11-29 15:53Z; not counted)

Pre-registered parameters (react 250 ms, θ 0.5¢, capture 25%, maker fee 0). Fill time
is `bet`: tape lag is 1.69 s pregame and 1.65 s in-play against a 10 s median in-play
delay, so `betTime` is the fill time.

| Cut | Quote-up fills | Events | Mean ¢/sh | t |
|---|---|---|---|---|
| All (gate) | 282 | 82 | +0.89 | 3.95 |
| Event-clustered | | 82 | +0.87 | 4.9 |
| Share-weighted | 282 | | +0.60 | |
| In-play | 247 | 69 | +0.96 | 3.75 |
| Pregame | 35 | 22 | +0.40 | 2.3 |
| Excluding NCAAF | 175 | 66 | +1.01 | 5.0 |
| First / second half of fills | 141 / 141 | | +1.13 / +0.66 | 5.7 / 1.6 |

- Paper profit at 25% capture was $134, of which NCAAF supplied $87 (Thanksgiving
  weekend). Fills of $200 or more averaged +0.24¢ (t 0.5).
- The hedge decays between T − 250 ms and the hedge instant: −0.84¢ in-play. Fills our
  rule would have cancelled average −1.49¢. 12% of quote-up fills lack top-of-book hedge
  depth, and those average +0.33¢.
- Exploratory sensitivity: react 100 ms +1.07¢, 1 s +0.71¢. A 1% maker fee gives +0.84¢
  (t 3.5), 2% gives t 1.8. Both are moot now that the fee is 0.
- Pregame is weak, as in the history screen. In-play carries the result.

Known biases of the probe, to report alongside the result:
- **Capture.** We assume our quote would have received 25% of each fill at the tape
  price. We do not see the SX book (it needs a key), so queue position is unknown.
- **Selection.** We observe the flow that existing quotes attracted. Our own quote could
  change who trades.
- **Depth.** The hedge depth is top-of-book only. The depth-ok share is reported.
- **Settlement.** SX voids (`NO_CONTEST`) refund, while a Polymarket void may resolve
  50/50. Soccer 1X2 is 90-minute play on both venues.

### 2.5 Window-6 pilot (20.4 h, 2026-11-29 16:55Z to 2026-11-30 13:22Z; not counted)

Scored at its pre-registered θ 0.5¢, with the mismatched game (`L21064873`, a name-match bug)
excluded: 202 quote-up fills, 59 events, mean +1.27¢ (median +1.03¢), t 4.42, event-clustered t
2.61, and share-weighted mean +1.61¢. In-play gave 189 fills at +1.33¢. No mapped league plays
04:20–14:20 UTC, so the window held about 13 h of games.

### 2.6 Strategy C: pregame maker, unhedged (PRE-REGISTERED 2026-11-30, owner's request)

**Why.** Window 7's first 3.3 h held only pregame European soccer: 0 of 561 fills were
quote-up for B. SX takers paid about the Polymarket ask (t − ask median −0.14¢), and the
Polymarket taker fee (~1.1¢) made every hedge lose. Yet the 30 s markout was −0.3¢: the SX
price sat a little above Polymarket's mid, and the price did not move toward the taker. In
pregame the maker's spread is real but smaller than the hedge fee. C keeps the spread and
skips the hedge.

**Rule** (`sxp-pregame`, `probe/pregame.py`). For every pregame SX taker fill on a mapped
market (an SX maker sold outcome X at t; fill time = `betTime`, pregame delay 0):
- fair = Polymarket mid of X at T − 250 ms (book ≤ 600 s old, as in the probe)
- **quote up** only if Polymarket has both sides, spread ≤ 2¢, and 0.5¢ ≤ t − fair ≤ 5¢.
  A gap over 5¢ means the fair value is not trusted (the name-match bug looks like this),
  so there is no quote.
- **outcome = CLV** = t − Polymarket mid of X at game time (spread ≤ 5¢ there, else the fill
  is unscored). No hedge: the maker holds to settlement, and CLV is its expected P&L if the
  closing mid is fair. Profit = CLV × shares × 25% capture; capital = (1 − t) × shares × 25%.
- SX maker fee 0 (as in §2.3a).

**Gate** (same six conditions as B): over quote-up fills with `betTime` from
**2026-11-30 17:30:00Z** (after deploy; no earlier fill counts) to **2026-12-07 13:22:33Z**
(window 7's end): at least 300 fills, at least 50 events, mean CLV ≥ +0.50¢/sh, t ≥ 2,
event-clustered t ≥ 2, share-weighted mean > 0.

**Continuity.** C reads window 7's files (`live-20261130T1322Z`) and never writes to them;
the probe is not restarted, so B's window 7 is untouched. C rebuilds its ledger from the
files on every start, so a restart of `sx-paper-pregame` loses nothing. If the probe itself
restarts, C's window ends with B's.

**Seen before registration.** The rule was written after the 3.3 h markouts above. A dry
run up to 17:00Z (2 games kicked off, 38 fills at θ 0.5¢) gave CLV −0.61¢ (t −2.3); none of
it counts and nothing was changed after it.

**Secondary (not gating):** CLV by class, league and time to kick-off; 60 s markout; θ
0 / 1 / 2¢ and "no rule" over every fill since 13:22Z (exploratory); open capital at risk.

**Known biases.** Polymarket's closing mid is taken as fair; settlement P&L (variance of
holding) is not measured. Capture is assumed as for B. An unhedged maker carries
one-sided exposure per game: the page shows capital at risk and the largest event.

**On PASS:** pre-register settlement-P&L tracking and inventory limits before any paper
trading on the SX book. **On FAIL:** drop C.

### 2.7 LIVE without the gates (owner's decision, 2026-11-30)

The owner chose to go live on 2026-11-30 with a small account, before the B (θ 1¢) and C gates
are scored on 2026-12-07. This is a business decision, not a gate result: the evidence so
far is the window-4 and window-6 pilots (B in-play +1.36¢ and +1.95¢ at θ 1¢) and C's dry
run (−0.61¢ CLV on 38 fills). The pre-registered windows keep running untouched, and their
verdicts are still written here on 2026-12-07.

- **What trades:** B in-play only (hedged on Polymarket at once) and C pregame only (unhedged),
  in every mapped league. Both run the pre-registered rules unchanged (θ 1¢ for B; θ 0.5¢,
  spread ≤ 2¢ and gap ≤ 5¢ for C). B adds C's 5¢ gap guard. Both outcomes of a market may be
  quoted, and the two strategies never quote the same market at the same time.
- **Caps:** open capital $100 (worst case, resting orders included); $10 per SX order (SX
  minimum $5); $25 per event; B unhedged $10; C liability $40; daily loss −$20, which kills
  trading.
- **Safety:** every order is postOnly GTC, and on a restart every open SX order is cancelled
  first. The SX heartbeat (15 s, refreshed every 5 s) cancels everything if the process dies.
  Quoting pauses, and our orders are cancelled, when the account stream, a book feed, the
  heartbeat or the event loop is unhealthy. The panel's kill persists across restarts.
- **Mapping (M2-lite):** the live catalog uses the strict matcher. Both teams must match on a
  non-generic token, and start times must agree within 15 min. This fixes the window-6 mismap
  (`L21064873`). Quarter and whole lines stay unmapped. The probe keeps the old matcher, so
  window 7 is unchanged.
- **Accounting:** live P&L **never counts toward any gate**. It goes in its own ledger
  (`/var/lib/sx-live/live.sqlite`). Shadow runs use `shadow.sqlite`.
- **Shadow (M5-lite):** `--mode shadow` runs the same engine with simulated SX orders, filled
  from the public tape at 25% capture and hedged by walking the live Polymarket asks. It does
  not model queue position.
- **Deferred:** M3/M4 (strategy A) run in shadow only, after go-live.
- **Micro preset (owner, 2026-11-30, after this section was written):** with $15 on each
  venue, `--preset micro` runs B only. Caps: $5 orders (also the floor), $25 total, $10 per
  event, $5 unhedged, a −$5 daily stop, and q ≤ 0.65. Orders are sized to the free USDC on
  both venues, including reserves for resting orders and their hedges. B never posts an
  order whose fill would be too small to hedge. SX's mainnet minimum is $1 (metadata), not $5.
- **Runbook:** [deploy/DUBLIN.md](deploy/DUBLIN.md).

## 3. Layout

```
src/sx_paper/
  units.py       SX/PM units, fees (SX on profit, PM r·p·(1−p)), maker/taker edge formulas
  sx.py          read-only SX client (public routes)
  poly.py        read-only Polymarket client (Gamma events, CLOB price history)
  match.py       SX outcome -> Polymarket token (strict: OT-matched, half-point lines)
  guarantee.py   G = worst case over final scores (spec "Profit condition")
  detector.py    pairs + soccer 1X2 triples over one game's outcomes (strategy A)
  executor.py    SimExecutor (arrival-time book walk, alpha haircut, FAK, retry, unwind)
  maker.py       quote floor, ladder rounding, SX maker frame, cancel rule (strategy B)
  sx_book.py     SX orderbook_v3 state (dedupe, versions, maker->taker frame)  [needs key]
  probe/         history screen, live recorder + status page (pk-pmus design), report (M0)
  venues/        sx-paper-venues: Kalshi, Polymarket US, Polymarket, Matchbook, Smarkets,
                 SX tape adapters; cross-venue catalog; window and hedge scoring (VENUES.md)
  live/          sxp-live (§2.7): SX order signing (EIP-712), cancels, heartbeat, account
                 stream; Polymarket FAK hedges; B + C engine; caps; ledger; panel :8093;
                 sxp-live-smoke
tests/           47 tests: spec checklist (fees, G per relation, 3¢ gap/2¢ reject, leg break)
```

## 4. Milestones

| M | What | Needs | Exit |
|---|---|---|---|
| M0 | Probe: 7-day VM recording + report against §2.3 (θ 1¢ per §2.3b) | VM | Gate verdict written here |
| M0v | Cross-venue monitor (sx-paper-venues): coverage, windows, hedge quality per venue | Running beside M0 | Window and hedge stats per venue pair after 7 days; decides which venue joins A's executor |
| M1 | SX account + API key: `fees-v3`, `orderbook_v3` WebSocket, verify `sx_book` field names, record SX books beside the tape. **Built 2026-11-29:** read-only key, fees read (maker 0), fields verified (`size`, not `totalSize`), `sxp-books` recording every event in the probe's leagues | Key (no funds) | 24 h of SX books on tape |
| M2 | Mapper rule checks: void rules per league, soccer 90-minute text, overtime, and SX quarter and whole lines (split or push) | M1 | Every admitted pair has a rules hash on both legs |
| M3 | Strategy A offline: detector over the recorded books; windows per game, duration, G at depth, G after the SX delay | M1–M2 | Window stats by relation |
| M4 | Strategy A shadow: `SimExecutor` live and in nightly replay; spec parameter sweep; spec acceptance gates | M3 | Spec gates |
| M5 | **M5-lite built 2026-11-30:** `sxp-live --mode shadow` (tape fills, no queue model). Full M5: strategy B paper on the real SX book: queue position from `orderbook_v3`, our quote's price/time priority, fills from the tape, hedge on recorded Polymarket books | M0 PASS, M1 | Second PREREG (written before M5 starts) |
| M6 | Live micro, $100 episode cap; maker heartbeat (`POST /heartbeat/v3`) armed. **Built 2026-11-30 (§2.7), live before the gates by owner's decision:** B + C, every mapped league, $100 / $10 | Polymarket from an unblocked host (Dublin) | Spec gates live |

## 5. Risks

- **SX fee rate.** Settled: maker 0 and taker 1% on profit (2026-11-29). SX can change
  per-account fees, so re-read `fees-v3` before M5 and M6.
- **Capital is split across chains.** SX collateral is USDC on SX Rollup (chain 4162);
  Polymarket is on Polygon. Each hedge pair locks collateral on both until settlement.
- **Polymarket orders are geoblocked from the US and France** (memory: Contabo FR is
  blocked; Ashburn is close-only). The hedge leg must run from an unblocked host.
- **Keys on a host (§2.7).** The SX and Polymarket signer keys sit in `/etc/sx-live.env`
  (root, 600) on the Dublin host. Each venue holds only the small trading balance.
- **Heartbeat and cancel-after-match.** An in-play taker order inside its delay still matches
  after we cancel (`CANCEL_AFTER_MATCH`). The engine treats such an order as filled and hedges
  the fill when it arrives.
- **Tape lag of about 3 s.** Live, the maker learns of a fill from the account channel
  (`account:fills_v3`), not the public tape. The probe uses the tape's server
  timestamps, so the lag does not bias it.
