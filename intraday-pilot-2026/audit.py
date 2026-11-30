import json
from pathlib import Path
from datetime import datetime, date
from zoneinfo import ZoneInfo
from collections import defaultdict
TZ=ZoneInfo('America/New_York')
syms='SPY QQQ DIA IWM XLK XLF XLE XLV XLI XLP XLU GLD TLT ES=F NQ=F RTY=F YM=F ZN=F ZB=F GC=F CL=F'.split()
for s in syms:
    rows=[]
    for f in sorted(Path('.').glob(s+'-2026-11-*.json')):
        r=json.loads(f.read_text())['chart']['result'][0]; q=r['indicators']['quote'][0]
        for ts,o,h,l,c,v in zip(r['timestamp'],q['open'],q['high'],q['low'],q['close'],q['volume']):
            dt=datetime.fromtimestamp(ts,TZ)
            if o is None: continue
            m=dt.hour*60+dt.minute-570
            if 0<=m<390 and dt.weekday()<5: rows.append((dt,o,h,l,c,v))
    rows.sort()
    eqprev=sum(1 for a,b in zip(rows,rows[1:]) if a[0].date()==b[0].date() and b[1]==a[4])
    zerov=sum(1 for r in rows if not r[5])
    flat=sum(1 for r in rows if r[1]==r[2]==r[3]==r[4])
    days=defaultdict(int)
    for r in rows: days[r[0].date()]+=1
    short={str(d)[5:]:n for d,n in days.items() if n<380 and d.day not in (26,27)}
    jumps=sorted(((abs(b[1]/a[4]-1),str(b[0])[5:16]) for a,b in zip(rows,rows[1:]) if a[0].date()==b[0].date()),reverse=True)[:2]
    print(f"{s:6} bars={len(rows):5} open==prevclose={eqprev/len(rows):.0%} zeroVol={zerov/len(rows):.0%} flatOHLC={flat/len(rows):.0%} short={short} topjump={[(round(j*1e4,1),t) for j,t in jumps]}")
