#!/usr/bin/env python3
"""Read-only relay on Hetzner: GET /status from cmb-kalshi (127.0.0.1:8097),
served on the WireGuard address 10.66.0.2:8098 for the Contabo monitor.
Anything other than GET /status gets 404, so POST /kill never crosses it."""
import os
import urllib.request
from http.server import BaseHTTPRequestHandler, HTTPServer

BIND = os.environ.get("CMB_RELAY_BIND", "10.66.0.2")
PORT = int(os.environ.get("CMB_RELAY_PORT", "8098"))
UPSTREAM = os.environ.get("CMB_RELAY_UPSTREAM", "http://127.0.0.1:8097/status")


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path.split("?")[0] != "/status":
            self.send_error(404)
            return
        try:
            with urllib.request.urlopen(UPSTREAM, timeout=2) as r:
                body, code = r.read(), 200
        except Exception as e:
            body, code = ('{"error":"cmb-kalshi status unreachable: %s"}' % type(e).__name__).encode(), 502
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *a):
        pass


if __name__ == "__main__":
    HTTPServer((BIND, PORT), Handler).serve_forever()
