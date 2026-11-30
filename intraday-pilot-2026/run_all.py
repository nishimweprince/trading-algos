import random, json
from engine import *
F=list(FUTURES)
HOLD=lambda d: date(2026,9,21)<=d<=date(2026,10,30)
y5=load_5m([*ETFS,*F],lambda d: HOLD(d) or d in NOV)
b1,_=load_1m([*ETFS,*F],fix_prints=True)
agg=aggregate(b1)          # November dev on 5-minute bars built from the cached 1-minute pilot data
hold_f=[d for d in sessions(y5,F,78) if HOLD(d)]
hold_e=[d for d in sessions(y5,ETFS,78) if HOLD(d)]
allhold=sorted({d for (_,d) in y5 if HOLD(d) and d.weekday()<5})
print('holdout weekdays',len(allhold),'futures sessions',len(hold_f),'ETF sessions',len(hold_e),
      'excluded',[str(d) for d in allhold if d not in hold_f or d not in hold_e])
MV={'M0 frozen':Mom(step=5),'M1 no stop':Mom(step=5,stop=None),'M2 fade':Mom(step=5,side=-1),
    'M3 z1.5 hold60':Mom(step=5,z=1.5,hold=60),'M4 ex-rates':Mom(step=5,universe=('ES=F','NQ=F','RTY=F','YM=F','GC=F','CL=F'))}
CV={'C0 frozen':Cross(step=5),'C1 fade':Cross(step=5,side=-1),'C2 before noon':Cross(step=5,end=150),'C3 20/100':Cross(step=5,fast=20,slow=100)}
def boot(r,n=10000,seed=7):
    rng=random.Random(seed); by={}
    for t in r['trades']: by.setdefault(t['date'],[]).append(t['net'])
    ds=[d['date'] for d in r['days']]; out=[]
    for _ in range(n):
        s=c=0
        for d in rng.choices(ds,k=len(ds)):
            v=by.get(d,[]); s+=sum(v); c+=len(v)
        out.append(1e4*s/max(c,1))
    out.sort(); return out[int(n*.05/9)], out[n//2]
res={}
for name,p in [*MV.items(),*CV.items()]:
    run=run_mom if name[0]=='M' else run_cross
    hd=hold_f if name[0]=='M' else hold_e
    dev=run(agg,NOV,p); ho=run(y5,hd,p)
    lo,_=boot(ho)
    met=ho['met']/ho['sessions']
    ok=ho['net_bps']>0 and lo>0 and met>=.9
    print(f'{name:16} DEV  {fmt(dev)}')
    print(f'{"":16} HOLD {fmt(ho)} | LB {lo:+.2f} bp | {"PASS" if ok else "fail"}')
    res[name]=dict(dev={k:v for k,v in dev.items() if k!='trades'},hold={k:v for k,v in ho.items() if k!='trades'},lb=lo,ok=ok,
                   cost={c:run(y5,hd,replace(p,**({'ticks':c} if name[0]=='M' else {'bps':c})))['net_bps'] for c in ((.5,2) if name[0]=='M' else (.5,1,4))})
    print(f'{"":16} holdout net bp by cost',{k:round(v,2) for k,v in res[name]['cost'].items()})
json.dump(res,open(Path(__file__).parent/'results'/'holdout.json','w'),default=str)
