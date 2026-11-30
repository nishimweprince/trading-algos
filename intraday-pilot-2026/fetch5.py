import json,sys,time,urllib.request
from urllib.parse import quote
from pathlib import Path
out=Path(sys.argv[1])
for s in 'SPY QQQ DIA IWM XLK XLF XLE XLV XLI XLP XLU GLD TLT ES=F NQ=F RTY=F YM=F ZN=F ZB=F GC=F CL=F'.split():
    u=f'https://query1.finance.yahoo.com/v8/finance/chart/{quote(s)}?interval=5m&range=60d'
    raw=urllib.request.urlopen(urllib.request.Request(u,headers={'User-Agent':'Mozilla/5.0'}),timeout=20).read()
    n=len(json.loads(raw)['chart']['result'][0]['timestamp'])
    (out/f'{s}.json').write_bytes(raw); print(s,n,flush=True); time.sleep(.3)
