from pathlib import Path
import json

r=json.loads(Path('pilot.json').read_text())
mom,ma=r['momentum']['1'],r['crossover']['2']
def pct(x): return f'{x:.2%}'
def table(headers, rows):
    head=''.join(f'<th scope="col">{s}</th>' for s in headers)
    body=''.join('<tr><th scope="row">'+str(label)+'</th>'+''.join(f'<td>{v}</td>' for v in values)+'</tr>'
                 for label,*values in rows)
    return f'<div class="tablewrap"><table><thead><tr>{head}</tr></thead><tbody>{body}</tbody></table></div>'

def metrics(d):
    return [d['total'],f"{d['mean']:.2f}",f"{d['median']:g}",f"{d['min']}–{d['max']}",
            f"{d['met']}/{len(d['days'])}",pct(d['ret']),pct(-d['drawdown']),
            f"{d['gross_bps']:+.2f} bp",f"{d['net_bps']:+.2f} bp",pct(d['profitable'])]
rows=[['Momentum',*metrics(mom)],['ETF crossover',*metrics(ma)]]
headers=['Variant','Round trips','Avg. per day','Median per day','Daily range','Days with ≥10','Net return','Max drawdown','Gross per trade','Net per trade','Net win rate']
costs=table(['Cost scenario','Momentum net return','Crossover net return'],[
  ('Lower friction · 0.5 futures tick / 1 ETF bp',pct(r['momentum']['0.5']['ret']),pct(r['crossover']['1']['ret'])),
  ('Base · 1 futures tick / 2 ETF bp',pct(mom['ret']),pct(ma['ret'])),
  ('Higher friction · 2 futures ticks / 4 ETF bp',pct(r['momentum']['2']['ret']),pct(r['crossover']['4']['ret'])),
])
assert [d['date'] for d in mom['days']]==[d['date'] for d in ma['days']]
daily=table(['Session','Momentum trades','Momentum net return','Crossover trades','Crossover net return'],
            [(a['date'],a['trades'],pct(a['ret']),b['trades'],pct(b['ret'])) for a,b in zip(mom['days'],ma['days'])])

block=f'''<section id="intraday"><h2>Intraday pilot</h2><p class="muted">November 2–25, 2026 · 16 matched U.S. sessions</p>
<div class="sheet stack">
<p class="aside"><strong>Both variants exceeded 10 completed trades every tested day. Both lost money before and after costs.</strong> A completed trade counts one entry and its exit. Intraday position counts use this convention throughout.</p>
<div><h3>Base-case results</h3>{table(headers,rows)}<p class="muted" style="margin-top:8px">Per-trade P&amp;L in basis points is the arithmetic mean per round trip, relative to the trade’s own notional. Portfolio returns use fixed fractions of session-opening NAV and compound daily.</p></div>
<div><h3>Cost sensitivity</h3>{costs}<p class="muted" style="margin-top:8px">Costs are per side. All futures scenarios also include a modeled $2.50 per contract per side.</p></div>
<details><summary><strong>Daily trade counts and returns</strong></summary>{daily}</details>
<div class="methodgrid">
<article><h3>5-minute futures momentum</h3><p>At each 5-minute decision, compare the completed 30-minute return with one volatility unit. Estimate that unit from the root mean square of the last twelve 5-minute returns, scaled by √6. Trade in the direction of a qualifying move, with one active position per group and preference for the largest volatility-scaled move. Exit after 30 minutes, on a completed 5-minute close at least one volatility unit against entry, or at the last minute’s open. Each group uses 25% of session-opening NAV per position.</p><p>Futures groups cover ES, NQ, RTY and YM for equity indices, ZN and ZB for Treasuries, GC for gold, and CL for oil.</p></article>
<article><h3>1-minute ETF crossover</h3><p>Buy on a fresh crossing of the 10/50 simple moving-average gap above 2 bp. Exit when the gap falls to zero or below, or at the last minute’s open. Each active ETF uses 1/13 of session-opening NAV. Signals use the current session’s completed bars and positions start flat each day.</p><p>The ETF basket includes SPY, QQQ, DIA, IWM, XLK, XLF, XLE, XLV, XLI, XLP, XLU, GLD, and TLT.</p></article>
<article><h3>Execution and drawdown</h3><p>Yahoo Finance one-minute trade bars provide the signal inputs and next-bar opens. Spread and slippage are modeled through the cost scenarios. Quotes and actual execution are unverified. For isolated missing bars the model carries forward the last close for signals, skips entries on missing bars, and defers exits to the next available open. Maximum drawdown uses minute-level marked NAV with modeled liquidation costs.</p></article>
<article><h3>Coverage and sizing</h3><p>Yahoo rejected older minute requests under its 30-day limit. The pilot uses the 09:30–16:00 ET window on matched November sessions. November 5, 24 and 27 were excluded for blocks of missing bars. November 26 was a U.S. equity holiday. Futures use Yahoo’s front-contract series and fractional notional sizing. Contract rounding and broker margin are outside the pilot.</p><p>The January-to-November, quote-based backtest remains unverified. The results below cover the original slow strategies.</p></article>
</div>
</div></section>
'''
report=Path.home()/'Downloads'/'2026-strategy-backtests.html'
page=report.read_text()
assert 'id="intraday"' not in page
page=page.replace('<nav aria-label="Report sections">','<nav aria-label="Report sections"><a href="#intraday">Intraday pilot</a>',1)
page=page.replace('<section class="summary" aria-label="Headline results">','<section class="summary" aria-label="Original strategy results">',1)
page=page.replace('<main class="wrap">','<main class="wrap">\n'+block+'<h2 style="margin-bottom:14px">Original strategy results</h2>',1)
report.write_text(page)
