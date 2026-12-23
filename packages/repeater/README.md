# CowabungaAI Repeater Backend

A CowabungaAI gRPC echo backend that returns the prompt back to the
caller. It verifies that the API can load backend configuration and
round-trip unary and streaming requests.

## Container image (Rust binary on Chainguard)

`Dockerfile` now packages the native Rust `cowabunga-repeater` binary
(`rust/crates/repeater`) on Chainguard images, replacing the legacy Python
`leapfrogai/python` runtime packaging for the container image. The
Python `main.py` in this directory is kept for local Python SDK
development only.

- Builder: `cgr.dev/chainguard/rust:latest-dev` pinned at
  `sha256:7452caa52b29b5594d20481ec9808b36bc2e7fc7c97b60e6d90dbead8811db73`
  (compiles `cargo build --release --locked -p cowabunga-repeater --bin cowabunga-repeater`).
- Runtime: `cgr.dev/chainguard/glibc-dynamic:latest` pinned at
  `sha256:8d154854285799e1f29d173513103a977f92d5445dd67477cda6d81c63f6042d`.

Runtime properties:

- Entrypoint: `["/usr/local/bin/cowabunga-repeater"]` (no shell or curl in
  runtime, so no shell `HEALTHCHECK`).
- Shutdown note: the Rust `serve()` loop does not install a SIGTERM
  graceful-stop handler; container stop falls back to SIGKILL after the
  configured stop grace period (measured `podman stop -t 5` exit code 137).
- User: `65532:65532`.
- Port: `50051` (`REPEATER_BIND` defaults to `0.0.0.0:50051`, override with
  `REPEATER_BIND` env).
- Services: `chat.ChatCompletionService` (`ChatComplete`),
  `chat.ChatCompletionStreamService` (`ChatCompleteStream`),
  `counting.TokenCountService` (`CountTokens`), and `name.NameService`
  (`Name`, returns `repeater`).
- `Cargo.lock` is shipped at `/usr/local/share/cowabunga/Cargo.lock` for
  SBOM scanners.

Build from the repository root:

```bash
docker build --platform linux/amd64 \
  -t ghcr.io/defenseunicorns/cowabungaai/repeater:dev \
  -f packages/repeater/Dockerfile .
```

## Usage

### Deployment

Build and deploy the Zarf package from the repository root:

```bash
make build-repeater LOCAL_VERSION=dev
uds zarf package deploy packages/repeater/zarf-package-repeater-*-dev.tar.zst --confirm
```

### Local development

Rust binary (recommended, matches the image):

```bash
cd rust
cargo run -p cowabunga-repeater
```

Python SDK local dev (legacy script):

```bash
cd packages/repeater
make dev
```

To run legacy Python integration tests that require a repeater model:

```bash
export LFAI_RUN_REPEATER_TESTS=true
pytest tests/pytest/test_api_auth.py
```
