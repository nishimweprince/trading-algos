# cmb runbook (paper)

Phase P: both hosts run paper only. No orders are sent, and no keys with
trading permission are needed.

| Host | App | Status port | WireGuard |
|---|---|---|---|
| Contabo FR | cmb-poly (Polymarket + Kalshi mirror, link client) | 8096 | 10.66.0.1 |
| Hetzner ASH | cmb-kalshi (Kalshi, link server) | 8097 | 10.66.0.2 |

## Bring-up, in order

1. **User and directories** (each host):

   ```sh
   sudo useradd -r -m -d /opt/cmb cmb
   sudo install -d -o cmb -g cmb /var/lib/cmb-poly
   ```

   On Hetzner the directory is `cmb-kalshi`. The hosts need chrony (offsets over
   250 ms engage the kill switch).
2. **WireGuard:** follow `deploy/wireguard/README.md`. `ping 10.66.0.2` from
   Contabo should show about 94 ms.
3. **Env files:**
   - Copy `config/cmb-poly.example.env` to `/etc/cmb-poly.env` (and the kalshi
     one to `/etc/cmb-kalshi.env`), mode 600, owner cmb.
   - Fill in `CMB_LINK_SECRET` (the same on both hosts), the read-only Kalshi
     key (`KALSHI_API_KEY_ID`, `KALSHI_PRIVATE_KEY_PATH`; Contabo needs it for
     the L4 mirror) and the alert destinations.
   - Keep inline comments out: systemd would read them as part of the value.
4. **Deploy** from a workstation with the repo:

   ```sh
   deploy/deploy.sh hetzner kalshi
   deploy/deploy.sh contabo poly
   ```

   This builds on the host, runs `ctest` and `cmb_check`, installs the binaries
   and units, and starts the catalog timers and the app. Deploy Hetzner first,
   so the link server is up when Contabo dials.
5. **First catalog:** the full timer runs a minute after boot. To run it now:

   ```sh
   sudo systemctl start cmb-catalog-full@poly
   ```

   The Polymarket pull takes about 8 min (~1,500 keyset pages of 100); Kalshi
   takes about 40 s. Until it exists the app has no blocks.
6. **Contabo CPU affinity:** measure the cores mt5-ic and ic-m8 use (`ps -eLo
   psr,comm | sort | uniq -c`). Then set them in a drop-in:

   ```sh
   sudo systemctl edit cmb-poly
   ```

   Add `[Service]` and `CPUAffinity=<other cores>`. `CPUQuota=150%`,
   the memory limits, `Nice=10` and best-effort IO 7 are already in the unit.
7. **Checks:**

   ```sh
   cmb_check --env /etc/cmb-poly.env
   ```

   Every line should read `ok`. Then open the status page through the
   cloudflared tunnel (`deploy/cloudflared/`) and confirm feeds connected,
   `books_valid` rising, and `link.up` true.

## The subscription ramp

`CMB_LAYERS` starts at `L1` on Contabo (`L1,L2` on Hetzner). Widen it one step
at a time (`L1,L2`, `L1,L2,L3a`, then `…,L4`, then `…,L3b`) and restart. At each step, watch CPU, message rate and
`eval_us` on the status page. If the cgroup throttles the app for 5 minutes,
the app drops the last layer itself and alerts. ic-m8 always keeps its share.

## Acceptance (M3, 24 h)

- Polymarket book agreement (`book_agree / (book_agree + book_disagree)`) is at
  least 97%.
- Kalshi has no unrecovered seq gaps: a gap reconnects and resubscribes from
  snapshots, so `feeds[].reconnects` stays small.
- CPU stays within the cap with L1+L2 subscribed.
- **Verify on Hetzner with the key:** `trade` and `market_lifecycle_v2` field
  names, which are parsed tolerantly. Compare a settled market's `resolve` line
  in the recording with the venue.

## Kill switch

