# CowabungaAI Build-Time Review and Chainguard + Dagger Overhaul

Date: 2026-12-28 (verified on Fedora 44 rootless Podman, 16 cores, 62 GB RAM, Dagger v0.21.12).

## Summary

This change moved CowabungaAI's container and Rust builds onto Chainguard Wolfi base
images, replaced uncached serial Podman/host builds with parallel Dagger pipelines
backed by persistent cargo, uv, and pip cache volumes, and fixed the Rust release
profile bottleneck. CI runs exclusively through Dagger (`ci/dagger/ci.py`), never
GitHub Actions (`.github/workflows` does not exist and must stay that way).

Entry points:

- `make dagger-venv` creates `.venv` with `dagger-io==0.21.12` (matches the local
  `dagger` CLI and engine version `0.21.12`).
- `make dagger-ci` or `PYTHONPATH= .venv/bin/python ci/dagger/ci.py` runs parallel
  clippy, UI unit tests, and Chainguard runtime import checks.
- `make dagger-build` / `make dagger-build-gpu` or `ci/dagger/build.py` builds
  Chainguard images in parallel and exports them directly into local Podman via
  `DOCKER_HOST` (no intermediate local registry push/pull).
- `./deploy/podman/up.sh` now defaults to the Dagger backend (`--podman-build`
  switches to the parallel Podman fallback).

## Measured build times

| Scenario | Before | After (Dagger + Chainguard) |
| --- | --- | --- |
| 4 non-GPU service images (`cowabunga-ui`, `rust-repeater`, Python `api`, Python `repeater`), cold Python 3.11 venvs + warm Rust target cache | Previously serial `podman build` per image plus a separate host release cargo build per Rust service; Rust deps built multiple times | **146.8s total wall** (`ui` 33.2s, `rust-repeater` 32.7s, `repeater` 87.1s, `api` 145.0s, all overlapping) |
| Full Rust release build from cold dependency cache on Chainguard Rust (`cowabunga-api`, `cowabunga-ui`, `cowabunga-repeater` + `migrate`) with thin LTO / 16 codegen units | Previously 3 separate Docker builds (`cargo chef cook` x2 on the whole workspace + `Dockerfile.migrations` with no dependency cache), each with fat LTO and `codegen-units = 1` | **4m58s cargo**, 5m43s including container/apk setup (`CARGO_BUILD_JOBS=12`) |
| Pure no-op `ci/dagger/build.py` (all 4 non-GPU images unchanged, exported to Podman) | Serial podman checks/rebuilds | **7.5s total wall** (`ui` 2.8s, `rust-repeater` 2.8s, `repeater` 4.2s, `api` 5.7s) |
| Rust source-only edit rebuild (`cargo` + Python images, narrow mount scopes) | Broad `/src` mounts re-ran Python venv installs on every Rust edit (~250s extra) | **api 30.0s, repeater 12.1s** (unchanged Python layers cache-hit); Rust images 259s (5 Rust crates changed -> release relink) |
| Dagger CI gate (`ci/dagger/ci.py`, all 4 gates in parallel) | No CI workflow present (`.github/workflows` removed); local serial checks | **73.2s wall** warm (clippy 66.4s, UI tests 71.7s, both Chainguard runtime imports 4.7s each); cold clippy/test target caches ran ~3 min |
| Warm `./deploy/podman/up.sh` (default Dagger backend, cached `ui` + `rust-repeater` branches + container restarts and health checks) | Previously always rebuilt `cowabunga-ui` on host cargo and packaged it via Podman, then restarted containers serially | **1m14.7s total** (Dagger cached build/export 35.0s when UI layer changed; pure no-op Dagger build is 7.5s, rest is container startup, CUDA warmup, and health polling) |
| End-to-end verification after Chainguard switch | 59 checks previously | **60/60 checks pass** (includes new footer copyright check; CDI GPU on all 7 containers, 7x7 TCP mesh, LFM3 chat/SSE, embeddings, Turso CRUD, API key lifecycle) |

