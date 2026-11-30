"""Status page for the probe recorder, in the pk-pmus / Polymarket Endgame design system.

CSS and the JS helpers (pairs, table, chart, formatters, refresh loop) are ported from
services/poly-kalshi-service/crates/pk-pmus/src/ui.html so the pages read as one family.
Data: api/summary (this recorder) and api/venues (proxied from sx-paper-venues).
"""

PAGE = r"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="color-scheme" content="light dark">
<title>SX Bet · Polymarket maker hedge</title>
<link rel="stylesheet" href="https://fonts.googleapis.com/css2?family=DM+Sans:wght@400;500;600;700&amp;display=swap">
<style>
:root { color-scheme:light dark; --bg:#fff; --surface:#f2f2f2; --text:#000; --muted:#595959; --pos:#1a7f4b; --neg:#c62828;
  background:var(--bg); color:var(--text); font:13px/1.55 "DM Sans",system-ui,sans-serif; }
@media (prefers-color-scheme:dark) {
  :root { --bg:#000; --surface:#141414; --text:#fff; --muted:#aaa; --pos:#4cc38a; --neg:#ff6b6b; }
}
::selection { background:var(--text); color:var(--bg); }
* { box-sizing:border-box; }
body { max-width:1120px; margin:auto; padding:clamp(18px,5vw,52px) clamp(14px,4vw,38px); }
h1,h2,h3,p,dl,dd { margin:0; }
h1 { font-size:24px; line-height:1.2; font-weight:650; letter-spacing:-.045em; }
h2 { font-size:14px; font-weight:650; letter-spacing:-.015em; }
h3 { font-size:12px; font-weight:650; margin-top:18px; }
.muted,dt { color:var(--muted); font-size:12px; }
header p, section > p { margin-top:5px; }
main { display:grid; gap:30px; margin-top:24px; }
.summaries { display:grid; grid-template-columns:repeat(2,minmax(0,1fr)); gap:12px; }
.summary { background:var(--surface); padding:14px 16px; border-radius:8px; }
dl { display:flex; gap:12px 24px; flex-wrap:wrap; margin-top:14px; }
dd { font-size:18px; font-weight:600; letter-spacing:-.035em; font-variant-numeric:tabular-nums; }
table { width:100%; border-collapse:collapse; margin-top:10px; font-size:12px; font-variant-numeric:tabular-nums; }
td,th { text-align:left; padding:7px 8px; overflow-wrap:anywhere; }
td:first-child,th:first-child { padding-left:0; }
td:last-child,th:last-child { text-align:right; padding-right:0; }
th { color:var(--muted); font-size:11px; font-weight:600; }
.chart { position:relative; margin-top:10px; }
.chart svg { display:block; width:100%; height:200px; overflow:visible; }
.chart text { fill:var(--muted); font-size:11px; font-variant-numeric:tabular-nums; font-family:inherit; }
.tip { position:absolute; pointer-events:none; background:var(--surface); padding:6px 10px; border-radius:8px;
  font-size:12px; display:none; white-space:nowrap; font-variant-numeric:tabular-nums; }
.tip b { font-weight:600; }
.err { margin-top:5px; font-size:12px; color:var(--neg); }
.pos,.good { color:var(--pos); } .neg,.bad { color:var(--neg); }
@media (max-width:760px) {
  table,tbody { display:block; }
  thead { position:absolute; width:1px; height:1px; overflow:hidden; clip-path:inset(50%); }
  tr { display:grid; grid-template-columns:repeat(auto-fit,minmax(min(100%,100px),1fr)); gap:5px 12px; padding:10px 0; }
  td,td:first-child,td:last-child { display:block; min-width:0; padding:0; text-align:left; }
  td::before { content:attr(data-label); display:block; color:var(--muted); font-size:11px; }
  td.lead { grid-column:1/-1; font-weight:600; }
  td.lead::before { display:none; }
}
@media (max-width:360px) { .summaries { grid-template-columns:1fr; } }
</style>
</head>
<body>
<header><h1 id="title">SX Bet · Polymarket maker hedge</h1><p class="muted" id="sub">Loading…</p><p class="err" id="err"></p></header>
<main>
  <div class="summaries">
    <section class="summary"><h2>Results</h2><p class="muted" id="results-note"></p><dl id="results"></dl></section>
    <section class="summary"><h2>Today (UTC)</h2><p class="muted" id="today-note"></p><dl id="today"></dl></section>
    <section class="summary"><h2>Progress to going live</h2><p class="muted" id="gate-note"></p><dl id="gate"></dl></section>
    <section class="summary"><h2>Feeds</h2><p class="muted" id="feeds-note"></p><dl id="feeds"></dl></section>
  </div>
  <section><h2>Cumulative P&amp;L</h2><p class="muted" id="chart-note"></p><div class="chart" id="chart"></div></section>
  <section><h2>Recent decisions</h2><p class="muted" id="recent-note">Every SX taker fill on a mapped market, scored 61 s after the fill. Our quote is up only if, 250 ms before the fill, the hedge on Polymarket still locked at least θ; otherwise we would have cancelled inside the taker's delay. Realized is the edge with Polymarket's ask 250 ms (plus its own order hold) after the fill.</p><div id="recent"></div></section>
  <section><h2>By phase and class</h2><p class="muted">Quote-up fills only for the edge columns. t is over fills (not clustered).</p><div id="groups"></div></section>
  <section><h2>By league</h2><div id="leagues"></div></section>
  <section><h2>Markouts</h2><p class="muted">Polymarket mid of the bought outcome minus the SX price, 5, 30 and 60 s after the fill. Positive means the SX taker was right: what an unhedged maker would face.</p><div id="markouts"></div></section>
  <section><h2>Taker comparison</h2><p class="muted">Was SX cheaper than Polymarket at the fill (take X on SX, not-X on Polymarket, after fees)? In-play an SX taker order waits the league delay, so in-play hits are an upper bound.</p><div id="taker"></div></section>
  <section><h2>Why fills were not counted</h2><div id="reasons"></div></section>
  <section><h2>Venues</h2><p class="muted" id="venues-note"></p>
    <div id="venues"></div>
    <h3>Coverage: games listed on both venues</h3><div id="coverage"></div>
    <h3>Cross-venue windows open now</h3><p class="muted" id="open-note"></p><div id="open"></div>
    <h3>Windows by venue set</h3><div id="wgroups"></div>
    <h3>Recently closed windows</h3><div id="closed"></div>
    <h3>SX fills hedged on each venue</h3><p class="muted">Each SX taker fill scored as an SX maker hedged on another venue's ask for the same contract, at tape receipt (~3 s after the fill). Edge is the worst case over played games; the last two columns add a cancelled game, where SX refunds but Polymarket and Polymarket US resolve 50-50. Secondary: not part of the gate.</p><div id="hedge"></div>
  </section>
</main>
<script>
"use strict";
const $ = (id) => document.getElementById(id);
const el = (tag, text, cls) => { const e = document.createElement(tag); if (text != null) e.textContent = text; if (cls) e.className = cls; return e; };
const num = (x) => typeof x === "number" && isFinite(x);
const usd = (x) => num(x) ? (x > 0 ? "+" : x < 0 ? "-" : "+") + Math.abs(x).toFixed(2) + " USD" : "—";
const cents = (x) => num(x) ? (x > 0 ? "+" : x < 0 ? "-" : "+") + Math.abs(x).toFixed(2) + "¢" : "—";
const pct = (x, d = 0) => num(x) ? (100 * x).toFixed(d) + "%" : "—";
const fx = (x, d) => num(x) ? x.toFixed(d) : "—";
const MON = ["Jan","Feb","Mar","Apr","May","Jun","Jul","Aug","Sep","Oct","Nov","Dec"];
const p2 = (n) => String(n).padStart(2, "0");
const utc = (ms) => { const d = new Date(ms); return `${MON[d.getUTCMonth()]} ${d.getUTCDate()} ${p2(d.getUTCHours())}:${p2(d.getUTCMinutes())}:${p2(d.getUTCSeconds())}`; };
const utcShort = (ms) => { const d = new Date(ms); return `${MON[d.getUTCMonth()]} ${d.getUTCDate()} ${p2(d.getUTCHours())}:${p2(d.getUTCMinutes())}`; };
const age = (s) => num(s) ? (s < 90 ? s.toFixed(1) + " s" : s < 5400 ? (s / 60).toFixed(0) + " min" : (s / 3600).toFixed(1) + " h") : "—";
const VNAME = { sx: "SX Bet", pm: "Polymarket", matchbook: "Matchbook", smarkets: "Smarkets", kalshi: "Kalshi", pmus: "Polymarket US" };

function pairs(id, items) {
  const dl = $(id);
  dl.replaceChildren(...items.map(([k, v, cls]) => { const d = el("div"); d.append(el("dt", k), el("dd", v, cls || "")); return d; }));
}

// Gains green, losses red (as on the Deriv and combo pages): a td or dd whose text is a
// signed, non-zero number gets pos or neg, unless it already carries a good/bad state.
const SIGNED = /^\$?([+\-\u2212])\$?(\d[\d,]*(?:\.\d+)?)/;
function tone() {
  document.querySelectorAll("td, dd").forEach((e) => {
    if (e.classList.contains("good") || e.classList.contains("bad")) return;
    e.classList.remove("pos", "neg");
    const m = SIGNED.exec(e.textContent.trim());
    if (m && parseFloat(m[2].replace(/,/g, "")) !== 0) e.classList.add(m[1] === "+" ? "pos" : "neg");
  });
}
const ok = (b) => b ? "good" : "bad";

function table(cols, rows, empty) {
  if (!rows.length) return el("p", empty || "Nothing yet.", "muted");
  const t = el("table"), thead = el("thead"), hr = el("tr");
  cols.forEach((c) => { const th = el("th", c.h); th.scope = "col"; hr.appendChild(th); });
  thead.appendChild(hr); t.appendChild(thead);
  const tb = el("tbody");
  rows.forEach((r) => {
    const tr = el("tr");
    cols.forEach((c, i) => {
      const td = el("td", c.v(r), [i === 0 ? "lead" : "", c.cls ? c.cls(r) || "" : ""].join(" ").trim());
      td.dataset.label = c.h; tr.appendChild(td);
    });
    tb.appendChild(tr);
  });
  t.appendChild(tb);
  return t;
}

function chart(series) {
  const box = $("chart");
  box.replaceChildren();
  if (series.length < 2) {
    $("chart-note").textContent = series.length ? "One quote-up fill so far." : "No quote-up fills yet.";
    return;
  }
  $("chart-note").textContent = `Realized hedge edge × shares × capture over ${series.length} quote-up fills. Hover for values.`;
  const W = box.clientWidth || 900, H = 200, L = 64, R = 4, T = 8, B = 24;
  const xs = series.map((p) => p[0]), ys = series.map((p) => p[1]);
  const x0 = xs[0], x1 = xs[xs.length - 1];
  let y0 = Math.min(0, ...ys), y1 = Math.max(0, ...ys);
  if (y1 - y0 < 1) { y1 += 0.5; y0 -= 0.5; }
  const pad = (y1 - y0) * 0.08; y0 -= pad; y1 += pad;
  const X = (t) => L + (W - L - R) * ((t - x0) / (x1 - x0 || 1));
  const Y = (v) => T + (H - T - B) * (1 - (v - y0) / (y1 - y0));
  const NS = "http://www.w3.org/2000/svg";
  const mk = (tag, a) => { const e = document.createElementNS(NS, tag); for (const k in a) e.setAttribute(k, a[k]); return e; };
  const svg = mk("svg", { viewBox: `0 0 ${W} ${H}`, role: "img", "aria-label": `Cumulative P&L, now ${usd(ys[ys.length - 1])}` });
  const raw = (y1 - y0) / 4, p = Math.pow(10, Math.floor(Math.log10(raw))), f = raw / p;
  const step = (f < 1.5 ? 1 : f < 3 ? 2 : f < 7 ? 5 : 10) * p;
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
    tip.replaceChildren(el("b", usd(ys[k]), ys[k] > 0 ? "pos" : ys[k] < 0 ? "neg" : ""), el("span", ` · fill ${k + 1} · ${utc(xs[k])} UTC`));
    tip.style.display = "block";
    tip.style.left = Math.min(r.width - tip.offsetWidth, Math.max(0, px * r.width / W + 12)) + "px";
    tip.style.top = Math.max(0, py * r.height / H - 40) + "px";
  });
  hit.addEventListener("pointerleave", () => { hair.setAttribute("visibility", "hidden"); dot.setAttribute("visibility", "hidden"); tip.style.display = "none"; });
}