- The file is `$CMB_STATE_DIR/KILL`, and its first line is the reason.
- It is engaged by:
  - the daily loss stop ($50);
  - three bad unwinds within 1 h;
  - a settled portfolio paying below its worst case (a relation bug: excise
    the relation, and the layer's PREREG count restarts);
  - clock skew over 250 ms;
  - `POST /kill` on the status port;
  - the **peer** host over the link (kills propagate both ways).
- **It is cleared only by hand:** find the cause, then
  `rm $CMB_STATE_DIR/KILL` on that host (and on the peer, if the kill
  propagated).

## The link

- `link.up` on the status page shows the link state.
- When the link is down:
  - cross-venue (L4) entries stop, since the peer snapshot goes stale after
    15 s;
  - each host keeps trading its own venue on paper;
  - an alert fires after 30 s.
- If a hello is refused (`rejected_hellos`), the secrets differ or the clocks
  do.

## Recordings and replay

- Hourly `rec-<venues>-YYYYMMDD-HH.jsonl.gz` files live in
  `$CMB_RECORD_DIR`. Files with an acted window move to `keep/` and are kept
  for good; the rest form a 48 h ring capped by size.
- Any file replays on its own, and gives the same journal the app wrote:

  ```sh
  cmb_replay --env /etc/cmb-poly.env --in rec-P,K-20261129-14.jsonl.gz --journal /tmp/j.jsonl
  ```

## L3b (LLM relations)

- The tool runs offline on any machine with the catalog files:

  ```sh
  cd tools/relations_llm && uv run cmb-relations-llm --env tools.env \
    --catalog current-poly.jsonl current-kalshi.jsonl --out relations_llm.jsonl --pilot 1000
  ```

  Pilot 1,000 pairs first to measure the cost per kept relation.
- Copy the file to the host and set `CMB_L3B_FILE`. Add `L3b` to `CMB_LAYERS`
  only after the M8 hand check (100 relations, 0 invalid) and, if Jev is used,
  its trial (`python -m relations_llm.jev_trial`).
- Relations whose rules changed since the audit are dropped automatically on
  load.

## Contabo budget (2026-11-29)

Contabo also runs ic-m8 with real money, so cmb-poly lives inside a fixed slice:

- **CPU:** Nice 10, CPUQuota 150%, pinned to cores 3-5 in a drop-in. At L1 its
  event loop needs about a third of a dedicated core; Contabo's shared cores
  give it less, so watch `feeds[].rx_age_ms` and books_valid after each step.
- **Memory:** MemoryHigh 4G, MemoryMax 4.5G, OOMScoreAdjust 900. Polymarket at
  L1 holds about 1.1 GB; a catalog rebuild adds about 1.6 GB while it runs.
- **Venues:** `P` only. The Kalshi mirror (`P,K`) adds ~0.8 GB and only
  feeds L4, which finds nothing today; add it with the L4 step, on a host with
  the room.
- **If it cannot keep up** (feeds go silent, valid books fall, memory climbs
  with the socket backlog), stop it: `systemctl disable --now cmb-poly`. The
  fix is a dedicated host (PLAN §12.4), not a bigger slice of Contabo.

## Polymarket trial on Hetzner (2026-11-30)

Contabo could not hold cmb-poly beside ic-m8 (4.2 GB peak at L1, load 7–8 on 6
cores), so cmb-poly and its timers are disabled there. Before buying a Dublin
host, cmb-poly runs paper on Hetzner ASH for 7 days at `P`, `L1`. Reads work
from the US (geoblock only stops trading). Books arrive later than from Dublin,
which makes results slightly pessimistic; `CMB_LNET_P_US` stays at the Dublin
value.

- **Monitor:** the Contabo page reads cmb-poly through the relay's `/poly/status`.
- **Install:** `deploy/hetzner-poly/install.sh` (as root, on the host). It writes
  `/etc/cmb-poly.env` once from the example plus `env.overrides` (status
  `:8093`, since sx-paper holds 8096; record cap 8 GB; snapshot cap 4 GB; link
  to cmb-kalshi on 10.66.0.2), and installs the drop-ins.
- **Memory:** `cmb-poly.slice` caps the app and its catalog pulls together at
  4.5 GB (app 4 GB), so pk-pmus, sx-paper and cmb-kalshi keep theirs.
- **L2 does not fit (measured 11-30):** at `L1,L2` (6,550 blocks, 79k tokens)
  the app passed 3.7 GB in 3 min and was OOM-killed inside the slice; a
  catalog pull takes another 2.6–3.2 GB. At `L1` (3,437 blocks, 25.6k tokens)
  it holds 1.2 GB. L2 on Polymarket needs a host with ~8 GB for cmb-poly alone.
- **Book integrity (fixed 11-30):** live agreement was ~41%. `best_bid_ask`
  messages arrive just before the `price_change` they describe (0.1% agreed on
  arrival) and each mismatch emptied the book until the venue's next `book`.
  Now: `best_bid_ask` is ignored; checks on an invalid book count as
  `book_unchecked`; a level better than the venue's reported best (5-share
  orders the venue no longer counts, 98% of what was left) is trimmed
  (`book_repaired`); a venue best we lack invalidates and the token is
  unsubscribed, then re-subscribed a second later for a fresh snapshot
  (`resnaps`). Measured 10:28 run: 99.755% agree, 99.999% agree or repaired,
  16 invalidations in 3.5 min, all recovered.
