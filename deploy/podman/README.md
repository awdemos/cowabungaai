# CowabungaAI on Rootless Podman (Off Talos)

This directory runs the full CowabungaAI platform directly on rootless Podman on
the Fedora host, replacing the previous Talos Linux container cluster and
Kubernetes/Zarf layer.

## Why rootless Podman instead of Talos

- The Talos docker-provisioner cluster on this host (`talos-default`) no longer had
  containers or a Podman network; only stale state files remained under `~/.talos/`.
  Those leftovers are backed up in `~/.talos/retired-20261228/`.
- Rootless Podman cannot run privileged Talos system containers or k3s cleanly
  (cgroup v2 and CAP_NET_ADMIN restrictions). The host has no passwordless sudo.
- GPU passthrough on rootless Podman works via CDI
  (`~/.config/cdi/nvidia.yaml`, regenerated against driver `620.85.02` with hook
  `/var/home/a/.local/usr/bin/nvidia-cdi-hook`) plus `--security-opt label=disable`
  (SELinux is Enforcing). With CDI, `nvidia-smi` and `/dev/nvidia*` are injected into
  every container node.

## Architecture

One bridge network `cowabungaai-net` with automatic DNS aliases. Every container
runs with `--device nvidia.com/gpu=all --security-opt label=disable`.

| Container | Alias | Host port (127.0.0.1) | Role | GPU use |
| --- | --- | --- | --- | --- |
| `cowabungaai-turso` | `turso` | `18082` | Official libsql-server (sqld) `/v2/pipeline` DB | CDI device node access |
| `cowabungaai-llama-cpp` | `llama-cpp` | `50061` | `llama-cpp-python` 0.3.38 built with CUDA (sm_89), `LiquidAI/LFM3-1.7B` Q4_K_M GGUF (model id `lfm3`, thinking disabled via `<think></think>` prompt prefix, recommended sampling defaults) | All layers offloaded (`COWABUNGA_N_GPU_LAYERS=-1`) |
| `cowabungaai-embeddings` | `embeddings` | `50062` | `LiquidAI/LFM2.5-Embedding-350M` (Q8_0 GGUF) on llama.cpp CUDA (`lfm_embed.py`) | All layers on GPU, CLS 1024-dim L2-normalized vectors |
| `cowabungaai-repeater` | `repeater` | `50063` | Python SDK gRPC echo backend | CDI device node access |
| `cowabungaai-rust-repeater` | `rust-repeater` | `50064` | Native Rust tonic gRPC echo backend (`rust/crates/repeater`) | CDI device node access |
| `cowabungaai-api` | `api` | `18080` | Full FastAPI OpenAI-compatible API (`legacy/cowabunga_api`) + Turso + gRPC routing | CDI device node access |
| `cowabungaai-ui` | `ui` | `13000` | Rust Leptos SSR UI (`cowabunga-ui`, `rust/crates/ui`) with server-side proxy to FastAPI (`/ui/chat`, `/ui/embeddings`) | CDI device node access |

We use `legacy/cowabunga_api` for the FastAPI OpenAI API because `rust/crates/api`
still hardcodes `StubBackend` responses and `stub-model`. For the UI, the legacy
SvelteKit project (`legacy/cowabunga_ui`) was removed (backed up outside the repo
and recoverable from git history) and replaced by the successor Rust Leptos SSR
UI `cowabunga-ui` (`rust/crates/ui`). `cowabunga-ui` renders a working chat page,
model selector, GPU status panel, and embeddings test, proxying `/ui/chat`,
`/ui/embeddings`, and `/ui/models` server-side to FastAPI using
`COWABUNGA_API_BASE_URL` and `COWABUNGA_API_KEY` so the API key never reaches the
browser and no Node/npm/wasm bundle is required.

GPU memory budget: Ollama LFM3 (~3 GB) and `regicide-decision` (~9.6 GB) stay
untouched. The LFM3-1.7B Q4_K_M LLM offloads all layers to CUDA
VRAM (`COWABUNGA_N_BATCH=128`, `COWABUNGA_N_UBATCH=128`, flash attention, and a
startup warmup decode that pre-allocates CUDA compute pools). The LFM2.5-Embedding-350M GGUF
server uses a fixed ~562 MiB VRAM with no ONNX Runtime CUDA memory-arena growth
(the old MiniLM ORT session cached up to ~2.2 GB after batches). Embeddings output
1024-dim L2-normalized vectors for 11 languages. Set `COWABUNGA_EMBED_PREFIX` if
asymmetric prefixes (`query: ` / `document: `) are desired. This leaves headroom on the 16 GB card alongside
other desktop/GPU processes. Containers use `--restart=on-failure:5`.

