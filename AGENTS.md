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

The build host runs docker = **podman 6.1.1 shim** over a rootful
podman machine VM. Everything is non-root via the world-writable socket:

```bash
# 1. Local registry (required before any image build)
make local-registry                      # registry on localhost:5000

# 2. Images (tag = git short SHA, e.g. 0bf35225)
docker build --platform linux/amd64 \
  --build-arg LOCAL_VERSION=$V --build-arg SDK_REGISTRY=localhost:5000 \
  -t ghcr.io/defenseunicorns/cowabungaai/<component>:$V \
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
`ghcr.io/defenseunicorns/leapfrogai/k3d-gpu:<tag or :patched2>` with the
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
   >= 0.3.x (qwen3 support, Apr 2025). The repo pinned 0.2.72 and was
   bumped to 0.3.20 for this reason. Do not downgrade blindly.
8. **vLLM image has no GGUF loader** (no gguf entry in
   `QUANTIZATION_METHODS` at the pinned version) — GGUF models go to
   llama-cpp-python, not vLLM.

## Code Style

- Rust: follow workspace conventions (`rust/crates/*`), keep error
  handling explicit; prefer `thiserror`-style variants.
- Python (backends): stdlib + SDK imports, log via `logging`, gRPC
  service classes subclass the SDK base classes (see
  `packages/*/main*.py`).
- UI code lives in `rust/crates/ui` (Leptos SSR components plus static JS/CSS
  assets); the legacy Leapfrog Svelte UI is retired and must not be rebuilt.
- Keep `zarf.yaml` variables defaulted; keep chart values valid
  Kubernetes quantities (never `cpu: 0`).

## Environment

- Registry: `localhost:5000` (world-access on the build host).
- In-cluster zarf registry: `127.0.0.1:31711` (from the node).
- Secrets: `turso-auth` (key `token`) in `cowabungaai` and `cowabunga`
  namespaces; `api-auth` (key `token`) provisioned in the API namespace
  (`cowabungaai`) and UI namespace (`cowabunga`) for API `COWABUNGA_API_KEY`
  and UI `OPENAI_API_KEY` via `secretKeyRef`.
- WebUI auth: the Rust WebUI has no built-in Keycloak auth. Users log in at
  `/login` with an API key validated against the API (stored in an in-memory
  session behind the `cb_session` cookie and forwarded per user upstream).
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
