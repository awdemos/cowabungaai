#!/usr/bin/env python3
"""Loopback-only OpenAI-compatible TTS server wrapping kokoro-onnx."""

import io
import json
import os
import threading
import wave
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import numpy as np
from kokoro_onnx import Kokoro

BASE_DIR = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
MODEL_PATH = os.environ.get(
    "KOKORO_MODEL", os.path.join(BASE_DIR, "models", "kokoro-v1.0.onnx")
)
VOICES_PATH = os.environ.get(
    "KOKORO_VOICES", os.path.join(BASE_DIR, "models", "voices-v1.0.bin")
)
PORT = int(os.environ.get("KOKORO_PORT", "8344"))

print(f"Loading Kokoro model from {MODEL_PATH}", flush=True)
kokoro = Kokoro(MODEL_PATH, VOICES_PATH)
lock = threading.Lock()
raw_voices = getattr(kokoro, "voices", None)
if raw_voices is not None and hasattr(raw_voices, "files"):
    available_voices = sorted(list(raw_voices.files))
elif isinstance(raw_voices, dict):
    available_voices = sorted(list(raw_voices.keys()))
else:
    available_voices = []
if not available_voices:
    available_voices = ["af_heart"]
print(f"Kokoro ready with {len(available_voices)} voices", flush=True)


def to_wav_bytes(samples, sample_rate):
    arr = np.asarray(samples, dtype=np.float32).reshape(-1)
    pcm = (np.clip(arr, -1.0, 1.0) * 32767.0).astype(np.int16)
    buf = io.BytesIO()
    with wave.open(buf, "wb") as wf:
        wf.setnchannels(1)
        wf.setsampwidth(2)
        wf.setframerate(int(sample_rate))
        wf.writeframes(pcm.tobytes())
    return buf.getvalue()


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
            self._json(200, {"ok": True, "voices": available_voices})
        elif self.path.startswith("/v1/models"):
            self._json(
                200,
                {
                    "object": "list",
                    "data": [
                        {
                            "id": "kokoro",
                            "object": "model",
                            "created": 0,
                            "owned_by": "kokoro-onnx",
                        }
                    ],
                },
            )
        elif self.path.startswith("/v1/voices"):
            self._json(200, {"voices": available_voices})
        else:
            self._json(404, {"error": "not found"})

    def do_POST(self):
        if not self.path.startswith("/v1/audio/speech"):
            self._json(404, {"error": "not found"})
            return
        try:
            length = int(self.headers.get("Content-Length", "0"))
        except ValueError:
            length = 0
        if length <= 0 or length > 100000:
            self._json(400, {"error": "invalid content length"})
            return
        raw = self.rfile.read(length)
        try:
            body = json.loads(raw.decode("utf-8"))
        except Exception:
            self._json(400, {"error": "body must be JSON"})
            return
        text = str(body.get("input", "")).strip()
        if not text or len(text) > 8000:
            self._json(400, {"error": "input must be 1..8000 characters"})
            return
        voice = str(body.get("voice", "af_heart") or "af_heart")
        if available_voices and voice not in available_voices:
            voice = (
                "af_heart" if "af_heart" in available_voices else available_voices[0]
            )
        try:
            speed = float(body.get("speed", 1.0) or 1.0)
        except (TypeError, ValueError):
            speed = 1.0
        speed = max(0.5, min(2.0, speed))
        try:
            with lock:
                samples, sample_rate = kokoro.create(
                    text, voice=voice, speed=speed, lang="en-us"
                )
            wav = to_wav_bytes(samples, sample_rate)
        except Exception as exc:
            self._json(500, {"error": f"TTS synthesis failed: {type(exc).__name__}"})
            return
        self.send_response(200)
        self.send_header("Content-Type", "audio/wav")
        self.send_header("Content-Length", str(len(wav)))
        self.end_headers()
        self.wfile.write(wav)


if __name__ == "__main__":
    server = ThreadingHTTPServer(("127.0.0.1", PORT), Handler)
    server.serve_forever()
