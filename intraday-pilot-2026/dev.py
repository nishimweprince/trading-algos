from engine import *
from collections import defaultdict
b1,fixes=load_1m([*ETFS,*FUTURES],fix_prints=True)
print('print fixes:',[(s,d,f'{570+i:}',round(c,2),round(n,2)) for s,d,i,c,n in fixes])
b1raw,_=load_1m([*ETFS,*FUTURES])
F=list(FUTURES)
agg=aggregate(b1raw)
y5=load_5m(F,lambda d:d in NOV)
print('1m pilot   ',fmt(run_mom(b1raw,NOV,Mom())))
print('agg 5m     ',fmt(run_mom(agg,NOV,Mom(step=5))))
print('yahoo 5m   ',fmt(run_mom(y5,NOV,Mom(step=5))))
print('cross fixed',fmt(run_cross(b1,NOV,Cross())))
def brk(trades,key,label):
    g=defaultdict(list)
    for t in trades: g[key(t)].append(t)
    print(' ',label)
    for k in sorted(g):
        v=g[k]; print(f'    {str(k):10} n={len(v):4} gross {1e4*mean(t["gross"] for t in v):+6.2f} net {1e4*mean(t["net"] for t in v):+6.2f}')
m=run_mom(b1raw,NOV,Mom())
T=m['trades']
brk(T,lambda t:t['symbol'],'momentum by symbol')
brk(T,lambda t:f"{(570+t['entry_minute'])//60:02}h",'momentum by entry hour ET')
brk(T,lambda t:t['reason'],'momentum by exit')
brk(T,lambda t:min(int(t['z']*2)/2,3),'momentum by |z| bucket')
brk(T,lambda t:t['side'],'momentum by side')
c=run_cross(b1,NOV,Cross())
C=c['trades']
brk(C,lambda t:t['symbol'],'crossover by symbol')
brk(C,lambda t:f"{(570+t['entry_minute'])//60:02}h",'crossover by entry hour')
brk(C,lambda t:min((t['exit_minute']-t['entry_minute'])//5*5,30),'crossover by hold minutes')
# day concentration
for name,r in (('mom',m),('cross',c)):
    rs=sorted(d['ret'] for d in r['days']); print(name,'daily rets bp',[round(x*1e4) for x in rs])
