# CowabungaAI — Agent Handbook

Instructions for AI coding agents working in this repository.
CowabungaAI (formerly LeapfrogAI) is a UDS-Zarf-deployable LLM inference
platform: a Rust OpenAI-compatible API, a Rust Leptos WebUI, zarf-packaged model
backends, and a GPU k3d cluster runtime.

*Verified against the working deployment: 2026-09-10.*

## Repository Layout

- `rust/crates/api/` — the main API service (Axum, OpenAI-compatible).
  - `rust/crates/api/src/main.rs` - server startup. Wires `LibsqlStorage`
    for local file paths or `libsql://`/`https://` `TURSO_URL` values. Non-dev
    charts set `COWABUNGA_DEV_MODE=0` and pass `COWABUNGA_API_KEY` from the
    `api-auth` secret (key `token`). Non-dev RAM `MemoryStorage` fallback
    requires explicit `COWABUNGA_ALLOW_INMEMORY=1` PLUS non-empty
    `COWABUNGA_API_KEY` (never automatic with `COWABUNGA_API_KEY` alone);
    `test-key` is seeded ONLY in `COWABUNGA_DEV_MODE=1` dev mode (or tests).
    libSQL env key seeding tags rows `name = 'env-bootstrap'`, revokes prior
    `env-bootstrap` rows on key rotation, and never overwrites `is_active`
    on conflict (`COWABUNGA_RESET_BOOTSTRAP_KEY=1` one-shot re-enables only
    the current env key). Local connections use `busy_timeout` 5s and
    transactional version-checked migrations. The chart uses local libSQL
    file `/data/cowabunga.db` on a shared PVC mounted at `/data`.
  - `rust/crates/api/src/bin/migrate.rs` — schema migrations binary.
    Reads `TURSO_URL` and optionally `TURSO_DATABASE_PATH`.
  - `rust/crates/repeater/` — minimal gRPC model backend in Rust
    (echo backend) proving the SDK server side; `just dev-repeater`.
- `rust/crates/db/src/libsql.rs` — libSQL client wrapper.
  **Important**: remote mode is used only for `libsql://` or `https://`
  URLs (both TLS); any other scheme (`http://`, `ws://`) falls back to
  `Builder::new_local` (file mode). Plain HTTP sqld endpoints therefore
  cannot be used remotely unless TLS is terminated.
- `rust/crates/sdk/` - Rust shared SDK crate (`cowabunga-sdk`): protobuf and
  gRPC bindings used by model backends.
- `rust/crates/ui/` - Rust Leptos SSR WebUI (`cowabunga-ui`): serves `/` and
  static assets plus same-origin `/ui-api/*` proxies and `/healthz`.
- `packages/` — one zarf package per component, each self-contained:
  - `packages/api/`, `packages/ui/`, `packages/vllm/`,
    `packages/text-embeddings/` (torch, 5.75 GB),
    `packages/text-embeddings-tiny/` (ONNX MiniLM, no torch),
    `packages/llama-cpp-python/`, `packages/whisper/`,
    `packages/turso/` (libSQL server), `packages/k3d-gpu/`.
  - Each has: `Dockerfile`, `zarf.yaml` (+ optional `zarf-config.yaml`
    for create-time sets/flavors), `values/upstream-values.yaml`
    (Helm), sometimes `chart/` ( Helm chart vendored) and `src/`.
- `legacy/cowabunga_sdk/` — source of the SDK wheel image.
- `Makefile` — the authoritative build/deploy flow (`make help`).
- `docs/notes/GPU_DEPLOYMENT_REPORT.md`, `docs/notes/KNOWN_ISSUES.md` — recon notes from the
  first GPU bring-up (some contents are stale; verify against code).

## Build & Deploy (the flow that actually works here)

Native Cargo targets on root `Makefile` (alongside Forge `build-forge`/`run-forge` and Zarf targets):
`build-rust` (`cargo build --release -p cowabunga-api -p cowabunga-ui`), `run-api` (dev mode defaults,
`COWABUNGA_DEV_MODE=1` seeds `test-key`), `run-ui` (`COWABUNGA_UI_BIND=127.0.0.1:3000` default, `OPENAI_API_KEY`
defaults to `test-key`), `test-rust` (`cargo test -p cowabunga-api -p cowabunga-db -p cowabunga-ui`),
`lint-rust`, `fmt-rust`. See `README.md` for native Rust quick start and env vars.

Container base images are Chainguard public images pinned by multi-arch index digest:
`packages/api/Dockerfile`, `packages/ui/Dockerfile`, and root `Dockerfile.migrations` use a 2-stage build from
`cgr.dev/chainguard/rust:latest-dev` (Wolfi `protoc` and `protobuf-dev` packages via retrying `apk add` (loop verifies `protoc --version` and `empty.proto` header; `build-base` preinstalled);
`ENV RUSTFLAGS=""` overrides dev `-D warnings` for release image builds; Chainguard `/usr/local/bin/cargo` wraps
cargo with `cargo-auditable`) into `cgr.dev/chainguard/glibc-dynamic:latest` runtime (`65532:65532`, API `/data`
copied pre-owned from builder because runtime has no shell). `packages/turso/Dockerfile` uses
`cgr.dev/chainguard/python:latest` pinned by digest with stdlib-only `packages/turso/api.py` (`http.server` +
`sqlite3`, no FastAPI/pip/bash/sqlite3 CLI; `scripts/init-db.sh` removed; handles SIGTERM via `os._exit(0)` as PID 1).
Turso migration job and `zarf.yaml` use pinned `cgr.dev/chainguard/curl:latest-dev`; unused `alpine:3.19` was removed.
`packages/ui/Dockerfile` also installs Wolfi `openssl-dev` in builder and copies `libssl.so.4`/`libcrypto.so.4` plus brotli
runtime deps (`libbrotlienc.so.1`, `libbrotlidec.so.1`, `libbrotlicommon.so.1`) into runtime for `webauthn-rs` (`=0.4.8` with `default-features = false` and
`incompatible-rust-versions = "fallback"` in `rust/.cargo/config.toml` for Rust 1.85 MSRV).
`packages/repeater/Dockerfile` builds the native Rust `cowabunga-repeater` binary on Chainguard Rust
into `glibc-dynamic` with `serve_with_shutdown` graceful SIGTERM/SIGINT shutdown.
`packages/llm-stub/Dockerfile` uses Chainguard `python:latest-dev` builder (Python 3.15.3, pip) and
`python:latest` runtime pinned by digest, installing pinned cp315 wheels (`grpcio==1.86.1`,
`protobuf==7.37.1`, etc.) and `legacy/cowabunga_sdk` via `--no-deps --no-build-isolation` from
`/tmp/build/cowabunga_sdk` (context `.`, directory basename `cowabunga_sdk` matters for setuptools `where=["../"]`).
`cowabunga-sdk` (`requires-python = ">=3.12"`, `grpcio==1.86.1`, `protobuf==7.37.1`, `pydantic==2.14.4`, `confz==2.1.0`)
and the ML backends run on modern Chainguard Python with NO Python 3.11:

