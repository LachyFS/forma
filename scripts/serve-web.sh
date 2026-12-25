#!/usr/bin/env bash
# Serve web/dist/ on http://127.0.0.1:${PORT:-8080}/ with the MIME types the
# page needs (application/wasm for streaming compilation, text/javascript
# for the ES modules). The single-threaded build uses no SharedArrayBuffer,
# so no COOP/COEP headers are needed. localhost counts as a secure context,
# which WebGPU and WebMCP both require; anything else must be HTTPS.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
dir="${1:-$root/web/dist}"
port="${PORT:-8080}"

if [ ! -f "$dir/index.html" ]; then
  echo "$dir/index.html is missing; run scripts/build-web.sh first" >&2
  exit 1
fi

exec python3 - "$dir" "$port" <<'PY'
import http.server
import sys

directory, port = sys.argv[1], int(sys.argv[2])


class Handler(http.server.SimpleHTTPRequestHandler):
    extensions_map = {
        **http.server.SimpleHTTPRequestHandler.extensions_map,
        ".wasm": "application/wasm",
        ".js": "text/javascript",
        ".mjs": "text/javascript",
        ".html": "text/html; charset=utf-8",
        ".json": "application/json",
    }

    def __init__(self, *args, **kwargs):
        super().__init__(*args, directory=directory, **kwargs)

    def end_headers(self):
        # Always fetch the latest build while iterating.
        self.send_header("Cache-Control", "no-cache")
        super().end_headers()


server = http.server.ThreadingHTTPServer(("127.0.0.1", port), Handler)
print(f"Serving {directory} at http://127.0.0.1:{port}/", flush=True)
try:
    server.serve_forever()
except KeyboardInterrupt:
    pass
PY
