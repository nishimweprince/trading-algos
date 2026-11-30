"""Status page for strategy C (pregame maker, unhedged). Same design family as the probe page:
the CSS and the JS helpers (pairs, tone, table, chart) are taken from ui.PAGE as is."""

from .ui import PAGE as _PROBE

_CSS = _PROBE.split("<style>", 1)[1].split("</style>", 1)[0]
_HELPERS = _PROBE[_PROBE.index("const $ = ") : _PROBE.index("function dur(")]

PAGE = (
    r"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="color-scheme" content="light dark">
<title>SX Bet · pregame maker</title>
<link rel="stylesheet" href="https://fonts.googleapis.com/css2?family=DM+Sans:wght@400;500;600;700&amp;display=swap">
<style>"""
    + _CSS
    + r"""</style>
</head>
<body>
<header><h1 id="title">SX Bet · pregame maker · Paper</h1><p class="muted"><a href="/" style="color:inherit">← Back to the maker hedge page</a></p><p class="muted" id="sub">Loading…</p><p class="err" id="err"></p></header>
<main>
  <div class="summaries">
    <section class="summary"><h2>Results</h2><p class="muted" id="results-note"></p><dl id="results"></dl></section>
    <section class="summary"><h2>Open risk</h2><p class="muted" id="risk-note">Quote-up fills whose game has not kicked off yet. The maker holds them to settlement, unhedged.</p><dl id="risk"></dl></section>
    <section class="summary"><h2>Progress to the gate</h2><p class="muted" id="gate-note"></p><dl id="gate"></dl></section>
    <section class="summary"><h2>Feed</h2><p class="muted" id="feeds-note"></p><dl id="feeds"></dl></section>
  </div>
  <section><h2>Cumulative P&amp;L</h2><p class="muted" id="chart-note"></p><div class="chart" id="chart"></div></section>
  <section><h2>Recent decisions</h2><p class="muted">Every pregame SX taker fill on a mapped market, scored when its game kicks off. Our quote is up only if, 250 ms before the fill, the SX price was at least θ above Polymarket's mid with a tight Polymarket spread. CLV is the SX price minus Polymarket's mid at kick-off: what the maker sold the outcome for, minus what it was worth when the game started.</p><div id="recent"></div></section>
  <section><h2>By class</h2><p class="muted">Counted quote-up fills only.</p><div id="groups"></div></section>
  <section><h2>By time to kick-off</h2><div id="lead"></div></section>
  <section><h2>By league</h2><div id="leagues"></div></section>
  <section><h2>θ sensitivity</h2><p class="muted">Exploratory, not part of the gate: the same rule at other θ over every fill since the window started, and every pregame fill with no rule.</p><div id="sens"></div></section>
  <section><h2>Why fills were not counted</h2><div id="reasons"></div></section>
</main>
<script>
"use strict";
"""
    + _HELPERS
    + r"""
function dur(s) {
  const d = Math.floor(s / 86400), h = Math.floor(s % 86400 / 3600), m = Math.floor(s % 3600 / 60);
  return d ? `${d}d ${h}h` : h ? `${h}h ${m}m` : `${m}m`;
}
const STATCOLS = [
  { h: "Fills", v: (r) => String(r.fills) }, { h: "Events", v: (r) => String(r.events) },
  { h: "CLV per share", v: (r) => cents(r.mean_c) }, { h: "t", v: (r) => fx(r.t, 2) },
  { h: "Event t", v: (r) => fx(r.t_event, 2) }, { h: "Share-weighted", v: (r) => cents(r.mean_w) },
  { h: "Mark 60 s", v: (r) => cents(r.mark60_c) }, { h: "Below 0", v: (r) => pct(r.neg_share) },
  { h: "P&L", v: (r) => usd(r.profit) },
];
const WHY = { up: "Up", below_theta: "Below θ", wide: "Wide PM spread", guard: "Gap over guard", no_book: "No PM book" };

function render(s) {
  const g = s.gate || {}, p = s.params || {}, c = s.counts || {}, rk = s.risk || {};
  const live = s.caught_up && num(s.lag_s) && s.lag_s < 120;
  $("sub").replaceChildren(el("span", s.caught_up ? (live ? "Following the probe" : "Behind the probe") : "Replaying the window", ok(live)));
  $("sub").append(" · " + [s.host, "window from " + utcShort(s.started * 1000) + " UTC", "build " + s.build,
    "Updated " + utc(s.now_ms) + " UTC"].join(" · "));
  $("results-note").textContent = `${g.fills || 0} counted quote-up fills since ${utcShort(s.registered * 1000)} UTC · θ ${fx(100 * p.theta, 1)}¢ over mid · capture ${pct(p.capture)} · unhedged`;
  pairs("results", [
    ["Net P&L at capture", usd(g.profit)],
    ["CLV per share", cents(g.mean_c)],
    ["Return per dollar", num(g.per_usd) ? `${fx(100 * g.per_usd, 2)}%` : "—"],
    ["t", fx(g.t, 2)],
  ]);
  pairs("risk", [
    ["Fills open", String(rk.fills ?? 0)],
    ["Capital at risk", usd(rk.capital).replace("+", "")],
    ["Largest event", usd(rk.max_event).replace("+", "")],
  ]);
  const conds = [g.fills >= g.need_fills, g.events >= g.need_events, num(g.mean_c) && g.mean_c >= g.need_mean_c,
    num(g.t) && g.t >= g.need_t, num(g.t_event) && g.t_event >= g.need_t, num(g.mean_w) && g.mean_w > 0];
  $("gate-note").textContent = `${conds.filter(Boolean).length} of 6 conditions met · pre-registered (PLAN §2.6), counts fills from ${utcShort(s.registered * 1000)} to ${utcShort(s.end * 1000)} UTC` + (g.pass ? " · ready for review" : "");
  pairs("gate", [
    ["Quote-up fills", `${g.fills ?? 0} / ${g.need_fills}`, conds[0] ? "good" : ""],
    ["Events", `${g.events ?? 0} / ${g.need_events}`, conds[1] ? "good" : ""],
    ["Mean CLV", `${cents(g.mean_c)} / ${cents(g.need_mean_c)}`, num(g.mean_c) ? ok(conds[2]) : ""],
    ["t", `${fx(g.t, 2)} / ${fx(g.need_t, 1)}`, num(g.t) ? ok(conds[3]) : ""],
    ["Event t", `${fx(g.t_event, 2)} / ${fx(g.need_t, 1)}`, num(g.t_event) ? ok(conds[4]) : ""],
    ["Share-weighted", cents(g.mean_w), num(g.mean_w) ? ok(conds[5]) : ""],
  ]);
  $("feeds-note").textContent = `Reads the M0 probe's recording (${s.run_dir.split("/").pop()}) without touching it`;
  pairs("feeds", [
    ["Data lag", num(s.lag_s) ? (s.lag_s < 90 ? s.lag_s.toFixed(0) + " s" : dur(s.lag_s)) : "—", ok(live)],
    ["Fills waiting for kick-off", String(c.pending ?? 0)],
    ["Memory", num(s.rss_mb) ? `${fx(s.rss_mb, 0)} MB` : "—"],
  ]);
  chart(s.series || []);
  $("chart-note").textContent = (s.series || []).length >= 2
    ? `CLV × shares × capture over counted quote-up fills, by kick-off time. Hover for values.`
    : "No counted fill has reached kick-off yet.";
  $("recent").replaceChildren(table([
    { h: "Fill (UTC)", v: (r) => utc(r.T * 1000) }, { h: "League", v: (r) => r.league }, { h: "Outcome", v: (r) => r.label },
    { h: "To kick-off", v: (r) => dur(60 * r.lead_min) }, { h: "Stake", v: (r) => `${fx(r.stake, 0)} USD` },
    { h: "SX price", v: (r) => fx(r.t, 3) }, { h: "PM mid before", v: (r) => fx(r.fair, 3) },
    { h: "Gap", v: (r) => num(r.gap) ? cents(100 * r.gap) : "—" },
    { h: "Quote", v: (r) => (WHY[r.why] || r.why) + (r.counted ? "" : " · before registration"), cls: (r) => r.quote_ok ? "good" : "" },
    { h: "PM mid at kick-off", v: (r) => fx(r.close, 3) }, { h: "CLV", v: (r) => num(r.clv) ? cents(100 * r.clv) : "—" },
  ], s.recent || [], "No fill has reached kick-off yet."));
  $("groups").replaceChildren(table([{ h: "Class", v: (r) => r.label }, ...STATCOLS], (s.groups || []).filter((r) => r.fills), "No counted fills yet."));
  $("lead").replaceChildren(table([{ h: "Time to kick-off", v: (r) => r.label }, ...STATCOLS], (s.lead || []).filter((r) => r.fills), "No counted fills yet."));
  $("leagues").replaceChildren(table([{ h: "League", v: (r) => r.label }, ...STATCOLS], s.leagues || [], "No counted fills yet."));
  $("sens").replaceChildren(table([{ h: "Rule", v: (r) => r.theta_c == null ? "No rule (every fill)" : `θ ${fx(r.theta_c, 1)}¢` }, ...STATCOLS], (s.sensitivity || []).filter((r) => r.fills), "Nothing scored yet."));
  $("reasons").replaceChildren(table([{ h: "Reason", v: (r) => r[0] }, { h: "Fills", v: (r) => String(r[1] ?? 0) }], [
    ["Quote up", c.up], ["SX price less than θ over Polymarket's mid", c.below_theta],
    [`Polymarket spread over ${fx(100 * p.spread_max, 0)}¢`, c.wide], [`Gap over ${fx(100 * p.gap_max, 0)}¢ (fair value not trusted)`, c.guard],
    ["No Polymarket book at the instant needed", c.no_book], ["No usable Polymarket mid at kick-off", c.no_close],
    ["Market not mapped to Polymarket", c.unmapped], ["Waiting for kick-off", c.pending],
  ]));
}

let last = null;
async function refresh() {
  try {
    const r = await fetch("/api/pregame", { cache: "no-store" });
    if (!r.ok) throw new Error("HTTP " + r.status);
    last = await r.json();
    $("err").textContent = "";
    render(last);
    tone();
  } catch (e) {
    $("err").textContent = "Could not refresh: " + e.message;
  }
}
refresh();
setInterval(refresh, 10000);
let rt; window.addEventListener("resize", () => { clearTimeout(rt); rt = setTimeout(() => last && chart(last.series || []), 150); });
</script>
</body>
</html>
"""
)


_CARD = r"""<section class="summary" id="pg-card" style="grid-column:1/-1"><h2>Pregame maker (C) · unhedged · <a href="/pregame" style="color:inherit">full page →</a></h2><p class="muted" id="pg-note">Loading…</p><dl id="pg"></dl></section>"""

_CARD_JS = r"""<script>
"use strict";
async function pgRefresh() {
  try {
    const r = await fetch("/api/pregame", { cache: "no-store" });
    if (!r.ok) throw new Error("HTTP " + r.status);
    const s = await r.json(), g = s.gate || {}, rk = s.risk || {}, c = s.counts || {};
    const live = s.caught_up && num(s.lag_s) && s.lag_s < 120;
    const conds = [g.fills >= g.need_fills, g.events >= g.need_events, num(g.mean_c) && g.mean_c >= g.need_mean_c,
      num(g.t) && g.t >= g.need_t, num(g.t_event) && g.t_event >= g.need_t, num(g.mean_w) && g.mean_w > 0];
    $("pg-note").textContent = `Rests on SX pregame at least ${fx(100 * s.params.theta, 1)}¢ above Polymarket's mid, no hedge; scored on Polymarket's mid at kick-off (CLV). ${conds.filter(Boolean).length} of 6 gate conditions met · counts fills from ${utcShort(s.registered * 1000)} UTC` + (live ? "" : " · behind the probe");
    pairs("pg", [
      ["Net P&L at capture", usd(g.profit)],
      ["CLV per share", `${cents(g.mean_c)} / ${cents(g.need_mean_c)}`, num(g.mean_c) ? ok(conds[2]) : ""],
      ["t", `${fx(g.t, 2)} / ${fx(g.need_t, 1)}`, num(g.t) ? ok(conds[3]) : ""],
      ["Event t", fx(g.t_event, 2), num(g.t_event) ? ok(conds[4]) : ""],
      ["Quote-up fills", `${g.fills ?? 0} / ${g.need_fills}`, conds[0] ? "good" : ""],
      ["Events", `${g.events ?? 0} / ${g.need_events}`, conds[1] ? "good" : ""],
      ["Waiting for kick-off", String(c.pending ?? 0)],
      ["Capital at risk", usd(rk.capital).replace("+", "")],
      ["Largest event", usd(rk.max_event).replace("+", "")],
    ]);
    tone();
  } catch (e) {
    $("pg-note").textContent = "Pregame ledger unavailable: " + e.message;
  }
}
pgRefresh();
setInterval(pgRefresh, 10000);
</script>
"""


def combined(probe_page: str) -> str:
    """The probe's own page with the strategy C card first among the summary cards.

    The probe page is served as is (its scripts fetch api/summary and api/venues, which
    the pregame server proxies to the probe), so window 7's page needs no redeploy.
    """
    anchor = '<div class="summaries">'
    if anchor not in probe_page or "</body>" not in probe_page:
        return probe_page
    out = probe_page.replace(anchor, anchor + "\n    " + _CARD, 1)
    return out.replace("</body>", _CARD_JS + "</body>", 1)