- Python 3.15 native (`python:latest` runtime already contains `/usr/bin/python3.15` and `libpython3.15`, so backends only
  copy `.venv` and `libgomp`): `llama-cpp-python` (`llama-cpp-python==0.3.38` compiled from sdist, `numpy==2.5.5` via dep),
  `text-embeddings` (`torch==2.16.0` cp315, `numpy==2.5.5`, `sentence-transformers==5.3.0`, `transformers==5.27.1`,
  `tokenizers==0.23.3` abi3, `InstructorEmbedding==1.0.1`, `tqdm==4.70.2`). Do NOT bump `sentence-transformers` to 6.x:
  `InstructorEmbedding` 1.0.1 calls `self._text_length`, which ST 6.x removed (verified via real `encode` test; ST 5.3.0
  retains it and allows `transformers<6.0.0`).
- Python 3.14 (`text-embeddings-tiny` and `whisper`) ONLY because upstream `onnxruntime` 1.32.0 publishes wheels up to
  `cp314` (and `faster-whisper==1.2.1` depends on `onnxruntime`): builders `apk del` `python-3.15*`/`py3.15*` packages
  (conflict on virtual `python-3`/`python3-dev`) and install `python-3.14 python-3.14-dev py3.14-pip libgomp`; runtimes copy
  `/usr/bin/python3.14`, `/usr/lib/libpython3.14.so.1.0`, `/usr/lib/python3.14`, `libgomp.so.1` (`libgomp.so.1.0.0`), and
  `/cowabungaai/.venv` from builder (runtime `python:latest` ships OpenSSL 4 `libssl.so.4`/`libcrypto.so.4` and `libffi`,
  `libexpat`, `libstdc++`, `libgcc_s`, `libsqlite3`, `liblzma`, `libbz2`, NOT `libgomp` or `libpython3.14`). When `onnxruntime`
  ships cp315 wheels, these two can switch straight to the native 3.15 pattern (drop apk python + 3 runtime COPY lines).
Backend builders pull SDK wheels from `${SDK_REGISTRY}/awdemos/cowabungaai/cowabunga-sdk:${LOCAL_VERSION}`; `${SDK_DEST}`
also holds SDK transitive wheels (pip ignores cross-Python-tag wheels in `--find-links` and fetches matching ones).
`tokenizers` stays `0.23.3` (abi3) to satisfy both `transformers` (`>=0.23.1,<0.24`) and `faster-whisper` (`<1`).
`packages/vllm` uses Chainguard `python:latest-dev` pinned for BOTH builder and runtime (`vllm==0.35.0` declares `requires-python = ">=3.11,<3.15"` so Wolfi `python-3.14` + `python-3.14-dev` + `gcc` via apk in both stages; runtime needs `gcc` + `Python.h` because vLLM 0.35 compiles Triton C launchers at runtime) with PyPI CUDA 13 wheels (`torch==2.14.0`), no `nvidia/cuda` or pyenv. Runtime `ENV` sets `CUDA_HOME` to bundled `nvidia/cu13`, puts its `bin` on `PATH`, sets `VLLM_USE_FLASHINFER_SAMPLER=0` (FlashAttention 2 still selected for attention). Wrapper `VLLM_*` vars are popped from `os.environ` after `AppConfig()` load and before importing `vllm` (avoids vLLM unknown-env warnings). Local manual GPU runs without nvidia-container-toolkit must pass `-e TRITON_LIBCUDA_PATH=/usr/lib` when bind-mounting host `libcuda.so.1*` into `/usr/lib` and `--shm-size=4g`. Dockerfile installs pinned deps from pyproject before `COPY packages/vllm` so source edits rebuild in seconds. Verified on RTX 4060 Ti (sm89) with Qwen2.5-0.5B-Instruct on vLLM 0.35.0 (`torch==2.14.0+cu130`, Python 3.14.11): unit tests plus live gRPC health, `CountTokens`, unary `ChatComplete`, 20-chunk `ChatCompleteStream`, and 3-way concurrent requests (`['4','6','8']` no cross-talk) passed for both `enforce_eager=True` and `False` (torch.compile 21s + piecewise/FULL CUDA graphs); SIGTERM stop exit 0 in ~3s. `build_sampling_params` normalizes proto3 unset scalars from `cowabunga_sdk.llm.GenerationConfig` (`repetition_penalty<=0` -> `1.0`, `top_p<=0` or `>1` -> `1.0`, `top_k` clamped >=0, `seed` omitted when 0) and passes `temperature` straight through (never zeroed from `do_sample`), because `cowabunga-api` leaves `do_sample` and `repetition_penalty` unset and vLLM 0.35 rejects `repetition_penalty=0`. Verified end-to-end in a rootless k3s cluster (chart Deployment/PVC/Service/ConfigMaps + `crun` RuntimeClass, nonroot UID 65532) with vLLM gRPC health/count/unary/stream/concurrent and `cowabunga-api` `/openai/v1/chat/completions`. Published image `ghcr.io/awdemos/cowabungaai/vllm:0.35.0` (chart/Zarf default tag `0.35.0`).
Runtime uses `USER 65532:65532` and exec-form `ENTRYPOINT`/`HEALTHCHECK` via `/cowabungaai/.venv/bin/python` (no shell in runtime).
Upstream `ghcr.io/defenseunicorns` base and image namespaces are purged; project images use
`ghcr.io/awdemos/cowabungaai/...` consistently in Makefile, Zarf manifests, and chart values. Remaining non-Chainguard
exceptions (k3d GPU node image, `kiwigrid/k8s-sidecar`, vendor `libsql-server`, dev `registry:2`) are listed in `README.md`.

