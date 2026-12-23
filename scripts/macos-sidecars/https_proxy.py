#!/usr/bin/env python3
"""Loopback-targeted TLS reverse proxy giving LAN browsers a secure context."""

import http.client
import os
import ssl
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

BASE = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CERT = os.environ.get("TLS_CERT", os.path.join(BASE, "tls", "cert.pem"))
KEY = os.environ.get("TLS_KEY", os.path.join(BASE, "tls", "key.pem"))
UPSTREAM_HOST = os.environ.get("TLS_UPSTREAM_HOST", "127.0.0.1")
UPSTREAM_PORT = int(os.environ.get("TLS_UPSTREAM_PORT", "3000"))
PORT = int(os.environ.get("TLS_PROXY_PORT", "3443"))

HOP_HEADERS = {
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
}


class ProxyHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):
        pass

    def do_GET(self):
        self._proxy()

    def do_POST(self):
        self._proxy()

    def do_PUT(self):
        self._proxy()

    def do_DELETE(self):
        self._proxy()

    def do_PATCH(self):
        self._proxy()

    def do_OPTIONS(self):
        self._proxy()

    def _proxy(self):
        length = int(self.headers.get("Content-Length", "0") or "0")
        body = self.rfile.read(length) if length > 0 else None
        conn = http.client.HTTPConnection(UPSTREAM_HOST, UPSTREAM_PORT, timeout=600)
        headers = {}
        for k, v in self.headers.items():
            lk = k.lower()
            if lk in HOP_HEADERS or lk == "content-length":
                continue
            if lk == "accept-encoding":
                headers[k] = "identity"
            else:
                headers[k] = v
        headers["X-Forwarded-Proto"] = "https"
        try:
            conn.request(self.command, self.path, body=body, headers=headers)
            resp = conn.getresponse()
        except Exception:
            self.send_response(502)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", "40")
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(b'{"error":{"message":"upstream unavailable"}}')
            self.close_connection = True
            conn.close()
            return

        ctype = resp.getheader("Content-Type") or ""
        is_stream = "text/event-stream" in ctype
        out_len = resp.getheader("Content-Length")
        self.send_response(resp.status)
        for k, v in resp.getheaders():
            lk = k.lower()
            if (
                lk in HOP_HEADERS
                or lk == "content-length"
                or lk == "content-security-policy"
            ):
                continue
            self.send_header(k, v)
        if out_len is not None and not is_stream:
            self.send_header("Content-Length", out_len)
        self.send_header("Connection", "close")
        self.end_headers()
        self.close_connection = True
        try:
            while True:
                chunk = resp.read1(8192)
                if not chunk:
                    break
                self.wfile.write(chunk)
                if is_stream or out_len is None:
                    self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError, TimeoutError):
            pass
        finally:
            conn.close()


class ThreadingServer(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True
    request_queue_size = 64

    def process_request_thread(self, request, client_address):
        try:
            request.settimeout(15)
            tls_sock = self.ssl_context.wrap_socket(request, server_side=True)
            tls_sock.settimeout(None)
        except Exception:
            try:
                request.close()
            except Exception:
                pass
            return
        try:
            super().process_request_thread(tls_sock, client_address)
        finally:
            try:
                tls_sock.close()
            except Exception:
                pass


if __name__ == "__main__":
    server = ThreadingServer(("0.0.0.0", PORT), ProxyHandler)
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain(certfile=CERT, keyfile=KEY)
    server.ssl_context = ctx
    server.serve_forever()
