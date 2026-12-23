"""Stdlib-only SQLite HTTP wrapper for the legacy standalone Turso container."""

import glob
import json
import os
import signal
import sqlite3
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

DB_PATH = os.getenv("TURSO_DATABASE_PATH", "/data/cowabunga.db")
LISTEN_ADDR = os.getenv("TURSO_LISTEN_ADDR", "0.0.0.0:8080")
MAX_BODY_BYTES = 1024 * 1024


def init_db():
    parent = os.path.dirname(DB_PATH)
    if parent:
        os.makedirs(parent, exist_ok=True)
    conn = sqlite3.connect(DB_PATH, timeout=15)
    try:
        conn.execute("PRAGMA foreign_keys = ON;")
        for path in sorted(glob.glob("/migrations/*.sql")):
            with open(path, "r", encoding="utf-8") as f:
                conn.executescript(f.read())
        conn.commit()
    finally:
        conn.close()


class Handler(BaseHTTPRequestHandler):
    def log_message(self, fmt, *args):
        pass

    def _json(self, status, obj):
        body = json.dumps(obj).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path == "/health":
            self._json(200, {"status": "healthy", "database": "turso"})
        else:
            self._json(404, {"detail": "Not found"})

    def do_POST(self):
        if self.path != "/query":
            self._json(404, {"detail": "Not found"})
            return
        try:
            length = int(self.headers.get("Content-Length", "0"))
        except ValueError:
            length = 0
        if length <= 0 or length > MAX_BODY_BYTES:
            self._json(400, {"detail": "Invalid Content-Length"})
            return
        try:
            body = json.loads(self.rfile.read(length).decode("utf-8"))
            query = body.get("query") if isinstance(body, dict) else None
            params = body.get("params", []) if isinstance(body, dict) else []
            if (
                not isinstance(query, str)
                or not query.strip()
                or not isinstance(params, list)
            ):
                self._json(
                    400,
                    {
                        "detail": "Body requires non-empty string 'query' and optional list 'params'"
                    },
                )
                return
        except (ValueError, UnicodeDecodeError):
            self._json(400, {"detail": "Invalid JSON body"})
            return

        conn = sqlite3.connect(DB_PATH, timeout=15)
        try:
            conn.row_factory = sqlite3.Row
            cur = conn.execute(query, params)
            rows = cur.fetchall()
            conn.commit()
            self._json(200, {"data": [dict(r) for r in rows]})
        except sqlite3.Error as exc:
            self._json(400, {"detail": str(exc)})
        finally:
            conn.close()


def main():
    signal.signal(signal.SIGTERM, lambda *_: os._exit(0))
    signal.signal(signal.SIGINT, lambda *_: os._exit(0))
    init_db()
    host, _, port_s = LISTEN_ADDR.rpartition(":")
    host = host or "0.0.0.0"
    port = int(port_s or "8080")
    server = ThreadingHTTPServer((host, port), Handler)
    server.daemon_threads = True
    print(f"Turso SQLite HTTP API listening on {host}:{port}", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()


if __name__ == "__main__":
    main()