The build host runs docker = **podman 6.1.1 shim** over a rootful
podman machine VM. Everything is non-root via the world-writable socket:

```bash
# 1. Local registry (required before any image build)
make local-registry                      # registry on localhost:5000

# 2. Images (tag = git short SHA, e.g. 0bf35225)
docker build --platform linux/amd64 \
  --build-arg LOCAL_VERSION=$V --build-arg SDK_REGISTRY=localhost:5000 \
  -t ghcr.io/awdemos/cowabungaai/<component>:$V \
  -f packages/<component>/Dockerfile .
docker push --tls-verify=false localhost:5000/...
```

**Zarf package create + deploy** (works with no internet access on the
deploy target — models are downloaded at `create` time via
`scripts/model_download*.py` and data-injected into `/data/.model`):

```bash
zarf package create <pkg dir> -o . --flavor upstream \
  --set IMAGE_VERSION=$V --confirm
# copy the .tar.zst into the k3d node and deploy from inside the node
zarf package deploy /tmp/<pkg>.tar.zst --confirm
```

**Cluster** (one-time, see `packages/k3d-gpu/`): custom node image
`ghcr.io/awdemos/cowabungaai/k3d-gpu:<tag or :patched2>` with the
k3d entrypoint fix; cluster created, then `zarf init` + package deploys
for turso, tiny-embeddings, api, ui (and llama-cpp-python / vllm).

## Gotchas (verified the hard way — keep these)

1. **Zarf variables must have defaults.** An unset `ZARF_VAR_*` renders
   as the literal `###ZARF_VAR_X###` in Helm values, which evaluates
   truthy — that once silently rendered `uds.dev` Package CRDs that
   fail without UDS/Istio CRDs ("resource mapping not found"). If this
   repo's app is deployed without UDS Studio, the api/ui charts must
   NOT render `uds-package.yaml`/`istio-*` templates.
2. **`write_file`/patch tools refuse templated YAML** — Helm files
   containing `{{ }}` must be edited via Python, not the built-in
   write/patch tools (their linter misparses them).
3. **Always `docker cp` the freshly built package into the node
   before deploy** — a previously copied `/tmp/pkg-*.tar.zst` is NOT
   refreshed automatically; stale packages have caused silent rollbacks
   of fixes (the UI deploy loop lost ~30 min to this).
4. **Half-installed Helm releases**: interrupted deploys leave
   `pending-install` releases in surprise namespaces (e.g. UI in
   `cowabunga` instead of `cowabungaai`). Check with
   `zarf tools helm list -A` before re-deploying; uninstall leftovers.
5. **Migration job env contract** (api chart): `TURSO_URL` must
   be set; if `TURSO_DATABASE_PATH` is set, the migrate binary runs in
   local-file mode (and needs a mounted `/data`). The API chart uses
   local-file mode on `/data/cowabunga.db` backed by a persistent volume
   claim mounted at `/data` in both the migration Job and the API
   Deployment (never an emptyDir), with `replicaCount: 1` and `Recreate`
   strategy for single-writer local file safety. The migration Job is a Helm
   `pre-install,pre-upgrade` hook (weight `-5`) so it completes before the API
   Deployment rolls out; the data PVC is a `pre-install` hook (weight `-10`)
   so fresh installs bind it before the Job runs. Zarf `onDeploy.after` waits
   on Deployment `cowabunga-api` `Available` (not on the hook Job).
6. **Model package layout**: backends read `/data/.model/…`. For
   llama-cpp-python the gguf must be named `model.gguf`; for
   text-embeddings-tiny the ONNX must be `onnx/model.onnx` →
   normalized to `model.onnx`.
7. **GGUF architecture support**: `prism-ml/Ternary-Bonsai-1.7B-gguf`
   declares `general.architecture=qwen3` — needs llama-cpp-python
   >= 0.3.x (qwen3 support). `packages/llama-cpp-python` pins `0.3.38`,
   which also compiles cleanly on Chainguard native Python 3.15.
   Do not downgrade to 0.2.x.
8. **vLLM image has no GGUF loader** (no gguf entry in
   `QUANTIZATION_METHODS` at `vllm==0.35.0`): GGUF models go to
   llama-cpp-python, not vLLM.

## Code Style

- Rust: follow workspace conventions (`rust/crates/*`), keep error
  handling explicit; prefer `thiserror`-style variants.
- Python (backends): stdlib + SDK imports, log via `logging`, gRPC
  service classes subclass the SDK base classes (see
  `packages/*/main*.py`).
- UI code lives in `rust/crates/ui` (Leptos SSR components plus ES module JS/CSS assets); the legacy Leapfrog Svelte UI is retired and must not be rebuilt.
- Keep `zarf.yaml` variables defaulted; keep chart values valid
  Kubernetes quantities (never `cpu: 0`).

## Environment

- Registry: `localhost:5000` (world-access on the build host).
- In-cluster zarf registry: `127.0.0.1:31711` (from the node).
- Secrets: `turso-auth` (key `token`) in `cowabungaai` and `cowabunga`
  namespaces; `api-auth` (key `token`) provisioned in the API namespace
  (`cowabungaai`) and UI namespace (`cowabunga`) for API `COWABUNGA_API_KEY`
  and UI `OPENAI_API_KEY` via `secretKeyRef`.
