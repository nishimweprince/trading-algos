"""Live panel for sxp-live (127.0.0.1:8093). Same design family as the probe page (CSS reused).

Data: GET api/state every 2 s. Controls: POST api/kill and api/arm with header X-Token =
SX_LIVE_UI_TOKEN (the controls stay disabled when the variable is unset).
"""

from ..probe.ui import PAGE as _PROBE

STYLE = _PROBE.split("<style>", 1)[1].split("</style>", 1)[0]

PAGE = (
    r"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="color-scheme" content="light dark">
<title>SX live · B + C</title>
<link rel="stylesheet" href="https://fonts.googleapis.com/css2?family=DM+Sans:wght@400;500;600;700&amp;display=swap">
<style>"""
    + STYLE
    + r"""
.strip { display:flex; gap:10px; align-items:center; flex-wrap:wrap; margin-top:12px; }
.badge { padding:3px 10px; border-radius:999px; font-weight:650; font-size:12px; background:var(--surface); }
.badge.live { background:var(--pos); color:var(--bg); }
.badge.killed { background:var(--neg); color:var(--bg); }
.badge.shadow { background:var(--muted); color:var(--bg); }
button { font:inherit; font-weight:650; border:0; border-radius:8px; padding:7px 14px; cursor:pointer; }
button.kill { background:var(--neg); color:#fff; }
button.arm { background:var(--surface); color:var(--text); }
button:disabled { opacity:.4; cursor:not-allowed; }
.bar { height:6px; background:var(--surface); border-radius:3px; margin-top:4px; overflow:hidden; width:120px; }
.bar > i { display:block; height:100%; background:var(--text); }
.bar > i.hot { background:var(--neg); }
.caps { display:flex; gap:18px; flex-wrap:wrap; margin-top:12px; }
.caps div { font-size:12px; }
input { font:inherit; padding:6px 8px; border-radius:8px; border:1px solid var(--surface); background:var(--bg); color:var(--text); width:160px; }
</style>
</head>
<body>
<header>
  <h1>SX Bet live · B in-play hedged + C pregame</h1>
  <p class="muted">Live money. Live P&amp;L never counts toward the M0 / C gates (PLAN §2.7).</p>
  <div class="strip">
    <span id="mode" class="badge">…</span>
    <span id="health" class="badge">…</span>
    <span id="preset" class="badge">…</span>
    <span id="kill" class="muted"></span>
    <span style="flex:1"></span>
    <input id="tok" type="password" placeholder="control token">
    <button class="kill" id="bkill">Kill · cancel all</button>
    <button class="arm" id="barm">Arm</button>
  </div>
  <div class="err" id="err"></div>
</header>
<main>
  <section>
    <div class="summaries">
      <div class="summary"><h2>Strategy B · in-play, hedged</h2><dl id="sb"></dl></div>
      <div class="summary"><h2>Strategy C · pregame, unhedged</h2><dl id="sc"></dl></div>
    </div>
  </section>
  <section><h2>Risk</h2><div class="caps" id="caps"></div></section>
  <section><h2>Balances and feeds</h2><dl id="feeds"></dl></section>
  <section><h2>Reaction time</h2>
    <p class="muted">From detection to the request leaving this process (network excluded). Round trips are under Balances and feeds.</p>
    <table id="e2e"></table></section>
  <section><h2>Open orders</h2><table id="orders"></table></section>
  <section><h2>Positions by event</h2><table id="events"></table></section>
  <section><h2>Fills</h2><table id="fills"></table></section>
  <section><h2>Log</h2><table id="log"></table></section>
</main>
<script>
const $ = id => document.getElementById(id);
const f2 = x => x == null ? "–" : Number(x).toFixed(2);
const usd = x => x == null ? "–" : (x < 0 ? "−$" : "$") + Math.abs(x).toFixed(2);
const cents = x => x == null ? "–" : (x >= 0 ? "+" : "−") + Math.abs(x).toFixed(2) + "¢";
const sgn = x => x == null || x === 0 ? "" : (x > 0 ? "pos" : "neg");
const ago = s => s == null ? "–" : s < 60 ? s.toFixed(0) + " s" : s < 3600 ? (s/60).toFixed(0) + " min" : (s/3600).toFixed(1) + " h";
const hhmm = t => new Date(t * 1000).toISOString().slice(11, 19);
const esc = s => String(s ?? "").replace(/[&<>"]/g, c => ({"&":"&amp;","<":"&lt;",">":"&gt;",'"':"&quot;"}[c]));
function pairs(el, rows) {
  el.innerHTML = rows.map(([k, v, c]) => `<div><dt>${esc(k)}</dt><dd class="${c || ""}">${v}</dd></div>`).join("");
}
function table(el, head, rows) {
  el.innerHTML = `<thead><tr>${head.map(h => `<th>${h}</th>`).join("")}</tr></thead><tbody>` +
    (rows.length ? rows.map(r => `<tr>${r.map((c, i) => `<td data-label="${head[i]}" class="${i === 0 ? "lead" : ""} ${c && c.c || ""}">${c && c.v !== undefined ? c.v : esc(c)}</td>`).join("")}</tr>`).join("")
      : `<tr><td class="muted" colspan="${head.length}">none</td></tr>`) + "</tbody>";
}
async function control(path) {
  const r = await fetch(path, {method: "POST", headers: {"X-Token": $("tok").value}});
  const j = await r.json().catch(() => ({}));
  $("err").textContent = r.ok ? "" : (j.error || r.status);
  refresh();
}
$("bkill").onclick = () => { if (confirm("Kill: cancel every order and stop quoting?")) control("api/kill"); };
$("barm").onclick = () => { if (confirm("Arm: resume quoting with real money?")) control("api/arm"); };
$("tok").value = localStorage.getItem("sxlive-tok") || "";
$("tok").onchange = () => localStorage.setItem("sxlive-tok", $("tok").value);

function render(s) {
  const m = $("mode");
  m.textContent = s.killed ? "KILLED" : s.mode.toUpperCase();
  m.className = "badge " + (s.killed ? "killed" : s.mode === "live" ? "live" : "shadow");
  const h = $("health");
  h.textContent = s.healthy ? "quoting" : "paused: " + s.health;
  h.className = "badge" + (s.healthy ? "" : " killed");
  $("kill").textContent = s.killed ? s.kill_reason : "";
  $("preset").textContent = `preset ${s.preset} · ${s.strategies} · B q ≤ ${s.b_max_q}`;
  const S = s.summary, E = s.exposure, C = s.caps, F = s.feeds, L = s.latency, B = s.balances || {};
  pairs($("sb"), [
    ["Fills", S.b_fills], ["Fully hedged", S.b_hedged],
    ["Mean locked edge", cents(S.b_edge_mean_c), sgn(S.b_edge_mean_c)],
    ["Locked P&L", usd(S.b_locked), sgn(S.b_locked)],
    ["Unhedged risk", usd(E.unhedged), E.unhedged > 0 ? "neg" : ""],
  ]);
  pairs($("sc"), [
    ["Fills", S.c_fills], ["CLV mean (n)", cents(S.c_clv_mean_c) + ` (${S.c_clv_n})`, sgn(S.c_clv_mean_c)],
    ["Liability", usd(E.c_liability)],
  ]);
  const bar = (name, used, cap) => {
    const p = cap > 0 ? Math.min(100, 100 * used / cap) : 0;
    return `<div>${name}<br><b>${usd(used)}</b> / ${usd(cap)}<div class="bar"><i class="${p > 85 ? "hot" : ""}" style="width:${p}%"></i></div></div>`;
  };
  $("caps").innerHTML = bar("Open capital", E.total, C.total) + bar("Largest event", E.max_event, C.per_event) +
    bar("B unhedged", E.unhedged, C.unhedged) + bar("C liability", E.c_liability, C.c_liability) +
    `<div>Day P&amp;L<br><b class="${sgn(E.day_pnl)}">${usd(E.day_pnl)}</b> / stop −$${C.day_loss}</div>` +
    `<div>Per order<br><b>${usd(C.per_order)}</b></div>` +
    `<div>SX cash room<br><b class="${(s.cash.sx_room ?? 1) < 5 ? "neg" : ""}">${s.cash.sx_room == null ? "∞" : usd(s.cash.sx_room)}</b><br><span class="muted">${esc(s.cash.source)}</span></div>` +
    `<div>PM cash room<br><b class="${(s.cash.pm_room ?? 1) < 5 ? "neg" : ""}">${s.cash.pm_room == null ? "∞" : usd(s.cash.pm_room)}</b></div>` +
    `<div>Marked total<br><b class="${sgn(S.mark_total)}">${usd(S.mark_total)}</b></div>`;
  pairs($("feeds"), [
    ["SX available", usd(B.sx_available)], ["SX escrowed", usd(B.sx_escrowed)], ["PM USDC", usd(B.pm_usdc)],
    ["Mapped outcomes", F.catalog_rows], ["PM books", `${F.pm_books}/${F.pm_tokens}`],
    ["PM lag p50/p99", `${F.pm_lag_p50 ?? "–"} / ${F.pm_lag_p99 ?? "–"} ms`],
    ["SX events", F.sx_events, F.sx_connected ? "" : "neg"],
    ["Account stream", F.account == null ? "shadow" : F.account ? "up" : "DOWN", F.account === false ? "neg" : ""],
    ["Heartbeat age", ago(F.hb_age_s)], ["Loop lag", F.loop_lag_ms + " ms"],
    ["Post p50/p99", `${L.post_p50 ?? "–"} / ${L.post_p99 ?? "–"} ms`],
    ["Cancel p50/p99", `${L.cancel_p50 ?? "–"} / ${L.cancel_p99 ?? "–"} ms`],
    ["Hedge p50/p99", `${L.hedge_p50 ?? "–"} / ${L.hedge_p99 ?? "–"} ms`],
  ]);
  const E2E = [
    ["move_to_cancel", "Book move → SX cancel sent"],
    ["move_to_new_post", "Book move → new SX quote sent"],
    ["move_to_replace_post", "Book move → replacement quote sent (includes cancel round trip)"],
    ["fill_to_hedge", "SX fill received → Polymarket hedge sent"],
    ["fill_stream_lag", "SX fill created → received (clock skew applies)"],
  ];
  const ms = x => x == null ? "–" : x < 1 ? (x * 1000).toFixed(0) + " µs" : x.toFixed(1) + " ms";
  table($("e2e"), ["Path", "p50", "p99", "Samples"],
    E2E.map(([k, name]) => { const v = (s.e2e || {})[k] || {}; return [name, ms(v.p50), ms(v.p99), v.n ?? 0]; }));
  table($("orders"), ["Outcome", "Strat", "League", "q", "Stake", "Left", "Edge now", "Age"],
    s.orders.map(o => [o.label + " · " + o.teams, o.strat, o.league, o.q.toFixed(4), usd(o.stake), usd(o.remaining),
      {v: o.edge == null ? "–" : cents(100 * o.edge), c: sgn(o.edge)}, ago(o.age_s) + (o.cancel_pending ? " (cancelling)" : "")]));
  table($("events"), ["Event", "League", "Fills", "Capital", "Marked"],
    s.events.map(e => [e.event, e.league, e.fills, usd(e.capital), {v: usd(e.mark), c: sgn(e.mark)}]));
  table($("fills"), ["Outcome", "Time", "Strat", "q", "Shares", "Stake", "Hedge", "Locked / CLV", "Marked", "State"],
    s.fills.map(p => [p.label + " · " + p.league, hhmm(p.ts), p.strat, p.q.toFixed(4), f2(p.shares), usd(p.stake),
      p.strat === "B" ? `${f2(p.hedged)} @ ${p.hedge_avg == null ? "–" : p.hedge_avg.toFixed(4)}` : "–",
      p.strat === "B" ? {v: usd(p.locked), c: sgn(p.locked)} : {v: p.clv == null ? "pending" : cents(100 * p.clv), c: sgn(p.clv)},
      {v: p.settled ? usd(p.settle_pnl) + " settled" : usd(p.mark), c: sgn(p.settled ? p.settle_pnl : p.mark)},
      {v: esc(p.state + (p.status !== "MATCHED" ? " · " + p.status : "")), c: ["unhedged", "partial"].includes(p.state) ? "neg" : ""}]));
  table($("log"), ["Message", "Time", "Kind"], s.log.map(l => [l.msg, hhmm(l.ts), l.kind]));
}
async function refresh() {
  try {
    const r = await fetch("api/state", {cache: "no-store"});
    render(await r.json());
  } catch (e) { $("err").textContent = "state: " + e; }
}
refresh(); setInterval(refresh, 2000);
</script>
</body>
</html>
"""
)
