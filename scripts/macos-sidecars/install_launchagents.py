#!/usr/bin/env python3
import os
import plistlib
import subprocess
import time
import urllib.request

HOME = os.path.expanduser("~")
SIDECAR = os.path.join(HOME, ".local/share/cowabungaai/sidecars")
MODELS = os.path.join(SIDECAR, "models")
BIN = os.path.join(SIDECAR, "bin")
LLAMA = os.path.join(HOME, "llama.cpp/build/bin/llama-server")
AGENTS = os.path.join(HOME, "Library/LaunchAgents")

specs = [
    (
        "ai.cowabungaai.vision",
        [
            LLAMA,
            "-m",
            os.path.join(MODELS, "Qwen2.5-VL-3B-Instruct-Q4_K_M.gguf"),
            "--mmproj",
            os.path.join(MODELS, "mmproj-Qwen2.5-VL-3B-Instruct-Q8_0.gguf"),
            "--host",
            "127.0.0.1",
            "--port",
            "8340",
            "-ngl",
            "99",
            "-c",
            "16384",
            "-np",
            "1",
            "--alias",
            "Qwen2.5-VL-3B-Instruct",
        ],
        {},
        "vision.log",
    ),
    (
        "ai.cowabungaai.embeddings",
        [
            LLAMA,
            "-m",
            os.path.join(MODELS, "bge-small-en-v1.5-q8_0.gguf"),
            "--embedding",
            "--embd-normalize",
            "2",
            "-c",
            "512",
            "-t",
            "4",
            "-ngl",
            "0",
            "--host",
            "127.0.0.1",
            "--port",
            "8341",
            "--alias",
            "bge-small-en-v1.5",
        ],
        {},
        "embeddings.log",
    ),
    (
        "ai.cowabungaai.sandbox",
        [
            os.path.join(SIDECAR, "sandbox-venv/bin/python"),
            os.path.join(BIN, "sandbox_server.py"),
        ],
        {"SANDBOX_PORT": "8342"},
        "sandbox.log",
    ),
    (
        "ai.cowabungaai.stt",
        [
            "/opt/homebrew/bin/whisper-server",
            "-m",
            os.path.join(MODELS, "ggml-base.en.bin"),
            "--host",
            "127.0.0.1",
            "--port",
            "8343",
            "-l",
            "en",
            "-t",
            "8",
            "--inference-path",
            "/v1/audio/transcriptions",
        ],
        {},
        "stt.log",
    ),
    (
        "ai.cowabungaai.tts",
        [
            os.path.join(SIDECAR, "tts-venv/bin/python"),
            os.path.join(BIN, "kokoro_server.py"),
        ],
        {
            "KOKORO_PORT": "8344",
            "KOKORO_MODEL": os.path.join(MODELS, "kokoro-v1.0.onnx"),
            "KOKORO_VOICES": os.path.join(MODELS, "voices-v1.0.bin"),
        },
        "tts.log",
    ),
]

for label, args, env, logname in specs:
    plist = {
        "Label": label,
        "ProgramArguments": args,
        "RunAtLoad": True,
        "KeepAlive": True,
        "ProcessType": "Interactive",
        "WorkingDirectory": SIDECAR,
        "StandardOutPath": os.path.join(SIDECAR, "logs", logname),
        "StandardErrorPath": os.path.join(SIDECAR, "logs", logname),
        "ThrottleInterval": 10,
    }
    if env:
        plist["EnvironmentVariables"] = env
    path = os.path.join(AGENTS, label + ".plist")
    with open(path, "wb") as f:
        plistlib.dump(plist, f)
    subprocess.run(["launchctl", "bootout", f"gui/501/{label}"], capture_output=True)
    subprocess.run(["launchctl", "enable", f"gui/501/{label}"], capture_output=True)
    ok = False
    for _ in range(20):
        r = subprocess.run(
            ["launchctl", "bootstrap", "gui/501", path], capture_output=True, text=True
        )
        if r.returncode == 0:
            ok = True
            break
        time.sleep(1)
    print(label, "bootstrapped ok" if ok else "bootstrap failed")

print("Waiting for services to become healthy...")
checks = {
    "vision": "http://127.0.0.1:8340/health",
    "embeddings": "http://127.0.0.1:8341/health",
    "sandbox": "http://127.0.0.1:8342/health",
    "stt": "http://127.0.0.1:8343/",
    "tts": "http://127.0.0.1:8344/health",
}
deadline = time.time() + 120
remaining = dict(checks)
while remaining and time.time() < deadline:
    for name, url in list(remaining.items()):
        try:
            with urllib.request.urlopen(url, timeout=3) as resp:
                if resp.status < 500:
                    print(name, "UP", resp.status)
                    del remaining[name]
        except Exception:
            pass
    if remaining:
        time.sleep(3)
print("Remaining down:", remaining)
