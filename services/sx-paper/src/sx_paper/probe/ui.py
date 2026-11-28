"""Status page for the probe recorder (served by live.py; data from /api/status)."""

PAGE = r"""<!doctype html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>sx-paper · M0 probe</title>
<style>
:root{--bg:#f7f7f5;--card:#fff;--ink:#1d1d1b;--mute:#6b6b66;--line:#e4e4df;--ok:#1f7a4d;--bad:#b3261e;--warn:#a15c00;--bar:#2f5d8a}
@media (prefers-color-scheme:dark){:root{--bg:#141413;--card:#1e1e1c;--ink:#ecebe6;--mute:#9a9992;--line:#33332f;--ok:#57c08a;--bad:#f2867d;--warn:#e0a345;--bar:#7aa7d6}}
*{box-sizing:border-box}body{margin:0;background:var(--bg);color:var(--ink);font:14px/1.45 ui-sans-serif,system-ui,-apple-system,Segoe UI,sans-serif}
main{max-width:1180px;margin:0 auto;padding:20px}
h1{font-size:18px;margin:0 0 2px}h2{font-size:14px;margin:22px 0 8px;text-transform:uppercase;letter-spacing:.04em;color:var(--mute)}
.sub{color:var(--mute);font-size:12.5px}
.grid{display:grid;gap:10px;grid-template-columns:repeat(auto-fill,minmax(170px,1fr))}
.card{background:var(--card);border:1px solid var(--line);border-radius:8px;padding:10px 12px}
.k{color:var(--mute);font-size:12px}.v{font-size:18px;font-variant-numeric:tabular-nums;margin-top:2px}
.ok{color:var(--ok)}.bad{color:var(--bad)}.warn{color:var(--warn)}
.gate{display:grid;gap:10px;grid-template-columns:repeat(auto-fill,minmax(250px,1fr))}
.meter{height:6px;background:var(--line);border-radius:3px;margin-top:8px;overflow:hidden}.meter>i{display:block;height:100%;background:var(--bar)}
table{width:100%;border-collapse:collapse;background:var(--card);border:1px solid var(--line);border-radius:8px;overflow:hidden;font-variant-numeric:tabular-nums}
th,td{padding:6px 9px;border-bottom:1px solid var(--line);text-align:right;white-space:nowrap}th{font-weight:600;color:var(--mute);font-size:12px;background:var(--card)}
td:first-child,th:first-child,td.l,th.l{text-align:left}tr:last-child td{border-bottom:0}
.scroll{overflow-x:auto}.verdict{font-weight:700}
footer{color:var(--mute);font-size:12px;margin-top:18px}
</style></head><body><main>
<h1>sx-paper · maker-vs-taker probe (M0)</h1>
<div class="sub" id="sub">loading…</div>

<h2>Pre-registered gate</h2>
<div class="gate" id="gate"></div>

<h2>Feed health</h2>
<div class="grid" id="health"></div>

<h2>Maker (rest on SX, hedge on Polymarket), by phase and class</h2>
<div class="scroll"><table id="groups"></table></div>

<h2>Recent scored SX fills (scored 61 s after the fill)</h2>
<div class="scroll"><table id="recent"></table></div>

<footer id="foot"></footer>
</main>
<script>
const $=id=>document.getElementById(id);
const f=(x,d=2)=>x==null||Number.isNaN(x)?'–':Number(x).toFixed(d);
const c=(x,d=2)=>x==null?'–':(x>=0?'+':'')+(100*x).toFixed(d);
const age=s=>s==null?'–':s<90?s.toFixed(0)+' s':s<5400?(s/60).toFixed(0)+' min':(s/3600).toFixed(1)+' h';
const dur=s=>s<3600?(s/60).toFixed(0)+' min':s<172800?(s/3600).toFixed(1)+' h':(s/86400).toFixed(1)+' d';
function card(k,v,cls=''){return `<div class="card"><div class="k">${k}</div><div class="v ${cls}">${v}</div></div>`}
function meter(k,have,need,txt,ok){const p=Math.max(0,Math.min(100,need?100*have/need:0));
 return `<div class="card"><div class="k">${k}</div><div class="v ${ok?'ok':''}">${txt}</div><div class="meter"><i style="width:${p}%"></i></div></div>`}
async function tick(){
 let s; try{s=await (await fetch('/api/status',{cache:'no-store'})).json()}catch(e){$('sub').innerHTML='<span class="bad">status unreachable</span>';return}
 const h=s.health,g=s.gate,p=s.params;
 $('sub').textContent=`running ${dur(s.now-s.started)} · build ${s.build} · react ${p.react_ms} ms · θ ${(100*p.theta).toFixed(1)}¢ · SX maker fee ${(100*p.sx_maker_fee).toFixed(0)}% · capture ${(100*p.capture).toFixed(0)}%`;
 $('gate').innerHTML=
  meter('Quote-up fills',g.quote_up,g.need_fills,`${g.quote_up} / ${g.need_fills}`,g.quote_up>=g.need_fills)+
  meter('Distinct SX events',g.events,g.need_events,`${g.events} / ${g.need_events}`,g.events>=g.need_events)+
  meter('Mean realized edge',Math.max(0,g.mean_c||0),g.need_mean_c,`${f(g.mean_c)}¢ / ≥ ${f(g.need_mean_c)}¢`,g.mean_c>=g.need_mean_c)+
  meter('t-stat',Math.max(0,g.t||0),g.need_t,`${f(g.t,1)} / ≥ ${f(g.need_t,1)}`,g.t>=g.need_t)+
  `<div class="card"><div class="k">Verdict (needs a 7-day run)</div><div class="v verdict ${g.pass?'ok':'warn'}">${g.pass?'PASS so far':'not yet'}</div></div>`;
 const fresh=(a,lim)=>a==null?'bad':a<lim?'ok':'bad';
 $('health').innerHTML=
  card('SX tape poll',age(h.sx_poll_age_s)+' ago',fresh(h.sx_poll_age_s,15))+
  card('Polymarket msg',age(h.pm_msg_age_s)+' ago',fresh(h.pm_msg_age_s,15))+
  card('PM shards up',`${h.shards_up} / ${h.shards}`,h.shards_up===h.shards?'ok':'warn')+
  card('PM books / tokens',`${h.books} / ${h.tokens}`)+
  card('SX markets mapped',h.sx_markets_mapped)+
  card('Catalog refreshed',age(h.catalog_age_s)+' ago',fresh(h.catalog_age_s,1800))+
  card('SX bets seen / mapped',`${s.counts.bets} / ${s.counts.mapped}`)+
  card('Scored / no book / pending',`${s.counts.scored} / ${s.counts.no_book} / ${s.counts.pending}`)+
  card('Tape lag pre / live',`${f(h.tape_lag_pre_s,1)} / ${f(h.tape_lag_live_s,1)} s`)+
  card('PM reconnects',s.stats.pm_reconnects,s.stats.pm_reconnects>20?'warn':'')+
  card('SX poll errors',s.stats.sx_errors,s.stats.sx_errors>20?'warn':'')+
  card('Disk free',f(h.disk_free_gb,1)+' GB',h.disk_free_gb<10?'bad':'');
 $('groups').innerHTML='<tr><th class="l">Phase</th><th class="l">Class</th><th>Fills</th><th>Quote up</th><th>Realized ¢/sh</th><th>t</th><th>&lt;0</th><th>Depth ok</th><th>Events</th><th>Profit @capture</th><th>Taker ≥θ</th></tr>'+
  s.groups.map(r=>`<tr><td class="l">${r.phase}</td><td class="l">${r.class}</td><td>${r.fills}</td><td>${r.quote_up}</td><td class="${r.mean_c==null?'':r.mean_c>=0?'ok':'bad'}">${f(r.mean_c)}</td><td>${f(r.t,1)}</td><td>${r.neg_share==null?'–':(100*r.neg_share).toFixed(0)+'%'}</td><td>${r.depth_ok==null?'–':(100*r.depth_ok).toFixed(0)+'%'}</td><td>${r.events}</td><td>$${f(r.profit)}</td><td>${r.taker_hits} / ${r.taker_n}</td></tr>`).join('')||'<tr><td class="l">no scored fills yet</td></tr>';
 $('recent').innerHTML='<tr><th class="l">Fill (UTC)</th><th class="l">League</th><th class="l">Outcome</th><th class="l">Phase</th><th>Stake $</th><th>SX t</th><th>PM ask before</th><th>PM ask hedge</th><th>Edge before ¢</th><th>Realized ¢</th><th class="l">Quote</th><th>Markout 30 s ¢</th></tr>'+
  s.recent.map(r=>`<tr><td class="l">${new Date(r.T*1000).toISOString().slice(11,19)}</td><td class="l">${r.league}</td><td class="l">${r.label}</td><td class="l">${r.live?'in-play':'pregame'}</td><td>${f(r.stake,0)}</td><td>${f(r.t,3)}</td><td>${f(r.ask_before,3)}</td><td>${f(r.ask_hedge,3)}</td><td>${c(r.edge_before)}</td><td class="${r.quote_ok?(r.edge_real>=0?'ok':'bad'):''}">${c(r.edge_real)}</td><td class="l">${r.quote_ok?'up':'cancelled'}</td><td>${c(r.mark30)}</td></tr>`).join('');
 $('foot').textContent=`run dir ${s.run_dir} · refreshed ${new Date().toISOString().slice(11,19)} UTC · offline report: sxp-probe-report <run dir>`;
}
tick();setInterval(tick,5000);
</script></body></html>
"""