- WebUI auth: Keycloak-free by default. Users log in at `/login` with an API key
  validated against the API, or via optional OIDC SSO when configured. Browser
  session cookie `cb_session` maps to `Session { api_key, expires_at }` in local
  memory for fast lookups; when `COWABUNGA_INTERNAL_SESSION_SECRET` is set on both
  UI and API, sessions also persist in libSQL `webui_sessions` (V5 migration)
  through API `/internal/sessions/{put,lookup,delete}` and `/internal/oidc/session`
  guarded by constant-time compared `x-cowabunga-internal-secret` (404 when
  secret unset). `revokeOnLogout` is `false` for user API-key logins (logout never
  revokes user keys) and `true` for OIDC sessions (logout revokes the minted
  session key). API-key login `Session` cookie adds `Secure` when
  `x-forwarded-proto` is `https`. Optional OIDC uses PKCE S256, state+nonce,
  RS256/ES256 JWK verification via `jsonwebtoken` `default-features = false`
  (no `time` crate; Rust 1.85 compatible), loopback-only http issuer exception
  (`valid_oidc_issuer`), `OIDC_ADMIN_EMAILS` role mapping, and 404 on
  `/login/oidc/*` when disabled. `users.is_admin` gates `admin/overview` and
  `admin/quotas` (403 otherwise) while chat quota enforcement applies to all.
  Env-bootstrap keys share one canonical operator `user_id` across rotations
  (preserving existing operator `user_id` on upgrade) with `users.is_admin=1`.
  `COWABUNGA_UI_ALLOWED_HOSTS` sets extra allowed Host/Origin hostnames for
  the Host-header check.
- API key management: authenticated `GET /openai/v1/keys` and `POST /openai/v1/keys`
  (body `{"name":"..."}` 1..64 non-control chars) plus `DELETE` (or `POST`)
  `/openai/v1/keys/{id}`. Created keys (`cb-` + 64 hex chars) belong to the caller's
  `user_id`, store only SHA-256 `key_hash` in `api_keys`, return plaintext once on
  create, cap at 50 active keys per user, and survive restarts (env seed rotation
  only touches `name = 'env-bootstrap'`). Current request key cannot be self-revoked.
  Rust WebUI proxies these at `/ui-api/keys` (cookie or Bearer auth) and exposes
  Preferences, API keys dialogs, Zen mode (`Alt+Z`), and footer copyright. Browser
  user preferences persist in localStorage key `cowabunga:user-preferences:v1` and
  set defaults for NEW chats. Per-chat sampling parameters live on each thread's
  `params` (`maxTokens`, `temperature`, `topP`, `topK` 0..200 (0 disables),
  `frequencyPenalty`/`presencePenalty` -2..2, `seed` uint32, `reasoningEffort`,
  `stop` string) and persist with thread localStorage data. UI proxy allowlist and
  API `ChatCompletionRequest::validate` both enforce `top_k` integer 0..200,
  penalties -2..2, `seed` uint32, and `stop` 1..4 non-empty sequences (<=256 chars
  at proxy, <=128 in UI validation). Chat panel also offers Markdown/JSON export,
  sidebar search (`Ctrl+K`), and a context token estimate meter.
- Feature Pack 2 (WebUI + API):
  - Branching chats: `thread.messages` is active branch's live array;
    `thread.branches` holds `{id,name,createdAt,messages}` snapshots and
    `activeBranchId` selects active branch (`syncActiveBranchSnapshot` keeps active
    entry synced). Editing a user message forks a new branch at its index.
  - Server chat sync (migration V3 tables `webui_chats`, `webui_shares`,
    `webui_documents`): authenticated `/api/v1/chats` GET and `/api/v1/chats/sync`
    POST (`{"threads":[],"deletedIds":[]}` LWW by `updatedAt` ms in one IMMEDIATE tx)
    return `{"threads":[...]}`; `/api/v1/chats/{id}` DELETE. WebUI syncs via
    `/ui-api/chats` when `syncChats` preference enabled or `Sync chats now` clicked.
  - Share links: `POST /api/v1/shares` returns `path` `/shared/<token>` once (only
    SHA-256 token hash stored); public unauthenticated API `GET
    /api/v1/shares/public/{token}` and UI page `/shared/<token>` (plus proxy
    `/ui-api/public-shares/<token>`), both rate-limited per IP. Revoke via
    `DELETE /api/v1/shares/{id}`. WebUI has Share link button + Copy in Chat
    parameters.
  - RAG: `POST`/`GET /api/v1/files` and `DELETE /api/v1/files/{id}` store text
    chunks (max 200k chars/doc, 100 docs/user). `POST /api/v1/rag/query` does
    lexical BM25 retrieval (`method: "bm25"`). WebUI Files / RAG dialog uploads
    text/code files and attaches docs per chat (`ragEnabled`, `attachedDocIds`).
  - Tools and web search: `POST /api/v1/tools/web_search` queries SearXNG at
    `COWABUNGA_SEARCH_BASE_URL` (default `http://127.0.0.1:18080`, 8s timeout,
    30/min per key). WebUI tool loop executes `calculator` (pure parser, never
    `eval`), `get_current_time`, `web_search` up to 3 rounds when `tools` enabled
    per chat or in Preferences. Proxy `build_allowlisted_payload` allows `tool`
    role, `tool_calls`, `tools`, `tool_choice` with bounds.
  - Other WebUI features: inline sidebar rename, prompt library and slash
    commands (`/branch`, `/zen`, `/clear`, `/search <query>` and `/<preset>` with
    `{{input}}`), per-chat folder/tags and pinned-first sidebar + folder filter
    (`Ctrl+K` search), themes (`dark`, `light`, `contrast`) and font sizes in
    Preferences, per-chat sampling parameter presets, image attachments gated to
    vision-capable models (runtime-only base64, `imageNames` persisted), browser
    SpeechRecognition dictation and speechSynthesis read-aloud.