function dur(s) {
  const d = Math.floor(s / 86400), h = Math.floor(s % 86400 / 3600), m = Math.floor(s % 3600 / 60);
  return d ? `${d}d ${h}h` : h ? `${h}h ${m}m` : `${m}m`;
}

function render(s) {
  const h = s.health || {}, g = s.gate || {}, p = s.params || {}, c = s.counts || {};
  $("title").textContent = "SX Bet · Polymarket maker hedge · Paper · M0";
  document.title = $("title").textContent;
  const feedsOk = num(h.sx_poll_age_s) && h.sx_poll_age_s < 15 && num(h.pm_msg_age_s) && h.pm_msg_age_s < 15 && h.shards_up === h.shards;
  $("sub").className = "muted";
  $("sub").replaceChildren(el("span", feedsOk ? "Feeds connected" : "Feeds degraded", ok(feedsOk)));
  $("sub").append(" · " + [ s.host, "up " + dur(s.now - s.started),
    "build " + s.build, "Updated " + utc(s.now_ms) + " UTC"].filter(Boolean).join(" · "));

  const all = (s.groups || []).find((r) => r.phase === "both" && r.class === "all") || {};
  const t = s.totals || {};
  $("results-note").textContent = `${all.quote_up || 0} quote-up fills of ${all.fills || 0} scored since ${utcShort(s.started * 1000)} UTC · capture ${pct(p.capture)} · θ ${fx(100 * p.theta, 1)}¢ · SX maker fee ${pct(p.sx_maker_fee)}`;
  pairs("results", [
    ["Net P&L at capture", usd(t.profit)],
    ["Realized per share", cents(all.mean_c)],
    ["Return per dollar", num(t.per_usd) ? `${fx(100 * t.per_usd, 2)}%` : "—"],
    ["t", fx(all.t, 2)],
  ]);
  const td = s.today || {};
  $("today-note").textContent = `${c.bets || 0} SX bets seen in total, ${c.mapped || 0} on mapped markets`;
  pairs("today", [
    ["P&L", usd(td.profit)],
    ["Fills scored", String(td.fills ?? 0)],
    ["Quote up", String(td.quote_up ?? 0)],
  ]);
  const conds = [g.quote_up >= g.need_fills, g.events >= g.need_events, num(g.mean_c) && g.mean_c >= g.need_mean_c, num(g.t) && g.t >= g.need_t];
  const met = conds.filter(Boolean).length;
  $("gate-note").textContent = `${met} of 4 conditions met · pre-registered, 7-day run from ${utcShort(s.started * 1000)} UTC` + (g.pass ? " · ready for review" : "");
  pairs("gate", [
    ["Quote-up fills", `${g.quote_up ?? 0} / ${g.need_fills}`, conds[0] ? "good" : ""],
    ["Events", `${g.events ?? 0} / ${g.need_events}`, conds[1] ? "good" : ""],
    ["Mean realized", `${cents(g.mean_c)} / ${cents(g.need_mean_c)}`, num(g.mean_c) ? ok(conds[2]) : ""],
    ["t", `${fx(g.t, 2)} / ${fx(g.need_t, 1)}`, num(g.t) ? ok(conds[3]) : ""],
    ["Days", `${fx((s.now - s.started) / 86400, 1)} / 7`],
  ]);
  $("feeds-note").textContent = `SX tape polled every 1.5 s · Polymarket WebSocket ${h.shards_up}/${h.shards} shards · tape lag ${fx(h.tape_lag_pre_s, 1)} s pregame, ${fx(h.tape_lag_live_s, 1)} s in-play`;
  pairs("feeds", [
    ["SX tape", age(h.sx_poll_age_s), ok(num(h.sx_poll_age_s) && h.sx_poll_age_s < 15)],
    ["Polymarket", age(h.pm_msg_age_s), ok(num(h.pm_msg_age_s) && h.pm_msg_age_s < 15)],
    ["Books / tokens", `${h.books ?? 0} / ${h.tokens ?? 0}`],
    ["SX markets mapped", String(h.sx_markets_mapped ?? 0)],
    ["Catalog", age(h.catalog_age_s)],
    ["Polymarket lag", num(h.pm_lag_ms_p50) ? `${fx(h.pm_lag_ms_p50, 0)} ms · p99 ${fx(h.pm_lag_ms_p99, 0)}` : "—",
      num(h.pm_lag_ms_p50) ? ok(h.pm_lag_ms_p50 < 250) : ""],
    ["Reconnects", String((s.stats || {}).pm_reconnects ?? 0), ((s.stats || {}).pm_reconnects ?? 0) > 20 ? "bad" : ""],
    ["Disk free", `${fx(h.disk_free_gb, 1)} GB`, h.disk_free_gb < 10 ? "bad" : ""],
    ["Memory", num(h.rss_mb) ? `${fx(h.rss_mb, 0)} MB of 2048 · gc ${fx(h.gc_ms, 0)} ms` : "—",
      num(h.rss_mb) ? (h.rss_mb > 1500 ? "bad" : "good") : ""],
    ["Shards retired", String(h.shards_retired ?? 0)],
  ]);

  chart(s.series || []);
  $("recent").replaceChildren(table([
    { h: "Fill (UTC)", v: (r) => utc(r.T * 1000) }, { h: "League", v: (r) => r.league },
    { h: "Outcome", v: (r) => r.label }, { h: "Phase", v: (r) => r.live ? "In-play" : "Pregame" },
    { h: "Stake", v: (r) => `${fx(r.stake, 0)} USD` }, { h: "SX price", v: (r) => fx(r.t, 3) },
    { h: "PM ask before", v: (r) => fx(r.ask_before, 3) }, { h: "PM ask hedge", v: (r) => fx(r.ask_hedge, 3) },
    { h: "Quote", v: (r) => r.quote_ok ? "Up" : "Cancelled", cls: (r) => r.quote_ok ? "good" : "" },
    { h: "Realized", v: (r) => cents(100 * r.edge_real) }, { h: "Markout 30 s", v: (r) => num(r.mark30) ? cents(100 * r.mark30) : "—" },
  ], s.recent || [], "No scored fills yet. A fill is scored 61 s after it happens."));
  const NAME = (r) => r.phase === "both" ? "All" : `${r.phase === "in-play" ? "In-play" : "Pregame"} · ${r.class === "all" ? "all" : r.class}`;
  $("groups").replaceChildren(table([
    { h: "Group", v: NAME }, { h: "Fills", v: (r) => String(r.fills) }, { h: "Quote up", v: (r) => String(r.quote_up) },
    { h: "Realized per share", v: (r) => cents(r.mean_c) }, { h: "t", v: (r) => fx(r.t, 2) },
    { h: "Below 0", v: (r) => pct(r.neg_share) }, { h: "Depth ok", v: (r) => pct(r.depth_ok) },
    { h: "Events", v: (r) => String(r.events) }, { h: "P&L", v: (r) => usd(r.profit) },
  ], s.groups || [], "No scored fills yet."));
  $("leagues").replaceChildren(table([
    { h: "League", v: (r) => r.label }, { h: "Fills", v: (r) => String(r.fills) }, { h: "Quote up", v: (r) => String(r.quote_up) },
    { h: "Realized per share", v: (r) => cents(r.mean_c) }, { h: "t", v: (r) => fx(r.t, 2) }, { h: "P&L", v: (r) => usd(r.profit) },
  ], s.leagues || [], "No scored fills yet."));
  $("markouts").replaceChildren(table([
    { h: "Phase", v: (r) => r.label === "both" ? "All" : r.label === "in-play" ? "In-play" : "Pregame" },
    { h: "Fills", v: (r) => String(r.fills) },
    { h: "5 s", v: (r) => cents(r.m5) }, { h: "30 s", v: (r) => cents(r.m30) }, { h: "60 s", v: (r) => cents(r.m60) },
    { h: "30 s, quote up", v: (r) => cents(r.m30_up) }, { h: "60 s, quote up", v: (r) => cents(r.m60_up) },
  ], (s.markouts || []).filter((r) => r.fills), "No scored fills yet."));
  $("taker").replaceChildren(table([
    { h: "Phase", v: (r) => r.label === "in-play" ? "In-play" : "Pregame" }, { h: "Fills with a PM book", v: (r) => String(r.n) },
    { h: "SX cheaper after fees", v: (r) => `${r.hits} (${pct(r.n ? r.hits / r.n : null)})` },
    { h: "Mean edge when cheaper", v: (r) => cents(r.mean_hit_c) },
  ], (s.taker || []).filter((r) => r.n), "No scored fills yet."));
  const rs = s.reasons || {};
  $("reasons").replaceChildren(table([
    { h: "Reason", v: (r) => r[0] }, { h: "Fills", v: (r) => String(r[1] ?? 0) },
  ], [["Counted (quote up)", rs.quote_up], ["Cancelled by the quote rule", rs.cancelled],
      ["No Polymarket book at the instant needed", rs.no_book], ["Market not mapped to Polymarket", rs.unmapped],
      ["Waiting for the 61 s markout", rs.pending]]));
}

