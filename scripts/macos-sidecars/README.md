# macOS Sidecar Services (Pack 3)

These lightweight loopback-only services run on Mac Studio alongside the native
Qwen4 `llama-server` instances (ports 8320-8322 and load balancer 8330). Every
sidecar binds `127.0.0.1` so external clients only ever reach them through the
authenticated `cowabunga-api` service on port 8080.

| Port | LaunchAgent | Purpose |
| --- | --- | --- |
| 8340 | `ai.cowabungaai.vision` | Qwen2.5-VL-3B-Instruct Q4_K_M with mmproj Q8_0 (`llama-server --alias Qwen2.5-VL-3B-Instruct`, 16k context) |
| 8341 | `ai.cowabungaai.embeddings` | `bge-small-en-v1.5` Q8_0 (`llama-server --embedding --embd-normalize 2`, 384-dim vectors) |
| 8342 | `ai.cowabungaai.sandbox` | `sandbox_server.py` Python runner inside `/usr/bin/sandbox-exec` (no network, restricted file reads/writes) with matplotlib plot artifacts |
| 8343 | `ai.cowabungaai.stt` | Homebrew `whisper.cpp` `whisper-server` with `ggml-base.en.bin` and `--inference-path /v1/audio/transcriptions` |
| 8344 | `ai.cowabungaai.tts` | `kokoro_server.py` wrapping `kokoro-onnx` with `kokoro-v1.0.onnx` and `voices-v1.0.bin` (OpenAI `/v1/audio/speech`, WAV PCM16) |
| 3443 | `ai.cowabungaai.https` | `https_proxy.py` self-signed TLS reverse proxy to UI `127.0.0.1:3000` giving LAN browsers a secure context for `getUserMedia` and service workers |

Base directory: `~/.local/share/cowabungaai/sidecars` with `models/`, `bin/`,
`logs/`, `sandbox-tmp/`, `tts-venv/`, and `sandbox-venv/`.

## Setup and management

1. Copy the `.py` files in this directory into `$BASE/bin/` (except
   `sandbox_runner.py`, which also goes in `bin/`).
2. Download the models listed above into `$BASE/models/`.
3. Create `tts-venv` (`pip install kokoro-onnx soundfile numpy`) and `sandbox-venv`
   (`pip install matplotlib numpy`) with Homebrew `python3.12`.
4. Install Homebrew whisper.cpp: `brew install whisper.cpp`.
5. Run `python3 bin/install_launchagents.py` (or `python3 bin/reload_agents.py
   ai.cowabungaai.<name>` to reload one service after editing its plist). Always use
   `bootout` plus `bootstrap` with retry (never bare `kickstart -k` for plist
   environment or argument changes).
6. Optional demo MCP server: `mcp_demo_server.py` is a newline-delimited JSON-RPC
   stdio MCP server offering `roll_dice`, `word_stats`, and `set_reminder_tag`.

API environment wiring on Mac Studio (`ai.cowabungaai.api` plist):
`COWABUNGA_HTTP_MODELS` adds Spark vLLM and local vision models,
`COWABUNGA_VISION_MODELS` marks vision-capable IDs, `COWABUNGA_EMBEDDINGS_BASE_URL`,
`COWABUNGA_STT_BASE_URL`, `COWABUNGA_TTS_BASE_URL`, `COWABUNGA_SANDBOX_BASE_URL` point
to these loopback ports, and `COWABUNGA_BACKEND_SLOTS` lists Qwen4 slot health URLs.

HTTPS uses `~/.local/share/cowabungaai/sidecars/tls/{cert.pem,key.pem}` generated with
`/usr/bin/openssl req -x509` (SAN IP `192.168.2.9`, `127.0.0.1`, DNS `localhost` and
`andrewhs-Mac-Studio.local`). TLS handshake runs inside each worker thread so
idle TCP probes cannot block new connections. Plain HTTP on port 3000 remains
unchanged; browsers without a trusted cert can use SSH port-forwarding to
`http://localhost:3000` for a secure context without cert warnings.