- Feature Pack 3 (multi-model, RAG, tools, voice, automation, sync, PWA):
  - Migration V4 (`webui_pack3`): tables `webui_kv` (per-user/kind/id JSON store, cap
    2000 items per kind and 4MB per value), `webui_doc_embeddings`, `webui_comments`,
    `api_usage_daily`, `api_key_quotas`; adds `live` and `thread_id` columns to
    `webui_shares`. All storage access is scoped by `user_id` except the internal
    scheduler method `list_kv_by_kind_all_users`.
  - Migration V5 (`webui_sessions`): libSQL-persisted WebUI session store
    keyed by SHA-256 `token_hash` with `revoke_on_logout` flag, expiry index,
    500-session cap per user, and `users.is_admin` role helpers.
  - Migration V6 (`platform_hardening`): `api_keys` policy columns (`scopes`,
    `allowed_models`, `allowed_cidrs`, `workspace_id`), `workspaces` and
    `workspace_members`, `webauthn_credentials`, `api_runs`, and
    `api_request_metrics` tables.
  - Extra OpenAI HTTP model backends: env `COWABUNGA_HTTP_MODELS` as comma-separated
    `public_name=http://host:port/v1` or `name=base@upstream_id` entries registered
    in `ModelRegistry` and `model_backends`. `COWABUNGA_VISION_MODELS` lists
    vision-capable model IDs and `COWABUNGA_MODEL_CONTEXTS` (`name=tokens,...`)
    overrides context windows; `/openai/v1/models` returns `context_window` and
    `capabilities`. Mac Studio registers Mac Qwen4 (`ThinkingCap-Qwen4-35B-A3B-Q4_K_M`),
    Spark vLLM (`ThinkingCap-Qwen4-35B-A3B-NVFP4` at `http://192.168.2.4:8320/v1`),
    and local vision (`Qwen2.5-VL-3B-Instruct` at `http://127.0.0.1:8340/v1`).
  - New API endpoints (under `auth_middleware` except noted): SSE `/api/v1/events`
    (per-user events filtered by `userId`; `webui_chats` sync/delete and scheduler
    emit `chats_changed`). Client-side model routing rules (KV kind
    `routing_rule` cached in localStorage `cowabunga:routing-rules:v1`) and
    fallback chain (`prefs.fallbackModels` or text models fallback default) run
    through `Pack3Routing` in `pack3_admin.js` and `ChatRunController` `start`:
    `pickModel` overrides the turn model before send, and pre-content upstream
    429/5xx, network, or stream errors retry with the fallback chain up to 3
    candidates without duplicating the user bubble (Arena/Eval `runCompletion`
    stays pinned), `GET`/`PUT /api/v1/preferences`, `GET /api/v1/backup`,
    `POST /api/v1/restore`, whitelisted `/api/v1/kv/{kind}[/{id}]` (`persona`,
    `routing_rule`, `eval_suite`, `eval_run`), `/api/v1/feedback` (`/export`),
    `/api/v1/admin/overview` and `POST /api/v1/admin/quotas` (daily per-key request/
    token quotas enforced in chat route with 429 `quota_exceeded`; usage recorded
    for unary and streamed responses), `/api/v1/schedules` CRUD plus `/{id}/run` and
    background `spawn_scheduler` (5-field UTC cron or `intervalMinutes`; results
    saved as new threads in `webui_chats` with optional SSRF-checked webhook),
    `/api/v1/collections` CRUD, `/api/v1/mcp/servers` CRUD plus `/{id}/test`,
    `/api/v1/mcp/tools/list` (OpenAI function names `mcp__...` <=64 chars) and
    `/api/v1/mcp/call` (stdio newline JSON-RPC via `tokio::process::Command` with
    `kill_on_drop` and streamable HTTP MCP with SSE parsing and `Mcp-Session-Id`),
    OpenAPI `/api/v1/tools/openapi/import`, `/api/v1/tools/openapi` (`DELETE
    /{name}`) and `/call` (`$ref` resolution, SSRF `validate_outbound_url`, redirect
    policy none), `POST /api/v1/tools/run_code` (sandbox proxy), audio `POST
    /openai/v1/audio/transcriptions` (base64 WAV/JSON -> manual CRLF multipart to
    whisper-server `/v1/audio/transcriptions`) and `POST /openai/v1/audio/speech`
    (JSON -> binary WAV passthrough). Per-key API usage and error ring buffer live
    in `Pack3Runtime` (`src/pack3_runtime.rs`); SSRF and HTML text helpers in
    `src/ssrf.rs`.
  - RAG & web search: `upload_file` indexes document chunks into embeddings via
    `COWABUNGA_EMBEDDINGS_BASE_URL` `/v1/embeddings` (best-effort; response adds
    `embeddings: bool`) and `delete_webui_document` deletes stored embeddings.
    `/api/v1/rag/query` accepts `collection_ids` and `use_embeddings` and returns
    RRF hybrid BM25+vector retrieval (`method: "hybrid"`) or falls back to pure BM25
    (`method: "bm25"`, `webui_pack2` assertions unchanged). `web_search` keeps
    `max_results` 1..8 and adds `allowed_domains`, `blocked_domains`, `time_range`,
    `redact_pii`, and `fetch_full` (full-page text capped and SSRF-checked).
  - Shares: `POST /api/v1/shares` accepts `live` and `threadId`; `PUT
    /api/v1/shares/{id}` updates owned active share payload; public `GET
    /api/v1/shares/public/{token}` includes `live` and `comments`; public
    rate-limited `POST /api/v1/shares/public/{token}/comments` adds comments.
  - WebUI: scripts `/app.js` (core `ChatRunController` + `window.CowabungaCore`
    bridge and `CowabungaPack3` hooks), `/pack3_logic.js` (pure functions exported
    and on `globalThis.Pack3Logic`), `/pack3_chat.js` (`Pack3ChatImpl`,
    `Pack3ChatPure`, and `CowabungaPack3` dispatcher), `/pack3_admin.js`
    (`Pack3AdminImpl`, `Pack3AdminPure`) all without inter-module imports so
    Prompt editor modal (`#prompt-editor-btn` in `.topbar .controls`, `Alt+P`,
    `/prompteditor`, command palette, inline button beside `#system-prompt`)
    edits chat `systemPrompt` via `updateThread` and template library via
    `CowabungaCore.getLocalLibraryData`/`applyLocalLibraryData` (same store as
    slash commands). Supports `{{var}}` fill fields, live preview + token
    estimate, revision history in localStorage `cowabunga:prompt-editor-meta:v1`
    (separate from prompt JSON because `sanitizePromptLibrary` keeps only
    `{id,name,template}`), insert-to-composer, and Run now.
    data-URL Node tests work. `/ui-api/*` proxies mirror the API endpoints plus
    SSE `/ui-api/events` and binary `/ui-api/audio/speech`. Features: multi-candidate
    compare, blind Model Arena leaderboard, Council synthesis, per-message stats/
    model badges/quote/bookmarks/outline, personas synced via KV, JSON schema mode
    with live badge and Repair JSON, thumbs feedback, context breakdown/compaction
    branch, queue vs steer follow-ups, web search depth UI with citations drawer,
    hybrid RAG collections and `@` mentions, MCP/OpenAPI/`run_code` tools with
    Approve/Always/Deny modal and plot artifacts, schedules UI, live share
    auto-push with public auto-polling and comments, SSE cross-device sync,
    incognito memory-only threads, per-thread drafts, backup/restore and branch/
    HTML/PDF exports, command palette (`Ctrl/Cmd+K`), `?` shortcuts and optional
    Vim nav, admin dashboard, eval harness, PWA `/manifest.webmanifest`, `/sw.js`,
    `/icon.svg`, and sidebar touch swipe. Keep UI concurrency defaults
    `global_sem` 8, `per_caller_concurrency` 6, `chat_rate_limit` 90.
  - macOS sidecars (`scripts/macos-sidecars/`): loopback-only LaunchAgents on Mac
    Studio `8340` vision (`llama-server` Qwen2.5-VL-3B Q4_K_M + mmproj Q8_0, alias
    `Qwen2.5-VL-3B-Instruct`), `8341` embeddings (`bge-small-en-v1.5` Q8_0), `8342`
    sandbox (`sandbox_server.py` using `/usr/bin/sandbox-exec` seatbelt denying
    network and sensitive file reads/writes plus matplotlib auto-save), `8343`
    Whisper STT (Homebrew `whisper-server` with `--inference-path
    /v1/audio/transcriptions`), and `8344` Kokoro TTS (`kokoro_server.py` OpenAI
    `/v1/audio/speech`). Also `ai.cowabungaai.https` Python TLS reverse proxy on
    `0.0.0.0:3443` forwarding to UI `127.0.0.1:3000` so browsers get a secure
    context for mic and service workers over LAN. Sidecar service changes require
    `bootout` plus `bootstrap` with retry (`bin/reload_agents.py` on Mac); bare
    `kickstart -k` does not reload plist arguments or env. Spark Docker `DOCKER-USER`
    chain needs rule allowing `192.168.2.9/32` tcp 8320 (persisted by Spark systemd
    unit `mac-vllm-docker-allow.service`).

