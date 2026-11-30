import calendar
import json
import math
import statistics
from collections import defaultdict
from datetime import date, datetime
from pathlib import Path
from zoneinfo import ZoneInfo

MA = 'SPY QQQ DIA'.split()
MOM = 'SPY QQQ IEF TLT GLD USO UUP FXE'.split()
CASH = 'SGOV'
START, END = date(2026, 1, 2), date(2026, 11, 27)
symbols = sorted(set(MA + MOM + [CASH]))
prices = {}
for symbol in symbols:
    chart, = json.loads(Path(f'{symbol}.json').read_text())['chart']['result']
    q, = chart['indicators']['quote']
    a, = chart['indicators']['adjclose']
    tz = ZoneInfo(chart['meta']['exchangeTimezoneName'])
    bars = {}
    for ts, o, c, ac in zip(chart['timestamp'], q['open'], q['close'], a['adjclose'], strict=True):
        day = datetime.fromtimestamp(ts, tz).date()
        if day <= END and all(v is not None and v > 0 for v in (o, c, ac)):
            bars[day] = (o * ac / c, ac)
    prices[symbol] = bars
    print(symbol, len(bars), min(bars), max(bars), round(bars[END][1], 2))

days = sorted(set.intersection(*(set(bars) for bars in prices.values())))
start_i = days.index(START)
for ticker in symbols:
    assert set(days[start_i-252:]) <= prices[ticker].keys()
    assert {d for d in prices[ticker] if days[start_i-252] <= d <= END} == {d for d in prices['SPY'] if days[start_i-252] <= d <= END}
assert sum(d >= START for d in days) == 228, sum(d >= START for d in days)
close = {t: [prices[t][d][1] for d in days] for t in symbols}
variances = {}
decay = 60 / 61
for t in MOM:
    series = close[t]
    variance = statistics.mean((series[i] / series[i-1] - 1)**2 for i in range(1, 21))
    lagged = [math.nan]*21
    for i in range(21, len(days)):
        variance = decay * variance + (1-decay) * (series[i] / series[i-1] - 1)**2
        lagged.append(variance)
    variances[t] = lagged

def weights(kind, tickers, i):
    if kind in ('hold', 'balanced'):
        return {t: (2/3 if kind == 'balanced' else 1)/len(tickers) for t in tickers}
    if kind == 'ma':
        return {t: (1/len(tickers) if statistics.mean(close[t][i-10:i]) > statistics.mean(close[t][i-50:i]) else 0) for t in tickers}
    s = days[i-1]
    yr = s.year-1
    prior = date(yr, s.month, min(s.day, calendar.monthrange(yr, s.month)[1]))
    j = max(k for k, d in enumerate(days[:i]) if d <= prior)
    cash_return = close[CASH][i-1]/close[CASH][j]
    raw = {t: math.copysign(1, close[t][i-1]/close[t][j] - cash_return) / math.sqrt(variances[t][i-1]) for t in tickers}
    if kind == 'invVol':
        raw = {t: abs(w) for t,w in raw.items()}
    gross = sum(map(abs, raw.values()))
    return {t: w/gross for t,w in raw.items()}

def simulate(kind, tickers, bps=5, borrow=0.01):
    holdings = dict.fromkeys(tickers, 0.)
    cash = 1.
    last_target = None
    equity, exposure, short_exposure = {}, [], []
    turnover, costs, borrow_costs, rebalances, flips = 0., 0., 0., 0, 0
    active = defaultdict(int)
    orders = defaultdict(int)
    for i in range(start_i, len(days)):
        d, prev = days[i], days[i-1]
        for period in (0, 1):
            short = -sum(min(v, 0.) for v in holdings.values())
            # Idle capital earns SGOV total return. Short sale proceeds stay segregated.
            cash_open, cash_close = prices[CASH][d]
            cash_ratio = cash_open / prices[CASH][prev][1] if period == 0 else cash_close / cash_open
            cash += (max(cash-short, 0.) * (cash_ratio-1)) if i != start_i or period == 1 else 0.
            if period == 0 and i != start_i:
                fee = short * borrow * (d-prev).days / 365
                cash -= fee
                borrow_costs += fee
            for t in tickers:
                o, c = prices[t][d]
                holdings[t] *= o / prices[t][prev][1] if period == 0 else c / o
            if period == 1:
                break
            target = weights(kind, tickers, i) if (kind == 'ma' or i == start_i or (kind in ('mom', 'invVol') and d.month != prev.month)) else None
            if target is not None and (kind != 'ma' or target != last_target):
                nav = cash + sum(holdings.values())
                rate = bps * 1e-4
                after = nav
                for _ in range(8):
                    traded = sum(abs(w * after - holdings[t]) for t, w in target.items())
                    after = nav - rate * traded
                assert abs(after - (nav - rate * traded)) < 1e-12
                for t,w in target.items():
                    old,new = holdings[t],w*after
                    if abs(new-old)>1e-12:
                        orders['net'] += 1
                        orders['initial' if i == start_i else 'later'] += 1
                        orders['reverse'] += old*new<0
                        orders['entries'] += new!=0 and (old==0 or old*new<0)
                        orders['exits'] += old!=0 and (new==0 or old*new<0)
                holdings = {t: w * after for t,w in target.items()}
                cash = after - sum(holdings.values())
                turnover += traded/nav
                costs += rate * traded
                rebalances += 1
                if last_target is not None:
                    flips += sum((w > 0) != (last_target[t] > 0) for t,w in target.items())
                last_target = target
            nav = cash + sum(holdings.values())
            exposure.append(sum(map(abs, holdings.values()))/nav)
            short_exposure.append(-sum(min(v, 0) for v in holdings.values())/nav)
            for t, value in holdings.items():
                active[t] += value > 0
        equity[d.isoformat()] = cash + sum(holdings.values())
    navs = [1.] + list(equity.values())
    returns = [b/a-1 for a,b in zip(navs, navs[1:])]
    peak = 1.
    max_dd, trough = 0., None
    for day,value in equity.items():
        peak = max(peak, value)
        if value/peak-1 < max_dd:
            max_dd, trough = value/peak-1, day
    return dict(equity=equity, ret=navs[-1]-1, dd=max_dd, trough=trough, vol=statistics.stdev(returns)*math.sqrt(252),
                turnover=turnover, trading_cost=costs, borrow_cost=borrow_costs, avg_gross=statistics.mean(exposure),
                avg_short=statistics.mean(short_exposure), rebalances=rebalances, flips=flips, active=dict(active), orders=dict(orders))

runs = {}
for label,kind,tickers in [('ma','ma',MA),('maHold','hold',MA),('mom','mom',MOM),('momHold','hold',MOM),('cash','hold',[CASH]),('maMixed','balanced',MA),('momInv','invVol',MOM)]:
    runs[label] = simulate(kind,tickers)
for cost in (0, 15, 30):
    for kind,tickers in [('mom',MOM),('ma',MA)]:
        runs[f'{kind}{cost}'] = simulate(kind,tickers,cost, 0.03 if cost == 30 else 0.01)
for t in MA:
    for kind in ('ma','hold'):
        runs[f'{t}{kind}'] = simulate(kind,[t])
for label,r in runs.items():
    print(label, json.dumps({k: round(v,5) if isinstance(v,float) else v for k,v in r.items() if k!='equity'}))
for m in range(1,12):
    i = next(i for i,d in enumerate(days) if d.year == 2026 and d.month==m)
    print(m, {t:round(w,3) for t,w in weights('mom', MOM,i).items()})

