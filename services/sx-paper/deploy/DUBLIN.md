# sx-live on the Dublin host

`sxp-live` trades strategies B and C with real money. It must run where Polymarket accepts
orders: Ireland is fine (AWS eu-west-1). The US (Hetzner ASH) and France (Contabo) are not.
The M0 probe, `sxp-books` and `sxp-pregame` stay on Hetzner, untouched.

## 0. Deploy script

[`deploy-dublin.sh`](deploy-dublin.sh) runs sections 1, 2 and 5 below. Run it from the laptop,
on the branch you want to ship:

```bash
D=services/sx-paper/deploy/deploy-dublin.sh
$D HOST -i ~/.ssh/dublin.pem --env-file ~/sx-live.env --mode shadow   # first deploy: shadow
$D HOST -i ~/.ssh/dublin.pem --smoke --mode shadow                    # smoke test (SX + PM), then shadow
$D HOST -i ~/.ssh/dublin.pem --mode live                              # go live
$D HOST -i ~/.ssh/dublin.pem                                          # later updates: same mode
```

Each run:

- ships the committed HEAD as a git bundle, with dependencies pinned from `uv.lock`
- creates the `sxl` user and installs `git` and `uv` the first time
- checks that the `coincurve` signing backend is installed
- installs `/etc/sx-live.env` from `--env-file`, if given
- checks that the variables the mode needs are set (names only, never values)
- checks the Polymarket geoblock from the host (live refuses if blocked)
- restarts `sx-live` and prints the panel's health

`--smoke` stops the service first, which cancels its orders. If any smoke line fails, the
service stays stopped.

Use `-u root` on a root-login host. Otherwise the ssh user needs passwordless sudo. The
manual steps follow.

## 1. Host

Ubuntu 24.04 or AL2023, 2 vCPU, 4 GB of RAM, a 20 GB disk. Allow inbound SSH only. The
panel binds to 127.0.0.1.

```bash
# as root
useradd --system --create-home --home-dir /opt/sx-live sxl
curl -LsSf https://astral.sh/uv/install.sh | env UV_INSTALL_DIR=/usr/local/bin sh
```

## 2. Code (git bundle; the host does not need GitHub)

On the laptop:

```bash
git bundle create /tmp/sx-live.bundle feat/sx-live
scp /tmp/sx-live.bundle root@DUBLIN:/opt/sx-live/
```

On the host:

```bash
cd /opt/sx-live && git clone -b feat/sx-live sx-live.bundle repo
uv venv --python 3.12 venv
VIRTUAL_ENV=/opt/sx-live/venv uv pip install ./repo/services/sx-paper
chown -R sxl:sxl /opt/sx-live
```

To update later, copy a new bundle, run `git -C repo pull ../sx-live.bundle feat/sx-live`,
repeat the `uv pip install`, and restart the unit.

## 3. Secrets: `/etc/sx-live.env` (root:root, 600)

```
SX_API_KEY=...              # SX key of the trading account (sx.bet, account page, API)
SX_PRIVATE_KEY=0x...        # the account's EOA key; it signs orders and owns the deployed proxy
PM_PRIVATE_KEY=0x...        # Polymarket signer
PM_FUNDER=0x...             # the wallet address on your Polymarket profile (holds the pUSD)
SX_LIVE_UI_TOKEN=...        # long random string; the panel's Kill and Arm buttons ask for it
SXL_MODE=shadow             # shadow first; change it to live to trade
```

```bash
chmod 600 /etc/sx-live.env
```

The wallet type (EOA, proxy, Safe or Deposit Wallet) is derived from `PM_FUNDER` by
`polymarket-client`, so `PM_SIG_TYPE` is no longer needed. If it is set and disagrees, the
start-up check prints a warning and the derived type wins.

These keys move money. Never commit them or paste them into a chat.

## 4. Smoke tests (step 10 of the plan; no position is taken)

```bash
set -a; . /etc/sx-live.env; set +a
/opt/sx-live/venv/bin/sxp-live-smoke
```

Every line must say `OK`:

- **SX:** the metadata reads chain 4162, `makerPayoutFee` is 0, and the account stream is up.
- **SX order:** a $5 postOnly order at 5% is posted, its orderId equals our EIP-712 digest, and
  it appears in REST and on the stream. Cancelling it by id lands it in `cancelled`.
