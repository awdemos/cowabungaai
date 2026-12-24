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
- [Resumable Runs, Routing, and Structured Outputs](#resumable-runs-routing-and-structured-outputs)
- [Observability, Cost, and Eval Gates](#observability-cost-and-eval-gates)
- [HTTP API](#http-api)
- [WebUI](#webui)
- [macOS Sidecars (Vision, Embeddings, Voice, Sandbox)](#macos-sidecars-vision-embeddings-voice-sandbox)
- [Prebuilt Docker Images (GHCR)](#prebuilt-docker-images-ghcr)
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
- **Persistent per-principal state**: libSQL (local file, `libsql://` or `https://` Turso URLs) with transactional versioned migrations (`V1` through `V6`), per-user chat sync, documents, embeddings, shares, schedules, feedback, and preferences.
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

On startup, local-file `LibsqlStorage` runs migrations `V1` through `V6` and seeds `COWABUNGA_API_KEY` with SHA-256 hash storage (`name = 'env-bootstrap'`). Rotating `COWABUNGA_API_KEY` revokes earlier `env-bootstrap` rows without touching operator-created keys, and revocations survive restart. All `env-bootstrap` keys map to one canonical operator `user_id` (preserving the pre-existing bootstrap `user_id` on upgrade) with `users.is_admin = TRUE`.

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
| `COWABUNGA_HTTP_MODELS` | unset | Extra HTTP models as `public=url` or `public=url@upstream_id`, comma-separated. For multi-replica prefix-affinity routing, put a pipe character between replica URLs (see example block below). |
| `COWABUNGA_VISION_MODELS` | unset | Comma-separated model IDs allowed to accept image attachments. |
| `COWABUNGA_MODEL_CONTEXTS` | unset | Per-model context window overrides `name=tokens`, for example `qwen4=262144,vision=16384`. |
| `COWABUNGA_GRPC_MODELS` | unset | gRPC model endpoints as `name=http://host:port,...` (`http://`/`https://` URI required). |

Multi-replica URL syntax uses a vertical bar (`|`) between replica base URLs (`;` separates models in `COWABUNGA_MODEL_REPLICAS`, `@upstream_id` optional after URLs in `COWABUNGA_HTTP_MODELS`):

```bash
export COWABUNGA_HTTP_MODELS='qwen4-replicas=http://127.0.0.1:8320/v1|http://127.0.0.1:8321/v1|http://127.0.0.1:8322/v1@ThinkingCap-Qwen4-35B-A3B-Q4_K_M'
export COWABUNGA_MODEL_REPLICAS='other-model=http://127.0.0.1:9100/v1|http://127.0.0.1:9101/v1'
```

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

### Passkeys (WebAuthn)

Passkeys let users sign in with Touch ID, Windows Hello, or a hardware security key without typing an API key. They require `COWABUNGA_INTERNAL_SESSION_SECRET` on both `cowabunga-api` and `cowabunga-ui` (persistent session storage and the internal key minter) and a secure browser context (`https://` or `http://localhost`).

- Enrollment: sign in normally, click **Passkeys & teams** in the sidebar, then **Register passkey** and give the credential a label (maximum 20 passkeys per user). Registration options require discoverable resident keys and user verification; credentials are verified with `webauthn-rs` and stored as serialized `Passkey` JSON in `webauthn_credentials` via secret-guarded `/internal/passkeys/*` API endpoints; raw public key material is never exposed back to list endpoints.
- Username-less login: click **Sign in with Passkey (Touch ID)** on `/login`. The UI verifies the assertion challenge, exact origin, `rpIdHash`, user verification and presence flags, `userHandle` binding to the user, and monotonic signature counter (rejects cloned-counter regressions) with ECDSA P-256 signature verification. Passkey sessions persist in libSQL and use a dedicated session API key (`revokeOnLogout: true`) that is revoked on logout.
- Relying party defaults: `rpId` and origin are derived from the validated request `Host` and `x-forwarded-proto` (plain HTTP only allowed for `localhost`/`127.0.0.1`/`::1`). Optional overrides: `WEBAUTHN_RP_ID` and `WEBAUTHN_RP_ORIGIN` on `cowabunga-ui`. For LAN access over plain HTTP passkeys are intentionally disabled; use `http://localhost:<port>` over an SSH port-forward (`ssh -L <port>:127.0.0.1:3000 ...`) or an HTTPS endpoint with a DNS hostname (`WEBAUTHN_RP_ID=<hostname>`) for Touch ID enrollment.
- Build note: `cowabunga-ui` links OpenSSL (`openssl-sys`) for WebAuthn. Native macOS builds use Homebrew OpenSSL (`export OPENSSL_DIR=/opt/homebrew/opt/openssl@3` and `PKG_CONFIG_PATH=/opt/homebrew/opt/openssl@3/lib/pkgconfig` if automatic discovery does not find it). `packages/ui/Dockerfile` installs Wolfi `openssl-dev` in the builder and copies `libssl.so.4`, `libcrypto.so.4`, and their Wolfi transitive brotli libraries (`libbrotlienc.so.1`, `libbrotlidec.so.1`, `libbrotlicommon.so.1`) into the Chainguard `glibc-dynamic` runtime.

### Scoped API keys and network/model allowlists

Keys created without policy fields keep full (`scopes` omitted) access. Scoped keys store policy arrays on `api_keys` and are evaluated on every Bearer request:

- `scopes` (JSON array on `POST /openai/v1/keys`, or `POST`/`PUT /openai/v1/keys/{id}/policy`): subset of `models:read`, `chat:write`, `tools:execute`, `keys:manage`, `admin:read`. Omitting `scopes` creates an unrestricted key (or inherits the caller's scopes when the caller is scoped). Explicit scopes on a scoped key must be a subset of the caller's scopes; a scoped key can never mint a full-access key. `/api/v1/me` is always reachable by any valid key and returns `userId`, `keyId`, `isAdmin`, `scopes`, `allowedModels`, `allowedCidrs`, and `workspaceId`.
- `allowedModels`: array of allowed model IDs. `/openai/v1/models` is filtered to allowed models, disallowed `/openai/v1/models/{id}` lookups return 404, and disallowed chat models return `403` (`model_not_allowed`). Fallback models also respect the caller's model allowlist. Scoped callers pass a non-empty subset of their own `allowedModels` (or inherit it).
- `allowedCidrs`: array of CIDRs or bare IPs (canonicalized to network CIDRs). Requests from a non-matching `client_ip` return `403` (`ip_not_allowed`). Callers with non-empty `allowedCidrs` always propagate their CIDR restriction to keys they create.
- Policy updates via `/openai/v1/keys/{id}/policy` apply immediately on the next API request (no token cache lag). `GET /openai/v1/keys?workspaceId=<id>` lists keys bound to a workspace for its members.

### Workspaces (shared team principals)

Workspaces group API keys under a shared principal (`api_keys.user_id` = workspace ID and `workspace_id` column set) so chats, KV, documents, and runs created with workspace keys are shared across members of that workspace while remaining isolated from each member's personal keys.

- `GET`/`POST /api/v1/workspaces` and `GET`/`DELETE /api/v1/workspaces/{id}` manage workspaces. `GET /api/v1/workspaces/{id}` returns workspace metadata, `members` (`userId`, `role`, `createdAt`), and workspace API keys for members.
- `POST /api/v1/workspaces/{id}/members` (`{"userId": "...", "role": "member" | "admin"}`) adds or updates a member. Only the owner or an admin-role member can add members. `DELETE /api/v1/workspaces/{id}/members/{user_id}` removes a member (or lets a member self-leave); the `owner` role can never be removed. `owner` can only be deleted by the workspace owner (or platform admin); deleting a workspace clears `workspace_id` from bound keys without deactivating keys.
- Bind a key at creation with `{"name": "...", "workspaceId": "..."}` (caller must be a member) and manage members in the WebUI **Passkeys & teams -> Workspaces & teams** tab.

## Resumable Runs, Routing, and Structured Outputs

### Resumable and background runs

Passing a client-generated `runId` (6..80 chars `[A-Za-z0-9_-]`) or `background: true` in `POST /openai/v1/chat/completions` registers a server-side run managed by `RunManager`. The detached producer owns upstream generation, so closing the browser tab or dropping the SSE connection does not stop inference.

- **Run SSE wire format**: `event: run_meta` with `id: 1`, followed by OpenAI chunk `data:` frames each carrying an incrementing SSE `id: <seq>` header, and `data: [DONE]` on every terminal state (`completed`, `error`, `cancelled`). Errors emit `event: error` before `[DONE]`. A `run_completed` event is also published on `GET /api/v1/events` (SSE) for the owning user.
- **Resume**: reconnect to `GET /api/v1/runs/{run_id}/stream?after=<last_seq>` (or send `Last-Event-ID: <seq>`) to replay buffered events with `seq > after` and follow live events. Reconnects never re-run the model or double-count token usage/cost. Completed runs persist in `api_runs` and can be replayed or inspected after an API restart.
- **Background submission**: `{"model": ..., "messages": [...], "background": true}` returns `202` immediately with `{"runId", "status": "running", ...}` while the model finishes server-side. Poll `GET /api/v1/runs/{run_id}` (returns `status`, `response` final OpenAI JSON, `error`, `lastSeq`) or subscribe to `/stream`.
- **Idempotency and lifecycle**: `(user_id, run_id)` deduplicates concurrent/retried submissions so one run never triggers two upstream generations. `POST /api/v1/runs/{run_id}/cancel` stops the run and records partial output; `GET /api/v1/runs` lists recent runs for the caller. All run endpoints enforce `user_id` ownership (cross-user lookups return 404). Incognito browser chats never attach `runId`, so incognito prompts are not persisted as runs.
- **WebUI**: normal non-incognito sends attach a `runId`, automatically reconnect dropped streams up to 3 times (500ms/1s/2s backoff) into the same assistant bubble, call server cancel on explicit Stop, reattach/merge completed background runs idempotently on load and on `run_completed` events, and show a topbar runs badge only while background runs are active.

Run routes (UI proxies mirror them under `/ui-api/runs*` including raw SSE `/ui-api/runs/{run_id}/stream`):

| Method and path | Purpose |
| --- | --- |
| `GET /api/v1/runs` | List the caller's 50 most recent runs (summary, status, preview). |
| `GET /api/v1/runs/{run_id}` | Full run status and final/assembled `response` JSON. |
| `GET /api/v1/runs/{run_id}/stream` | Resumable SSE stream supporting `?after=` and `Last-Event-ID`. |
| `POST /api/v1/runs/{run_id}/cancel` | Cancel a running run (idempotent on finished runs). |

### Inference-aware routing, queues, and circuit breakers

| Variable | Default | Purpose |
| --- | --- | --- |
| `COWABUNGA_HTTP_MODELS` multi-URL | single URL | Multiple replica base URLs per model (URLs separated by pipe characters, see example below) enable prefix-affinity replica selection. |
| `COWABUNGA_MODEL_REPLICAS` | unset | Extra replica map (`model=` plus pipe-separated URLs; `;` separates models, see example below). |
| `COWABUNGA_MODEL_FALLBACKS` | unset | Server-side fallback chains `modelA=modelB,modelC;modelB=modelD` tried on pre-content 429/5xx/transport errors (up to 4 candidate attempts, respecting model allowlists). |
| `COWABUNGA_MODEL_CONCURRENCY` | unset | Per-model upstream concurrency limits `modelA=4;modelB=8`. |
| `COWABUNGA_MODEL_CONCURRENCY_DEFAULT` | `32` | Default per-model concurrency cap (separate from per-API-key chat guard caps). |
| `COWABUNGA_MODEL_QUEUE_TIMEOUT_MS` | `30000` | Max wait in per-model queue before HTTP `429` with `code: "model_queue_timeout"` and `Retry-After: 2`. |
| `COWABUNGA_CB_FAILURE_THRESHOLD` | `3` | Consecutive retryable failures before a backend circuit opens. |
| `COWABUNGA_CB_COOLDOWN_SECS` | `30` | Cooldown before one half-open probe request is allowed; success closes circuit. |

Prefix affinity hashes prompt checkpoints (cumulative early-message prefixes >= 64 chars, SHA-256) and prefers replicas that already saw matching prefixes, breaking ties by least in-flight load and circuit availability. Circuits are tracked per backend target with a single half-open probe at a time.

### Strict JSON schema outputs

`ChatCompletionRequest` forwards OpenAI `response_format` (`json_object` or `json_schema`) to vLLM/llama.cpp grammar-constrained decoding. `json_schema.schema` definitions are validated up front (keywords, types, regex `pattern`, local `$ref` only; invalid definitions return `400` even without strict mode). Non-stream requests with `response_format.json_schema.strict: true` OR top-level `schemaStrict: true` (supported in WebUI proxy allowlist) are validated server-side against the JSON Schema, retried once with a repair prompt on failure, and returned with canonical compact JSON plus `schema_validated: true` on success or HTTP `422` with code `schema_validation_failed` when the repair also fails. Non-strict requests and SSE streams are never buffered or repaired by the server.

## Observability, Cost, and Eval Gates

### OpenTelemetry traces and cost accounting

The API propagates W3C `traceparent` context end to end: browsers send `traceparent` on `/ui-api/chat`, the WebUI validates/propagates it, the API extracts/creates a `trace_id`, and `CURRENT_TRACEPARENT` task-local context adds child `traceparent` headers to upstream HTTP backend requests (`OpenAiCompatBackend`). Each completed or failed upstream execution records a `RequestTelemetry` span with model, backend, status, TTFT, total latency, tokens, tokens/sec, queue wait, route reason, and estimated cost into an in-memory ring and libSQL `api_request_metrics` (migration V6, 30-day retention), deduplicated across stream reconnects.

| Variable | Default | Purpose |
| --- | --- | --- |
| `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` | unset | Full OTLP/HTTP traces URL (e.g. `http://collector:4318/v1/traces`) enabling JSON OTLP export. |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | unset | Base OTLP URL fallback (appends `/v1/traces`). |
| `OTEL_SERVICE_NAME` | `cowabunga-api` | OTLP `service.name` resource attribute. |
| `OTEL_EXPORTER_OTLP_HEADERS` | unset | Extra OTLP HTTP headers `k1=v1,k2=v2`. |
| `COWABUNGA_MODEL_PRICES` | unset (cost `0`) | USD price per 1M tokens `model=in:out` entries separated by `;` or `,` (optional `*=in:out` wildcard default). Example: `model=0.5:1.5,*=0.2:0.6`. |

Admin-only endpoints (`users.is_admin = TRUE`, else `403`):

- `GET /api/v1/admin/observability?hours=24` (`hours` clamped 1..720): returns `summary` (request count, error count/rate, token totals, `totalCostUsd`, avg/p50/p95 TTFT, avg total ms, avg tokens/sec), `byModel`, `byKey`, `recentRequests` (latest 50 with `traceId`), `routing` (queue depths, concurrency limits, circuit breaker states, prefix cache counts), `activeRuns`, and `otlpEnabled`. Data merges libSQL rows with unflushed in-memory metrics so the dashboard is real-time without double counting.
- `GET /api/v1/admin/traces/{trace_id}`: returns all recorded spans for a 32-hex `traceId` with parent links and per-request attributes.

In the WebUI **Admin dashboard**, the **Observability & cost** section shows KPI cards, per-model and per-key cost tables, circuit breaker and queue status, and recent requests with click-to-view trace span details. The **Eval** results panel also includes a **Check eval gate** button comparing an eval run's pass rate and regressions against a threshold.

### CI eval gates and supply-chain signing

`scripts/run_eval_gates.py` (Python stdlib only) runs the WebUI's exact eval scoring algorithm (`scoreEvalAnswer` parity verified in tests against Node) on suites from `--suite-file` (repeatable) or saved WebUI KV suites (`--from-kv` reading `/api/v1/kv/eval_suite`), or fully offline from `--offline-fixture`. It supports optional deterministic `check` types `exact`, `regex`, and `json_schema`, bounded concurrency, and baseline regression gates:

```bash
# Offline deterministic gate (no model or server needed)
python3 scripts/run_eval_gates.py \
  --suite-file scripts/fixtures/eval_suite_sample.json \
  --offline-fixture scripts/fixtures/eval_fixture.json \
  --min-pass-rate 1.0 --max-regressions 0 --output eval-report.json

# Live gate against an API using saved WebUI eval suites, compared with a previous baseline
python3 scripts/run_eval_gates.py \
  --api-base http://127.0.0.1:8080 --api-key "$COWABUNGA_API_KEY" \
  --model ThinkingCap-Qwen4-35B-A3B-Q4_K_M --from-kv \
  --min-pass-rate 0.8 --max-regressions 0 \
  --baseline prev-report.json --output report.json
```

`--min-pass-rate` accepts a fraction (`0.8`) or percentage (`80`). Gate passes exit `0`; threshold or regression failures exit `1`; invalid arguments/unreadable or malformed files/KV fetch failures exit `2`. A regression is an item that passed in `--baseline` and now fails; regressions fail the gate whenever they exceed `--max-regressions` even if `--min-pass-rate` is `0.0`. `make test-eval-gates` runs the unit/Node parity/live-server test suite; `make eval-gates ARGS="..."` runs the CLI.

GitHub Actions workflows:

- `.github/workflows/eval-gates.yml`: on every PR and push to `main` runs Python unit tests plus cross-language `scoreEvalAnswer` parity tests against Node, executes the offline fixture gate at 100% pass rate, uploads the JSON report artifact, and asserts that a synthetic pass-to-fail regression exits exactly `1` even with `--min-pass-rate 0.0`. Manual `workflow_dispatch` with `live: true` runs against live repo vars `COWABUNGA_EVAL_BASE_URL`, `COWABUNGA_EVAL_MODEL` and secret `COWABUNGA_EVAL_API_KEY` using saved `eval_suite` KV suites.
- `.github/workflows/supply-chain.yml`: on PRs and pushes generates SPDX JSON SBOM artifacts for `rust` and `packages` (via SHA-pinned `anchore/sbom-action`). On push to `main` or `workflow_dispatch` (`build-sign-publish` job with job-scoped `packages: write` and `id-token: write`) it builds and pushes `cowabunga-api`, `cowabunga-ui`, and `api-migrations` images under `ghcr.io/<owner>/cowabungaai/...` tagged by commit SHA and `latest`, signs each image digest with keyless Sigstore cosign (`id-token: write`, no private keys), generates per-image SPDX SBOMs, attaches SBOM attestations with `cosign attest`, and verifies signatures and attestations with `cosign verify`. New GHCR packages may default to private visibility until adjusted in GitHub package settings.

## HTTP API

Public endpoints (no auth):

- `GET /healthz`, `GET /live`, `GET /ready` (readiness checks database and model backends).
- `GET /api/v1/shares/public/{token}` (rate-limited public share view, includes `live` and `comments`).
- `POST /api/v1/shares/public/{token}/comments` (rate-limited public comments).

Authenticated endpoints (`Authorization: Bearer`):

- Inference and models: `POST /openai/v1/chat/completions` (SSE or JSON), `GET /openai/v1/models`, `GET /openai/v1/models/{model}`. Responses carry `usage`, and model list entries include `context_window` and `capabilities`.
- Keys and identity: `GET /api/v1/me`, `GET`/`POST /openai/v1/keys`, `POST`/`PUT`/`DELETE /openai/v1/keys/{id}` (`POST`/`PUT /openai/v1/keys/{id}/policy` updates scopes/allowlists).
- Runs: `GET /api/v1/runs`, `GET /api/v1/runs/{run_id}`, `GET /api/v1/runs/{run_id}/stream` (resumable SSE), `POST /api/v1/runs/{run_id}/cancel`.
- Workspaces: `GET`/`POST /api/v1/workspaces`, `GET`/`DELETE /api/v1/workspaces/{id}`, `POST /api/v1/workspaces/{id}/members`, `DELETE /api/v1/workspaces/{id}/members/{user_id}`.
- Legacy OpenAI-compatible groups: `/openai/v1/threads`, `/openai/v1/messages`, `/openai/v1/assistants`, `/openai/v1/files`.
- Audio: `POST /openai/v1/audio/transcriptions` (JSON `audioBase64` converted to multipart for Whisper server) and `POST /openai/v1/audio/speech` (returns binary `audio/wav` bytes).
- Sync and shares: `GET /api/v1/chats`, `POST /api/v1/chats/sync` (transactional LWW merge and tombstone deletes), `DELETE /api/v1/chats/{id}`, `GET`/`POST /api/v1/shares`, `PUT`/`DELETE /api/v1/shares/{id}` (supports `live` links).
- Documents and RAG: `GET`/`POST /api/v1/files` (upload indexes embeddings best-effort and returns `embeddings: bool`), `DELETE /api/v1/files/{id}`, `POST /api/v1/rag/query` (`method: "hybrid"` or `"bm25"`), and `/api/v1/collections` CRUD.
- Tools and MCP: `POST /api/v1/tools/web_search`, `POST /api/v1/tools/run_code`, `/api/v1/mcp/servers` CRUD plus `/{id}/test`, `/api/v1/mcp/tools/list`, `/api/v1/mcp/call`, and `/api/v1/tools/openapi` import/list/call/delete.
- Automation and ops: `/api/v1/schedules` CRUD plus `POST /api/v1/schedules/{id}/run`, `GET /api/v1/events` (SSE per-principal events), `GET`/`PUT /api/v1/preferences`, `GET /api/v1/backup`, `POST /api/v1/restore`, `/api/v1/feedback` (`/export`), `/api/v1/admin/overview`, `POST /api/v1/admin/quotas`, `GET /api/v1/admin/observability`, and `GET /api/v1/admin/traces/{trace_id}` (admin role).
- Whitelisted generic KV: `/api/v1/kv/{kind}` and `/api/v1/kv/{kind}/{id}` for `persona`, `routing_rule`, `eval_suite`, `eval_run`.

The WebUI proxies these same-origin under `/ui-api/*` for logged-in cookie sessions or Bearer callers (including binary `/ui-api/audio/speech`, SSE `/ui-api/events` and `/ui-api/runs/{id}/stream`, `/ui-api/runs*`, `/ui-api/workspaces*`, `/ui-api/passkeys`, and `/ui-api/admin/observability`/`traces/*`). Public passkey login endpoints live at `/login/passkey/auth/start` and `/login/passkey/auth/finish`; authenticated registration at `/login/passkey/register/start` and `/login/passkey/register/finish` (all require persistent session secret).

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

## Prebuilt Docker Images (GHCR)

Official container images are built automatically from `main` and version tags and published to the GitHub Container Registry (GHCR). Packages are public, anonymous pulls work without `docker login`, and images are multi-arch native builds (`linux/amd64` on `ubuntu-latest` and `linux/arm64` on `ubuntu-24.04-arm`).

Published public images:

- `ghcr.io/awdemos/cowabungaai/cowabunga-api`: Rust OpenAI-compatible API (runs libSQL migrations automatically on startup).
- `ghcr.io/awdemos/cowabungaai/cowabunga-ui`: Rust WebUI (`/login` API-key login, chat, settings, and Passkeys on HTTPS or localhost).
- `ghcr.io/awdemos/cowabungaai/api-migrations`: standalone migration runner binary for containerized/Kubernetes deployments.
- `ghcr.io/awdemos/cowabungaai/repeater`: tiny native Rust gRPC echo model backend (~14 MB, zero GPU) useful for smoke-testing a deployment end to end.

Available tags: `latest` (rolling multi-arch `main`), full commit SHA tags (immutable per-commit reference), single-arch `amd64` and `arm64` convenience tags, and version tags matching `v*` Git tags such as `v2026.12.23`. Every push/tag build runs native container smoke tests on each architecture before publishing, signs image digests with keyless Sigstore cosign (GitHub OIDC), generates SPDX SBOMs, and attaches SBOM attestations. Version-tag builds also create a GitHub Release with pull instructions, SBOM files, and SHA-256 checksums.

### Quickstart with prebuilt images (zero GPU, echo model included)

`compose.ghcr.yaml` in this repository starts API, WebUI, and the echo gRPC backend from public GHCR images. Ports bind to loopback `127.0.0.1` only.

```bash
curl -fsSLO https://raw.githubusercontent.com/awdemos/cowabungaai/main/compose.ghcr.yaml
docker compose -f compose.ghcr.yaml up -d
# Podman users: podman-compose -f compose.ghcr.yaml up -d
```

Open `http://localhost:3000` and sign in with `cb-local-compose-operator-key-4f9d2c7e` (the local demo default key in `compose.ghcr.yaml`). Set `COWABUNGA_API_KEY` in a `.env` file next to `compose.ghcr.yaml` to override it, or for any shared deployment. Send any chat message: the `repeater` backend echoes your prompt back so you can verify the whole stack end to end without a GPU.

To use a real model server (Ollama on your host, llama.cpp, vLLM, or any OpenAI-compatible HTTP endpoint), create a `.env` file next to `compose.ghcr.yaml`:

```bash
COWABUNGA_API_KEY=<strong random key>
COWABUNGA_GRPC_MODELS=
COWABUNGA_MODEL=qwen2.5
COWABUNGA_MODEL_BASE_URL=http://host.docker.internal:11434/v1
```

Then run `docker compose -f compose.ghcr.yaml up -d` again. Setting `COWABUNGA_GRPC_MODELS` to an empty value switches the API from the bundled echo backend to the OpenAI-compatible HTTP endpoint in `COWABUNGA_MODEL_BASE_URL`.

### Direct `docker run` (without compose)

```bash
docker pull ghcr.io/awdemos/cowabungaai/cowabunga-api:latest
docker pull ghcr.io/awdemos/cowabungaai/cowabunga-ui:latest
docker network create cowabunga-net
docker volume create cowabunga-data

docker run -d --name cowabunga-api --network cowabunga-net \
  -p 127.0.0.1:8080:8080 \
  -e COWABUNGA_BIND=0.0.0.0:8080 \
  -e COWABUNGA_DEV_MODE=0 \
  -e TURSO_URL=/data/cowabunga.db \
  -e COWABUNGA_API_KEY=<strong random key> \
  -e COWABUNGA_MODEL_BASE_URL=http://host.docker.internal:11434/v1 \
  -e COWABUNGA_MODEL=qwen2.5 \
  -v cowabunga-data:/data \
  ghcr.io/awdemos/cowabungaai/cowabunga-api:latest

docker run -d --name cowabunga-ui --network cowabunga-net \
  -p 127.0.0.1:3000:3000 \
  -e COWABUNGA_UI_BIND=0.0.0.0:3000 \
  -e COWABUNGA_API_BASE_URL=http://cowabunga-api:8080 \
  ghcr.io/awdemos/cowabungaai/cowabunga-ui:latest
```

On Linux hosts without Docker Desktop `host.docker.internal` magic, pass `--add-host=host.docker.internal:host-gateway` (or use the host's LAN/bridge IP) for `docker run` commands.

### Verifying image signatures and SBOMs

Install [cosign](https://github.com/sigstore/cosign) and verify any tag or digest from the public repo (no secret key needed):

```bash
IMG=ghcr.io/awdemos/cowabungaai/cowabunga-api:latest
cosign verify \
  --certificate-identity-regexp "https://github.com/awdemos/cowabungaai/" \
  --certificate-oidc-issuer "https://token.actions.githubusercontent.com" \
  "$IMG"
cosign verify-attestation \
  --type spdxjson \
  --certificate-identity-regexp "https://github.com/awdemos/cowabungaai/" \
  --certificate-oidc-issuer "https://token.actions.githubusercontent.com" \
  "$IMG" > /dev/null
```

Releases publish the matching SPDX SBOM JSON files and `sha256sums.txt` as release assets. Rebuilding locally with `packages/api/Dockerfile`, `packages/ui/Dockerfile`, and `Dockerfile.migrations` (or Zarf/Helm charts) remains available when you want custom base pins or GPU model packages; see [Containers and Chainguard Images](#containers-and-chainguard-images).

## Containers and Chainguard Images

Rust service and migration images use Chainguard public base images pinned by digest:

- Builders: `cgr.dev/chainguard/rust` (`latest-dev`, includes `cargo-auditable` wrapper and `apk`).
- Runtimes: `cgr.dev/chainguard/glibc-dynamic` (`latest`) running as non-root `65532:65532`. `packages/api/Dockerfile` pre-creates and copies a `65532`-owned `/data` directory for local libSQL PVC mounts.
- Helper images: `cgr.dev/chainguard/curl` (`latest-dev`, pinned by digest in Turso migration job and Zarf `images` list) and pre-existing pinned `cgr.dev/chainguard/bash` init containers in backend charts.
- Rust UI image: `packages/ui/Dockerfile` installs Wolfi `openssl-dev` in the builder and copies `libssl.so.4` and `libcrypto.so.4` into `glibc-dynamic` for WebAuthn.
- Repeater image: `packages/repeater/Dockerfile` builds the native Rust `cowabunga-repeater` gRPC echo backend (`~14 MB` runtime) on Chainguard Rust with graceful SIGTERM/SIGINT shutdown, replacing the Python repeater image packaging.
- Python sidecar images: `packages/turso/Dockerfile`, `packages/llm-stub/Dockerfile.tz-bridge`, and `packages/llm-stub/Dockerfile` use Chainguard Python (`python:latest` and `python:latest-dev`, pinned by digest). The Turso wrapper is pure stdlib; `llm-stub` installs verified cp315 `grpcio`/`protobuf` wheels and the local `cowabunga_sdk` from `legacy/cowabunga_sdk` and stops cleanly on SIGTERM.
- ML Python gRPC backends: `legacy/cowabunga_sdk/Dockerfile` and `packages/{llama-cpp-python,text-embeddings,text-embeddings-tiny,whisper}/Dockerfile` run entirely on Chainguard Python (`python:latest-dev` builder and `python:latest` distroless runtime, both pinned by digest and glibc 2.44). The builders replace the preinstalled Python 3.15 packages with Wolfi's prebuilt `python-3.11` (3.11.18 on glibc 2.44 and OpenSSL 4), so pinned `cp311` wheels (`onnxruntime==1.18.1`, `torch==2.2.2`, `numpy==1.26.4`, `ctranslate2==4.4.0`) install cleanly without relying on Chainguard's Python 3.15-only public tags or compiling CPython against incompatible OpenSSL 4 headers. Runtimes copy `python3.11`, `libpython3.11.so.1.0`, its stdlib, and `libgomp` from the builder and run as `65532:65532` with no shell and no upstream Defense Unicorns base images.

Remaining non-Chainguard base or runtime images are intentional and limited to cases where public Chainguard does not offer a compatible anonymous-pull image:

| Component | Image / source | Reason it stays |
| --- | --- | --- |
| GPU vLLM backend (`packages/vllm/Dockerfile`) | `nvidia/cuda` | Requires vendor CUDA runtime/toolkit layers for GPU PyTorch/vLLM builds; public anonymous Chainguard catalog has no CUDA base image. |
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
│   ├── migrations/refinery # Embedded SQL migrations (V1..V6)
│   └── proto/              # Protobuf definitions for gRPC SDK
├── packages/               # Helm charts and Zarf packages (optional deploy path)
├── scripts/
│   ├── macos-sidecars/     # Loopback sidecar servers and LaunchAgent helpers
│   └── ...
├── legacy/                 # Optional legacy Python gRPC SDK and eval tooling
├── bundles/                # Optional UDS bundles
├── Makefile                # Native Rust, Forge, and optional Zarf build targets
├── dagger.json             # Dagger module config (module code in .dagger/)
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

### Dagger Build and Verification

This repository ships a first-class [Dagger](https://dagger.io) module (`dagger.json` at the repo root, Python SDK module in `.dagger/src/cowabungaai/`) pinned to engine `v0.21.12`. All Rust and Python functions run inside pinned Chainguard containers. Rust checks use the CI-matching Rust `1.85` toolchain (including `rustfmt` and `clippy`), installed once into a content-cached container snapshot layer with retries, with persistent Dagger cache volumes for Cargo registry downloads and per-crate target directories.

Functions (run from the repository root):

- `dagger call lint`: `cargo fmt --all -- --check`, `cargo clippy --locked` for `cowabunga-api`, `cowabunga-ui`, and `cowabunga-db`, and `node --check` syntax validation over repository `.js`/`.mjs` files.
- `dagger call test-python`: runs `scripts/test_run_eval_gates.py` (including Node parity tests) and the offline fixture eval gate.
- `dagger call test-rust --package cowabunga-db` (or `--package cowabunga-api`, `cowabunga-ui`, `cowabunga-sdk`, `cowabunga-repeater`): runs `cargo test --locked` for one crate. Omit `--package` (or pass `all`) to run `cowabunga-db`, `cowabunga-api`, and `cowabunga-ui` concurrently.
- `dagger call build-image --target api`: builds `packages/api/Dockerfile` from repo context (`targets: api`, `ui`, `migrations`, `repeater`, `llm-stub`) and returns the Dagger `Container`. Chain `publish --address <registry/image:tag>` to push to a registry.
- `dagger call smoke-image --target api`: builds a Dockerfile and health-checks it with Dagger service bindings (`api` `/healthz`, `ui` `/healthz` and `/login`, `repeater` TCP 50051, `migrations` one-shot run).
- `dagger call ci`: runs `lint`, `test-python`, and `test-rust` concurrently and fails if any component fails.

On rootless Podman hosts (and hosts with systemd-resolved stub DNS), Dagger's default Docker provider can hang on `docker exec` stdio tunnels and default to unreachable container DNS upstreams. Use the included helper, which starts (or reuses) a local engine container with a host-mounted unix socket, working upstream DNS, and Dagger Cloud telemetry disabled:

```bash
# Option 1: pass dagger arguments directly through the helper
scripts/dagger-local.sh call lint
scripts/dagger-local.sh call smoke-image --target api

# Option 2: export the socket environment into your shell, then call dagger normally
eval "$(scripts/dagger-local.sh)"
dagger call test-python
```

Override the container runtime (`docker` vs `podman`), engine name, or socket directory with `COWABUNGA_DAGGER_RUNTIME`, `COWABUNGA_DAGGER_ENGINE_NAME`, or `COWABUNGA_DAGGER_SOCK_DIR`. After editing `.dagger/src/cowabungaai/main.py` signatures, run `scripts/dagger-local.sh develop` (or `dagger develop` with the socket environment) to regenerate the gitignored `.dagger/sdk` runtime bindings. On standard Docker Desktop or Linux Docker Engine hosts, plain `dagger call ...` also works directly.

## Contributing and Community

Please read [Contributing](.github/CONTRIBUTING.md), [Security Policies](.github/SECURITY.md), and [Code of Conduct](.github/CODE_OF_CONDUCT.md) before opening issues or pull requests. Search existing issues before filing duplicates.

**Sponsor CowabungaAI**: [GitHub Sponsors](https://github.com/sponsors/awdemos) keeps development moving. See [SPONSORS.md](./SPONSORS.md) for tiers and supporters.

CowabungaAI was forked from LeapfrogAI and now runs a Rust-native API and WebUI stack. Thanks to community contributors and organizations, including Defense Unicorns, Chainguard, Beast Code, and Exovera. To add an organization or suggest an improvement, [open a PR](https://github.com/awdemos/cowabungaai/compare).
