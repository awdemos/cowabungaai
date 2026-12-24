# CowabungaAI

CowabungaAI is an inference-as-a-service platform written in Rust. It serves an OpenAI-compatible chat API with per-key authentication, model routing and fallbacks, quotas, tool and retrieval augmented generation (RAG) services, and a chat web UI, and it can run as two native binaries on a laptop, in a container, or in an air-gapped cluster.

[![OpenSSF Scorecard](https://api.securityscorecards.dev/projects/github.com/awdemos/cowabungaai/badge)](https://api.securityscorecards.dev/projects/github.com/awdemos/cowabungaai)

Current package version: `0.14.0` (see [CHANGELOG.md](CHANGELOG.md)).

## What it does

The platform is split into two native Rust binaries:

- `cowabunga-api`: the HTTP API. It exposes OpenAI-compatible endpoints, checks API keys, applies per-key limits, and fronts model backends, tools, and RAG.
- `cowabunga-ui`: the web UI, a Leptos server-side-rendered shell with a modular ES frontend, which talks to the API and proxies its server sent events (SSE) streams.

Both read their configuration from environment variables and persist state in libSQL, the SQLite-compatible database that Turso hosts as a managed service. A local file path is enough for a single node; a `libsql://` or `https://` URL points at a remote database.

Model backends are any reachable OpenAI-compatible HTTP server, such as `llama-server` from llama.cpp, the vLLM OpenAI server, or Ollama. Point the API at one and it becomes a multi-user inference service with keys, usage accounting, and a complete web UI.

You do not need Kubernetes, Docker, Python, or an external identity provider to run the core platform. The native path needs a Rust toolchain and a reachable inference server. Nothing else. The repository also carries container, Zarf, and UDS packaging for the deployment paths described below, plus Python tooling and older Python code that are not part of that path.

Why run your own inference service:

- **Data control**: prompts, documents, and chat history stay on your own infrastructure instead of a third-party API.
- **Cost and predictability**: serve local models on your own GPUs or Apple Silicon memory without per-token API billing or constant wide-area-network dependence.
- **Drop-in compatibility**: OpenAI-style `/openai/v1/chat/completions` and `/openai/v1/models` endpoints work with existing SDKs by pointing `base_url` at `http://<host>:8080/openai/v1`, or your configured ingress prefix.
- **Air-gap and edge ready**: native binaries, local libSQL files, Chainguard minimal base images, and optional Zarf packages with data-injected weights.

## Repository background

This repository is a fork. The Python code it descends from is still present under `legacy/` and `packages/`, and the older deployment instructions live in [docs/QUICKSTART_legacy.md](docs/QUICKSTART_legacy.md) and [docs/DEVELOPMENT_legacy.md](docs/DEVELOPMENT_legacy.md). Those paths are kept for existing deployments; the Rust binaries under `rust/` are the current implementation.

## Highlights

- **Native Rust control plane**: `cowabunga-api` (Axum) and `cowabunga-ui` build to standalone binaries.
- **OpenAI-compatible HTTP inference backends**: `OpenAiCompatBackend` talks to any `/v1/chat/completions` server, including llama.cpp and vLLM, with SSE streaming and tool calls. Register one model with `COWABUNGA_MODEL_BASE_URL` or many models at once with `COWABUNGA_HTTP_MODELS`.
- **Optional gRPC model SDK**: the Rust `cowabunga-sdk` and `cowabunga-repeater` crates support gRPC model backends via `COWABUNGA_GRPC_MODELS`. A gRPC model id owns its name in the registry and cannot be shadowed by an HTTP model.
- **Multi-model operations**: model Arena (blind A/B with win-rate and throughput leaderboard), Council synthesis, multi-candidate compare, user-defined routing rules, and pre-response automatic failover chains.
- **Inference service guardrails**: SHA-256 hashed API keys, per-key request and token quotas, sliding-window rate limits, stream and non-stream concurrency caps, `max_tokens` ceilings, and non-stream timeouts.
- **Persistent per-principal state**: libSQL (local file, `libsql://` or `https://` Turso URLs) with transactional versioned migrations (`V1` through `V6`), per-user chat sync, documents, embeddings, shares, schedules, feedback, and preferences.
- **WebUI**: branching and edit-and-resend, inline rename, folders, pins and tags, Prompt Editor with live variable preview and revision history, personas, JSON Schema output with Repair JSON, hybrid BM25 plus embedding RAG with collections and `@` mentions, web search citations with SearXNG, MCP, OpenAPI and sandboxed Python tools with human approval, neural text-to-speech and speech-to-text with hands-free voice mode, live share links with comments, SSE cross-browser sync, Incognito mode, schedules, backup and restore, admin dashboard, eval harness, Zen mode, themes, and a PWA offline shell.
- **Inference backends on supported platforms**: llama.cpp, vLLM, or external OpenAI-compatible endpoints. Legacy gRPC Python model backend packages remain in `packages/` for existing Zarf deployments.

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

## Quick start (native Rust)

### Prerequisites

- A Rust toolchain, installed with `rustup`, including `rustfmt` and `clippy`. The workspace pins `1.85` in `rust/rust-toolchain.toml`.
- `protoc` on `PATH`. The Rust SDK crate generates code from protobuf definitions at build time.
- OpenSSL development libraries and `pkg-config`. `cowabunga-ui` links OpenSSL for WebAuthn passkey support. On macOS with Homebrew, `export OPENSSL_DIR=/opt/homebrew/opt/openssl@3` and `PKG_CONFIG_PATH=/opt/homebrew/opt/openssl@3/lib/pkgconfig` if the build does not find it automatically.
- An OpenAI-compatible inference server. For llama.cpp, start `llama-server` with `--host 127.0.0.1 --port 8330` and load a model whose alias or id matches your model setting.

Python is not required for this path. The `pyproject.toml` at the repository root declares Python development dependencies used by the tooling and the legacy packages.

### 1. Start the API

```bash
make run-api
# Equivalent direct Cargo command:
cd rust && COWABUNGA_DEV_MODE=1 \
  COWABUNGA_MODEL=ThinkingCap-Qwen4-35B-A3B-Q4_K_M \
  COWABUNGA_UPSTREAM_MODEL=ThinkingCap-Qwen4-35B-A3B-Q4_K_M \
  COWABUNGA_MODEL_BASE_URL=http://127.0.0.1:8330/v1 \
  cargo run -p cowabunga-api
```

This runs `cargo run -p cowabunga-api` with `COWABUNGA_DEV_MODE=1` and `COWABUNGA_MODEL_BASE_URL=http://127.0.0.1:8330/v1` unless you already set them. Development mode uses in-memory storage and seeds a `test-key` API key, so do not use it on a shared deployment.

To point at a different backend, set the variable in the environment; the Makefile passes it through:

```bash
COWABUNGA_MODEL_BASE_URL=http://127.0.0.1:11434/v1 make run-api
```

Or set the model names explicitly, for example `llama3.2` on an Ollama server:

```bash
cd rust && COWABUNGA_DEV_MODE=1 \
  COWABUNGA_MODEL=llama3.2 COWABUNGA_UPSTREAM_MODEL=llama3.2 \
  COWABUNGA_MODEL_BASE_URL=http://127.0.0.1:11434/v1 \
  cargo run -p cowabunga-api
```

### 2. Start the web UI

In a second terminal:

```bash
make run-ui
```

This runs `cargo run -p cowabunga-ui` with `COWABUNGA_API_BASE_URL=http://127.0.0.1:8080`, `COWABUNGA_UI_BIND=127.0.0.1:3000`, and `OPENAI_API_KEY=test-key` unless you set them. Open `http://127.0.0.1:3000` and sign in with the API key (`test-key` in default development mode). If you set a real key on the API, pass the same value as `OPENAI_API_KEY`.

To reach the UI from another machine on the network, set `COWABUNGA_UI_BIND=0.0.0.0:3000` and add the hostname or IP to `COWABUNGA_UI_ALLOWED_HOSTS`. Browsers only allow microphone access and service workers on `https://` or `localhost`, so use an SSH port forward (`ssh -L 3000:127.0.0.1:3000 <host>`) if you need those features over plain HTTP.

### 3. Persistent, non-development mode

`make run-api` is a development target. For a deployment that keeps data across restarts, run the release binary directly with development mode off, a libSQL storage location, and an explicit API key:

```bash
mkdir -p data
cd rust && COWABUNGA_DEV_MODE=0 \
  TURSO_URL="$(pwd)/../data/cowabunga.db" \
  COWABUNGA_API_KEY="cb-local-$(openssl rand -hex 24)" \
  COWABUNGA_BIND=0.0.0.0:8080 \
  COWABUNGA_MODEL_BASE_URL=http://127.0.0.1:8330/v1 \
  cargo run --release -p cowabunga-api
```

On startup, local-file `LibsqlStorage` runs migrations `V1` through `V6` and seeds `COWABUNGA_API_KEY` with SHA-256 hash storage (`name = 'env-bootstrap'`). Rotating `COWABUNGA_API_KEY` revokes earlier `env-bootstrap` rows without touching operator-created keys, and revocations survive restart. All `env-bootstrap` keys map to one canonical operator `user_id`, preserving the pre-existing bootstrap `user_id` on upgrade, with `users.is_admin = TRUE`.

Non-development mode never falls back silently to in-memory storage. The storage URL, API key, listen address, and model settings are read by the API at startup. See [docs/1.Overview.md](docs/1.Overview.md) and the configuration in `rust/` for the full set.

### Faster local builds with Forge

[Forge](https://forge.prismsdk.dev/) is an alternative native compiler for Rust. The Makefile and `rust/justfile` wire it up alongside Cargo:

```bash
make build-forge      # forge build --release -p cowabunga-api
make build-ui-forge   # forge build --release -p cowabunga-ui
make run-forge        # build and run the API with Forge
make run-ui-forge     # build and run the web UI with Forge
make test-forge       # run API tests compiled with Forge
```

## Configuration

### Variables the Makefile targets set or pass through

| Variable | Default in `make` targets | Used by | Purpose |
| --- | --- | --- | --- |
| `COWABUNGA_DEV_MODE` | `1` | API | Development mode: in-memory storage and a seeded `test-key`. |
| `COWABUNGA_MODEL_BASE_URL` | `http://127.0.0.1:8330/v1` | API | Base URL of the OpenAI-compatible inference server. |
| `COWABUNGA_API_BASE_URL` | `http://127.0.0.1:8080` | UI | Where the UI finds the API. |
| `COWABUNGA_UI_BIND` | `127.0.0.1:3000` | UI | Listen address for the web UI. |
| `OPENAI_API_KEY` | `test-key` | UI | Key the UI signs in with. |

### Core API environment variables

| Variable | Default | Purpose |
| --- | --- | --- |
| `COWABUNGA_BIND` | `0.0.0.0:8080` | API listen address (`PORT` fallback supported). |
| `COWABUNGA_DEV_MODE` | `0` | `1` enables dev mode and seeds `test-key`. Never enable on shared deployments. |
| `COWABUNGA_API_KEY` | unset | Bootstrap operator key. Seeded as SHA-256 hash in non-dev and also usable in dev. |
| `TURSO_URL` | unset | Local SQLite/libSQL file path (no `://`), or TLS `libsql://`/`https://` URL. Non-dev requires this, or explicit `COWABUNGA_ALLOW_INMEMORY=1` plus `COWABUNGA_API_KEY`. |
| `TURSO_AUTH_TOKEN` | unset | Token for remote `libsql://` or `https://` databases. |
| `COWABUNGA_MODEL` | `ThinkingCap-Qwen4-35B-A3B-Q4_K_M` | Public model id clients pass in `model` and shown in `/openai/v1/models`. |
| `COWABUNGA_UPSTREAM_MODEL` | `COWABUNGA_MODEL` | Upstream model string sent to the HTTP backend. |
| `COWABUNGA_MODEL_BASE_URL` | `http://127.0.0.1:8330/v1` (no gRPC) | Base `/v1` URL of the primary OpenAI-compatible HTTP inference server. Leave unset only for pure gRPC mode. |
| `COWABUNGA_MODEL_API_KEY` | `qwen4` | Bearer token sent to upstream HTTP backends (many local servers ignore it). |
| `COWABUNGA_HTTP_MODELS` | unset | Extra HTTP models as `public=url` or `public=url@upstream_id`, comma-separated. For multi-replica prefix-affinity routing, put a pipe character between replica URLs. |
| `COWABUNGA_VISION_MODELS` | unset | Comma-separated model ids allowed to accept image attachments. |
| `COWABUNGA_MODEL_CONTEXTS` | unset | Per-model context window overrides as `name=tokens`, for example `qwen4=262144,vision=16384`. |
| `COWABUNGA_GRPC_MODELS` | unset | gRPC model endpoints as `name=http://host:port,...` (`http://`/`https://` URI required). |

Multi-replica URL syntax uses a vertical bar (`|`) between replica base URLs (`;` separates models in `COWABUNGA_MODEL_REPLICAS`, and `@upstream_id` is optional after URLs in `COWABUNGA_HTTP_MODELS`):

```bash
export COWABUNGA_HTTP_MODELS='qwen4-replicas=http://127.0.0.1:8320/v1|http://127.0.0.1:8321/v1|http://127.0.0.1:8322/v1@ThinkingCap-Qwen4-35B-A3B-Q4_K_M'
export COWABUNGA_MODEL_REPLICAS='other-model=http://127.0.0.1:9100/v1|http://127.0.0.1:9101/v1'
```

### Chat guard limits (per API key)

| Variable | Default | Notes |
| --- | --- | --- |
| `COWABUNGA_CHAT_RATE_LIMIT` | `120` | Sliding-window chat POSTs per window (`0` disables). |
| `COWABUNGA_CHAT_RATE_WINDOW_SECS` | `60` | Rate window length in seconds. |
| `COWABUNGA_CHAT_CONCURRENCY_LIMIT` | `8` | Non-stream concurrent requests (`0` disables only the concurrency cap). |
| `COWABUNGA_STREAM_CONCURRENCY_LIMIT` | `4` | Concurrent SSE streams held by permit for the stream lifetime (`0` disables). |
| `COWABUNGA_NON_STREAM_TIMEOUT_SECS` | `90` | Non-stream upstream timeout (`0` falls back to `90`; `COWABUNGA_NON_STREAM_TIMEOUT_MS` takes precedence if greater than 0). |
| `COWABUNGA_CHAT_MAX_TOKENS` | `32768` | Server `max_tokens` ceiling. |

Daily per-key request and token quotas (`0` means unlimited) are managed through `POST /api/v1/admin/quotas` or the web UI Admin dialog and enforced with HTTP `429` (`quota_exceeded`).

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

## Authentication and security

The platform is Keycloak-free by default. Core inference authentication is Cowabunga API keys; UDS and Keycloak are only relevant if you explicitly deploy into a UDS Core environment.

What you configure:

- An API key for the API. Keys are the credential for both the HTTP API and the web UI login form.
- A shared internal session secret on the API and the UI if you want browser sessions to survive a UI restart, and if you want OpenID Connect (OIDC) single sign-on or WebAuthn passkeys. Both need a secure browser context (`https://` or `localhost`).
- Network exposure. Bind the API to loopback unless something in front of it terminates TLS and enforces access control.

How it is enforced:

- **WebUI login**: `/login` accepts an API key, validated against the API, and sets a session cookie (`cb_session`, `HttpOnly`, `SameSite=Lax`, plus `Secure` automatically on HTTPS). It never requires Keycloak. Logout deletes the session and clears only the presented cookie.
- **Persistent libSQL sessions**: set `COWABUNGA_INTERNAL_SESSION_SECRET` to the same high-entropy random value on `cowabunga-api` and `cowabunga-ui` to persist browser sessions in libSQL (`webui_sessions` table, migration V5). Cookie values are random tokens and only their SHA-256 hashes are used as lookup keys. The UI keeps a local in-memory cache for fast requests and falls back to `POST /internal/sessions/lookup` on the API after a UI restart, so restarting the web UI does not log users out. When the secret is unset, sessions stay in memory per UI process and internal endpoints return 404.
- **Internal session endpoints**: `/internal/sessions/put`, `/internal/sessions/lookup`, `/internal/sessions/delete`, and `/internal/oidc/session` live outside the normal `auth_middleware` and require the header `x-cowabunga-internal-secret`, verified by constant-time SHA-256 comparison. Bind and restrict network exposure to trusted loopback or VPN.
- **Bearer API access**: `/openai/v1/*` and `/api/v1/*` protected endpoints require `Authorization: Bearer <key>`, or cookie or Bearer via `/ui-api/*`.
- **Key management**: `POST /openai/v1/keys` creates named keys for the caller's principal (`cb-` plus 64 hex characters). Plaintext is returned once; only the SHA-256 hash is persisted in `api_keys`. Maximum 50 active keys per user principal; the OIDC and session minter prunes old session keys to stay well below that limit.
- **Unified operator principal and roles**: `env-bootstrap` keys share one canonical operator `user_id`, preserving the existing active operator `user_id` on upgrade so stored chats and documents remain attached, and an `is_admin = TRUE` row in `users`. Non-bootstrap keys created for a user share that user's `user_id`. Global admin endpoints `GET /api/v1/admin/overview` and `POST /api/v1/admin/quotas` require `users.is_admin = TRUE` and return `403` otherwise; daily per-key quota enforcement in chat still applies to all users.
- **Principal isolation**: synced chats, documents, embeddings, collections, KV items, shares, schedules, and quotas are scoped to the owning `user_id` and cannot be read or mutated by other users. Because keys created under an admin `user_id` inherit account membership, use separate non-admin users for untrusted tools or teammates.
- **Storage fail-closed rules**: non-dev refuses `http://` or `ws://` remote database URLs and never auto-enables RAM storage. In-memory storage in non-dev requires both `COWABUNGA_ALLOW_INMEMORY=1` and a non-empty `COWABUNGA_API_KEY`.
- **Outbound SSRF defenses**: web search full-page fetches, OpenAPI URL imports and calls, and webhook URLs validate scheme and DNS-resolved IP ranges, block cloud metadata addresses and loopback or private ranges unless `allowPrivate` is explicitly enabled for a user-configured local integration, never follow cross-host redirects blindly (`redirect(Policy::none())`), and cap response bytes.
- **UI proxy safety**: the web UI applies Host allowlist checks (`COWABUNGA_UI_ALLOWED_HOSTS`) and Origin and Fetch-Site CSRF checks on state-changing requests, builds an allowlisted chat payload (bounded `tools`, `top_k`, penalties, `stop`, `response_format`, image content parts), and scrubs upstream error bodies.
- **Browser secure contexts**: browsers allow `getUserMedia` and service workers only on HTTPS or `localhost`. Plain LAN HTTP still serves chat; use HTTPS or an SSH port-forward to `http://localhost:3000` for microphone and PWA install features.

### Optional OIDC single sign-on (Authorization Code plus PKCE, off by default)

To add browser single sign-on with a small identity provider such as [PocketID](https://github.com/pocket-id/pocket-id) or [Authelia](https://www.authelia.com/), or any standard OIDC provider, set the following on `cowabunga-ui`, and set `COWABUNGA_INTERNAL_SESSION_SECRET` on both services so OIDC users receive sessions and session API keys:

| Variable | Default | Notes |
| --- | --- | --- |
| `COWABUNGA_INTERNAL_SESSION_SECRET` | unset | Required for OIDC login. Shared with `cowabunga-api` (64 or more hex characters recommended). |
| `OIDC_ISSUER_URL` | unset | OIDC issuer URL. `https://` required except loopback `http://127.0.0.1` or `http://localhost` for testing. OIDC is disabled if this or `OIDC_CLIENT_ID` is unset. |
| `OIDC_CLIENT_ID` | unset | OIDC client id registered at the identity provider. |
| `OIDC_CLIENT_SECRET` | unset | Client secret for confidential clients. Omit for public PKCE clients. |
| `OIDC_REDIRECT_URL` | derived | Callback URL, default `<scheme>://<Host>/login/oidc/callback` using validated Host and forwarded proto. Register this exact URL at the identity provider. |
| `OIDC_PROVIDER_NAME` | `Single Sign-On` | Label shown on the login button (`Sign in with <name>`). |
| `OIDC_TOKEN_AUTH_METHOD` | `basic` | `basic` (`client_secret_basic`) or `post` (`client_secret_post`). |
| `OIDC_ADMIN_EMAILS` | unset | Comma-separated verified email addresses granted `is_admin = TRUE` on login. |

When enabled, `/login` shows both the provider SSO button and the API key form, so access still works if the identity provider is offline. The flow uses PKCE S256, one-time state and nonce checks with 5-minute expiry, RS256 or ES256 ID token signature verification against the provider JWKS (HS256 and `none` are rejected), and `iss`, `aud`, `exp`, and `nonce` validation. Discovery and JWKS documents are cached for 10 minutes with refetch on unknown `kid`. OIDC identities map to deterministic `user_id`s; each browser login mints a dedicated session API key revoked on logout, so logging out one browser session does not revoke other sessions or user API keys. Without OIDC configured, `/login/oidc/start` and `/login/oidc/callback` return 404 and the login page shows only the API key form.

### Passkeys (WebAuthn)

Passkeys let users sign in with Touch ID, Windows Hello, or a hardware security key without typing an API key. They require `COWABUNGA_INTERNAL_SESSION_SECRET` on both `cowabunga-api` and `cowabunga-ui` (persistent session storage and the internal key minter) and a secure browser context (`https://` or `http://localhost`).

- Enrollment: sign in normally, click **Passkeys & teams** in the sidebar, then **Register passkey** and give the credential a label (maximum 20 passkeys per user). Registration options require discoverable resident keys and user verification; credentials are verified with `webauthn-rs` and stored as serialized `Passkey` JSON in `webauthn_credentials` via secret-guarded `/internal/passkeys/*` API endpoints; raw public key material is never exposed back to list endpoints.
- Username-less login: click **Sign in with Passkey (Touch ID)** on `/login`. The UI verifies the assertion challenge, exact origin, `rpIdHash`, user verification and presence flags, `userHandle` binding to the user, and monotonic signature counter (rejecting cloned-counter regressions) with ECDSA P-256 signature verification. Passkey sessions persist in libSQL and use a dedicated session API key (`revokeOnLogout: true`) that is revoked on logout.
- Relying party defaults: `rpId` and origin are derived from the validated request `Host` and `x-forwarded-proto` (plain HTTP only allowed for `localhost`, `127.0.0.1`, or `::1`). Optional overrides are `WEBAUTHN_RP_ID` and `WEBAUTHN_RP_ORIGIN` on `cowabunga-ui`. For LAN access over plain HTTP passkeys are intentionally disabled; use `http://localhost:<port>` over an SSH port-forward (`ssh -L <port>:127.0.0.1:3000 ...`) or an HTTPS endpoint with a DNS hostname (`WEBAUTHN_RP_ID=<hostname>`) for Touch ID enrollment.
- Build note: `cowabunga-ui` links OpenSSL (`openssl-sys`) for WebAuthn. Native macOS builds use Homebrew OpenSSL (`export OPENSSL_DIR=/opt/homebrew/opt/openssl@3` and `PKG_CONFIG_PATH=/opt/homebrew/opt/openssl@3/lib/pkgconfig` if automatic discovery does not find it). `packages/ui/Dockerfile` installs Wolfi `openssl-dev` in the builder and copies `libssl.so.4`, `libcrypto.so.4`, and their Wolfi transitive brotli libraries (`libbrotlienc.so.1`, `libbrotlidec.so.1`, `libbrotlicommon.so.1`) into the Chainguard `glibc-dynamic` runtime.

### Scoped API keys and network and model allowlists

Keys created without policy fields keep full access (`scopes` omitted). Scoped keys store policy arrays on `api_keys` and are evaluated on every Bearer request:

- `scopes` (JSON array on `POST /openai/v1/keys`, or `POST`/`PUT /openai/v1/keys/{id}/policy`): a subset of `models:read`, `chat:write`, `tools:execute`, `keys:manage`, `admin:read`. Omitting `scopes` creates an unrestricted key, or inherits the caller's scopes when the caller is scoped. Explicit scopes on a scoped key must be a subset of the caller's scopes; a scoped key can never mint a full-access key. `/api/v1/me` is always reachable by any valid key and returns `userId`, `keyId`, `isAdmin`, `scopes`, `allowedModels`, `allowedCidrs`, and `workspaceId`.
- `allowedModels`: array of allowed model ids. `/openai/v1/models` is filtered to allowed models, disallowed `/openai/v1/models/{id}` lookups return 404, and disallowed chat models return `403` (`model_not_allowed`). Fallback models also respect the caller's model allowlist.

## Deployment options

- **Native binaries**: `make build-rust` produces release binaries for the API and the UI. This is the smallest path and works on a laptop, a workstation, or a single server.
- **Containers**: `compose.ghcr.yaml` runs the published images, `Dockerfile.migrations` builds the database migration image, and `.dagger/` holds the Dagger pipelines that build and test the images. Optional deployment paths include OCI containers on Chainguard base images.
- **Air-gapped and cluster**: `bundles/` contains Zarf bundles for CPU and GPU nodes. Zarf is a packaging tool that ships containers, manifests, and data to a disconnected cluster, and UDS Core is a hardened Kubernetes baseline built on it. Helm charts and the older Python model backend packages under `packages/` support the same deployments.

## Repository layout

| Path | Contents |
| --- | --- |
| `rust/` | Rust workspace: `cowabunga-api`, `cowabunga-ui`, and supporting crates. |
| `packages/` | Python model backend packages used by the legacy Zarf deployments. |
| `legacy/` | Older Python API code kept for reference. |
| `bundles/` | Zarf bundles and UDS configuration for CPU and GPU nodes. |
| `docs/` | Overview, architecture, workflow, boundary interfaces, and legacy guides. |
| `adr/` | Architecture decision records, including vector database, model backend, database, and testing choices. |
| `specs/` and `.specify/` | Feature specifications and the planning templates used with them. |
| `tests/` | Test suites. |
| `website/` and `netlify.toml` | Documentation site. |
| `.dagger/` | Dagger build pipelines. |
| `scripts/` | Helper scripts. |

## Development and testing

```bash
make help        # list available targets
make build-rust  # release binaries for API and UI
make test-rust   # unit and integration tests for the core crates
make lint-rust   # rustfmt check plus clippy with warnings as errors
make fmt-rust    # format Rust sources
```

The Makefile includes `mk-clean.mk` for cleanup targets. The repository also uses pre-commit hooks (`.pre-commit-config.yaml`), commitlint for commit messages, markdownlint for Markdown, and hadolint for Dockerfiles.

The `gen-proto` target exists in the Makefile but has no recipe body yet, so running it does nothing.

## Documentation

- [docs/1.Overview.md](docs/1.Overview.md): what the platform is and how the pieces fit.
- [docs/2.Architecture.md](docs/2.Architecture.md) and [docs/3.Workflow.md](docs/3.Workflow.md): architecture and request flow.
- [docs/4.Deep-Exploration](docs/4.Deep-Exploration): per-domain detail for inference, gateway, persistence, infrastructure, and UI.
- [docs/5.Boundary-Interfaces.md](docs/5.Boundary-Interfaces.md): external interfaces.
- [docs/6.Database-Overview.md](docs/6.Database-Overview.md): database layout.
- [adr/](adr): why the project chose its database, model backend, and testing strategy.
- [AGENTS.md](AGENTS.md): guidance for automated contributors.

## Contributing and community

Read [.github/CONTRIBUTING.md](.github/CONTRIBUTING.md) before opening a pull request, and follow [.github/SECURITY.md](.github/SECURITY.md) for reporting vulnerabilities. Bug reports, feature requests, and technical debt items have issue templates under `.github/ISSUE_TEMPLATE`. The code of conduct is in [.github/CODE_OF_CONDUCT.md](.github/CODE_OF_CONDUCT.md), and supporters are listed in [SPONSORS.md](SPONSORS.md).

## License

Licensed under the terms in [LICENSE](LICENSE). An additional Apache 2.0 notice is in [LICENSE.apache](LICENSE.apache).