- **SX heartbeat:** when the heartbeat lapses, SX cancels the second order.
- **Polymarket:** the host is not geoblocked (Ireland's website-only flag is accepted), API
  creds are derived, the wallet type is shown, the pUSD balance is above 0, trading
  approvals are in place, and a FAK buy of $1 at a max price of 1¢ on an outcome priced
  30–70% is answered "no match" (it cannot fill). The line before it shows the hedge's sign
  time with a warm market cache.
- If approvals are missing, run `sxp-live-smoke --pm-only --pm-approve` once. It calls
  `setup_trading_approvals()`: a gasless relayer transaction for proxy and deposit wallets
  (an EOA pays gas in POL). Live refuses to start with no approvals at all.

If `orderId == digest` is False but the order was accepted, signing still works (SX verified
the signature). Note it and continue. If the post fails with a signature error, stop.

## 5. Shadow, then live

```bash
cp /opt/sx-live/repo/services/sx-paper/deploy/sx-live.service /etc/systemd/system/
systemctl daemon-reload && systemctl enable --now sx-live
ssh -L 8093:127.0.0.1:8093 root@DUBLIN      # then open http://localhost:8093
```

1. Run shadow for at least 1 h while games are on (in-play from about 00Z for US games and
   from 12Z to 22Z for European soccer). On the panel, check:
   - quotes appear and track Polymarket
   - "Edge now" stays at or above 1¢ for B
   - cancels happen when Polymarket moves
   - simulated fills hedge
   - the caps stop posting at their limits
   - loop lag stays below 50 ms, and Polymarket lag p99 stays below about 500 ms
2. Go live: set `SXL_MODE=live` in `/etc/sx-live.env` and run `systemctl restart sx-live`. Watch
   the first 10 fills by hand. Each B fill should show `hedged`, with a hedge price close to
   the ask at fill.
3. **Kill:** use the panel button, or run `systemctl stop sx-live`. Either way, every order is
   cancelled. A kill persists across restarts in `/var/lib/sx-live/KILL` until you press Arm.

## 6. Presets and caps

Pick a preset with `--preset` on the deploy script, which writes `SXL_ARGS=--preset NAME` into
`/etc/sx-live.env`. You can also set it on the command line. Explicit flags (`--cap-order 7`
and so on) override the preset.

| Setting | `standard` ($100 account) | `micro` ($15 on each venue) |
|---|---|---|
| Strategies | B + C | **B only** |
| Open capital (worst case: resting orders, unsettled fills, hedge cost) | $100 | $25 |
| Per SX order | $10 | $5, also the minimum (`--min-stake`) |
| Per event | $25 | $10 |
| B unhedged | $10 | $5 |
| C liability | $40 | $0 (C off) |
| Daily loss stop (kill) | −$20 | −$5 |
| Highest q quoted by B (`--b-max-q`) | 0.98 | 0.65 |

Both presets also apply these rules:

- **Cash sizing.** Live, each new order fits the free USDC polled from both venues every 15 s,
  minus what was spent since the last poll. Every resting order counts as fully filled. A
  resting B order also reserves its whole Polymarket hedge (shares × worst hedge price). If
  the balances are unknown or more than 2 min old, nothing is posted. In shadow, `micro`
  simulates $15 on each venue.
- **Hedgeable size.** B never posts an order whose full fill would be below Polymarket's
  5-share or $1 minimum.
- **SX minimum.** SX's own minimum is read from `/metadata/obv3` at start. It is currently $1:
  the docs page said $5, but mainnet metadata says 1,000,000 base units.

With `micro` at q ≈ 0.5, a filled $5 order ties up about $5 on SX and $5 on Polymarket until
the game settles. That allows about two B positions at a time. Expect cents per fill, on the
order of $0.15–0.20 at the pilots' +1.5¢/sh. Treat it as a live test of the system, not a
source of income.

## 7. Funding

- **SX:** USDC on SX Rollup (chain 4162), in the proxy wallet.
- **Polymarket:** pUSD (Polymarket V2 collateral, 1:1 with USDC) on Polygon, in the
  `PM_FUNDER` wallet. Deposits through the website arrive as pUSD; raw USDC.e sent to the
  wallet must be wrapped first, which the bot never does by itself.

B needs both sides: a filled $10 SX order needs up to about $10 of Polymarket hedge. Keep at
least $40 on each venue. Capital stays locked until the games settle, so with $100 the
trader stops posting after roughly 4–5 filled B orders or 4 C orders, until settlement frees
the capital.