- Model endpoints: bundles wire gRPC via Zarf var `GRPC_MODELS` (Helm
  `api.grpcModels`, env `COWABUNGA_GRPC_MODELS`) in format
  `name=http://host:port,...` (full `http://` or `https://` URIs required, never
  bare `host:port`). The `name` key is the public client-facing model ID in
  `model_registry` and chat `model` requests (`GrpcBackend` channel lookup by
  `request.model`); keep `MODEL` (`COWABUNGA_MODEL`) and UI `MODEL`
  (`DEFAULT_MODEL`) equal to that public key. Bundles use public model
  `ThinkingCap-Qwen4-35B-A3B-Q4_K_M` pointing to
  `http://llama-cpp-python-model.cowabungaai.svc.cluster.local:50051` (CPU) or
  `http://vllm-model.cowabunga.svc.cluster.local:50051` (GPU).
- Optional HTTP model override: Zarf `MODEL_BASE_URL` (Helm `api.modelBaseUrl`,
  env `COWABUNGA_MODEL_BASE_URL`) defaults to `""` (rendered only when non-empty)
  for a reachable OpenAI-compatible HTTP `/v1` endpoint used by
  `OpenAiCompatBackend` HTTP `/chat/completions`. Never point it at a gRPC
  `:50051` Service or nonexistent placeholder; gRPC-only mode leaves it unset.
  A name in `COWABUNGA_GRPC_MODELS` owns that model ID (no competing HTTP model
  or `/ready` HTTP probe is registered for it, even if `MODEL_BASE_URL` is set).
- Chat guard per-key limits on `/openai/v1/chat/completions`: non-streaming
  concurrency `COWABUNGA_CHAT_CONCURRENCY_LIMIT` (default `8`), streaming
  concurrency `COWABUNGA_STREAM_CONCURRENCY_LIMIT` (default `4`, permit held
  for SSE body lifetime; `0` disables stream cap), sliding-window rate
  `COWABUNGA_CHAT_RATE_LIMIT` (default `120` per `60`s), and non-streaming
  timeout `COWABUNGA_NON_STREAM_TIMEOUT_SECS` (default `90`, `0` falls back to
  `90`).
- Pre-commit `js-syntax-check` uses the host `node` on `PATH` (`language:
  system` ignores `default_language_version`) and requires Node.js >= 18.
- Pre-commit `hadolint-docker` sets `require_serial: true` to avoid concurrent
  `:Z` SELinux relabel races on `.hadolint.yaml`.
- NodePorts: UI on `30080/30081` (node-level; reach patterns documented
  in the podman-machine-k8s skill).
- Model tooling venv for HF downloads: `.venv-modeltools/`
  (python3.12; huggingface_hub + hf_transfer). PEP 668 blocks pip
  system installs — always use this venv.

## Verification Checklist Before Claiming "Deployed"

- `kubectl -n cowabungaai get pods` → all Running/Completed, no
  `CreateContainerError`.
- `kubectl exec deploy/cowabunga-api -c sidecar -- wget -qO- \
  http://cowabunga-api:8080/ready` → `{"ready":true,...}`.
- UI service returns HTTP 200 (`wget`/curl probe through a pod).
- For model services: one real inference round-trip before declaring
  success (embed call for te*, generate for llama-cpp / vllm).

## Feature Pack 6 (security, runs, routing, observability, supply chain)

- Passkeys: WebUI `/login/passkey/{auth/register}/{start,finish}` in
  `ui/src/passkey_auth.rs` backed by API `/internal/passkeys/*` (shared internal
  secret, `webauthn_credentials` V6 table, 20/user cap, cross-user `cred_id`
  Conflict). Registration uses `webauthn-rs` 0.4.8; discoverable login uses
  `start_passkey_authentication(&[])` challenge options plus strict manual W3C
  assertion verification (challenge, origin, rpIdHash, UP/UV flags, userHandle
  UUID v5 match, clone counter check) and ES256 DER-to-raw verification via
  `jsonwebtoken` `crypto::verify` (ring). Passkey sessions mint API keys with
  `keyName: "webui-passkey-session"` (`revokeOnLogout: true`, revoked on
  logout). Passkey routes return 503 unless internal secret set and 400 on
  non-HTTPS non-loopback rpId. Use `localhost` or DNS hostnames for enrollment.
