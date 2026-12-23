# CowabungaAI UI (Rust WebUI)

The CowabungaAI WebUI is the native Rust `cowabunga-ui` crate in
`rust/crates/ui/` (Leptos SSR on Axum with a same-origin proxy to the
CowabungaAI Rust API). The legacy Leapfrog Svelte UI has been retired.

## Configuration

Environment variables read by `cowabunga-ui`:

| Variable | Default | Purpose |
|----------|---------|---------|
| `COWABUNGA_API_BASE_URL` | `http://127.0.0.1:8080` | Base URL of the CowabungaAI Rust API (without `/openai/v1`) |
| `OPENAI_API_KEY` | `test-key` | Bearer API key the UI server uses when calling the API |
| `DEFAULT_MODEL` | `ThinkingCap-Qwen4-35B-A3B-Q4_K_M` | Default model selected in the chat model dropdown |
| `COWABUNGA_UI_BIND` | `0.0.0.0:3000` | Listen address for the WebUI server |

## Native build and run (Forge)

Forge (https://forge.prismsdk.dev) is used for native Rust builds:

```bash
make build-ui-forge
make run-ui-forge
```

Or directly with cargo from `rust/`:

```bash
cd rust && cargo build --release -p cowabunga-ui
```

## Zarf package build and deploy

`packages/ui` builds the same Rust `cowabunga-ui` binary (`packages/ui/Dockerfile`),
exposes port 3000, and is stateless (thread persistence is owned by the API).

```bash
make build-ui LOCAL_VERSION=dev
uds zarf package deploy packages/ui/zarf-package-cowabunga-ui-*-dev.tar.zst --confirm
```
