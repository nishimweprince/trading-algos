#!/usr/bin/env python3
"""cmb monitor: one read-only page for both hosts (stdlib only).

Runs on Contabo at 127.0.0.1:8098. Polls cmb-poly's status (on Hetzner since 2026-11-30, via the relay's /poly/status)
and cmb-kalshi's status on Hetzner through the WireGuard relay
(10.66.0.2:8098, GET /status only). It never forwards POST /kill: the kill
switch stays on the hosts (RUNBOOK "Kill switch").

  GET /      the page (refreshes itself every 5 s)
  GET /api   {"hosts": {"poly": {...}, "kalshi": {...}}, "at": <unix s>}
"""
import json
import os
import time
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

BIND = os.environ.get("CMB_UI_BIND", "127.0.0.1")
PORT = int(os.environ.get("CMB_UI_PORT", "8098"))
SOURCES = {
    "poly": os.environ.get("CMB_UI_POLY", "http://10.66.0.2:8098/poly/status"),
    "kalshi": os.environ.get("CMB_UI_KALSHI", "http://10.66.0.2:8098/status"),
}


def fetch(url):
    t0 = time.time()
    try:
        with urllib.request.urlopen(url, timeout=3) as r:
            body = json.loads(r.read().decode() or "{}")
        return {"ok": True, "ms": round((time.time() - t0) * 1000), "status": body}
    except Exception as e:  # unreachable host, app down, bad JSON
        return {"ok": False, "ms": round((time.time() - t0) * 1000), "error": f"{type(e).__name__}: {e}"}


