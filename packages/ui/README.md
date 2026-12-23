# CowabungaAI UI (Rust WebUI)

The CowabungaAI WebUI is the native Rust `cowabunga-ui` crate in
`rust/crates/ui/` (Leptos SSR on Axum with a same-origin proxy to the
CowabungaAI Rust API). The legacy Leapfrog Svelte UI has been retired.

## Authentication and configuration

The WebUI has its own session login rather than Keycloak. Users sign in at
`/login` with an API key that the server validates against the CowabungaAI API.
The key is held in an in-memory server session behind the `cb_session` cookie
and forwarded per user on `/ui-api/*` calls, so two users' inference calls use
their own identities.

Environment variables read by `cowabunga-ui`:

| Variable | Default | Purpose |
|----------|---------|---------|
| `COWABUNGA_API_BASE_URL` | `http://127.0.0.1:8080` | Base URL of the CowabungaAI Rust API (without `/openai/v1`) |
| `DEFAULT_MODEL` | `ThinkingCap-Qwen4-35B-A3B-Q4_K_M` | Default model selected in the chat model dropdown |
| `COWABUNGA_UI_BIND` | `0.0.0.0:3000` in container/chart (rendered from `service.port`); `127.0.0.1:3000` locally | Listen address for the WebUI server |
| `COWABUNGA_UI_ALLOWED_HOSTS` | rendered service DNS names in chart | Extra comma-separated hostnames allowed by the Host/Origin check |

The server also serves `/healthz` (HTTP 200, unauthenticated) for Kubernetes
liveness and readiness probes.

The packaged Helm chart also renders `OPENAI_API_KEY` from a Kubernetes Secret
via `valueFrom.secretKeyRef` (`auth.existingSecret` default `api-auth`,
`auth.secretKey` default `token`), never a plain `value` or `test-key` default,
so no shared dev credential is embedded in rendered manifests or pod spec.

## Native build and run (Forge)

Forge (https://forge.prismsdk.dev) is used for native Rust builds:

```bash
make build-ui-forge
make run-ui-forge
```

For a local authenticated round trip, start the API in dev mode with
`make run-forge` (which sets `COWABUNGA_DEV_MODE=1` so the local dev API seeds
`test-key`), then sign in at the WebUI `/login` page with `test-key` (or set
`COWABUNGA_API_KEY` on the API and sign in with that value). `make run-ui-forge`
binds loopback `127.0.0.1:3000` by default (override `COWABUNGA_UI_BIND` to
expose elsewhere).

Or directly with cargo from `rust/`:

```bash
cd rust && cargo build --release -p cowabunga-ui
```

## Zarf package build and deploy

`packages/ui` builds the same Rust `cowabunga-ui` binary (`packages/ui/Dockerfile`)
and exposes port 3000. The WebUI server keeps session state only in memory:
conversation history is persisted browser-locally via `localStorage` (per
browser profile) and restored in the browser on reload. The API's dev thread
endpoints use a volatile in-memory store and are not a durable history backend.

## Model name alignment with the API

`MODEL` (Zarf variable, mapped to `DEFAULT_MODEL`) must be a model ID that the
paired API registers and routes to a live model backend:

- Bundled CPU and GPU UDS bundles set `cowabunga-ui.model` and `cowabunga-api.model`
  to `ThinkingCap-Qwen4-35B-A3B-Q4_K_M` and set the API `GRPC_MODELS` map with that
  exact public model name pointing at the bundle's real gRPC Service
  (`llama-cpp-python-model.cowabungaai.svc.cluster.local:50051` on CPU or
  `vllm-model.cowabunga.svc.cluster.local:50051` on GPU). `GRPC_MODELS` values use
  `name=http://host:port,...` format with full `http://` or `https://` URIs; the
  `name` key is the public client-facing model ID matched by `request.model`.
- For an OpenAI-compatible HTTP model server instead, set the API `MODEL_BASE_URL`
  Zarf variable (Helm `api.modelBaseUrl`) to a reachable HTTP `/v1` URL and set
  `MODEL` on API and UI to the model ID it serves. `MODEL_BASE_URL` defaults to
  `""` (no placeholder HTTP Service URL). See
  [packages/api/README.md](../api/README.md) for full details.

Create the `api-auth` Secret (key `token`) in the UI release namespace if you
reference it through the default chart `auth.existingSecret` value (or override
`auth.existingSecret` / `auth.secretKey` to an existing Secret). For API auth,
also provision `api-auth` with key `token` in the API namespace (`cowabungaai`)
matching `COWABUNGA_API_KEY` for the API:

```bash
kubectl -n cowabunga create secret generic api-auth --from-literal=token='<api-key>'
```

Build and deploy commands (matching the root `Makefile`):

```bash
make build-ui LOCAL_VERSION=dev
uds zarf package deploy packages/ui/zarf-package-cowabunga-ui-*-dev.tar.zst --confirm
```