function renderVenues(v) {
  if (!v) {
    const port = (last && last.venues_port) || "?";
    $("venues-note").className = "bad";
    $("venues-note").textContent = `Venues service down (sx-paper-venues on 127.0.0.1:${port}).`;
    ["venues", "coverage", "open", "wgroups", "closed", "hedge"].forEach((id) => $(id).replaceChildren());
    return;
  }
  $("venues-note").className = "muted";
  $("venues-note").textContent = `${v.games} games in the cross-venue catalog, ${v.games_multi} on two or more venues · scan ${fx(v.scan_ms_p50, 0)} ms typical, ${fx(v.scan_ms_max, 0)} ms max · windows need G ≥ ${pct(v.params.min_g, 1)} of capital, quotes under ${v.params.fresh_s} s old, worst case includes a cancelled game · up ${dur(v.now - v.started)}`;
  const rows = Object.entries(v.venues || {}).map(([k, x]) => ({ k, ...x }));
  $("venues").replaceChildren(table([
    { h: "Venue", v: (r) => VNAME[r.k] || r.k }, { h: "Role", v: (r) => r.tradable ? "Tradable" : "Reference" },
    { h: "State", v: (r) => r.enabled ? (num(r.last_ok_age_s) && r.last_ok_age_s < 120 ? "Live" : "Stale") : "Off",
      cls: (r) => r.enabled ? ok(num(r.last_ok_age_s) && r.last_ok_age_s < 120) : "" },
    { h: "Markets", v: (r) => String(r.markets) }, { h: "Fresh quotes", v: (r) => String(r.fresh_quotes) },
    { h: "Last ok", v: (r) => age(r.last_ok_age_s) },
    { h: "Requests / month", v: (r) => r.enabled ? Math.round(r.req_per_month).toLocaleString() : "—" },
    { h: "Errors", v: (r) => r.errors ? `${r.errors} (${r.last_error})` : "0", cls: (r) => r.errors ? "bad" : "" },
    { h: "Lag", v: (r) => num(r.lag_ms_p50) ? `${fx(r.lag_ms_p50, 0)} ms · p99 ${fx(r.lag_ms_p99, 0)}` : "—" },
    { h: "Notes", v: (r) => r.note },
  ], rows, "No venues."));
  const cov = Object.entries(v.pairs || {}).sort((a, b) => b[1] - a[1]);
  $("coverage").replaceChildren(table([
    { h: "Venues", v: (r) => r[0].split("+").map((x) => VNAME[x] || x).join(" + ") }, { h: "Games", v: (r) => String(r[1]) },
  ], cov, "No game is listed on two venues yet."));
  const legs = (w) => w.legs.map((l) => `${VNAME[l.v] || l.v}: ${l.c}`).join(" · ");
  $("open-note").textContent = `${(v.open || []).length} open`;
  $("open").replaceChildren(table([
    { h: "Game", v: (w) => w.game }, { h: "Legs", v: legs }, { h: "Tradable", v: (w) => w.tradable ? "Yes" : "No (reference leg)", cls: (w) => w.tradable ? "good" : "" },
    { h: "G per share", v: (w) => cents(100 * w.g) }, { h: "Played only", v: (w) => cents(100 * w.g_play) },
    { h: "Depth", v: (w) => `${fx(w.qty, 0)} sh` }, { h: "Open for", v: (w) => age(v.now - w.opened) },
  ], v.open || [], "No window open."));
  $("wgroups").replaceChildren(table([
    { h: "Venues", v: (r) => r.venues.split("+").map((x) => VNAME[x] || x).join(" + ") },
    { h: "Tradable", v: (r) => r.tradable ? "Yes" : "No" }, { h: "Windows", v: (r) => String(r.n) },
    { h: "Duration p50", v: (r) => age(r.dur_p50_s) }, { h: "Max G p50", v: (r) => cents(100 * (r.max_g_p50 ?? NaN)) },
    { h: "Max G", v: (r) => cents(100 * (r.max_g_max ?? NaN)) },
  ], v.window_groups || [], "No window has closed yet."));
  $("closed").replaceChildren(table([
    { h: "Closed (UTC)", v: (w) => utc(w.closed * 1000) }, { h: "Game", v: (w) => w.game }, { h: "Legs", v: legs },
    { h: "Tradable", v: (w) => w.tradable ? "Yes" : "No" }, { h: "Lasted", v: (w) => age(w.dur_s) },
    { h: "Max G per share", v: (w) => cents(100 * w.max_g) }, { h: "Depth at max", v: (w) => `${fx(w.max_qty, 0)} sh` },
  ], v.closed || [], "No window has closed yet."));
  const hrows = Object.entries(v.hedge || {}).map(([k, x]) => ({ k, ...x }));
  $("hedge").replaceChildren(table([
    { h: "Hedge venue", v: (r) => VNAME[r.k] || r.k }, { h: "Fills", v: (r) => String(r.n) },
    { h: "Mean edge", v: (r) => cents(r.mean_c) }, { h: "At least θ", v: (r) => pct(r.share_ok) },
    { h: "Mean when at least θ", v: (r) => cents(r.mean_ok_c) },
    { h: "Mean incl. cancel", v: (r) => cents(r.mean_cancel_c) }, { h: "At least θ incl. cancel", v: (r) => pct(r.share_ok_cancel) },
  ], hrows, "No SX fill matched another venue yet."));
}

let last = null;
async function refresh() {
  try {
    const r = await fetch("api/summary", { cache: "no-store" });
    if (!r.ok) throw new Error("HTTP " + r.status);
    last = await r.json();
    $("err").textContent = "";
    render(last);
    tone();
  } catch (e) {
    $("err").textContent = "Could not refresh: " + e.message;
  }
  try {
    const r = await fetch("api/venues", { cache: "no-store" });
    renderVenues(r.ok ? await r.json() : null);
  } catch (e) { renderVenues(null); }
  tone();
}
refresh();
setInterval(refresh, 10000);
let rt; window.addEventListener("resize", () => { clearTimeout(rt); rt = setTimeout(() => last && chart(last.series || []), 150); });
</script>
</body>
</html>
"""