## CowabungaAI Studio (Leptos + SSR Chatbot UX)

`rust/crates/ui` is now a full OpenWebUI-inspired chatbot workspace served by Rust
Leptos SSR on Axum (`server-side API key`, no Node/wasm build needed):

- Chat: SSE token streaming through `/ui/chat/stream`, stop/cancel button, safe
  server-side Markdown rendering (`pulldown-cmark`) with code copy buttons and
  raw HTML escaping, collapsible Thinking accordions for `<think>` blocks (also
  stripped from follow-up context, copy, and speech), message actions (copy, edit
  and resend, retry, delete, speak TTS, like/dislike), text/code file attachments,
  suggestion starter cards, and Markdown export.
- Threads sidebar: persistent multi-thread conversations stored in Turso tables
  `ui_threads` and `ui_messages` via sqld `/v2/pipeline`, with search, rename,
  delete, and automatic LFM3-generated short titles after the first reply (manual renames are never overwritten).
- System prompt studio (`Prompts` tab): 8 built-in presets plus user prompt CRUD,
  duplicate, default selection, `{{input}}` template variables, and an active
  prompt preview bar on chat. Saved in Turso `ui_prompts` (builtins protected).
- User preferences (`Settings` button): dark/light theme, default model,
  temperature, top_p, max tokens, font size, compact density, Enter-to-send
  preference, Markdown toggle, stats toggle, default prompt selector, inline
  default system prompt, and live GPU stats refresh. Stored in Turso `ui_prefs`.
- Zen mode: `Zen` button, `Ctrl+Shift+Z` toggle, `Esc` exit. Hides chrome and
  centers a distraction-free reading column.
- API generator (`API & Keys` tab): generate real `lfai_...` keys via the FastAPI
  `/cowabunga/v1/auth/api-keys` endpoints (using a local session JWT), view masked
  existing keys, revoke keys, copy once, test key authentication, and a
  multi-language client code generator (Python, cURL, JavaScript, LangChain) with
  a server-side Run Live Test that uses the pasted key without CORS issues.
- Keyboard shortcuts: `Ctrl+B` sidebar, `Ctrl+K` chat search, `Alt+N` new chat,
  `Ctrl+Shift+Z` Zen mode, `Esc` exit Zen / close modal, `Enter` / `Ctrl+Enter`
  send per preference.

## Usage

```bash
# Build missing images via parallel Dagger builds on Chainguard bases and start everything
./up.sh
./up.sh --rebuild          # rebuild all buildable images (Dagger layer/cache hits keep warm runs fast)
./up.sh --podman-build     # skip Dagger, use parallel podman build fallback

# Direct Dagger entrypoints (images exported straight into Podman via DOCKER_HOST)
make dagger-venv           # once: .venv with dagger-io matching the local Dagger CLI
make dagger-build          # non-GPU images in parallel
make dagger-build-gpu      # include llama-cpp-gpu and embeddings-gpu
make dagger-ci             # parallel clippy, UI tests, and runtime import checks

# Run the full verification suite (GPU on all nodes, 7x7 TCP mesh, inference, UI, DB)
./verify.sh

# Stop and remove containers (preserves DB data and .env credentials)
./down.sh
```

