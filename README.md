![CowabungaAI](./cowabungaai_logo.png)

[![OpenSSF Scorecard](https://api.securityscorecards.dev/projects/github.com/awdemos/cowabungaai/badge)](https://api.securityscorecards.dev/projects/github.com/awdemos/cowabungaai)

## CowabungaAI

CowabungaAI is a Rust-native inference-as-a-service platform. It serves an OpenAI-compatible inference API, per-key authentication, model routing and fallbacks, quotas, tool and RAG services, and a full chat WebUI from two native Rust binaries (`cowabunga-api` and `cowabunga-ui`) backed by libSQL/Turso storage.

You do not need Kubernetes, Docker, Python, or an external identity provider to run the core platform. Point the Rust API at any reachable OpenAI-compatible HTTP inference server, such as `llama-server` (llama.cpp), vLLM's OpenAI server, Ollama, or another OpenAI-compatible endpoint, and it becomes a multi-tenant inference service with keys, usage accounting, and a complete WebUI.

Optional deployment paths include OCI containers on Chainguard base images, Helm and Zarf packages for Kubernetes or air-gapped environments, and gRPC model backends built with the Rust SDK.

## Table of Contents

- [Highlights](#highlights)
- [Architecture](#architecture)
- [Quick Start (Native Rust)](#quick-start-native-rust)
- [Configuration](#configuration)
- [Authentication and Security](#authentication-and-security)
- [HTTP API](#http-api)
- [WebUI](#webui)
- [macOS Sidecars (Vision, Embeddings, Voice, Sandbox)](#macos-sidecars-vision-embeddings-voice-sandbox)
- [Containers and Chainguard Images](#containers-and-chainguard-images)
- [Helm and Zarf Deployment (Optional)](#helm-and-zarf-deployment-optional)
- [Repository Layout](#repository-layout)
- [Development and Testing](#development-and-testing)
- [Contributing and Community](#contributing-and-community)

## Highlights

- **Native Rust control plane**: `cowabunga-api` (Axum) and `cowabunga-ui` (Leptos SSR shell with modular ES frontend) build to standalone binaries.
- **OpenAI-compatible HTTP inference backends**: `OpenAiCompatBackend` talks to any `/v1/chat/completions` server, including llama.cpp and vLLM, with SSE streaming and tool calls. Register one model with `COWABUNGA_MODEL_BASE_URL` or many models at once with `COWABUNGA_HTTP_MODELS`.
- **Optional gRPC model SDK**: the Rust `cowabunga-sdk` and `cowabunga-repeater` crates support gRPC model backends via `COWABUNGA_GRPC_MODELS`. A gRPC model ID owns its name in the registry and cannot be shadowed by an HTTP model.
- **Multi-model operations**: model Arena (blind A/B with win-rate and throughput leaderboard), Council synthesis, multi-candidate compare, user-defined routing rules, and pre-response automatic failover chains.
- **Inference service guardrails**: SHA-256 hashed API keys, per-key request/token quotas, sliding-window rate limits, stream and non-stream concurrency caps, `max_tokens` ceilings, and non-stream timeouts.
- **Persistent per-principal state**: libSQL (local file, `libsql://` or `https://` Turso URLs) with transactional versioned migrations (`V1` through `V5`), per-user chat sync, documents, embeddings, shares, schedules, feedback, and preferences.
- **WebUI**: branching and edit-and-resend, inline rename, folders/pins/tags, Prompt Editor with live variable preview and revision history, personas, JSON Schema output with Repair JSON, hybrid BM25 plus embedding RAG with collections and `@` mentions, web search citations with SearXNG, MCP/OpenAPI/sandboxed Python tools with human approval, neural TTS/STT and hands-free voice mode, live share links with comments, SSE cross-browser sync, Incognito mode, schedules, backup/restore, admin dashboard, eval harness, Zen mode, themes, and PWA offline shell.
- **Inference backends on supported platforms**: `llama.cpp`, vLLM, or external OpenAI-compatible endpoints. Legacy gRPC Python model backend packages remain in `packages/` for existing Zarf deployments.

## Architecture

```text
Browser / OpenAI clients
        |
        v
cowabunga-ui (Rust :3000)     <-- same-origin /ui-api/* proxies and SSE, cookie or Bearer auth
        |
        v
cowabunga-api (Rust :8080)    <-- OpenAI HTTP API, API-key auth, quotas, chat guards, tools/RAG/MCP/audio
        |             |                  |
        v             v                  v
libSQL / Turso      HTTP OpenAI      Local sidecars (loopback only)
persistence         backends        vision, embeddings, STT, TTS, code sandbox
                    (llama.cpp,
                     vLLM, Ollama)
```

Why run your own inference service:

- **Data control**: prompts, documents, and chat history stay on your own infrastructure instead of a third-party API.
- **Cost and predictability**: serve local models on your own GPUs or Apple Silicon memory without per-token API billing or constant WAN dependence.
- **Drop-in compatibility**: OpenAI-style `/openai/v1/chat/completions` and `/openai/v1/models` endpoints work with existing SDKs by pointing `base_url` at `http://<host>:8080/openai/v1` (or your configured ingress prefix).
- **Air-gap and edge ready**: native binaries, local libSQL files, Chainguard minimal base images, and optional Zarf packages with data-injected weights.

## Quick Start (Native Rust)

Prerequisites:

- Rust toolchain `1.85` (pinned in `rust/rust-toolchain.toml`, install via `rustup`) with `rustfmt` and `clippy`.
- `protoc` on `PATH` (used by `prost-build` for the SDK crate).
- A reachable OpenAI-compatible inference server. For llama.cpp, start `llama-server` with `--host 127.0.0.1 --port 8330` and load a model whose alias or id matches your model setting.

### 1. Start the API

Development mode (in-memory storage, seeds the `test-key` API key, points at a local llama.cpp server on port `8330`):

```bash
make run-api
# Equivalent direct Cargo command:
cd rust && COWABUNGA_DEV_MODE=1 \
  COWABUNGA_MODEL=ThinkingCap-Qwen4-35B-A3B-Q4_K_M \
  COWABUNGA_UPSTREAM_MODEL=ThinkingCap-Qwen4-35B-A3B-Q4_K_M \
  COWABUNGA_MODEL_BASE_URL=http://127.0.0.1:8330/v1 \
  cargo run -p cowabunga-api
```

For a different model name on your backend (for example `llama3.2` on Ollama port `11434`):

```bash
cd rust && COWABUNGA_DEV_MODE=1 \
  COWABUNGA_MODEL=llama3.2 COWABUNGA_UPSTREAM_MODEL=llama3.2 \
  COWABUNGA_MODEL_BASE_URL=http://127.0.0.1:11434/v1 \
  cargo run -p cowabunga-api
```

### 2. Start the WebUI

In a second terminal (for dev mode the login key is `test-key`; set `OPENAI_API_KEY` to match `COWABUNGA_API_KEY` if you configured one):

```bash
make run-ui
```

Open `http://127.0.0.1:3000`, sign in with the API key (`test-key` in default dev mode), and chat. When exposing the WebUI on a LAN IP or hostname, set `COWABUNGA_UI_BIND=0.0.0.0:3000` and add the hostname or IP to `COWABUNGA_UI_ALLOWED_HOSTS`.

### 3. Persistent production-style mode (non-dev)

Non-dev mode never falls back silently to in-memory storage. Use a local libSQL file path (or `libsql://`/`https://` TLS URL) and set an explicit API key:

```bash
mkdir -p data
cd rust && COWABUNGA_DEV_MODE=0 \
  TURSO_URL="$(pwd)/../data/cowabunga.db" \
  COWABUNGA_API_KEY="cb-local-$(openssl rand -hex 24)" \
  COWABUNGA_BIND=0.0.0.0:8080 \
  COWABUNGA_MODEL_BASE_URL=http://127.0.0.1:8330/v1 \
  cargo run --release -p cowabunga-api
```

On startup, local-file `LibsqlStorage` runs migrations `V1` through `V5` and seeds `COWABUNGA_API_KEY` with SHA-256 hash storage (`name = 'env-bootstrap'`). Rotating `COWABUNGA_API_KEY` revokes earlier `env-bootstrap` rows without touching operator-created keys, and revocations survive restart. All `env-bootstrap` keys map to one canonical operator `user_id` (preserving the pre-existing bootstrap `user_id` on upgrade) with `users.is_admin = TRUE`.

### Faster builds with Forge

[Forge](https://forge.prismsdk.dev/) native compilation targets are also wired into the `Makefile` and `rust/justfile`:

```bash
make build-forge      # forge build --release -p cowabunga-api
make build-ui-forge   # forge build --release -p cowabunga-ui
make run-forge        # build and run API with Forge
make run-ui-forge     # build and run Rust WebUI with Forge
```

## Configuration

### Core API environment variables

| Variable | Default | Purpose |
| --- | --- | --- |
| `COWABUNGA_BIND` | `0.0.0.0:8080` | API listen address (`PORT` fallback supported). |
| `COWABUNGA_DEV_MODE` | `0` | `1` enables dev mode and seeds `test-key`. Never enable on shared deployments. |
| `COWABUNGA_API_KEY` | unset | Bootstrap operator key. Seeded as SHA-256 hash in non-dev and also usable in dev. |
| `TURSO_URL` | unset | Local SQLite/libSQL file path (no `://`), or TLS `libsql://`/`https://` URL. Non-dev requires this (or explicit `COWABUNGA_ALLOW_INMEMORY=1` plus `COWABUNGA_API_KEY`). |
| `TURSO_AUTH_TOKEN` | unset | Token for remote `libsql://` or `https://` databases. |
| `COWABUNGA_MODEL` | `ThinkingCap-Qwen4-35B-A3B-Q4_K_M` | Public model ID clients pass in `model` and shown in `/openai/v1/models`. |
| `COWABUNGA_UPSTREAM_MODEL` | `COWABUNGA_MODEL` | Upstream model string sent to the HTTP backend. |
| `COWABUNGA_MODEL_BASE_URL` | `http://127.0.0.1:8330/v1` (no gRPC) | Base `/v1` URL of the primary OpenAI-compatible HTTP inference server. Leave unset only for pure gRPC mode. |
| `COWABUNGA_MODEL_API_KEY` | `qwen4` | Bearer token sent to upstream HTTP backends (many local servers ignore it). |
| `COWABUNGA_HTTP_MODELS` | unset | Extra HTTP models as `public=url` or `public=url@upstream_id`, comma-separated. Example: `spark=http://192.168.2.4:8320/v1,vision=http://127.0.0.1:8340/v1`. |
| `COWABUNGA_VISION_MODELS` | unset | Comma-separated model IDs allowed to accept image attachments. |
| `COWABUNGA_MODEL_CONTEXTS` | unset | Per-model context window overrides `name=tokens`, for example `qwen4=262144,vision=16384`. |
| `COWABUNGA_GRPC_MODELS` | unset | gRPC model endpoints as `name=http://host:port,...` (`http://`/`https://` URI required). |

### Chat guard limits (per API key)

| Variable | Default | Notes |
| --- | --- | --- |
| `COWABUNGA_CHAT_RATE_LIMIT` | `120` | Sliding-window chat POSTs per window (`0` disables). |
| `COWABUNGA_CHAT_RATE_WINDOW_SECS` | `60` | Rate window length in seconds. |
| `COWABUNGA_CHAT_CONCURRENCY_LIMIT` | `8` | Non-stream concurrent requests (`0` disables only concurrency cap). |
| `COWABUNGA_STREAM_CONCURRENCY_LIMIT` | `4` | Concurrent SSE streams held by permit for stream lifetime (`0` disables). |
| `COWABUNGA_NON_STREAM_TIMEOUT_SECS` | `90` | Non-stream upstream timeout (`0` falls back to `90`; `COWABUNGA_NON_STREAM_TIMEOUT_MS` takes precedence if > 0). |
| `COWABUNGA_CHAT_MAX_TOKENS` | `32768` | Server `max_tokens` ceiling. |

Daily per-key request and token quotas (`0` = unlimited) are managed through `POST /api/v1/admin/quotas` or the WebUI Admin dialog and enforced with HTTP `429` (`quota_exceeded`).

### Sidecar and search URLs

All default to loopback and can point to any reachable compatible service:

| Variable | Default | Used for |
| --- | --- | --- |
| `COWABUNGA_EMBEDDINGS_BASE_URL` | `http://127.0.0.1:8341` | OpenAI `/v1/embeddings` server (llama.cpp `--embedding` with bge-small) for hybrid RAG. |
| `COWABUNGA_STT_BASE_URL` | `http://127.0.0.1:8343` | Speech-to-text server with `/v1/audio/transcriptions` (whisper.cpp server). |
| `COWABUNGA_TTS_BASE_URL` | `http://127.0.0.1:8344` | Text-to-speech server with `/v1/audio/speech` (Kokoro sidecar). |
| `COWABUNGA_SANDBOX_BASE_URL` | `http://127.0.0.1:8342` | Code execution sandbox `/run` service. |
| `COWABUNGA_SEARCH_BASE_URL` | `http://127.0.0.1:18080` | SearXNG base URL for `/api/v1/tools/web_search`. |
| `COWABUNGA_BACKEND_SLOTS` | unset | Admin dashboard health probes as `name=http://host/health,...`. |

## Authentication and Security

The platform is Keycloak-free by default. Core inference authentication is Cowabunga API keys; UDS/Keycloak is only relevant if you explicitly deploy into a UDS Core environment.

- **WebUI login**: `/login` accepts an API key (validated against the API) and sets a session cookie (`cb_session`, `HttpOnly`, `SameSite=Lax`, plus `Secure` automatically on HTTPS). It never requires Keycloak. Logout deletes the session and clears only the presented cookie.
- **Persistent libSQL sessions**: set `COWABUNGA_INTERNAL_SESSION_SECRET` (high-entropy random hex) to the same value on `cowabunga-api` and `cowabunga-ui` to persist browser sessions in libSQL (`webui_sessions` table, migration V5). Cookie values are random tokens and only their SHA-256 hashes are used as lookup keys. The UI keeps a local in-memory cache for fast requests and falls back to `POST /internal/sessions/lookup` on the API after a UI restart, so restarting the WebUI does not log users out. When the secret is unset, sessions stay in-memory per UI process and internal endpoints return 404.
- **Internal session endpoints**: `/internal/sessions/put`, `/internal/sessions/lookup`, `/internal/sessions/delete`, and `/internal/oidc/session` live outside normal `auth_middleware` and require header `x-cowabunga-internal-secret` verified by constant-time SHA-256 comparison. Bind and restrict network exposure to trusted loopback/VPN.
- **Bearer API access**: `/openai/v1/*` and `/api/v1/*` protected endpoints require `Authorization: Bearer <key>` (or cookie/Bearer via `/ui-api/*`).
- **Key management**: `POST /openai/v1/keys` creates named keys for the caller's principal (`cb-` plus 64 hex characters). Plaintext is returned once; only the SHA-256 hash is persisted in `api_keys`. Maximum 50 active keys per user principal; the OIDC/session minter prunes old session keys to stay well below that limit.
- **Unified operator principal and roles**: `env-bootstrap` keys share one canonical operator `user_id` (preserving the existing active operator `user_id` on upgrade so stored chats and documents remain attached) and an `is_admin = TRUE` row in `users`. Non-bootstrap keys created for a user share that user's `user_id`. Global admin endpoints `GET /api/v1/admin/overview` and `POST /api/v1/admin/quotas` require `users.is_admin = TRUE` and return `403` otherwise; daily per-key quota enforcement in chat still applies to all users.
- **Principal isolation**: synced chats, documents, embeddings, collections, KV items, shares, schedules, and quotas are scoped to the owning `user_id` and cannot be read or mutated by other users. Because keys created under an admin `user_id` inherit account membership, use separate non-admin users for untrusted tools or teammates.
- **Storage fail-closed rules**: non-dev refuses `http://` or `ws://` remote database URLs and never auto-enables RAM storage. In-memory storage in non-dev requires both `COWABUNGA_ALLOW_INMEMORY=1` and a non-empty `COWABUNGA_API_KEY`.
- **Outbound SSRF defenses**: web search full-page fetches, OpenAPI URL imports/calls, and webhook URLs validate scheme and DNS-resolved IP ranges, block cloud metadata addresses and loopback/private ranges unless `allowPrivate` is explicitly enabled for a user-configured local integration, never follow cross-host redirects blindly (`redirect(Policy::none())`), and cap response bytes.
- **UI proxy safety**: the WebUI applies Host allowlist checks (`COWABUNGA_UI_ALLOWED_HOSTS`) and Origin/Fetch-Site CSRF checks on state-changing requests, builds an allowlisted chat payload (bounded `tools`, `top_k`, penalties, `stop`, `response_format`, image content parts), and scrubs upstream error bodies.
- **Browser secure contexts**: browsers allow `getUserMedia` and service workers only on HTTPS or `localhost`. Plain LAN HTTP still serves chat; use HTTPS or an SSH port-forward to `http://localhost:3000` for microphone and PWA install features.

### Optional OIDC SSO (Authorization Code + PKCE, off by default)

To add browser single sign-on with a small IdP such as [PocketID](https://github.com/pocket-id/pocket-id) or [Authelia](https://www.authelia.com/), or any standard OIDC provider, set the following on `cowabunga-ui` (and set `COWABUNGA_INTERNAL_SESSION_SECRET` on BOTH services so OIDC users receive sessions and session API keys):

| Variable | Default | Notes |
| --- | --- | --- |
| `COWABUNGA_INTERNAL_SESSION_SECRET` | unset | Required for OIDC login. Shared with `cowabunga-api` (64+ hex chars recommended). |
| `OIDC_ISSUER_URL` | unset | OIDC issuer URL. `https://` required except loopback `http://127.0.0.1` or `http://localhost` for testing. OIDC is disabled if this or `OIDC_CLIENT_ID` is unset. |
| `OIDC_CLIENT_ID` | unset | OIDC client ID registered at the IdP. |
| `OIDC_CLIENT_SECRET` | unset | Client secret for confidential clients. Omit for public PKCE clients. |
| `OIDC_REDIRECT_URL` | derived | Callback URL, default `<scheme>://<Host>/login/oidc/callback` using validated Host and forwarded proto. Register this exact URL at the IdP. |
| `OIDC_PROVIDER_NAME` | `Single Sign-On` | Label shown on the login button (`Sign in with <name>`). |
| `OIDC_TOKEN_AUTH_METHOD` | `basic` | `basic` (`client_secret_basic`) or `post` (`client_secret_post`). |
| `OIDC_ADMIN_EMAILS` | unset | Comma-separated verified email addresses granted `is_admin = TRUE` on login. |

When enabled, `/login` shows both the provider SSO button and the API-key form so access still works if the IdP is offline. The flow uses PKCE S256, one-time state and nonce checks (5-minute expiry), RS256 or ES256 ID token signature verification against the IdP JWKS (HS256 and `none` are rejected), and `iss`, `aud`, `exp`, and `nonce` validation. Discovery and JWKS documents are cached for 10 minutes with refetch on unknown `kid`. OIDC identities map to deterministic `user_id`s; each browser login mints a dedicated session API key revoked on logout (logging out one browser session does not revoke other sessions or user API keys). Without OIDC configured, `/login/oidc/start` and `/login/oidc/callback` return 404 and the login page shows only the API-key form.

## HTTP API

Public endpoints (no auth):

- `GET /healthz`, `GET /live`, `GET /ready` (readiness checks database and model backends).
- `GET /api/v1/shares/public/{token}` (rate-limited public share view, includes `live` and `comments`).
- `POST /api/v1/shares/public/{token}/comments` (rate-limited public comments).

Authenticated endpoints (`Authorization: Bearer`):

- Inference and models: `POST /openai/v1/chat/completions` (SSE or JSON), `GET /openai/v1/models`, `GET /openai/v1/models/{model}`. Responses carry `usage`, and model list entries include `context_window` and `capabilities`.
- Keys: `GET`/`POST /openai/v1/keys`, `DELETE`/`POST /openai/v1/keys/{id}`.
- Legacy OpenAI-compatible groups: `/openai/v1/threads`, `/openai/v1/messages`, `/openai/v1/assistants`, `/openai/v1/files`.
- Audio: `POST /openai/v1/audio/transcriptions` (JSON `audioBase64` converted to multipart for Whisper server) and `POST /openai/v1/audio/speech` (returns binary `audio/wav` bytes).
- Sync and shares: `GET /api/v1/chats`, `POST /api/v1/chats/sync` (transactional LWW merge and tombstone deletes), `DELETE /api/v1/chats/{id}`, `GET`/`POST /api/v1/shares`, `PUT`/`DELETE /api/v1/shares/{id}` (supports `live` links).
- Documents and RAG: `GET`/`POST /api/v1/files` (upload indexes embeddings best-effort and returns `embeddings: bool`), `DELETE /api/v1/files/{id}`, `POST /api/v1/rag/query` (`method: "hybrid"` or `"bm25"`), and `/api/v1/collections` CRUD.
- Tools and MCP: `POST /api/v1/tools/web_search`, `POST /api/v1/tools/run_code`, `/api/v1/mcp/servers` CRUD plus `/{id}/test`, `/api/v1/mcp/tools/list`, `/api/v1/mcp/call`, and `/api/v1/tools/openapi` import/list/call/delete.
- Automation and ops: `/api/v1/schedules` CRUD plus `POST /api/v1/schedules/{id}/run`, `GET /api/v1/events` (SSE per-principal events), `GET`/`PUT /api/v1/preferences`, `GET /api/v1/backup`, `POST /api/v1/restore`, `/api/v1/feedback` (`/export`), `/api/v1/admin/overview`, and `POST /api/v1/admin/quotas`.
- Whitelisted generic KV: `/api/v1/kv/{kind}` and `/api/v1/kv/{kind}/{id}` for `persona`, `routing_rule`, `eval_suite`, `eval_run`.

The WebUI proxies these same-origin under `/ui-api/*` for logged-in cookie sessions or Bearer callers (including binary `/ui-api/audio/speech` and SSE `/ui-api/events`).

## WebUI

`cowabunga-ui` serves an SSR HTML shell (Leptos component in `rust/crates/ui/src/app.rs`) plus ES modules (`app.js` core pipeline and `CowabungaCore` bridge, `pack3_logic.js` pure helpers, `pack3_chat.js` chat/orchestration/voice features, `pack3_admin.js` workspace/admin/tools features) and `style.css` with dark, light, and high-contrast themes.

Highlights:

- **Prompt Editor**: top-bar button, `Alt+P`, `/prompteditor`, or command palette. Edit chat system prompt or reusable templates, fill `{{variable}}` placeholders with live preview and token estimate, restore revision history, insert to composer, or run immediately. Templates sync with `/slash` commands.
- **Chat organization**: branching (bubble button, edit-and-resend, `/branch`), inline sidebar rename, pin, folders, tags, search, drafts autosaved per chat, and Incognito memory-only threads.
- **Sampling controls**: per-chat `temperature`, `top_p`, `top_k`, penalties, `seed`, `stop` sequences, reasoning effort, presets, and chat JSON schema mode.
- **Tools and grounding**: built-in calculator and clock tools, SearXNG web search with citations, hybrid RAG collections, MCP servers (stdio and HTTP), OpenAPI tool imports, and Python sandbox tool with approval prompts and inline plot artifacts.

## macOS Sidecars (Vision, Embeddings, Voice, Sandbox)

For Mac Studio (Apple Silicon) deployments running native `llama-server` instances, `scripts/macos-sidecars/` provides loopback-only sidecar servers and LaunchAgent installers. All bind `127.0.0.1` so only the API proxy exposes them externally:

| Port | Sidecar | Backend |
| --- | --- | --- |
| `8340` | Vision | `llama-server` with Qwen2.5-VL GGUF and mmproj (`Qwen2.5-VL-3B-Instruct` alias). |
| `8341` | Embeddings | `llama-server --embedding` with bge-small (`bge-small-en-v1.5` 384-dim vectors). |
| `8342` | Code sandbox | `sandbox_server.py` running Python under `/usr/bin/sandbox-exec` seatbelt (no network, restricted file reads/writes, matplotlib auto-save). |
| `8343` | Whisper STT | Homebrew `whisper-server` with `--inference-path /v1/audio/transcriptions`. |
| `8344` | Kokoro TTS | `kokoro_server.py` wrapping `kokoro-onnx` (`/v1/audio/speech`, WAV PCM16). |
| `3443` | HTTPS proxy | `https_proxy.py` TLS reverse proxy to `127.0.0.1:3000` for secure-context browser mic and PWA. |

See `scripts/macos-sidecars/README.md` for setup, model downloads, and safe `bootout`/`bootstrap` reload procedures (`reload_agents.py`). On LAN networks, allow the Mac's subnet in `pf` or use loopback only.

## Containers and Chainguard Images

Rust service and migration images use Chainguard public base images pinned by digest:

- Builders: `cgr.dev/chainguard/rust` (`latest-dev`, includes `cargo-auditable` wrapper and `apk`).
- Runtimes: `cgr.dev/chainguard/glibc-dynamic` (`latest`) running as non-root `65532:65532`. `packages/api/Dockerfile` pre-creates and copies a `65532`-owned `/data` directory for local libSQL PVC mounts.
- Helper images: `cgr.dev/chainguard/curl` (`latest-dev`, pinned by digest in Turso migration job and Zarf `images` list) and pre-existing pinned `cgr.dev/chainguard/bash` init containers in backend charts.
- Python sidecar images: `packages/llm-stub/Dockerfile.tz-bridge` and `packages/turso/Dockerfile` use `cgr.dev/chainguard/python` (pinned by digest). The Turso wrapper is pure Python stdlib with zero pip installs and handles SIGTERM cleanly as PID 1.

Remaining non-Chainguard base or runtime images are intentional and limited to cases where public Chainguard does not offer a compatible anonymous-pull image:

| Component | Image / source | Reason it stays |
| --- | --- | --- |
| ML gRPC backends (`packages/llama-cpp-python`, `text-embeddings`, `text-embeddings-tiny`, `whisper`, `repeater`, `llm-stub/Dockerfile`, `legacy/cowabunga_sdk/Dockerfile`) | `ghcr.io/defenseunicorns/leapfrogai/python:3.11` and `3.11-dev` | These are minimal Wolfi-based Python 3.11 images. Backend wheels (`torch`, `numpy==1.26.4`, `onnxruntime==1.18.1`, `llama-cpp-python`) are pinned to the CPython 3.11 ABI and hardcode `python3.11` paths. Public Chainguard `python` is currently Python 3.15 (`python:3.11` tags are Chainguard Enterprise). |
| GPU vLLM backend (`packages/vllm/Dockerfile`) | `nvidia/cuda` | Requires vendor CUDA runtime/toolkit layers for GPU PyTorch/vLLM builds; public anonymous Chainguard catalog has no CUDA base image. |
| Kubernetes GPU node image (`packages/k3d-gpu/Dockerfile`) | `rancher/k3s`, `nvidia/cuda` | Vendor k3s and CUDA node/device stack images. |
| libSQL server (`packages/turso` chart) | `ghcr.io/tursodatabase/libsql-server` | Official vendor Rust libSQL server image. |
| API config sidecar (`packages/api/chart/values.yaml`) | `kiwigrid/k8s-sidecar` | Chainguard `k8s-sidecar` is not in the anonymous public catalog (returns `403`). |
| Local dev registry (`make local-registry`) | `registry:2` | Chainguard `registry` requires Enterprise auth (`403` anonymous). Used only as a local dev registry. |

Digest pins in Dockerfiles, Helm/Zarf files, and Makefile should be updated together so image lists match templates. Keep the unused-image list in Zarf packages clean (for example, the unused `alpine:3.19` reference in Turso was removed).

## Helm and Zarf Deployment (Optional)

`packages/` contains component charts and Zarf packages (`api`, `ui`, `turso`, `text-embeddings`, `text-embeddings-tiny`, `llama-cpp-python`, `vllm`, `whisper`, `repeater`, `llm-stub`, `k3d-gpu`). The API and UI charts package the Rust `cowabunga-api` and `cowabunga-ui` images and share a local libSQL file on a single-writer RWO PVC (`replicaCount: 1`, `Recreate` strategy). A pre-install/pre-upgrade migration Job runs the `migrate` binary with `TURSO_URL`.

Key chart rules (verified):

- Zarf variables must always have defaults so `ZARF_VAR_*` never renders a literal `###ZARF_VAR_...###`.
- Non-UDS deployments must not render `uds-package.yaml` or Istio templates from the API/UI charts.
- Migration Job and Deployment share the same local PVC-backed `TURSO_URL` file path (never `emptyDir`).
- Bundles set `COWABUNGA_GRPC_MODELS` for gRPC backends or `MODEL_BASE_URL` (`COWABUNGA_MODEL_BASE_URL`) for OpenAI HTTP backends; keep `MODEL`/`COWABUNGA_MODEL` and UI `DEFAULT_MODEL` equal to the public model registry key.

Use `make docker-api`, `make docker-ui`, `make build-api`, `make build-ui`, and `make local-registry` (requires `uds`/`zarf` and Podman/Docker) for the Zarf packaging flow. See `AGENTS.md` for detailed chart gotchas and environment notes.

## Repository Layout

```text
cowabungaai/
├── rust/
│   ├── crates/
│   │   ├── api/            # Rust OpenAI-compatible inference API (cowabunga-api)
│   │   ├── ui/             # Rust WebUI server, Leptos SSR shell, ES modules (cowabunga-ui)
│   │   ├── db/             # libSQL and memory Storage implementations and migrations
│   │   ├── models/         # Model registry configuration
│   │   ├── sdk/            # Rust protobuf/gRPC model SDK crate (cowabunga-sdk)
│   │   └── repeater/       # Minimal Rust gRPC echo backend for tests
│   ├── migrations/refinery # Embedded SQL migrations (V1..V5)
│   └── proto/              # Protobuf definitions for gRPC SDK
├── packages/               # Helm charts and Zarf packages (optional deploy path)
├── scripts/
│   ├── macos-sidecars/     # Loopback sidecar servers and LaunchAgent helpers
│   └── ...
├── legacy/                 # Optional legacy Python gRPC SDK and eval tooling
├── bundles/                # Optional UDS bundles
├── Makefile                # Native Rust, Forge, and optional Zarf build targets
└── AGENTS.md               # Verified operational rules for agents and maintainers
```

## Development and Testing

```bash
# Rust unit and integration suites for core crates
make test-rust
# Or directly:
cd rust && cargo test -p cowabunga-db -p cowabunga-api -p cowabunga-ui

# Format and lint
make lint-rust
cd rust && cargo clippy --workspace --all-targets -- -D warnings

# Node tests for WebUI logic (loads app.js via data URL, no bundler needed)
node --test rust/crates/ui/tests/app_logic.test.mjs \
  rust/crates/ui/tests/pack3_chat.test.mjs \
  rust/crates/ui/tests/pack3_logic.test.mjs

# Pre-commit hooks (requires Node >= 18 on PATH for js-syntax-check)
pre-commit run --all-files
```

`rust/justfile` also provides `check`, `build`, `test` (nextest), `lint`, `fmt`, `audit`, `dev-api`, and `dev-repeater` recipes.

## Contributing and Community

Please read [Contributing](.github/CONTRIBUTING.md), [Security Policies](.github/SECURITY.md), and [Code of Conduct](.github/CODE_OF_CONDUCT.md) before opening issues or pull requests. Search existing issues before filing duplicates.

**Sponsor CowabungaAI**: [GitHub Sponsors](https://github.com/sponsors/awdemos) keeps development moving. See [SPONSORS.md](./SPONSORS.md) for tiers and supporters.

CowabungaAI was forked from LeapfrogAI and now runs a Rust-native API and WebUI stack. Thanks to community contributors and organizations, including Defense Unicorns, Chainguard, Beast Code, and Exovera. To add an organization or suggest an improvement, [open a PR](https://github.com/awdemos/cowabungaai/compare).
