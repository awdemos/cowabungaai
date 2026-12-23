#!/usr/bin/env python3
"""Loopback-only sandboxed Python execution service using macOS seatbelt."""

import base64
import json
import os
import shutil
import signal
import subprocess
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

BASE_DIR = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TMP_ROOT = os.path.join(BASE_DIR, "sandbox-tmp")
os.makedirs(TMP_ROOT, exist_ok=True)
RUNNER_PATH = os.path.join(
    os.path.dirname(os.path.abspath(__file__)), "sandbox_runner.py"
)
PYTHON_BIN = os.environ.get(
    "SANDBOX_PYTHON", os.path.join(BASE_DIR, "sandbox-venv", "bin", "python")
)
PORT = int(os.environ.get("SANDBOX_PORT", "8342"))
SANDBOX_EXEC = "/usr/bin/sandbox-exec"
RUN_SLOTS = threading.BoundedSemaphore(4)
HOME_DIR = os.path.expanduser("~")

ARTIFACT_TYPES = {
    ".png": "image/png",
    ".svg": "image/svg+xml",
    ".csv": "text/csv",
    ".txt": "text/plain",
    ".json": "application/json",
}


def build_profile(work_dir, tmp_dir):
    return f"""(version 1)
(allow default)
(deny network*)
(deny file-write*)
(allow file-write* (literal "/dev/null") (subpath "{work_dir}") (subpath "{tmp_dir}"))
(deny file-read*
  (subpath "{HOME_DIR}/.ssh")
  (subpath "{HOME_DIR}/.aws")
  (subpath "{HOME_DIR}/.gnupg")
  (subpath "{HOME_DIR}/.config")
  (subpath "{HOME_DIR}/Library/Keychains")
  (subpath "{HOME_DIR}/Library/LaunchAgents")
  (literal "{BASE_DIR}/../cowabunga.db")
  (literal "{os.path.join(HOME_DIR, ".local/share/cowabungaai/cowabunga.db")}")
)
"""


def run_sandboxed(code, timeout_secs):
    timeout_secs = max(1, min(30, int(timeout_secs or 15)))
    started = time.time()
    work_dir = tempfile.mkdtemp(prefix="run-", dir=TMP_ROOT)
    real_work = os.path.realpath(work_dir)
    tmp_dir = os.path.join(real_work, ".tmp")
    mpl_dir = os.path.join(real_work, ".mpl")
    os.makedirs(tmp_dir, exist_ok=True)
    os.makedirs(mpl_dir, exist_ok=True)
    code_path = os.path.join(real_work, "user_code.py")
    with open(code_path, "w", encoding="utf-8") as f:
        f.write(code)
    profile = build_profile(real_work, tmp_dir)
    cmd = [
        SANDBOX_EXEC,
        "-p",
        profile,
        PYTHON_BIN,
        "-u",
        RUNNER_PATH,
        code_path,
        str(timeout_secs),
    ]
    env = {
        "PATH": os.path.dirname(PYTHON_BIN) + ":/opt/homebrew/bin:/usr/bin:/bin",
        "HOME": real_work,
        "TMPDIR": tmp_dir,
        "MPLCONFIGDIR": mpl_dir,
        "MPLBACKEND": "Agg",
        "PYTHONDONTWRITEBYTECODE": "1",
        "LANG": "en_US.UTF-8",
    }
    proc = None
    timed_out = False
    try:
        proc = subprocess.Popen(
            cmd,
            cwd=real_work,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            start_new_session=True,
        )
        try:
            out, err = proc.communicate(timeout=timeout_secs + 4)
        except subprocess.TimeoutExpired:
            timed_out = True
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            out, err = proc.communicate(timeout=10)
        exit_code = (
            -9
            if timed_out
            else (proc.returncode if proc.returncode is not None else -1)
        )
    finally:
        if proc is not None and proc.poll() is None:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except Exception:
                pass

    artifacts = []
    try:
        for name in sorted(os.listdir(real_work)):
            ext = os.path.splitext(name)[1].lower()
            if (
                ext not in ARTIFACT_TYPES
                or name.startswith(".")
                or name == "user_code.py"
            ):
                continue
            full = os.path.join(real_work, name)
            if not os.path.isfile(full):
                continue
            size = os.path.getsize(full)
            if size <= 0 or size > 2 * 1024 * 1024:
                continue
            with open(full, "rb") as f:
                b64 = base64.b64encode(f.read()).decode("ascii")
            artifacts.append(
                {"name": name, "mimeType": ARTIFACT_TYPES[ext], "dataBase64": b64}
            )
            if len(artifacts) >= 8:
                break
    except Exception:
        pass
    shutil.rmtree(real_work, ignore_errors=True)
    stdout_s = out.decode("utf-8", errors="replace")[-64000:]
    stderr_s = err.decode("utf-8", errors="replace")[-16000:]
    if timed_out:
        stderr_s = (stderr_s + f"\nExecution timed out after {timeout_secs}s.").strip()
    return {
        "ok": exit_code == 0 and not timed_out,
        "exitCode": exit_code,
        "stdout": stdout_s,
        "stderr": stderr_s,
        "artifacts": artifacts,
        "durationMs": int((time.time() - started) * 1000),
    }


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
        if self.path.startswith("/health"):
            self._json(200, {"ok": True})
        else:
            self._json(404, {"error": "not found"})

    def do_POST(self):
        if self.path not in ("/run", "/v1/run"):
            self._json(404, {"error": "not found"})
            return
        try:
            length = int(self.headers.get("Content-Length", "0"))
        except ValueError:
            length = 0
        if length <= 0 or length > 256 * 1024:
            self._json(
                413 if length > 256 * 1024 else 400, {"error": "invalid request size"}
            )
            return
        raw = self.rfile.read(length)
        try:
            body = json.loads(raw.decode("utf-8"))
        except Exception:
            self._json(400, {"error": "body must be JSON"})
            return
        code = body.get("code")
        if not isinstance(code, str) or not code.strip() or len(code) > 50000:
            self._json(400, {"error": "code must be 1..50000 characters"})
            return
        timeout_secs = body.get("timeout_secs", 15)
        try:
            timeout_secs = max(1, min(30, int(timeout_secs)))
        except Exception:
            timeout_secs = 15
        if not RUN_SLOTS.acquire(timeout=8):
            self._json(503, {"error": "sandbox is busy, try again shortly"})
            return
        try:
            result = run_sandboxed(code, timeout_secs)
        except Exception as exc:
            self._json(500, {"error": f"sandbox error: {type(exc).__name__}"})
            return
        finally:
            RUN_SLOTS.release()
        self._json(200, result)


if __name__ == "__main__":
    server = ThreadingHTTPServer(("127.0.0.1", PORT), Handler)
    server.serve_forever()