Additional measurements from probes on this host:

- Cold Chainguard Python API venv build + install + `import cowabunga_api.main` on
  Python 3.12 (concurrent with a cold Rust build): 262.8s; subsequent venv install
  with warm uv cache layers: API image completed in 145s wall including export.
- Non-dev slim Chainguard runtime (`python:latest`, no shell or `apk`) runs the
  installed FastAPI app cleanly when given the builder's `apk --root` library
  rootfs, `/opt/venv`, and `/opt/uv-python`.
- Host cold debug `cargo test -p cowabunga-ui` (contending with a container build)
  took 3m42s before `[profile.dev] debug = 1`.

## Bottleneck findings (ranked)

### 1. Rust workspace dependencies were compiled three times per zarf build set

- `packages/api/Dockerfile` and `packages/ui/Dockerfile` each ran `cargo chef prepare`
  on the **workspace root** `Cargo.toml`. That recipe covers every workspace member's
  dependencies, so building the API image also compiled the Leptos UI dependency tree
  and building the UI image also compiled libsql/tonic API dependencies, into two
  separate Docker layer caches.
- `Dockerfile.migrations` used neither cargo-chef nor cache mounts and compiled all
  dependencies from scratch.
- `Makefile` `docker-api` and `docker-ui` **each** built `Dockerfile.migrations`, so a
  full build compiled the migrations binary twice from scratch.
- `deploy/podman/up.sh` bypassed those Dockerfiles entirely and ran two sequential
  host `cargo build` invocations, always rebuilding `cowabunga-ui` even when nothing
  changed, on host glibc, then copying binaries into `fedora:44` images.

Fix: one cargo command in a single Chainguard Rust container builds all service
binaries (`cargo build --release -p cowabunga-api -p cowabunga-ui -p cowabunga-repeater --bins`,
which also produces `migrate`). Persistent Dagger cache volumes
(`cb-cargo-registry`, `cb-cargo-git`, `cb-cargo-target`) retain registry sources and
compiled artifacts across runs. All Rust runtime images are assembled from that one
artifact set.

### 2. Fat LTO with `codegen-units = 1` throttled every release link

`rust/Cargo.toml` had `lto = true` and `codegen-units = 1`. Fat LTO plus a single
codegen unit forces single-threaded whole-program LLVM optimization at link time for
large async crates (axum, tonic, libsql, leptos). For network I/O-bound services, thin
LTO captures nearly all cross-crate optimization benefit while allowing parallel
codegen.

Fix: `lto = "thin"`, `codegen-units = 16`, `strip = true`, plus `[profile.dev] debug = 1`
to cut DWARF object bloat during debug tests and clippy.

### 3. Python caches were explicitly disabled everywhere

Every active Dockerfile set `PIP_NO_CACHE_DIR=1` or passed `pip install --no-cache-dir`
and `pip wheel --no-cache-dir`. Rebuilds re-downloaded grpcio, pydantic, onnxruntime,
nvidia CUDA libraries, and transitive wheels every time.

