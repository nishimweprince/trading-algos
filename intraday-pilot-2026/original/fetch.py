from concurrent.futures import ThreadPoolExecutor
from datetime import datetime,timezone
from pathlib import Path
from urllib.request import urlopen,Request
from urllib.parse import urlencode,quote
import json
symbols='SPY QQQ DIA IWM XLK XLF XLE XLV XLI XLP XLU GLD TLT ES=F NQ=F RTY=F YM=F ZN=F ZB=F GC=F CL=F'.split()
def ts(s): return int(datetime.fromisoformat(s).replace(tzinfo=timezone.utc).timestamp())
def fetch(job):
 s,a,b=job
 f=Path(f'{s}-{a}.json')
 url='https://query1.finance.yahoo.com/v8/finance/chart/'+quote(s)+'?'+urlencode(dict(interval='1m',period1=ts(a),period2=ts(b)))
 for _ in range(3):
  try:
   with urlopen(Request(url,headers={'User-Agent':'Mozilla/5.0'}),timeout=10) as r: raw=r.read()
   res=json.loads(raw)['chart']['result'][0]
   f.write_bytes(raw)
   return s,a,len(res['timestamp'])
  except Exception as e: err=str(e)
 return s,a,err
windows=[('2026-11-02','2026-11-07'),('2026-11-09','2026-11-14'),('2026-11-16','2026-11-21'),('2026-11-23','2026-11-28')]
with ThreadPoolExecutor(max_workers=12) as pool:
 for result in pool.map(fetch,((s,a,b) for a,b in windows for s in symbols)): print(*result,flush=True)