- Scoped keys & workspaces: `AuthUser` carries `scopes`, `allowed_models`,
  `allowed_cidrs`, `workspace_id`, `client_ip`; `auth_middleware` enforces scope
  mapping (`required_scope`) and CIDRs (`ip_allowed`, 403 `ip_not_allowed`).
  `scopes` empty = unrestricted legacy keys. `POST /openai/v1/keys` accepts
  `scopes`/`allowedModels`/`allowedCidrs`/`workspaceId` with caller-subset and
  CIDR inheritance anti-escalation; `POST|PUT /openai/v1/keys/{id}/policy`
  updates policies live. Workspace keys set `api_keys.user_id = workspace.id`
  (shared workspace principal) and `workspace_id` column. UI `security_ui.js`
  serves `/security_ui.js` with `SecurityUIPure` helpers, Passkeys & teams
  modal, and a single `window.fetch` wrapper on `POST /ui-api/keys`.
- Runs: `RunManager` in `api/src/run_manager.rs` keyed by `(user_id, run_id)`
  (idempotent), detached upstream producer independent of client SSE drop,
  `api_runs` checkpoints/final rows, SSE `id:` seq frames with `run_meta` named
  event and `[DONE]` on all terminal states, `GET /api/v1/runs/{id}/stream`
  resume via `?after=`/`Last-Event-ID` and DB fallback replay after restart,
  watch-channel cancel, `run_completed` fanout on `pack3.events`. Routes under
  `/api/v1/runs*` and UI `/ui-api/runs*`. Browser `app.js` attaches `runId` and
  `traceparent` only on non-incognito turns and reconnects up to 3 times.
- Routing & schema: `RouterState` in `api/src/routing.rs` holds per-model
  semaphores (`COWABUNGA_MODEL_CONCURRENCY`, default limit 32, queue timeout
  30s -> 429 `model_queue_timeout` + `Retry-After: 2`), circuit breakers
  (`COWABUNGA_CB_FAILURE_THRESHOLD` 3, `COWABUNGA_CB_COOLDOWN_SECS` 30, single
  half-open probe), prefix SHA-256 checkpoint affinity across `|` multi-replica
  URLs or `COWABUNGA_MODEL_REPLICAS`, and fallback chains
  (`COWABUNGA_MODEL_FALLBACKS` `a=b,c;d=e` format, pre-content 429/5xx/transport
  only, model allowlist respected). `schema_guard.rs` validates schema
  definitions on all `json_schema` requests (400 on invalid) and enforces
  strict non-stream validation + 1 repair retry + 422 `schema_validation_failed`
  only when `json_schema.strict` or `schemaStrict: true` is set (never on plain
  non-strict formats or SSE streams). UI `OpenAiCompatBackend::post` attaches
  `CURRENT_TRACEPARENT` task-local header.
- Observability & cost: `api/src/otel.rs` `SpanHub` buffers `RequestTelemetry`,
  flushes every 3s to `insert_api_request_metric` and exports OTLP/HTTP JSON in
  chunks of <=512 (`OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`/`OTEL_EXPORTER_OTLP_ENDPOINT`),
  keeps deduped in-memory metrics/spans for immediate queries. Admin-only
  `/api/v1/admin/observability?hours=24` and `/api/v1/admin/traces/{trace_id}`
  gated on `is_admin`. Admin UI Observability & cost section in `pack3_admin.js`
  plus `Pack3AdminPure.evalGateVerdict` UI gate check. `COWABUNGA_MODEL_PRICES`
  `model=in:out` per 1M USD with `*` wildcard drives `estimate_cost_usd`.
- Eval & supply chain: stdlib `scripts/run_eval_gates.py` ports exact JS
  `scoreEvalAnswer` (JS half-up rounding; verified vs Node in unittest),
  supports `--from-kv`, `--offline-fixture`, `--baseline` pass-to-fail
  regression gate (exit 0 pass, 1 gate fail, 2 config/IO error) and Makefile
  `test-eval-gates`/`eval-gates` targets. Workflows `eval-gates.yml` (offline PR
  gate + fail-closed regression self-test + manual live `--from-kv`) and
  `supply-chain.yml` (SBOM artifacts on PR, build+push+cosign keyless OIDC
  sign+SBOM attest+verify on main/dispatch to `cowabunga-api`, `cowabunga-ui`,
  `api-migrations` GHCR repos). `Makefile` `docker-llm-stub` builds from root
  context `.` without `sdk-wheel-registry` prereq. CI `rust-ui-checks.yml`
  installs `libssl-dev` and runs `--locked` clippy/tests including
  `cowabunga-db`. `.github/scripts` / pre-commit hooks must pass on all files.

Public prebuilt GHCR images (published by `.github/workflows/supply-chain.yml`):
`ghcr.io/awdemos/cowabungaai/{cowabunga-api,cowabunga-ui,api-migrations,repeater}`.
Workflow `build-arch` matrix builds native amd64 (`ubuntu-latest`) and arm64
(`ubuntu-24.04-arm`, public-repo ARM runner, never QEMU Rust cross-compile) for
all 4 images with `--provenance=false`, pushes fixed arch tags `:amd64` and
`:arm64`, smoke-tests each arch natively on its runner (API `/healthz`, UI
`/healthz`, migrations run exit 0, repeater TCP 50051), then `merge-sign-publish`
merges multi-arch indexes via `docker buildx imagetools create` for `:latest`,
commit SHA tag, and optional version tag (`v*` push or `release_tag` dispatch
input). Job-level `concurrency` (`supply-chain-${{ ... 'release-images' }}`,
`cancel-in-progress: false`) serializes main/tag image runs so concurrent main and
tag pushes never race on tags. `repeater` package Dockerfile has source label so
new package links and stays public like the other 3 (all 4 verified `public`).
Signing by immutable `@sha256` index digest + cosign attest SPDX SBOM + verify
before publishing GitHub Release (tags only) with SBOMs and `sha256sums.txt`.
Root `compose.ghcr.yaml` pulls public GHCR `latest` images and runs API + UI +
gRPC `repeater` echo model on loopback ports with named volume `/data` and
`COWABUNGA_DEV_MODE=0`; `COWABUNGA_GRPC_MODELS` uses `${VAR-default}` (no colon)
so setting it empty overrides to `COWABUNGA_MODEL_BASE_URL` HTTP model.

