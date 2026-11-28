# Sports venues: what to monitor, and why

Checked 2026-11-28/29 from the Ashburn VM and the docs. Owner based in Rwanda. Accounts
available or openable: SX Bet, Polymarket (international), Matchbook, Smarkets.

## Verdict

| Role | Venues |
|---|---|
| **Legs we can trade** (in-game arbitrage, hedging) | SX Bet, Polymarket, Matchbook; Smarkets once its API-user status is approved |
| **Hedge for an SX maker fill** | Polymarket first (deep books, WebSocket, no NBA hold), Matchbook second (thin but tradable) |
| **Fair-value and cross-venue references** (read-only) | Kalshi, Polymarket US; Matchbook doubles as a reference |
| **Excluded** | Betfair (no account; app key needs a funded account), BETDAQ (brand bought by Matchbook in October 2026; service closed 21 October 2026; accounts did not transfer), US-only exchanges (KYC) |

All six venues in the table below are recorded by `sx-paper-venues` (port 8097). Smarkets
is built but stays off until a session exists. Its quotes are delayed without one, and
delayed quotes are useless in-game.

## Facts per venue

| Venue | Can the owner trade? | How we read it | Sports coverage we map | Fees in the model | In-play delay | Cancelled game |
|---|---|---|---|---|---|---|
| SX Bet | Yes | Public taker tape + `/markets/active`; book needs an API key | 1X2, ML (incl. OT), half-point spreads/totals | Per-account fee on profit (rate unknown, 0 in the model) | NBA 4 s, top-five soccer 6 s, default 8 s; pregame 0 | Void, refunded |
| Polymarket (intl) | Yes (live orders need a non-US host) | Public WebSocket, Gamma for markets | ML, 3-way soccer, spreads, totals | 0.05·p(1−p) taker | `secondsDelay`: NBA 0, soccer 1 s | 50-50 |
| Matchbook | Yes (account) | `GET /edge/rest/events?include-prices=true&minimum-liquidity=0`, **unauthenticated** (owner's choice) | Moneyline, Match Odds, full-game Handicap/Total (half lines) | 2% of net winnings, modelled as a profit fee | Not published | Void, refunded |
| Smarkets | Yes once API-user status is approved | `/v3/markets/{ids}/quotes/` with a session; **delayed** without | Winner (2/3-way), Handicap, Over/Under "including overtime" | 2% of net winnings, modelled as a profit fee | Per market (`bet_delay`) | Void, refunded |
| Kalshi | No (reference) | Public `/trade-api/v2/markets?series_ticker=` (WebSocket needs a signed key) | `KX<league>GAME/SPREAD/TOTAL` for NBA, NCAAMB, NFL, NCAAF, NHL, EPL, La Liga, Serie A, Bundesliga, Ligue 1, UCL, MLS | 0.07·p(1−p) | Unknown | Rule not parsed (counted as 0) |
| Polymarket US | No (US KYC; reference) | Public gateway `/v2/leagues/{l}/events`, `/v1/markets/{slug}/book?_=` (CDN-cached 30 s without the cache-buster) | Game winners only: NBA, CBB, NFL, CFB, NHL, EPL, La Liga, Serie A, Bundesliga, UCL, MLS | feeCoefficient (0.11)·p(1−p) | Unknown | 50-50 |

Measured from Ashburn: SX 117 ms, Matchbook 153 ms, Smarkets 146 ms, Kalshi 40 ms (REST
round trip). Depth seen: Polymarket US NBA moneyline about 380k shares at the bid;
Matchbook NCAA basketball $70–$212 at the top; Polymarket soccer totals in the thousands.

## Settlement rules: which pairs may be admitted

A cross-venue pair is only a guarantee if both legs settle on the same event. The mapper
enforces this; the detector then adds a **cancelled-game state**, in which each leg pays
its venue's rule.

| Question | Rule in the code |
|---|---|
| Overtime | Basketball/hockey/football lines must include OT on every venue. SX 226/342/28, Smarkets "(including overtime)" and Kalshi "Full Game" do. SX 52/3/2 and Smarkets "regular time" are not admitted |
| Soccer period | 90 minutes + stoppage on every venue: SX type 1, Kalshi GAME ("does not include extra time"), Polymarket 3-way, Matchbook Match Odds |
| First half and other periods | Excluded. Matchbook types "1st Half Total" as `total`, so it is filtered by market name |
| Pushes | Half-point lines only. Whole and quarter lines are dropped everywhere |
| Ties (football moneyline) | SX "12" voids on a tie; Matchbook/Polymarket US/Kalshi "X wins" pay nothing on a tie. They are different contracts and are never equated |
| Cancelled game | SX, Matchbook, Smarkets refund; Polymarket and Polymarket US resolve 50-50; Kalshi unknown (0). G includes this state, so a cheap SX leg against a Polymarket leg can fail even when every played score is covered |

## Matchbook fair use

Unauthenticated reads were the owner's choice (2026-11-29). Logged-in GETs would cost £100
per 1M. The recorder polls live events every 5 s and events starting within 3 h every 60 s,
in batches of 20 ids, and lists everything every 10 min. That is about 30–40 requests a
minute against a 700-a-minute events cap. The page shows the projected monthly volume.
If Matchbook blocks the IP, its rows go stale and the other venues keep running.

## What the monitor measures

- **Coverage:** how many games each pair of venues lists together.
- **Windows:** every set of legs (pairs, and soccer 1X2 triples, across or within venues)
  whose worst case, including a cancelled game, clears 0.5% of capital, from when it opens
  until it closes. Each is marked tradable only if every leg is on a venue we can trade.
  Windows above 10¢ a share are flagged as suspect (likely a stale or mismatched quote).
- **Hedge quality:** each SX taker fill scored as an SX maker hedged on every other venue
  that lists the same contract.

## Sources

- SX Bet docs: https://docs.sx.bet/llms.txt, betting delays, fees; `GET /metadata/obv3`
- Matchbook developer docs: https://developers.matchbook.com/docs/pricing.md, fair-usage-policy.md, reference/get-events.md
- Matchbook acquires the Betdaq brand: https://igamingbusiness.com/strategy/ma/matchbook-completes-acquisition-rival-exchange-betdaq/
- Smarkets trading API spec: https://api.smarkets.com/v0/control/openapi/?tags=trading_api
- Kalshi API: https://docs.kalshi.com/llms.txt
- Polymarket US API: https://docs.polymarket.us/llms.txt (sports, markets, rate limits)
- Polymarket fees and geoblock: https://docs.polymarket.com
