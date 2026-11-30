"""Parameterised re-implementation of the frozen intraday pilot (pilot.py) with a trade ledger.

Momentum runs on a bar grid of K minutes (K=1 reproduces pilot.py; K=5 runs on 5-minute bars).
Crossover runs on 1-minute bars only.
"""
from collections import defaultdict
from dataclasses import dataclass, field, replace
from datetime import datetime, date
from math import sqrt
from pathlib import Path
from statistics import mean, median
from zoneinfo import ZoneInfo
import json

ROOT = Path(__file__).parent
TZ = ZoneInfo('America/New_York')
ETFS = 'SPY QQQ DIA IWM XLK XLF XLE XLV XLI XLP XLU GLD TLT'.split()
FUTURES = {
    'ES=F': ('index', .25, 50), 'NQ=F': ('index', .25, 20),
    'RTY=F': ('index', .1, 50), 'YM=F': ('index', 1, 5),
    'ZN=F': ('rates', 1/64, 1000), 'ZB=F': ('rates', 1/32, 1000),
    'GC=F': ('gold', .1, 100), 'CL=F': ('oil', .01, 1000),
}
NOV = [date(2026, 11, i) for i in range(2, 28)
       if date(2026, 11, i).weekday() < 5 and i not in {5, 24, 26, 27}]


