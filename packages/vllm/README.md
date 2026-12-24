# CowabungaAI vLLM Backend

A CowabungaAI SDK-compatible [vLLM](https://github.com/vllm-project/vllm) gRPC model backend for GPU inference with `vllm==0.35.0`.

## Runtime Stack

- Base image: Chainguard `python:latest-dev` pinned by digest for both builder and runtime. The runtime stage stays on the Chainguard `-dev` variant because vLLM 0.35 compiles Triton C launcher extensions at runtime and needs `gcc` plus `Python.h` from `python-3.14-dev`. No `nvidia/cuda` Ubuntu base image is used.
- Python: Wolfi `python-3.14` (`3.14.x`) on Chainguard. vLLM 0.35.0 declares `requires-python = ">=3.11,<3.15"`, so Python 3.15 is removed from both stages.
- PyTorch and CUDA: `torch==2.14.0` and CUDA 13 libraries installed from PyPI wheels directly into `/cowabungaai/.venv`, with bundled `nvidia/cu13/bin` (`nvcc`) on `PATH` and `VLLM_USE_FLASHINFER_SAMPLER=0` (FlashAttention 2 handles attention; vLLM's native sampler avoids FlashInfer cubin downloads). No pyenv build is used.
- User and entrypoint: runs as UID/GID `65532:65532` and serves CowabungaAI gRPC on port `50051` via `cowabunga_sdk.cli --app-dir=/cowabungaai/app main:Model`.
- Executor: defaults to `distributed_executor_backend="mp"` (Ray is not bundled in the image).

Wrapper `VLLM_*` settings are read into `AppConfig` and removed from `os.environ` before `vllm` is imported, so vLLM's own environment registry does not warn about them.

## Model Selection

The default Zarf package configuration downloads `Qwen/Qwen2.5-Coder-7B-Instruct` (`main`). Model weights are injected into `/data/.model/` via Zarf `dataInjections`.

To build with a different model from the root of the repository:

```bash
make build-vllm LOCAL_VERSION=dev \
  ZARF_FLAGS="--set MODEL_REPO_ID=Qwen/Qwen2.5-7B-Instruct-AWQ --set MODEL_REVISION=main"
```

`src/model_download.py` reads these environment variables:

- `COWABUNGA_REPO_ID` (or legacy `LFAI_REPO_ID`): Hugging Face repository ID, required.
- `COWABUNGA_REVISION` (or legacy `LFAI_REVISION`): git revision, defaults to `main`.
- `COWABUNGA_MODEL_DIR`: local target directory, defaults to `.model`.
- `COWABUNGA_MODEL_ALLOW`: optional comma-separated glob allowlist for files to download.

Install the host download dependency with:

```bash
pip install 'huggingface_hub==2.8.0'
```

## Runtime Configuration

SDK settings come from `config.yaml` (or `COWABUNGA_CONFIG_FILE`), which the Helm chart provides from `cowabungaaiConfig`.

vLLM engine options are read from `VLLM_*` environment variables (set by `vllm-engine-configmap.yaml` from Helm `vllmConfig` and Zarf variables):

- `VLLM_TENSOR_PARALLEL_SIZE` (default `1`)
- `VLLM_QUANTIZATION` (default `None`, meaning auto-detect from model config)
- `VLLM_LOAD_FORMAT` (default `auto`)
- `VLLM_ENFORCE_EAGER` (default `False`)
- `VLLM_GPU_MEMORY_UTILIZATION` (default `0.90`)
- `VLLM_DISTRIBUTED_EXECUTOR_BACKEND` (default `mp`; replaces removed `VLLM_ENGINE_USE_RAY` and `VLLM_WORKER_USE_RAY` flags)
- `VLLM_TRUST_REMOTE_CODE` (default `False`)

Note: GGUF files belong on `llama-cpp-python`, not this backend. vLLM expects Hugging Face `safetensors` or supported quantized formats.

Sampling defaults handle proto3 unset scalars from `cowabunga-sdk` (`repetition_penalty=0`, `top_p=0`, `seed=0`, `do_sample=False`): `temperature` is passed through directly (`0` is greedy), `top_p <= 0` or `> 1` becomes `1.0`, `top_k < 0` becomes `0` (disabled), `repetition_penalty <= 0` becomes `1.0` (required by vLLM 0.35), and `seed` is only set when nonzero.

## Published Image

Prebuilt Chainguard Python 3.14 images with vLLM 0.35.0 are published at `ghcr.io/awdemos/cowabungaai/vllm:0.35.0` (and `:latest`). The Helm `image.tag` and Zarf `image_version` defaults both point to `0.35.0`.

## Deployment

Build and deploy the Zarf package into a GPU-enabled cluster from the repository root:

```bash
make build-vllm LOCAL_VERSION=dev
uds zarf package deploy packages/vllm/zarf-package-vllm-*-dev.tar.zst --confirm
```

## Local Development

From `packages/vllm`:

```bash
cp .env.example .env
make install
python src/model_download.py
make dev
```

To build and run the container locally from the repository root (uses the local registry on `localhost:5000`):

```bash
make local-registry
LOCAL_VERSION=dev make docker-vllm
docker run --rm --device nvidia.com/gpu=all --env-file packages/vllm/.env \
  -v "$PWD/packages/vllm/config.yaml:/cowabungaai/config.yaml" \
  -v "$PWD/packages/vllm/.model:/data/.model" \
  ghcr.io/awdemos/cowabungaai/vllm:dev
```

## Local Docker Runs Without NVIDIA Container Toolkit

On Kubernetes with `runtimeClassName: nvidia`, NVIDIA Container Toolkit mounts driver libraries and updates `/sbin/ldconfig` cache. For a manual `docker run` or `podman run` with raw `/dev/nvidia*` devices and host `libcuda.so.1*` bind-mounted into `/usr/lib`, also pass `-e TRITON_LIBCUDA_PATH=/usr/lib` (and `LD_LIBRARY_PATH=/usr/lib`) so Triton's `libcuda_dirs()` finds `libcuda.so.1`, plus `--shm-size=4g` for vLLM multiprocessing queues.