PAGE = r"""<!doctype html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>cmb monitor</title>
<style>
:root { color-scheme:light dark; --bg:#fff; --surface:#f2f2f2; --text:#000; --muted:#595959; --pos:#1a7f4b; --neg:#c62828;
  background:var(--bg); color:var(--text); font:13px/1.55 "DM Sans",system-ui,sans-serif; }
@media (prefers-color-scheme:dark) { :root { --bg:#000; --surface:#141414; --text:#fff; --muted:#aaa; --pos:#4cc38a; --neg:#ff6b6b; } }
* { box-sizing:border-box; }
body { max-width:1120px; margin:auto; padding:clamp(18px,5vw,52px) clamp(14px,4vw,38px); }
h1,h2,p,dl,dd { margin:0; }
h1 { font-size:24px; line-height:1.2; font-weight:650; letter-spacing:-.045em; }
h2 { font-size:14px; font-weight:650; letter-spacing:-.015em; }
.muted,dt { color:var(--muted); font-size:12px; }
header p { margin-top:5px; }
main { display:grid; gap:30px; margin-top:24px; }
.grid { display:grid; grid-template-columns:repeat(2,minmax(0,1fr)); gap:12px; }
.card { background:var(--surface); padding:14px 16px; border-radius:8px; min-width:0; }
.wide { grid-column:1/-1; }
dl { display:flex; gap:12px 24px; flex-wrap:wrap; margin-top:14px; }
dd { font-size:18px; font-weight:600; letter-spacing:-.035em; font-variant-numeric:tabular-nums; }
.pos,.good { color:var(--pos); } .neg,.bad { color:var(--neg); }
table { width:100%; border-collapse:collapse; margin-top:10px; font-size:12px; font-variant-numeric:tabular-nums; }
td,th { text-align:left; padding:6px 8px; overflow-wrap:anywhere; }
td:first-child,th:first-child { padding-left:0; }
td:last-child,th:last-child { text-align:right; padding-right:0; }
th { color:var(--muted); font-size:11px; font-weight:600; }
@media (max-width:760px) { .grid { grid-template-columns:1fr; } }
</style></head>
<body>
<header><h1>Combo arb monitor</h1><p class="muted" id="hdr">Loading...</p></header>
<main id="main"></main>
<script>
const esc = s => String(s ?? "").replace(/[&<>"]/g, c => ({"&":"&amp;","<":"&lt;",">":"&gt;",'"':"&quot;"}[c]));
const sg = (x, d=2) => (x === undefined || x === null) ? "–" : (x > 0 ? "+" : "") + num(x, d);
const num = (x, d=0) => (x === undefined || x === null) ? "–" : Number(x).toLocaleString(undefined,{maximumFractionDigits:d,minimumFractionDigits:d});
const dur = s => { s = Math.max(0, s|0); const h = (s/3600)|0, m = ((s%3600)/60)|0; return h ? `${h}h ${m}m` : `${m}m ${s%60}s`; };
const kv = (k, v, cls="") => `<div><dt>${esc(k)}</dt><dd class="${cls}">${v}</dd></div>`;
const TITLES = {poly: "cmb-poly · Hetzner ASH · Polymarket", kalshi: "cmb-kalshi · Hetzner ASH · Kalshi"};

function hostCard(name, h) {
  if (!h.ok) return `<section class="card wide"><h2>${TITLES[name]}</h2><p class="bad" style="margin-top:8px">Unreachable: ${esc(h.error)}</p></section>`;
  const s = h.status || {}, p = s.paper || {}, link = s.link || {};
  const agree = (s.book_agree||0) + (s.book_disagree||0);
  const agreePct = agree ? 100 * s.book_agree / agree : null;
  const kill = p.kill === true;
  let out = `<section class="card wide"><h2>${TITLES[name]}</h2>
  <p class="muted">venues ${esc(s.venues)} · layers ${esc(s.layers)} · up ${dur(s.uptime_s)} · status fetched in ${h.ms} ms</p><dl>
  ${kv("Kill switch", kill ? "ENGAGED" : "off", kill ? "bad" : "good")}
  ${kv("Link", link.up ? `up (${esc(link.role)})` : (link.role ? "DOWN" : "–"), link.up ? "good" : "bad")}
  ${kv("Blocks", num(s.blocks))}
  ${kv("Books valid", `${num(s.books_valid)} / ${num(s.books)}`)}
  ${kv("Book agreement", agreePct === null ? "–" : num(agreePct,1) + "%", agreePct !== null && agreePct < 97 ? "bad" : "")}
  ${kv("Windows", num(p.windows))}
  ${kv("Acts", num(p.acts))}
  ${kv("Breaches", num(p.breaches), p.breaches ? "bad" : "")}
  ${kv("eval p50 / p99 µs", `${num(s.eval_us?.p50)} / ${num(s.eval_us?.p99)}`)}
  ${kv("Recorder lines", num(s.recorder_lines))}
  </dl>`;
  const feeds = s.feeds || [];
  if (feeds.length) {
    out += `<table><thead><tr><th>Feed</th><th>State</th><th>Frames</th><th>Reconnects</th><th>Last frame</th><th>Error</th></tr></thead><tbody>` +
      feeds.map(f => `<tr><td>${esc(f.name)}</td><td class="${f.connected?"good":"bad"}">${f.connected?"connected":"down"}</td>
      <td>${num(f.frames)}</td><td>${num(f.reconnects)}</td><td>${f.rx_age_ms < 0 ? "never" : num(f.rx_age_ms/1000,1)+" s ago"}</td><td>${esc(f.error)}</td></tr>`).join("") +
      `</tbody></table>`;
  }
  const models = p.models || {}, rows = [];
  for (const [m, layers] of Object.entries(models))
    for (const [l, v] of Object.entries(layers))
      rows.push(`<tr><td>${esc(m)}</td><td>${esc(l)}</td><td>${num(v.portfolios)}</td><td>${num(v.full)}/${num(v.partial)}/${num(v.broken)}</td>
      <td>${num(v.settled)}</td><td>${sg(v.guaranteed,2)}</td><td>${sg(v.t_unclustered,2)}</td><td>${num(v.tripwires)}</td><td>${sg(v.pnl,2)}</td></tr>`);
  out += rows.length
    ? `<table><thead><tr><th>Fill model</th><th>Layer</th><th>Portfolios</th><th>Full/part/broken</th><th>Settled</th><th>Guaranteed $</th><th>t</th><th>Tripwires</th><th>Paper P&amp;L $</th></tr></thead><tbody>${rows.join("")}</tbody></table>`
    : `<p class="muted" style="margin-top:10px">No paper portfolios yet.</p>`;
  if (link.role) out += `<p class="muted" style="margin-top:10px">link: sent ${num(link.sent)} · received ${num(link.received)} · requests ${num(link.requests)} · results ${num(link.results)} · reconnects ${num(link.reconnects)} · rejected hellos ${num(link.rejected_hellos)}</p>`;
  return out + `</section>`;
}

// Gains green, losses red: a td or dd whose text is a signed, non-zero number gets pos or neg.
const SIGNED = /^\$?([+\-\u2212])\$?(\d[\d,]*(?:\.\d+)?)/;
function tone() {
  document.querySelectorAll("td, dd").forEach((e) => {
    if (e.classList.contains("good") || e.classList.contains("bad")) return;
    e.classList.remove("pos", "neg");
    const m = SIGNED.exec(e.textContent.trim());
    if (m && parseFloat(m[2].replace(/,/g, "")) !== 0) e.classList.add(m[1] === "+" ? "pos" : "neg");
  });
}
async function tick() {
  try {
    const r = await fetch("api", {cache: "no-store"}); const d = await r.json();
    document.getElementById("main").innerHTML = `<div class="grid">${hostCard("poly", d.hosts.poly)}${hostCard("kalshi", d.hosts.kalshi)}</div>`;
    tone();
    document.getElementById("hdr").textContent = `Paper only · updated ${new Date(d.at*1000).toLocaleTimeString()} · refreshes every 5 s · kill switch: POST /kill on the host, or touch $CMB_STATE_DIR/KILL`;
  } catch (e) { document.getElementById("hdr").textContent = "Monitor unreachable: " + e; }
}
tick(); setInterval(tick, 5000);
</script></body></html>"""


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        path = self.path.split("?")[0]
        if path in ("/", "/index.html"):
            body, ctype = PAGE.encode(), "text/html; charset=utf-8"
        elif path == "/api":
            body = json.dumps({"at": int(time.time()), "hosts": {k: fetch(u) for k, u in SOURCES.items()}}).encode()
            ctype = "application/json"
        else:
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Type", ctype)
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *a):
        pass


if __name__ == "__main__":
    ThreadingHTTPServer((BIND, PORT), Handler).serve_forever()
