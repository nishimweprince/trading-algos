"""Live panel for sxp-live (127.0.0.1:8093), in the paper page's design (probe/ui.py).

The CSS and the JS helpers (pairs, table, tone, formatters) are taken from the probe page as
is, so the two pages read as one family; only weights are lowered (no bold) and the controls
are plain text buttons.

Data: GET api/state every 2 s. Controls: POST api/kill and api/arm with header X-Token =
SX_LIVE_UI_TOKEN (the server refuses them when the variable is unset).
"""

import re

from ..probe.ui import PAGE as _PROBE

# No bold on this page: headings at 500, everything else at 400.
STYLE = re.sub(
    r"font-weight:\s*[6-9]\d\d",
    "font-weight:500",
    _PROBE.split("<style>", 1)[1].split("</style>", 1)[0],
)
# el, num, usd, cents, pct, fx, utc, utcShort, age, pairs, tone, ok, table
HELPERS = _PROBE.split('"use strict";', 1)[1].split("function chart(", 1)[0]

PAGE = (
    r"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="color-scheme" content="light dark">
<title>SX Bet · Polymarket maker hedge · Live</title>
<link rel="stylesheet" href="https://fonts.googleapis.com/css2?family=DM+Sans:wght@400;500&amp;display=swap">
<style>"""
    + STYLE
    + r"""
dd { font-weight:400; }
th, .tip b, td.lead { font-weight:400; }
.controls { display:flex; gap:14px; align-items:center; flex-wrap:wrap; margin-top:10px; font-size:12px; }
.controls input { font:inherit; padding:2px 0; border:0; border-bottom:1px solid var(--surface);
  background:transparent; color:var(--text); width:150px; outline:none; }
.controls input:focus { border-bottom-color:var(--muted); }
.controls button { font:inherit; border:0; background:none; padding:0; cursor:pointer; color:var(--muted); }
.controls button:hover { color:var(--text); }
.controls button.kill { color:var(--neg); }
.controls button:disabled { opacity:.4; cursor:not-allowed; }
@media (min-width:761px) { td:not(.lead) { white-space:nowrap; } }
</style>
</head>
<body>
<header>
  <h1 id="title">SX Bet · Polymarket maker hedge · Live</h1>
  <p class="muted" id="sub">Loading…</p>
  <p class="err" id="err"></p>
  <div class="controls">
    <input id="tok" type="password" placeholder="Control token" aria-label="Control token">
    <button class="kill" id="bkill">Kill and cancel all</button>
    <button id="barm">Arm</button>
  </div>
</header>
<main>
  <div class="summaries">
    <section class="summary"><h2>Results</h2><p class="muted" id="results-note"></p><dl id="results"></dl></section>
    <section class="summary"><h2>Risk</h2><p class="muted" id="risk-note"></p><dl id="risk"></dl></section>
    <section class="summary"><h2>Strategy B · in-play, hedged</h2><p class="muted" id="b-note"></p><dl id="sb"></dl></section>
    <section class="summary"><h2>Strategy C · pregame, unhedged</h2><p class="muted" id="c-note"></p><dl id="sc"></dl></section>
    <section class="summary"><h2>Cash</h2><p class="muted" id="cash-note"></p><dl id="cash"></dl></section>
    <section class="summary"><h2>Feeds</h2><p class="muted" id="feeds-note"></p><dl id="feeds"></dl></section>
  </div>
  <section><h2>Cumulative P&amp;L</h2><p class="muted" id="chart-note"></p><div class="chart" id="chart"></div></section>
  <section><h2>Open orders</h2><p class="muted">Edge now is what the hedge would lock if the order filled at this instant.</p><div id="orders"></div></section>
  <section><h2>Fills</h2><div id="fills"></div></section>
  <section><h2>Positions by event</h2><div id="events"></div></section>
  <section><h2>Reaction time</h2><p class="muted">From detection to the request leaving this process; the network is excluded. Round trips below include it.</p><div id="e2e"></div>
    <h3>Round trips</h3><div id="rtt"></div></section>
  <section><h2>Log</h2><div id="log"></div></section>
</main>
<script>
"use strict";
"""
    + HELPERS
    + r"""
const ms = (x) => num(x) ? (x < 1 ? (x * 1000).toFixed(0) + " µs" : x.toFixed(1) + " ms") : "—";
const dur = (s) => { const d = Math.floor(s / 86400), h = Math.floor(s % 86400 / 3600), m = Math.floor(s % 3600 / 60);
  return d ? `${d}d ${h}h` : h ? `${h}h ${m}m` : `${m}m`; };
const dollars = (x) => num(x) ? Math.abs(x).toFixed(2) + " USD" : "—";
const used = (u, cap) => num(u) && num(cap) ? `${u.toFixed(2)} / ${cap.toFixed(2)}` : "—";
const hot = (u, cap) => cap > 0 && u / cap > 0.85 ? "bad" : "";

async function control(path) {
  const r = await fetch(path, { method: "POST", headers: { "X-Token": $("tok").value } });
  const j = await r.json().catch(() => ({}));
  $("err").textContent = r.ok ? "" : "Refused: " + (j.error || r.status);
  refresh();
}
$("bkill").onclick = () => { if (confirm("Kill: cancel every order and stop quoting?")) control("api/kill"); };
$("barm").onclick = () => { if (confirm("Arm: resume quoting with real money?")) control("api/arm"); };
$("tok").value = localStorage.getItem("sxlive-tok") || "";
$("tok").onchange = () => localStorage.setItem("sxlive-tok", $("tok").value);

// Per fill: settled P&L once settled, else the locked edge (B) or the mark (C).
const fillValue = (p) => p.settled ? (p.settle_pnl || 0) : p.strat === "B" ? (p.locked || 0) : (p.mark || 0);

function chart(fills) {
  const box = $("chart");
  box.replaceChildren();
  const pts = fills.slice().sort((a, b) => a.ts - b.ts);
  if (pts.length < 2) {
    $("chart-note").textContent = pts.length ? "One fill so far." : "No fills yet.";
    return;
  }
  let run = 0;
  const series = pts.map((p) => [p.ts * 1000, (run += fillValue(p))]);
  $("chart-note").textContent = `${series.length} fills. Settled P&L once a game settles, before that the locked edge for B and the mark for C. Hover for values.`;
  const W = box.clientWidth || 900, H = 200, L = 64, R = 4, T = 8, B = 24;
  const xs = series.map((p) => p[0]), ys = series.map((p) => p[1]);
  const x0 = xs[0], x1 = xs[xs.length - 1];
  let y0 = Math.min(0, ...ys), y1 = Math.max(0, ...ys);
  if (y1 - y0 < 0.2) { y1 += 0.1; y0 -= 0.1; }
  const pad = (y1 - y0) * 0.08; y0 -= pad; y1 += pad;
  const X = (t) => L + (W - L - R) * ((t - x0) / (x1 - x0 || 1));
  const Y = (v) => T + (H - T - B) * (1 - (v - y0) / (y1 - y0));
  const NS = "http://www.w3.org/2000/svg";
  const mk = (tag, a) => { const e = document.createElementNS(NS, tag); for (const k in a) e.setAttribute(k, a[k]); return e; };
  const svg = mk("svg", { viewBox: `0 0 ${W} ${H}`, role: "img", "aria-label": `Cumulative P&L, now ${usd(ys[ys.length - 1])}` });
  const raw = (y1 - y0) / 4, p10 = Math.pow(10, Math.floor(Math.log10(raw))), f = raw / p10;
  const step = (f < 1.5 ? 1 : f < 3 ? 2 : f < 7 ? 5 : 10) * p10;
  for (let v = Math.ceil(y0 / step) * step; v <= y1; v += step) {
    const zero = Math.abs(v) < step / 1e6;
    svg.appendChild(mk("line", { x1: L, x2: W - R, y1: Y(v), y2: Y(v), stroke: zero ? "var(--muted)" : "var(--surface)", "stroke-width": 1 }));
    const t = mk("text", { x: L - 8, y: Y(v) + 4, "text-anchor": "end" }); t.textContent = usd(v).replace(" USD", ""); svg.appendChild(t);
  }
  const nt = W < 600 ? 1 : 4;
  for (let k = 0; k <= nt; k++) {
    const t = x0 + (x1 - x0) * k / nt;
    const lab = mk("text", { x: X(t), y: H - 4, "text-anchor": k === 0 ? "start" : k === nt ? "end" : "middle" });
    lab.textContent = utcShort(t); svg.appendChild(lab);
  }
  let d = "";
  series.forEach((q, k) => { d += (k ? "L" : "M") + X(q[0]).toFixed(1) + " " + Y(q[1]).toFixed(1); });
  svg.appendChild(mk("path", { d, fill: "none", stroke: ys[ys.length - 1] >= 0 ? "var(--pos)" : "var(--neg)", "stroke-width": 2, "stroke-linejoin": "round", "stroke-linecap": "round" }));
  const hair = mk("line", { y1: T, y2: H - B, stroke: "var(--muted)", "stroke-width": 1, visibility: "hidden" });
  const dot = mk("circle", { r: 4, fill: "var(--text)", stroke: "var(--bg)", "stroke-width": 2, visibility: "hidden" });
  const hit = mk("rect", { x: L, y: 0, width: W - L - R, height: H - B, fill: "transparent" });
  svg.append(hair, dot, hit);
  const tip = el("div", null, "tip");
  box.append(svg, tip);
  hit.addEventListener("pointermove", (e) => {
    const r = svg.getBoundingClientRect(), sx = (e.clientX - r.left) * W / r.width;
    const t = x0 + (sx - L) / (W - L - R) * (x1 - x0);
    let lo = 0, hi = xs.length - 1;
    while (hi - lo > 1) { const m = (lo + hi) >> 1; if (xs[m] < t) lo = m; else hi = m; }
    const k = Math.abs(xs[lo] - t) < Math.abs(xs[hi] - t) ? lo : hi;
    const px = X(xs[k]), py = Y(ys[k]);
    hair.setAttribute("x1", px); hair.setAttribute("x2", px); hair.setAttribute("visibility", "visible");
    dot.setAttribute("cx", px); dot.setAttribute("cy", py); dot.setAttribute("visibility", "visible");
    tip.replaceChildren(el("span", usd(ys[k]), ys[k] > 0 ? "pos" : ys[k] < 0 ? "neg" : ""), el("span", ` · fill ${k + 1} · ${utc(xs[k])} UTC`));
    tip.style.display = "block";
    tip.style.left = Math.min(r.width - tip.offsetWidth, Math.max(0, px * r.width / W + 12)) + "px";
    tip.style.top = Math.max(0, py * r.height / H - 40) + "px";
  });
  hit.addEventListener("pointerleave", () => { hair.setAttribute("visibility", "hidden"); dot.setAttribute("visibility", "hidden"); tip.style.display = "none"; });
}

function render(s) {
  const S = s.summary || {}, K = s.counts || {}, E = s.exposure || {}, C = s.caps || {}, F = s.feeds || {}, L = s.latency || {};
  const B = s.balances || {}, cash = s.cash || {};
  const mode = s.mode === "live" ? "Live" : "Shadow";
  $("title").textContent = `SX Bet · Polymarket maker hedge · ${mode}`;
  document.title = $("title").textContent;
  const state = s.killed ? ["Killed: " + (s.kill_reason || ""), "bad"] : s.healthy ? ["Quoting", "good"] : ["Paused: " + (s.health || ""), "bad"];
  $("sub").replaceChildren(el("span", state[0], state[1]));
  $("sub").append(" · " + [
    mode === "Live" ? "Real orders" : "No orders sent (simulated fills)",
    `preset ${s.preset}`, `strategies ${s.strategies}`, `B quotes q ≤ ${fx(s.b_max_q, 2)}`, num(s.theta_b) ? `θ ${fx(100 * s.theta_b, 1)}¢` : "",
    num(s.started) ? "up " + dur(s.now - s.started) : "", "Updated " + utc(s.now * 1000) + " UTC",
  ].filter(Boolean).join(" · "));
  $("bkill").disabled = !!s.killed;
  $("barm").disabled = !s.killed;

  $("results-note").textContent = `${S.b_fills ?? 0} B fills, ${S.c_fills ?? 0} C fills since start. Live P&L never counts toward the M0 or C gates (PLAN §2.7).`;
  pairs("results", [
    ["Marked P&L", usd(S.mark_total)],
    ["Locked by hedges (B)", usd(S.b_locked)],
    ["Settled today", usd(S.settled_pnl)],
    ["Day P&L", usd(E.day_pnl)],
    ["Fill rate ($ quoted)", num(S.fill_rate_usd) ? `${fx(100 * S.fill_rate_usd, 2)}% · ${dollars(K.filled_usd)} of ${dollars(K.posted_usd)}` : "—"],
    ["Fill rate (orders)", num(S.fill_rate_orders) ? `${fx(100 * S.fill_rate_orders, 2)}% · ${K.fills ?? 0} fills / ${K.accepted ?? 0} orders` : "—"],
  ]);
  $("risk-note").textContent = `Worst case: every resting order fills. Kills at a day loss of ${dollars(C.day_loss)}; at most ${dollars(C.per_order)} per order. Used / cap in USD.`;
  pairs("risk", [
    ["Open capital", used(E.total, C.total), hot(E.total, C.total)],
    ["Largest event", used(E.max_event, C.per_event), hot(E.max_event, C.per_event)],
    ["B unhedged", used(E.unhedged, C.unhedged), E.unhedged > 0 ? "bad" : ""],
    ["C liability", used(E.c_liability, C.c_liability), hot(E.c_liability, C.c_liability)],
  ]);
  const bOn = String(s.strategies || "").includes("B"), cOn = String(s.strategies || "").includes("C");
  $("b-note").textContent = bOn ? "Maker on SX in-play; each fill is bought back on Polymarket at once." : "Off in this preset.";
  pairs("sb", [
    ["Fills", String(S.b_fills ?? 0)],
    ["Fully hedged", String(S.b_hedged ?? 0), (S.b_fills ?? 0) > (S.b_hedged ?? 0) ? "bad" : ""],
    ["Mean locked edge", cents(S.b_edge_mean_c)],
    ["Locked P&L", usd(S.b_locked)],
  ]);
  $("c-note").textContent = cOn ? "Maker on SX before the game, held to settlement. CLV is against Polymarket's mid at game time." : "Off in this preset.";
  pairs("sc", [
    ["Fills", String(S.c_fills ?? 0)],
    ["Mean CLV", cents(S.c_clv_mean_c)],
    ["Scored", String(S.c_clv_n ?? 0)],
    ["Liability", dollars(E.c_liability)],
  ]);
  $("cash-note").textContent = (cash.source || "") + (num(B.t) ? ` · balances read ${age(s.now - B.t)} ago` : "");
  const room = (x) => x == null ? "No limit" : dollars(x);
  pairs("cash", [
    ["Free for SX orders", room(cash.sx_room), num(cash.sx_room) && cash.sx_room < 5 ? "bad" : ""],
    ["Free for hedges", room(cash.pm_room), num(cash.pm_room) && cash.pm_room < 5 ? "bad" : ""],
    ["SX available", dollars(B.sx_available)],
    ["SX in orders", dollars(B.sx_escrowed)],
    ["Polymarket pUSD", dollars(B.pm_usdc)],
  ]);
  const pmOk = num(F.pm_alive_s) && F.pm_alive_s < 25;
  $("feeds-note").textContent = `${F.catalog_rows ?? 0} SX outcomes mapped to Polymarket · catalog ${age(F.catalog_age_s)} old · event loop lag ${fx(F.loop_lag_ms, 1)} ms`;
  pairs("feeds", [
    ["Polymarket", (pmOk ? "Connected" : "Down") + (num(F.pm_age_s) ? ` · last book change ${age(F.pm_age_s)} ago` : ""), ok(pmOk)],
    ["Books", `${F.pm_books ?? 0} / ${F.pm_tokens ?? 0}`],
    ["Polymarket lag", num(F.pm_lag_p50) ? `${fx(F.pm_lag_p50, 0)} ms · p99 ${fx(F.pm_lag_p99, 0)}` : "—", num(F.pm_lag_p50) ? ok(F.pm_lag_p99 < 500) : ""],
    ["SX books", `${F.sx_events ?? 0} events`, F.sx_events ? ok(F.sx_connected) : ""],
    ["Account stream", s.mode !== "live" || F.account == null ? "Not used" : F.account ? "Up" : "Down", s.mode !== "live" || F.account == null ? "" : ok(F.account)],
    ["SX heartbeat", s.mode !== "live" ? "Not used" : F.hb_age_s == null ? "None yet" : age(F.hb_age_s) + " ago", s.mode !== "live" ? "" : ok(num(F.hb_age_s) && F.hb_age_s < 15)],
  ]);

  chart(s.fills || []);
  $("orders").replaceChildren(table([
    { h: "Outcome", v: (o) => `${o.label} · ${o.teams}` }, { h: "Strategy", v: (o) => o.strat }, { h: "League", v: (o) => o.league },
    { h: "q", v: (o) => fx(o.q, 4) }, { h: "Stake", v: (o) => dollars(o.stake) }, { h: "Unfilled", v: (o) => dollars(o.remaining) },
    { h: "Edge now", v: (o) => num(o.edge) ? cents(100 * o.edge) : "—" },
    { h: "Age", v: (o) => age(o.age_s) + (o.cancel_pending ? " · cancelling" : "") },
  ], s.orders || [], "No open orders."));
  $("fills").replaceChildren(table([
    { h: "Outcome", v: (p) => `${p.label} · ${p.league}` }, { h: "Time (UTC)", v: (p) => utc(p.ts * 1000) },
    { h: "Strategy", v: (p) => p.strat }, { h: "q", v: (p) => fx(p.q, 4) }, { h: "Shares", v: (p) => fx(p.shares, 2) },
    { h: "Stake", v: (p) => dollars(p.stake) },
    { h: "Hedge", v: (p) => p.strat === "B" ? `${fx(p.hedged, 2)} at ${fx(p.hedge_avg, 4)}` : "—" },
    { h: "Locked or CLV", v: (p) => p.strat === "B" ? usd(p.locked) : num(p.clv) ? cents(100 * p.clv) : "Pending" },
    { h: "P&L", v: (p) => p.settled ? usd(p.settle_pnl) + " settled" : usd(p.mark) },
    { h: "State", v: (p) => p.state + (p.status && p.status !== "MATCHED" ? " · " + p.status : ""),
      cls: (p) => ["unhedged", "partial"].includes(p.state) ? "bad" : "" },
  ], s.fills || [], "No fills yet."));
  $("events").replaceChildren(table([
    { h: "Event", v: (e) => e.event }, { h: "League", v: (e) => e.league }, { h: "Fills", v: (e) => String(e.fills) },
    { h: "Capital", v: (e) => dollars(e.capital) }, { h: "Marked", v: (e) => usd(e.mark) },
  ], s.events || [], "No positions."));
  const E2E = [
    ["move_to_cancel", "Book move to SX cancel sent"],
    ["move_to_new_post", "Book move to new SX quote sent"],
    ["move_to_replace_post", "Book move to replacement quote sent, after the cancel round trip"],
    ["fill_to_hedge", "SX fill received to Polymarket hedge sent"],
    ["fill_stream_lag", "SX fill created to received (clock skew applies)"],
  ];
  $("e2e").replaceChildren(table([
    { h: "Path", v: (r) => r[1] }, { h: "p50", v: (r) => ms(r[2].p50) }, { h: "p99", v: (r) => ms(r[2].p99) },
    { h: "Samples", v: (r) => String(r[2].n ?? 0) },
  ], E2E.map(([k, name]) => [k, name, (s.e2e || {})[k] || {}])));
  $("rtt").replaceChildren(table([
    { h: "Request", v: (r) => r[0] }, { h: "p50", v: (r) => ms(r[1]) }, { h: "p99", v: (r) => ms(r[2]) },
  ], [["SX post", L.post_p50, L.post_p99], ["SX cancel", L.cancel_p50, L.cancel_p99], ["Polymarket hedge", L.hedge_p50, L.hedge_p99]]));
  $("log").replaceChildren(table([
    { h: "Message", v: (l) => l.msg }, { h: "Time (UTC)", v: (l) => utc(l.ts * 1000) }, { h: "Kind", v: (l) => l.kind },
  ], s.log || [], "Nothing logged."));
}

let last = null;
async function refresh() {
  try {
    const r = await fetch("api/state", { cache: "no-store" });
    if (!r.ok) throw new Error("HTTP " + r.status);
    last = await r.json();
    if (!$("err").textContent.startsWith("Refused")) $("err").textContent = "";
    render(last);
    tone();
  } catch (e) {
    $("err").textContent = "Could not refresh: " + e.message;
  }
}
refresh();
setInterval(refresh, 2000);
let rt; window.addEventListener("resize", () => { clearTimeout(rt); rt = setTimeout(() => last && chart(last.fills || []), 150); });
</script>
</body>
</html>
"""
)