- **Memory (11-30):** the in-process new-listing pull (`CMB_POLY_NEW_MARKET_PULL=false`
  here), `MemoryHigh` throttling (it stalled the loop 20 min) and the 15-min
  incremental pull (3.2 GB peak) are all off; full pulls every 3 h only.
- **Recording volume:** ~2 GB/h gzipped at L1, so the 8 GB cap holds ~4 h.
- **Timers:** the Polymarket full pull runs at `01/3:37`, apart from Kalshi's.
- **Build:** `nice -n 19` with `-j1`. deploy.sh's `-j$(nproc)` would take both
  cores from pk-pmus.
- **Decision rule (fixed before the run):** buy the Dublin host only if a layer
  shows a positive `delayed` P&L over at least ~30 settled portfolios. Otherwise
  stop the Polymarket leg.
- **Stop:** `systemctl disable --now cmb-poly cmb-catalog-full@poly.timer cmb-catalog-incr@poly.timer`.

## Kalshi L2 and L3a (2026-11-30)

cmb-kalshi runs `CMB_LAYERS=L1,L2,L3a` with `CMB_KALSHI_FAIR_PRICE=coherent`.

- **Fair price (owner decision, paper only):** Kalshi settles cancelled games
  and ladders at a "fair price". Taken as "any payoff" it blocks every
  arbitrage in the block. `coherent` assumes Kalshi's fair prices are
  consistent across related markets, so the cancellation world is a mix of
  played outcomes and is left out. Only for blocks where every member settles
  at a fair price or says nothing; the block notes it and `catalog_build`
  records `kalshi_fair_price`. The live gate must decide whether to accept it.
  On the 11-30 catalog it removes the cancellation world from 1,436 of 4,692
  L3a blocks and from all L2 blocks.
- **L2 on Kalshi** (`build_l2_kalshi`): games grouped by event suffix across
  series. Soccer (90 min) GAME/SPREAD/TOTAL/TEAMTOTAL/BTTS on the goals grid;
  NFL, NCAAF, NBA, WNBA and NCAA basketball full-game GAME, SPREAD,
  TOTAL(PRECISE), TEAMTOTAL, TIE, WINMARGIN and BOTH on a home-margin × total
  grid cut at the markets' lines. NFL ties pay 0.5 per the rules; basketball
  has no tie states; NHL, periods and props are left out; winner-only games
  are skipped (L1 has them). 126 blocks on the 11-30 catalog (82 soccer, 44
  US; NFL/NBA hit the 48-member cap).
- **Two false L3a relations found and fixed (11-30), both hidden until the
  fair-price world was dropped:** (1) ladders keyed by event only, so a spread
  event's two teams formed one ladder; now keyed by the sub-title with numbers
  blanked. (2) `strike_type` is not reliable: "exactly N" buckets come as
  `less` with floor = cap, and 13 `less` markets read "above". A Kalshi ladder
  member now needs rule text that agrees (no bucket words, the direction word,
  not the opposite). That admits 42.6k of 49k greater/less markets.
- **Historical check** (`cmb_histcheck`, `tools/histcheck/fetch_kalshi_settled.py`):
  rebuilds blocks from settled Kalshi events and checks each outcome is a
  world. 11-30 (47k events, 916k markets): L2 931 blocks 0 violations; L3a
  20,549 blocks 0 violations; L1 43 of 17,446 are dead heats (payout split
  0.5/0.5, sum still 1: fine for the basket closed form, wrong for any LP use
  of L1 worlds). It cannot catch shapes with no settled sample (the Starship
  bucket), so read every L3a act by hand for the first days.
  Run with `systemd-run --pipe -p MemoryMax=1800M` per chunk.
- Rollback: `/etc/cmb-kalshi.env.bak-20261130` and the `*.prev` binaries.

## Known limits (2026-11-28)

- **L4 soccer finds nothing by construction.** Kalshi settles cancelled or
  abandoned games at a "fair price", which leaves no guaranteed cross-venue
  position. The layer runs and reports why. L4 crypto is rejected because the
  indices differ (Binance candles vs CF Benchmarks BRTI).
- **Polymarket team-name moneylines** (cricket and others) are excluded from L2.