def _bars_from(result, keep, step):
    q = result['indicators']['quote'][0]
    out = defaultdict(dict)
    for ts, o, h, l, c in zip(result['timestamp'], q['open'], q['high'], q['low'], q['close'], strict=True):
        dt = datetime.fromtimestamp(ts, TZ)
        if dt.second or o is None or c is None or not keep(dt.date()):
            continue
        m = dt.hour * 60 + dt.minute - 570
        if 0 <= m < 390 and m % step == 0 and o > 0 and c > 0:
            out[dt.date()][m // step] = (o, h, l, c)
    return out


def load_1m(symbols, dates=NOV, fix_prints=False):
    """pilot.py loader. fix_prints replaces an isolated outlier close (>=30 bp away from both
    the bar's own open and the next bar's open, which agree within 10 bp) with the next open."""
    bars, fixes = {}, []
    for s in symbols:
        merged = defaultdict(dict)
        for f in sorted((ROOT / 'data' / 'intra').glob(s + '-2026-11-*.json')):
            for d, b in _bars_from(json.loads(f.read_text())['chart']['result'][0], lambda d: d in dates, 1).items():
                merged[d].update(b)
        for d in dates:
            b = merged[d]
            if fix_prints:
                for i in sorted(b):
                    if i + 1 in b:
                        o, h, l, c = b[i]
                        nxt = b[i + 1][0]
                        if abs(c / o - 1) > .003 and abs(c / nxt - 1) > .003 and abs(nxt / o - 1) < .001:
                            fixes.append((s, str(d), i, c, nxt))
                            b[i] = (o, max(o, nxt), min(o, nxt), nxt)
            bars[s, d] = {i: (v[0], v[3]) for i, v in b.items()}
    return bars, fixes


def load_5m(symbols, keep):
    bars = {}
    for s in symbols:
        for d, b in _bars_from(json.loads((ROOT / 'data' / 'data5' / f'{s}.json').read_text())['chart']['result'][0], keep, 5).items():
            bars[s, d] = {i: (v[0], v[3]) for i, v in b.items()}
    return bars


def aggregate(bars1, step=5):
    """1-minute (open, close) -> step-minute bars: first open, last close in the bucket."""
    out = {}
    for k, b in bars1.items():
        agg = {}
        for i in sorted(b):
            j = i // step
            agg[j] = (agg[j][0], b[i][1]) if j in agg else b[i]
        out[k] = agg
    return out


def sessions(bars, symbols, n):
    """Dates on which every symbol has its opening and final bar (the pilot's inclusion rule)."""
    ds = sorted({d for (_, d) in bars})
    return [d for d in ds if all(0 in bars.get((s, d), {}) and n - 1 in bars.get((s, d), {}) for s in symbols)]


@dataclass(frozen=True)
class Mom:
    step: int = 1            # minutes per bar
    look: int = 30           # trailing-move window, minutes
    nvol: int = 12           # number of 5-minute returns in the volatility estimate
    z: float = 1.0           # entry threshold in vol units
    hold: int = 30           # time exit, minutes
    stop: float = 1.0        # stop distance in entry-time vol units (None = no stop)
    side: int = 1            # +1 momentum, -1 fade
    first: int = 65          # first eligible decision minute
    last_gap: int = 30       # minimum minutes left before the final exit
    size: float = .25        # fraction of session-opening NAV per position
    ticks: float = 1.0       # adverse ticks per side
    universe: tuple = tuple(FUTURES)
    zmax: float = 1e9        # skip entries above this |z|


@dataclass(frozen=True)
class Cross:
    fast: int = 10
    slow: int = 50
    enter: float = .0002
    exit: float = 0.
    bps: float = 2.          # cost per side
    step: int = 1            # minutes per bar; fast/slow/min_hold/max_hold/start are in minutes
    end: int = 390           # last entry must be before this minute
    side: int = 1            # +1 long on up-cross (frozen), -1 short on up-cross
    min_hold: int = 1        # minutes before the gap exit may fire
    max_hold: int = 10**6
    start: int = 0           # earliest entry minute
    universe: tuple = tuple(ETFS)
    size: float = None       # default 1/len(universe)
    cost_map: dict = field(default=None, hash=False, compare=False)


def _closes(b, n):
    c = []
    for i in range(n):
        c.append(b[i][1] if i in b else c[-1])
    return c


def _summary(days, trades):
    counts = [d['trades'] for d in days]
    nav = 1.
    for d in days:
        nav *= 1 + d['ret']
    n = len(trades) or 1
    return dict(sessions=len(days), total=len(trades), mean=mean(counts), median=median(counts),
                min=min(counts), max=max(counts), met=sum(v >= 10 for v in counts), ret=nav - 1,
                gross_bps=1e4 * sum(t['gross'] for t in trades) / n,
                net_bps=1e4 * sum(t['net'] for t in trades) / n,
                win=sum(t['net'] > 0 for t in trades) / n)


def run_mom(bars, dates, p: Mom):
    K = p.step
    n = 390 // K
    look, hold = p.look // K, p.hold // K
    per5 = 5 // K
    days, ledger = [], []
    equity, peak, dd = 1., 1., 0.
    for d in dates:
        bs = {s: bars[s, d] for s in p.universe}
        cl = {s: _closes(b, n) for s, b in bs.items()}
        pos, pending, trades, realized, start = {}, set(), [], 0., equity

        def fee(s, px):
            _, tick, mult = FUTURES[s]
            return tick * p.ticks + 2.5 / mult

        for i in range(n):
            minute = i * K
            for s, (ei, entry, side, stopd, z) in list(pos.items()):
                last = i == n - 1
                reason = None
                if i - ei >= hold:
                    reason = 'time'
                elif p.stop is not None and minute % 5 == 0 and side * (cl[s][i - 1] - entry) <= -stopd:
                    reason = 'stop'
                elif last:
                    reason = 'eod'
                if reason:
                    pending.add((s, reason)) if not any(x[0] == s for x in pending) else None
                pr = next((x for x in pending if x[0] == s), None)
                if pr is None or i not in bs[s]:
                    continue
                pending.discard(pr)
                px = bs[s][i][0]
                g = side * (px - entry) / entry
                net = g - (fee(s, entry) + fee(s, px)) / entry
                realized += p.size * net
                t = dict(date=str(d), symbol=s, entry_minute=ei * K, exit_minute=minute, side=side,
                         entry=entry, exit=px, gross=g, net=net, reason=pr[1], z=z)
                trades.append(t)
                del pos[s]
            if p.first <= minute <= 390 - K - p.last_gap and minute % 5 == 0:
                occupied = {FUTURES[s][0] for s in pos}
                exited = {t['symbol'] for t in trades if t['exit_minute'] == minute}
                cands = []
                for s, c in cl.items():
                    if FUTURES[s][0] in occupied or s in exited or i not in bs[s]:
                        continue
                    samples = [c[j - 1] / c[j - 1 - per5] - 1 for j in range(i - (p.nvol - 1) * per5, i + 1, per5)]
                    sigma = sqrt(6 * mean(r * r for r in samples)) * sqrt(p.look / 30)
                    move = c[i - 1] / c[i - 1 - look] - 1
                    if sigma > 0 and p.z <= abs(move) / sigma < p.zmax:
                        cands.append((abs(move) / sigma, s, (1 if move > 0 else -1) * p.side, sigma))
                for zz, s, side, sigma in sorted(cands, reverse=True):
                    if FUTURES[s][0] in occupied:
                        continue
                    e = bs[s][i][0]
                    pos[s] = (i, e, side, e * sigma * (p.stop or 0), zz)
                    occupied.add(FUTURES[s][0])
            marked = realized + sum(p.size * (side * (cl[s][i] - e) - fee(s, e) - fee(s, cl[s][i])) / e
                                    for s, (_, e, side, _, _) in pos.items())
            equity = start * (1 + marked)
            peak = max(peak, equity)
            dd = min(dd, equity / peak - 1)
        assert not pos, (d, pos)
        days.append(dict(date=str(d), trades=len(trades), ret=realized))
        ledger += trades
    return dict(**_summary(days, ledger), drawdown=dd, days=days, trades=ledger)


def run_cross(bars, dates, p: Cross, filt=None):
    """filt(symbol, date, minute, closes) -> bool optionally gates entries."""
    size = p.size or 1 / len(p.universe)
    K = p.step
    n = 390 // K
    fast, slow = p.fast // K, p.slow // K
    days, ledger = [], []
    equity, peak, dd = 1., 1., 0.
    for d in dates:
        bs = {s: bars[s, d] for s in p.universe}
        cl = {s: _closes(b, n) for s, b in bs.items()}
        pos, pending, trades, realized, start, prev = {}, set(), [], 0., equity, {}

        def fee(s, px):
            return px * (p.cost_map[s] if p.cost_map else p.bps) / 1e4

        for i in range(n):
            m = i * K
            gap = ({s: mean(c[i - fast:i]) / mean(c[i - slow:i]) - 1 for s, c in cl.items()}
                   if i >= slow else {})
            for s, (ei, entry, side) in list(pos.items()):
                held = (i - ei) * K
                if (held >= p.min_hold and gap[s] <= p.exit) or held >= p.max_hold or i == n - 1:
                    pending.add(s)
                if s not in pending or i not in bs[s]:
                    continue
                pending.remove(s)
                px = bs[s][i][0]
                g = side * (px - entry) / entry
                net = g - (fee(s, entry) + fee(s, px)) / entry
                realized += size * net
                trades.append(dict(date=str(d), symbol=s, entry_minute=ei * K, exit_minute=m, side=side,
                                   entry=entry, exit=px, gross=g, net=net))
                del pos[s]
            if prev and p.start <= m < min(p.end, 390 - K):
                for s, gg in gap.items():
                    if s not in pos and i in bs[s] and prev[s] <= p.enter < gg and (filt is None or filt(s, d, i, cl[s])):
                        pos[s] = (i, bs[s][i][0], p.side)
            prev = gap
            marked = realized + sum(size * (side * (cl[s][i] - e) - fee(s, e) - fee(s, cl[s][i])) / e
                                    for s, (_, e, side) in pos.items())
            equity = start * (1 + marked)
            peak = max(peak, equity)
            dd = min(dd, equity / peak - 1)
        assert not pos
        days.append(dict(date=str(d), trades=len(trades), ret=realized))
        ledger += trades
    return dict(**_summary(days, ledger), drawdown=dd, days=days, trades=ledger)


def fmt(r):
    return (f"n={r['total']:4} /day {r['mean']:5.1f} (min {r['min']:2}) ≥10 {r['met']}/{r['sessions']} "
            f"ret {r['ret']:+7.2%} dd {r['drawdown']:6.2%} gross {r['gross_bps']:+6.2f} net {r['net_bps']:+6.2f} bp win {r['win']:.0%}")


if __name__ == '__main__':
    b1, _ = load_1m([*ETFS, *FUTURES])
    for t in (.5, 1, 2):
        print('mom', t, fmt(run_mom(b1, NOV, Mom(ticks=t))))
    for c in (1, 2, 4):
        print('cross', c, fmt(run_cross(b1, NOV, Cross(bps=c))))
