from collections import defaultdict
from datetime import datetime, date
from math import sqrt
from pathlib import Path
from statistics import mean, median
from zoneinfo import ZoneInfo
import json

ETFS = 'SPY QQQ DIA IWM XLK XLF XLE XLV XLI XLP XLU GLD TLT'.split()
# One simultaneous position per correlated group. Tick sizes and dollar multipliers use standard contracts.
FUTURES = {
    'ES=F': ('index', .25, 50), 'NQ=F': ('index', .25, 20),
    'RTY=F': ('index', .1, 50), 'YM=F': ('index', 1, 5),
    'ZN=F': ('rates', 1/64, 1000), 'ZB=F': ('rates', 1/32, 1000),
    'GC=F': ('gold', .1, 100), 'CL=F': ('oil', .01, 1000),
}
TZ = ZoneInfo('America/New_York')
DATES = [date(2026,11,i) for i in range(2,28) if date(2026,11,i).weekday()<5 and i not in {5,24,26,27}]
BARS = defaultdict(dict)
for symbol in [*ETFS, *FUTURES]:
    files = sorted(Path('.').glob(symbol+'-2026-11-*.json'))
    assert len(files) == 4, (symbol,len(files))
    for file in files:
        result = json.loads(file.read_text())['chart']['result'][0]
        q = result['indicators']['quote'][0]
        for ts,o,c in zip(result['timestamp'],q['open'],q['close'],strict=True):
            dt = datetime.fromtimestamp(ts,TZ)
            if dt.date() not in DATES or dt.second or o is None or c is None:
                continue
            i = dt.hour*60+dt.minute-570
            end = 210 if dt.day==27 else 390
            if 0<=i<end and o>0 and c>0:
                BARS[symbol,dt.date()][i]=(o,c)

def simulate(strategy, cost):
    universe = FUTURES if strategy=='momentum' else ETFS
    days, all_trades = [], []
    equity=peak=1.
    drawdown=0.
    for d in DATES:
        minutes=210 if d.day==27 else 390
        by_symbol = {s:BARS[s,d] for s in universe}
        closes={}
        for s,b in by_symbol.items():
            assert 0 in b and minutes-1 in b,(s,d)
            c=[]
            for i in range(minutes):
                c.append(b[i][1] if i in b else c[-1])
            closes[s]=c
        pending=set()
        position={}
        trades=[]
        realized=0.
        start_nav=equity
        sleeve=1/(4 if strategy=='momentum' else len(ETFS))
        ma_gap={}
        def fee(symbol, price):
            if strategy=='crossover':
                return price*cost/10_000
            _,tick,mult=FUTURES[symbol]
            return tick*cost+2.50/mult
        for i in range(minutes):
            assert all(v[0]<i for v in position.values())
            if strategy=='crossover' and i>=50:
                new_gap={s:mean(c[i-10:i])/mean(c[i-50:i])-1 for s,c in closes.items()}
            else:
                new_gap={}
            for s,(enter_i,entry,side,stop) in list(position.items()):
                end_of_day=i==minutes-1
                if strategy=='momentum':
                    exit_signal=i-enter_i>=30 or (i%5==0 and side*(closes[s][i-1]-entry)<=-stop)
                else:
                    exit_signal=new_gap[s]<=0
                if exit_signal or end_of_day: pending.add(s)
                if s not in pending or i not in by_symbol[s]: continue
                pending.remove(s)
                exit_price=by_symbol[s][i][0]
                assert enter_i<i
                gross=side*(exit_price-entry)/entry
                net=gross-(fee(s,entry)+fee(s,exit_price))/entry
                realized+=sleeve*net
                trades.append(dict(symbol=s,entry_minute=enter_i,exit_minute=i,side=side,net=net,gross=gross))
                del position[s]
            if strategy=='momentum' and 65<=i<=minutes-31 and i%5==0:
                occupied={FUTURES[s][0] for s in position}
                candidates=[]
                exited={v['symbol'] for v in trades if v['exit_minute']==i}
                for s,c in closes.items():
                    if FUTURES[s][0] in occupied or s in exited or i not in by_symbol[s]: continue
                    samples=[c[j-1]/c[j-6]-1 for j in range(i-55,i+1,5)]
                    sigma=sqrt(6*mean(r*r for r in samples))
                    move=c[i-1]/c[i-31]-1
                    if sigma>0 and abs(move)/sigma>=1:
                        candidates.append((abs(move)/sigma,s,1 if move>0 else -1,sigma))
                for _,s,side,sigma in sorted(candidates,reverse=True):
                    group=FUTURES[s][0]
                    if group in occupied: continue
                    entry=by_symbol[s][i][0]
                    position[s]=(i,entry,side,entry*sigma)
                    occupied.add(group)
            if strategy=='crossover' and ma_gap and i<minutes-1:
                for s,gap in new_gap.items():
                    if s not in position and i in by_symbol[s] and ma_gap[s]<=.0002<gap:
                        position[s]=(i,by_symbol[s][i][0],1,0)
            ma_gap=new_gap
            marked=realized
            for s,(_,entry,side,_) in position.items():
                price=closes[s][i]
                marked+=sleeve*(side*(price-entry)-fee(s,entry)-fee(s,price))/entry
            equity=start_nav*(1+marked)
            peak=max(peak,equity)
            drawdown=min(drawdown,equity/peak-1)
        assert not position
        days.append(dict(date=str(d),trades=len(trades),ret=realized,equity=equity))
        all_trades+=trades
    counts=[d['trades'] for d in days]
    return dict(days=days,total=len(all_trades),mean=mean(counts),median=median(counts),
                min=min(counts),max=max(counts),met=sum(v>=10 for v in counts),ret=equity-1,
                drawdown=drawdown,net_bps=10000*mean(t['net'] for t in all_trades),
                gross_bps=10000*mean(t['gross'] for t in all_trades),
                profitable=sum(t['net']>0 for t in all_trades)/len(all_trades))
out={s:{str(c):simulate(s,c) for c in costs} for s,costs in
     [('momentum',(.5,1,2)),('crossover',(1,2,4))]}
for s,runs in out.items():
    for c,r in runs.items(): print(s,c,{k:round(v,6) for k,v in r.items() if k!='days'})
Path('pilot.json').write_text(json.dumps(out))