## Dagger Build Module (v0.21.12)

`dagger.json` at repo root (`source: ".dagger"`, Python SDK) defines the `cowabungaai` module in `.dagger/src/cowabungaai/main.py` (class name must stay `Cowabungaai` to match `__init__.py`). Functions: `lint` (fmt, clippy on api/ui/db, JS syntax), `test-python` (eval gates + offline fixture), `test-rust` (`package="all"` -> db/api/ui concurrently, or one of `RUST_PACKAGES`), `build-image` (`source.docker_build` returning `dagger.Container`), `smoke-image` (service-bound probes for `api`, `ui`, `repeater`, one-off for `migrations`), and `ci` (`asyncio.gather(..., return_exceptions=True)` over lint/test-python/test-rust).

Verified gotchas on rootless Podman (Fedora):

- Dagger source `DefaultPath(".")` resolves relative to `dagger.json` dir (repo root), so `.` is correct and `".."` is rejected.
- Dagger Python SDK chain setters are synchronous `.with_user(...)`, `.with_env_variable(...)`, `.with_mounted_cache(...)`; `.user()` is an async getter. Terminal `.stdout()` is async and requires `await`.
- Install Rust `1.85` (`rust-toolchain.toml` channel) in `_rust_toolchain_base()` (a container with NO cache-volume and NO `/src` mounts, installing into immutable rootfs `/opt/rustup`), and have `_rust_container()` chain off that container object, adding cache volumes and `/src` AFTER. Dagger evaluates/snapshots the toolchain install layer once and every lint/test branch forks from it (never put rustup installs in per-branch execs over a shared mutable `/rustup-home` cache volume: parallel siblings race and corrupt toolchains; per-branch installs after unique cache mounts also duplicate downloads 5x). Also `smoke_image` for `ui` must set `COWABUNGA_UI_ALLOWED_HOSTS=app` because UI `security_mw` rejects `Host: app:3000` with 403 `host_forbidden` otherwise. `rustup-init.sh`'s internal downloader has no `--retry` and `static.rust-lang.org` occasionally drops TLS (`Unexpected TLS EOF`), so wrap `sh /tmp/rustup-init.sh` in an outer 6-attempt retry loop. Symlink toolchain dir to `/opt/rust-1.85` and invoke real binaries `/opt/rust-1.85/bin/cargo` with `PATH=/opt/rust-1.85/bin:/usr/bin:/bin` and explicit `RUSTC`/`RUSTFMT` (never mix `/cargo-home/bin` rustup proxy hardlinks with Chainguard's `/usr/bin` 1.100+ toolchain or its `/usr/local/bin/cargo` wrapper: mixing clippy-driver/sysroot paths causes `E0463 can't find crate for std/core`). Bundled Chainguard toolchain (1.100+) also has newer clippy lints (`result_large_err`, `sort_by_key`) that fail under repo `rustflags = ["-D", "warnings"]` and do not match CI 1.85. `RUST_SETUP` must also install Wolfi `python-3 nodejs npm` (`/usr/bin/python3` and `node`/`npm` on PATH) alongside `protoc protobuf-dev openssl-dev curl`: Chainguard `rust:latest-dev` has no python/node by default, while `ubuntu-latest` CI does and `cowabunga-api` tests spawn `python3` MCP stdio servers (`webui_pack3_tools::mcp_stdio_real_python_end_to_end_and_validation`) and `node`/`npm` OpenAI SDK tests (`wave13_chat`, `wave13_router_threads`). Only `CARGO_HOME=/cargo-home` (registry cache) and per-crate `CARGO_TARGET_DIR` use Dagger cache volumes. Dagger engine injects `OTEL_EXPORTER_OTLP_*` env vars AT EXEC TIME (`http://127.0.0.1:<port>` tracing receiver), OVERRIDING container `withEnvVariable` values, which breaks `SpanHub::new()` tests asserting OTLP disabled by default (`pack6_observability::otlp_http_export_reaches_local_mock_receiver`); `unset OTEL_EXPORTER_OTLP_ENDPOINT OTEL_EXPORTER_OTLP_TRACES_ENDPOINT OTEL_EXPORTER_OTLP_METRICS_ENDPOINT` inside the `sh -c` wrapper of `_test_one_crate` so the child `cargo test` process never inherits them. Mount source with `.with_directory("/src", _clean_source(source))`, NEVER `.with_mounted_directory("/src", ...)`: bind-mounted source has fresh mtimes every session and busts both Dagger `withExec` layer cache and Cargo fingerprints, forcing full local-crate recompiles on every call. Also note Dagger `Container.from` image pull/export can take 2-3 min per new session on cold snapshot namespaces; be patient and check `ps`/`podman logs` before assuming a hang. `_test_one_crate` wraps `cargo test` in `sh -c "... > log 2>&1; rc=$?; cat log; echo CARGO_TEST_EXIT=$rc"` (shell exits 0) so `.stdout()` returns logs even on exit 101 instead of raising a bare `exit code: 101` with no failure details.
- On rootless Podman, `DOCKER_HOST` + default Dagger Docker provider breaks `docker exec` stdio when clients disconnect, leaving hung conmons. Use `scripts/dagger-local.sh` which runs a `--privileged` engine container with host bind-mounted socket dir and `unix://` `_EXPERIMENTAL_DAGGER_RUNNER_HOST`, `DAGGER_NO_CLOUD=1`, `DAGGER_CLOUD_TOKEN` unset, and non-`host` CNI worker networking (`--oci-worker-net host` breaks namespace workers).
- Engine containers restart `/etc/dnsmasq-resolv.conf` to link-local `169.254.1.1` on (re)start; `scripts/dagger-local.sh` rewrites it on every invocation from `resolvectl dns` + `1.1.1.1`/`8.8.8.8` via non-interactive `$RUNTIME exec` (never `-i`). Never SIGKILL the Dagger CLI; cancel cleanly via SIGTERM/task stop.
- After changing `@function` signatures run `dagger develop` (or `scripts/dagger-local.sh develop`). `.dagger/sdk` and `.dagger/.venv` are gitignored; `.dagger/uv.lock` is committed.