Fix: `uv` installs with `UV_CACHE_DIR` on a persistent cache volume, pip BuildKit
`--mount=type=cache,target=/root/.cache/pip,sharing=locked` cache mounts (supported by
both Dagger's Dockerfile frontend and Podman 6 buildah, verified locally), and
removal of `PIP_NO_CACHE_DIR` and `--no-cache-dir`. Python 3.11 is installed once as a
prebuilt standalone interpreter by `uv` (seconds) instead of compiling Python with
pyenv (as `packages/vllm/Dockerfile` did).

### 4. Serial orchestration and broken parallel flags in Makefile and up.sh

- `up.sh` `build_if_needed` ran `podman build` sequentially. `--rebuild` serialized
  the CUDA llama.cpp compile (~19 min recorded in AGENTS.md) behind API, repeater,
  and embeddings image builds.
- `Makefile` `silent-build-*` targets call `$(MAKE) -j${MAX_JOBS}`, but `MAX_JOBS` is
  never defined anywhere in the repo. It expands to `make -j` (unbounded job slots),
  which invites memory thrashing or OOM during CUDA and Rust compiles.
- Only `help` (and now the Dagger targets) are declared `.PHONY` in `Makefile`. Each
  recursive `$(MAKE)` sub-make in `silent-build-*` re-executes shared `sdk-wheel` /
  `local-registry` prerequisites concurrently, racing to build and push the same
  `cowabunga-sdk:${LOCAL_VERSION}` image tag to `localhost:5000`.
- `make build-cpu` / `make build-gpu` claim parallel builds in comments, but plain
  `make build-cpu` runs prerequisites serially.

Fix: `ci/dagger/build.py` uses `asyncio.gather` so Dagger evaluates independent image
branches concurrently as a DAG (shared steps such as the SDK venv install are
content-addressed and deduplicated by Dagger). Cargo and nvcc parallelism are bounded
(`--jobs` default 8, `CMAKE_PARALLEL` default 8) rather than unbounded. Legacy zarf
Makefile targets were left intact; for zarf release builds, the recommended follow-up
is to replace the recursive `silent-build-*` make chain with one Dagger build call and
define `.PHONY` properly.

### 5. Cargo target-dir lock contention when parallelizing CI naively

Running clippy, tests, and release builds concurrently against the same
`CARGO_TARGET_DIR` serializes them on cargo's package cache and target directory file
locks. `ci/dagger/ci.py` mounts separate target cache volumes per parallel gate
(`cb-ci-clippy-target`, `cb-ci-test-target`) while sharing registry/git cache volumes
and the read-heavy `cb-cargo-target` build cache stays in `build.py`. Separate target
volumes trade extra disk for true parallelism (disk has hundreds of GB free; target
directories are on the same filesystem).

## Chainguard coverage

Chainguard's free tier on `cgr.dev/chainguard` currently exposes only `latest`,
`latest-dev` (and variant tags like `latest-tzdata`) for `python` and `rust`. Those are
Wolfi rolling releases: `python:latest` is **Python 3.15** today and `rust:latest` is
**Rust 1.101** (cargo is wrapped by `cargo-auditable`). Both `python:latest-dev` and
`python:latest` run as uid/gid `65532` by default and have entrypoint `/usr/bin/python`.

Consequences handled in all Dockerfiles and Dagger code:

1. **Python 3.11 via uv, not Chainguard's default 3.15.** Pinned dependencies such as
   `grpcio==1.66.1`, `pydantic==2.8.2`, `torch==2.2.2`, and `tokenizers==0.19.1` do not
   publish cp315 wheels. `cgr.dev/chainguard/python:latest-dev` includes `uv`, so
   builders set `UV_PYTHON_INSTALL_DIR=/opt/uv-python` and run
   `uv python install 3.11` + `uv venv --python 3.11 /opt/venv`. Runtime images copy
   both `/opt/venv` and `/opt/uv-python` so venv interpreter symlinks stay valid.
2. **Non-dev Chainguard images have no shell and no `apk`.** No `RUN` step or
   `CMD ["sh", ...]` is used on `glibc-dynamic:latest` or `python:latest` stages. File
   modes come from `COPY --chmod=...` and healthchecks use exec-form Python urllib
   calls instead of `curl`.
3. **System libraries on `python:latest` runtimes.** Runtime shared libraries
   (`libmagic`, `glib`, `libxml2`, `libxslt`, `libgomp`, `libstdc++`,
   `ca-certificates`) are installed into a clean rootfs in the builder via
   `apk add --root /runtime-root --initdb ...` and copied into `/` on the slim
   runtime. This avoids shipping gcc, headers, and apk tooling in the final image.
   `LD_LIBRARY_PATH=/usr/lib` is set on API runtimes for `libmagic.so.1` etc.
4. **Rust glibc alignment.** Chainguard `rust:latest-dev` links against Wolfi glibc;
   runtime images use `cgr.dev/chainguard/glibc-dynamic:latest` (same Wolfi glibc
   family) with `ca-certificates`. This removes the old host-glibc (Fedora) binary
   copy into `fedora:44` coupling.
5. **Rootless Podman bind mounts and uid 65532.** On rootless Podman, container uid 0
   maps to the host user (uid 1000) and container uid 65532 maps to an unprivileged
   subuid. `deploy/podman` config (`0700` dir, `0600` files) and model directories
   (`0700`) are owned by host uid 1000. Therefore `deploy/podman` services that read
   bind-mounted host config or GGUFs (`api`, `llama-cpp`, `embeddings`) run as
   `USER 0:0` (root inside the user namespace, unprivileged on the host, matching
   their previous behavior). Stateless containers without host bind mounts
   (`cowabunga-ui` image, `repeater`) and Kubernetes/zarf images run as `65532:65532`.

### Exceptions where Chainguard is not the base (and why)

| Image / stage | Base used | Reason |
| --- | --- | --- |
| `deploy/podman/Dockerfile.llama-cpp-gpu` `builder` stage (build only, not shipped) | `nvidia/cuda:12.4.1-devel-ubuntu22.04` | CUDA 12.4 `nvcc` rejects host GCC > 13 (`#if __GNUC__ > 13` in `crt/host_config.h`); Wolfi ships gcc 16.2 and glibc 2.44. Final runtime is `cgr.dev/chainguard/python:latest` and `ldd` is verified on Chainguard in the `rt-verify` stage before export. |
| `packages/k3d-gpu/Dockerfile` | `rancher/k3s` + `nvidia/cuda` | Privileged Kubernetes node OS runtime (k3s server/agent, containerd, nvidia-container-toolkit, manifests, `sysctl`). Chainguard has no k3s node image. Not part of app or Podman image builds. Also contains a pre-existing shell bug (`sed ... \| tee ...` missing `&&` before `apt-get update`) noted during review and left untouched here. |
| `localhost/cowabungaai/turso:podman` in `up.sh` | Official `ghcr.io/tursodatabase/libsql-server` pinned by sha256 | Upstream prebuilt sqld binary image pulled directly, not compiled from this repo. (`packages/turso/Dockerfile` itself is now Chainguard `python:latest-dev`.) |
| `${SDK_REGISTRY}/.../cowabunga-sdk` stages in legacy zarf Dockerfiles | Local SDK wheelhouse image | Built from `legacy/cowabunga_sdk/Dockerfile`, which is now `cgr.dev/chainguard/python:latest-dev`, so this is a Chainguard first-party stage. |

## Dagger pipeline design

Files under `ci/dagger/`:

- `requirements.txt`: pins `dagger-io==0.21.12`. Keep this matching `dagger version`
  (`v0.21.12`). When a different `dagger-io` minor/patch version connects, the Python
  client stops and replaces the running `dagger-engine-*` container (observed during
  testing: a `0.21.7` client replaced `dagger-engine-v0.21.12`, and connecting back
  with `0.21.12` replaced it back). Use `PYTHONPATH=` when invoking `.venv/bin/python`
  so host site-packages with other `dagger` versions (e.g. `0.20.8`) are never picked
  up.
- `common.py`: Chainguard image constants, `EXCLUDES` for small host context snapshots,
  `run_logged` (captures full step logs and propagates real exit codes through Dagger's
  `.stdout()`), Rust/Python builder bases with cache volumes, runtime assembler, and
  `export_to_podman` (works around a `dagger-io==0.21.12` beartype `dagger.Void` return
  mismatch on `export_image`).
- `images.py`: shared image assembly functions for `build.py` and `ci.py`.
- `build.py`: parallel image branches exporting directly to Podman over `DOCKER_HOST`.
  `--only` selects any subset of `ui,rust-repeater,api,repeater,llama-cpp-gpu,embeddings-lfm`.
  Non-GPU images build natively in Dagger. If `llama-cpp-gpu` and/or `embeddings-lfm` are
  selected, `build.py` runs their `podman build` steps concurrently with the native
  Dagger branches (`run_gpu_chain` coroutine via `asyncio.create_subprocess_exec`),
  reusing the host's cached `nvidia/cuda` base image and BuildKit pip/uv cache mounts.
  This delegation is deliberate: during verification, Dagger's internal
  `Directory.dockerBuild` pull of `nvidia/cuda:12.4.1-devel-ubuntu22.04` stalled at a
  fixed layer offset (~31 MB) for over 20 minutes with zero build containers running,
  whereas host Podman already had the base cached and built immediately. All shipped
  GPU runtime stages are still Chainguard `python:latest` and verified by `ldd` inside
  the Dockerfile's Chainguard `rt-verify` stage.
- Narrow cache-invalidation scopes: `py_builder_base` mounts **no source tree** before
  `uv python install` / `uv venv`. The SDK install layer mounts only
  `legacy/cowabunga_sdk`, the FastAPI install layer mounts only
  `legacy/cowabunga_api`, and Rust layers mount only `rust/`. With the earlier whole
  repo `/src` mount, editing any Rust file invalidated Python venv installs (taking
  them from ~260s to 4.7s after the fix, or 12-30s full image branches on a Rust-only
  edit).
- `ci.py`: parallel gates:
  1. `cargo clippy --workspace --all-targets --no-deps -- -D warnings`
  2. `cargo test -p cowabunga-ui` (6 unit tests, including the footer copyright test)
  3. Chainguard non-dev `python:latest` FastAPI runtime import smoke check
  4. Chainguard non-dev `python:latest` repeater runtime import smoke check

Bringing the workspace clippy gate to green on Rust 1.101 also surfaced and fixed
pre-existing clippy findings: `clippy::result_large_err` on tonic `Status`-based gRPC
types (allowed at module/crate level in `sdk`, `repeater`, and `api` rather than boxing
`tonic::Status` across public gRPC interfaces), a redundant `trim_end_matches` closure
with a duplicated `'!'` (now `['.', '!', '。']`), an unnecessary `clone()` slice
(`std::slice::from_ref`), and `len() > 0` (`!is_empty()`). Whole-repo `cargo fmt --check`
still reports pre-existing formatting drift in `api_routes.rs` and is not a hard gate.
- `deploy/podman/up.sh`: defaults to `ci/dagger/build.py` and falls back automatically
  to parallel `podman build` jobs (each logging to `deploy/podman/build/podman-*.log`)
  if `.venv` Dagger SDK cannot be used or `--podman-build` is passed.

## Remaining opportunities (not implemented here)

- **Faster linker**: Wolfi packages `mold` or `lld` (`apk add mold` in the Rust
  builder with `-C link-arg=-fuse-ld=mold`) can cut final link times further, especially
  for the libsql/tonic-heavy API binary.
- **SBOM labels and cargo-auditable**: Chainguard's cargo wrapper embeds crate audit
  metadata; runtime images can also carry explicit `org.opencontainers.image.created`
  and revision labels from `build.py` if Zarf SBOM scans need them on Podman images.
- **Legacy zarf Dockerfile wheelhouse rebuilds**: zarf Python images still rebuild
  wheels per package inside Dockerfiles, though now with pip cache mounts and Chainguard
  bases. For zarf releases, building venvs once in Dagger and assembling all model
  images natively (like `build.py` does for `api`/`repeater`) would extend the same
  sharing to whisper and text-embeddings.
- **CI caching persistence**: Dagger cache volumes (`cb-cargo-*`, `cb-uv-cache`,
  `cb-pip-cache`) live in the Dagger engine state volume and persist across runs on
  this machine. For ephemeral CI runners, export/cache-volume snapshots would be
  needed for cross-runner cache hits.