All service images build from and run on Chainguard Wolfi images
(`cgr.dev/chainguard/rust:latest-dev`, `python:latest-dev` / `python:latest`, and
`glibc-dynamic:latest`). Rust binaries are built in a single shared cargo command
with persistent cargo registry/git/target cache volumes; Python 3.11 comes from
`uv` on Chainguard with persistent uv/pip cache volumes. When GPU image targets need
building, `ci/dagger/build.py` also runs their `podman build` steps concurrently with
the native Dagger branches (reusing the host's cached CUDA base layers and BuildKit
pip/uv cache mounts). The only non-Chainguard build stage is the CUDA 12.4 `nvcc`
compiler stage for llama.cpp (nvcc 12.4 rejects Wolfi's gcc 16), and its runtime is
still Chainguard. See `docs/notes/BUILD_SPEED_REVIEW.md` for the build-time review
and measurements.

Local endpoints:
- UI: http://127.0.0.1:13000 (Rust Leptos SSR `cowabunga-ui`)
- API docs: http://127.0.0.1:18080/docs (OpenAI-compatible under `/openai/v1`)
- Turso HTTP pipeline: http://127.0.0.1:18082/v2/pipeline

By default, credentials (`API_KEY`, `LOCAL_AUTH_USER`, `LOCAL_AUTH_PASSWORD`) are
stored in `deploy/podman/.env` (mode 0600, gitignored). Alternatively they can be
sealed against the host's TPM 2.0 chip so plaintext is never written to `.env`.

## TPM 2.0-backed secrets

`tpm_secrets.py` seals secrets under the TPM's Storage Root Key using `tpm2-tools`
against `/dev/tpmrm0` (the kernel TPM resource manager, which avoids polkit
prompts). Only sealed TPM blobs (`secrets/<KEY>.pub`, `secrets/<KEY>.priv`) and
non-secret policy metadata (`secrets/<KEY>.json`) are kept on disk. All are mode
`0600` inside a `0700` directory and gitignored.

One-time setup to let your unprivileged user talk to `/dev/tpmrm0`:

```bash
sudo ./setup-tpm-access.sh
```

This installs a udev rule that sets a POSIX ACL for your user on `/dev/tpmrm0`
(persists across reboots and device re-creation) and applies the ACL immediately
so it works in the current session without logging out. It also runs
`usermod -aG tss` as a supplementary group grant. Verify with:

```bash
./tpm_secrets.py status
```

Seal existing `.env` secrets and start the stack:

```bash
./up.sh --tpm-secrets
```

On first run this imports `API_KEY` (and any of `TURSO_AUTH_TOKEN`,
`LOCAL_AUTH_USER`, `LOCAL_AUTH_PASSWORD` present) from `.env` into `secrets/`,
strips those keys from `.env`, and unseals `API_KEY` for the Turso bootstrap.
Once `secrets/API_KEY.priv` exists, later `./up.sh` runs use TPM secrets
automatically (override with `--tpm-secrets` or `--no-tpm-secrets`, or
`COWABUNGA_TPM_SECRETS=1|0`). `verify.py` also unseals `API_KEY` from the TPM store
when `.env` has no plaintext key.

Manual secret management:

```bash
printf '%s' 'my-new-secret' | ./tpm_secrets.py set MY_SECRET_KEY
./tpm_secrets.py list
./tpm_secrets.py get MY_SECRET_KEY
./tpm_secrets.py delete MY_SECRET_KEY
```

Optional PCR binding: pass `COWABUNGA_TPM_PCRS=7` (or `0,7`) at seal/import time to
bind unsealing to specific TPM Platform Configuration Register values. If those
PCRs change later (for example after a firmware or Secure Boot key change),
unsealing fails until you reseal with current values. Without PCR binding,
secrets unseal on any boot state of this machine's TPM chip.

Runtime secret delivery: `up.sh` unseals `API_KEY` into a tmpfs file under
`$XDG_RUNTIME_DIR/cowabungaai-secrets` (RAM-backed, never written to persistent
disk) and bind-mounts it read-only at `/run/secrets/api_key` in `cowabungaai-ui`.
The secret is therefore absent from `podman inspect` environment listings, and
`down.sh` removes the tmpfs directory. `cowabunga-ui` resolves its API key in
order: `COWABUNGA_API_KEY` env var, `COWABUNGA_API_KEY_FILE`, then
`/run/secrets/api_key`.

Threat model: this protects secrets against offline disk theft, `.env` leaks into
git/backups, and `podman inspect` exposure. Like any OS-level key unsealing on a
live host, a process or root attacker already running on the unlocked machine
can request unsealing or read process memory.

Unit tests (use `swtpm` TPM 2.0 emulator, do not touch the hardware TPM):

```bash
python3 deploy/podman/test_tpm_secrets.py -v
```

### Makefile and Dagger CI integration

Equivalent Makefile targets and optional `TPM2` flag:

```bash
make tpm2-setup            # one-time sudo setup (same as setup-tpm-access.sh)
make podman-up TPM2=1      # passes --tpm-secrets to up.sh (later runs auto-detect TPM store)
make podman-verify         # runs verify.py (unseals from TPM when .env has no key)
make podman-down           # down.sh, also removes tmpfs secret files
make podman-up TPM2=1 PODMAN_UP_FLAGS="--no-build"   # extra up.sh flags via PODMAN_UP_FLAGS
```

Dagger CI (Dagger-only CI, no GitHub Actions):

```bash
make dagger-tpm2-test      # runs only the TPM2 secret-store gate in Dagger (fast, no host TPM needed)
make dagger-ci TPM2=1      # runs full Dagger CI plus the TPM2 secret-store gate in parallel
```

The Dagger gate (`ci/dagger/ci.py --tpm2` or `--tpm2-only`, function
`tpm2_secret_gate`) runs `test_tpm_secrets.py` against `swtpm` inside a
`docker.io/library/fedora:43` test container with `tpm2-tools`, `swtpm`, and
`python3` installed via `dnf`. Chainguard Wolfi's public repo has `tpm2-tss`
libraries but not `tpm2-tools` or `swtpm`, so Fedora is used for this test-only
container; shipped runtime images stay on Chainguard. It mounts only
`tpm_secrets.py` and `test_tpm_secrets.py`, never host `.env` or sealed
`secrets/` (`deploy/podman/secrets` is also in `ci/dagger/common.py` `EXCLUDES`).
`dnf` install is cached by Dagger between runs.

## Repo fixes and local overrides made for this deployment

- `packages/llama-cpp-python/main.py`: `COWABUNGA_N_GPU_LAYERS` env var overrides
  `n_gpu_layers` (default stays `0`, so CPU behavior is unchanged). Optional env
  knobs `COWABUNGA_N_BATCH`, `COWABUNGA_N_UBATCH`, `COWABUNGA_FLASH_ATTN`,
  `COWABUNGA_LLAMA_VERBOSE`, `COWABUNGA_LLAMA_WARMUP`, and fallback defaults `COWABUNGA_DEFAULT_TOP_K`, `COWABUNGA_DEFAULT_TOP_P`, `COWABUNGA_DEFAULT_REPEAT_PENALTY` also default to stock values.
- `packages/text-embeddings-tiny/main_tiny.py`: `COWABUNGA_ORT_PROVIDERS` env var
  selects ONNX Runtime execution providers (default stays `CPUExecutionProvider`)
  and logs active providers. Also fixed tokenizer settings: the Qdrant ONNX
  `tokenizer.json` shipped with fixed 128-token padding and truncation, which
  silently cut longer chunks to 128 tokens and padded short ones to 128. Now uses
  `COWABUNGA_MAX_SEQ_LEN` (default 512) with dynamic per-batch padding and
  L2-normalizes output vectors for cosine similarity.
- `legacy/cowabunga_api/routers/health.py`: fixed `config.configs` attribute typo to
  `config.models` so `/health` and `/ready` work.
- `turso/init.sql`: reconciles `api_keys` columns (`api_key`, `checksum`) with
  `_InsertAPIKeyRPC` in `turso_client.py` and adds `assistant_objects` (the default
  table in `CRUDAssistant`).

## Host-specific gotchas solved here

- Linuxbrew `nft` (`~/.linuxbrew/sbin/nft`) shadows Fedora's `/usr/sbin/nft` in PATH
  and causes `netavark: nftables error: "nft" did not return successfully` on any
  new bridge network. `up.sh` and `verify.sh` prepend system `/usr/sbin` paths to
  `PATH` so netavark uses `/usr/sbin/nft`.
- Buildah `RUN` steps do not have `libcuda.so.1` (driver library) mounted unless
  CDI is used at runtime. The llama Dockerfiles check shared libraries with `ldd`
  allowing only `libcuda.so.1` unresolved at build time, and `verify.py` runs the
  real CUDA import and inference checks against running containers with CDI.
- ONNX Runtime CUDA provider needs `libcufft.so.11` and `libnvrtc.so.12`
  from pip `nvidia-cufft-cu12` (`nvidia/cufft/lib`) and `nvidia-cuda-nvrtc-cu12`
  (`nvidia/cuda_nvrtc/lib`) in `LD_LIBRARY_PATH`. `Dockerfile.embeddings-gpu`
  verifies `ldd` has zero `not found` entries.

## Verification

`./verify.sh` runs the full check suite (`build/verify.log` and `build/verify-report.json`).
Latest run: 59/59 passed (including Studio chatbot and LFM3 auto-title checks).

## Known upstream repo quirks (not introduced here)

- `TursoQueryBuilder` in `turso_client.py` only sends the sqld Bearer token, so
  `x-custom-api-key` set in `database_session.py` is not forwarded with SQL
  queries. API key validation checks `SELECT * FROM api_keys` is non-empty and
  validates key format `lfai_<64hex>_<8hex>`.
- sqld runs without `SQLD_AUTH_JWT_KEY_FILE` inside the private Podman network;
  published DB port is bound to `127.0.0.1` only.
- `user podman-restart.service` is masked on this host, so containers do not
  auto-start after a host reboot. Re-run `./up.sh` after reboot.
