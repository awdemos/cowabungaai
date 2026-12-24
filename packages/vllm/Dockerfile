# vLLM backend on Chainguard Python 3.14 (vLLM 0.35 requires Python <3.15).
# Runtime uses python:latest-dev (Chainguard, pinned) because vLLM 0.35 JIT-compiles
# Triton C launchers and sampler kernels at runtime, requiring gcc and Python.h.
ARG LOCAL_VERSION
ARG SDK_REGISTRY=ghcr.io
ARG CG_PYTHON_DEV=cgr.dev/chainguard/python:latest-dev@sha256:d810424026be55b9c07a3fa366a0910c3c2d27a90e8c81b4cd1f64c80b8d037d

FROM ${SDK_REGISTRY}/awdemos/cowabungaai/cowabunga-sdk:${LOCAL_VERSION} AS sdk

FROM ${CG_PYTHON_DEV} AS builder

ARG SDK_DEST=src/cowabunga_sdk/build
USER root
WORKDIR /cowabungaai

ENV PIP_NO_CACHE_DIR=1 PIP_DISABLE_PIP_VERSION_CHECK=1

RUN P315=$(apk info -q | grep -E "^(python-3\.15|py3\.15)" || true); \
    apk update -q && { [ -z "$P315" ] || apk del $P315; } && \
    for _ in 1 2 3 4 5; do \
      if apk add --no-cache --timeout 30 python-3.14 python-3.14-dev py3.14-pip libgomp && \
          /usr/bin/python3.14 --version; then break; fi; \
      sleep 3; \
    done && /usr/bin/python3.14 --version

RUN /usr/bin/python3.14 -m venv .venv
ENV PATH="/cowabungaai/.venv/bin:$PATH"

COPY --from=sdk /cowabungaai/${SDK_DEST} ${SDK_DEST}
COPY packages/vllm/pyproject.toml packages/vllm/README.md packages/vllm/

RUN python -c "import tomllib; print('\n'.join(tomllib.load(open('packages/vllm/pyproject.toml', 'rb'))['project']['dependencies']))" > /tmp/requirements.txt && \
    python -m pip install --timeout 120 --retries 5 --find-links=${SDK_DEST} -r /tmp/requirements.txt

COPY packages/vllm packages/vllm

RUN python -m pip install --no-deps --no-build-isolation --no-index packages/vllm && \
    python -c "import sys, torch, vllm; print('VLLM_BUILD_OK py=' + sys.version.split()[0], 'torch=' + torch.__version__, 'vllm=' + vllm.__version__)" && \
    PYTHONPATH=packages/vllm/src python -c "import main; print('VLLM_WRAPPER_IMPORT_OK')" && \
    mkdir -p /data/.model

FROM ${CG_PYTHON_DEV} AS runtime

USER root
WORKDIR /cowabungaai

RUN P315=$(apk info -q | grep -E "^(python-3\.15|py3\.15)" || true); \
    apk update -q && { [ -z "$P315" ] || apk del $P315; } && \
    apk add --no-cache python-3.14 python-3.14-dev libgomp gcc && \
    /usr/bin/python3.14 --version && test -f /usr/include/python3.14/Python.h

ENV PATH="/cowabungaai/.venv/bin:/cowabungaai/.venv/lib/python3.14/site-packages/nvidia/cu13/bin:/usr/local/bin:/usr/bin:/bin" \
    PYTHONPATH="/cowabungaai/app" \
    CUDA_HOME="/cowabungaai/.venv/lib/python3.14/site-packages/nvidia/cu13" \
    CUDA_PATH="/cowabungaai/.venv/lib/python3.14/site-packages/nvidia/cu13" \
    COWABUNGA_CONFIG_FILE="/cowabungaai/config.yaml" \
    HOME="/tmp" \
    XDG_CACHE_HOME="/tmp/.cache" \
    HF_HOME="/tmp/hf" \
    TRITON_CACHE_DIR="/tmp/triton" \
    TORCHINDUCTOR_CACHE_DIR="/tmp/inductor" \
    VLLM_USE_FLASHINFER_SAMPLER="0" \
    VLLM_NO_USAGE_STATS="1"

LABEL org.opencontainers.image.title="CowabungaAI vLLM Backend"
LABEL org.opencontainers.image.description="GPU LLM inference backend using vLLM for CowabungaAI"
LABEL org.opencontainers.image.vendor="CowabungaAI"
LABEL org.opencontainers.image.authors="CowabungaAI Team"
LABEL org.opencontainers.image.source="https://github.com/awdemos/cowabungaai"
LABEL org.opencontainers.image.documentation="https://github.com/awdemos/cowabungaai"
LABEL org.opencontainers.image.licenses="BSL-1.1"
LABEL org.opencontainers.image.version="0.14.0"
LABEL maintainer="CowabungaAI Team"

COPY --chown=65532:65532 --from=builder /cowabungaai/.venv/ /cowabungaai/.venv/
COPY --chown=65532:65532 --from=builder /data/.model /data/.model

COPY --chown=65532:65532 packages/vllm/src/ /cowabungaai/app/
COPY --chown=65532:65532 --chmod=644 packages/vllm/config.yaml /cowabungaai/config.yaml

USER 65532:65532

EXPOSE 50051

HEALTHCHECK --interval=30s --timeout=10s --start-period=180s --retries=5 \
    CMD ["/cowabungaai/.venv/bin/python", "-c", "import grpc; from grpc_health.v1 import health_pb2, health_pb2_grpc; ch = grpc.insecure_channel('127.0.0.1:50051'); grpc.channel_ready_future(ch).result(timeout=5); assert health_pb2_grpc.HealthStub(ch).Check(health_pb2.HealthCheckRequest(), timeout=5).status == 1"]

ENTRYPOINT ["/cowabungaai/.venv/bin/python", "-u", "-m", "cowabunga_sdk.cli", "--app-dir=/cowabungaai/app", "main:Model"]
