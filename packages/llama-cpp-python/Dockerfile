# syntax=docker/dockerfile:1
ARG LOCAL_VERSION
ARG SDK_REGISTRY=ghcr.io
FROM ${SDK_REGISTRY}/defenseunicorns/cowabungaai/cowabunga-sdk:${LOCAL_VERSION} AS sdk

FROM cgr.dev/chainguard/python:latest-dev AS builder
ARG SDK_DEST=src/cowabunga_sdk/build
USER root
ENV UV_PYTHON_INSTALL_DIR=/opt/uv-python \
    UV_CACHE_DIR=/root/.cache/uv \
    PIP_CACHE_DIR=/root/.cache/pip
WORKDIR /cowabungaai

RUN uv python install 3.11 >/dev/null && \
    uv venv --seed --python 3.11 /cowabungaai/.venv >/dev/null

ENV PATH="/cowabungaai/.venv/bin:$PATH"

COPY --from=sdk /cowabungaai/${SDK_DEST} ${SDK_DEST}
COPY packages/llama-cpp-python packages/llama-cpp-python

RUN --mount=type=cache,target=/root/.cache/pip,sharing=locked \
    mkdir -p /runtime-root && \
    apk add --root /runtime-root --initdb --no-cache \
      --keys-dir /etc/apk/keys --repositories-file /etc/apk/repositories \
      libstdc++ libgomp ca-certificates >/dev/null && \
    rm -f packages/llama-cpp-python/build/*.whl && \
    python -m pip wheel packages/llama-cpp-python -w packages/llama-cpp-python/build --find-links=${SDK_DEST} && \
    pip install packages/llama-cpp-python/build/lfai_llama_cpp_python*.whl --no-index --find-links=packages/llama-cpp-python/build/

FROM cgr.dev/chainguard/python:latest AS runtime

ENV UV_PYTHON_INSTALL_DIR=/opt/uv-python \
    LD_LIBRARY_PATH=/usr/lib \
    PATH="/cowabungaai/.venv/bin:$PATH"

USER root
COPY --from=builder /runtime-root /
COPY --from=builder /opt/uv-python /opt/uv-python
COPY --from=builder /cowabungaai/.venv/ /cowabungaai/.venv/

WORKDIR /cowabungaai

# Add CowabungaAI labels
LABEL org.opencontainers.image.title="CowabungaAI LLaMA C++ Python Backend"
LABEL org.opencontainers.image.description="CPU-based LLM inference backend using llama-cpp-python for CowabungaAI"
LABEL org.opencontainers.image.vendor="CowabungaAI"
LABEL org.opencontainers.image.authors="CowabungaAI Team"
LABEL org.opencontainers.image.source="https://github.com/awdemos/cowabungaai"
LABEL org.opencontainers.image.documentation="https://github.com/awdemos/cowabungaai"
LABEL org.opencontainers.image.licenses="BSL-1.1"
LABEL org.opencontainers.image.version="0.14.0"
LABEL maintainer="CowabungaAI Team"

COPY --chmod=644 --chown=65532:65532 packages/llama-cpp-python/main.py .
COPY --chmod=644 --chown=65532:65532 packages/llama-cpp-python/config.yaml .

USER 65532:65532

EXPOSE 50051

HEALTHCHECK --interval=30s --timeout=10s --start-period=5s --retries=3 \
    CMD ["/cowabungaai/.venv/bin/python", "-c", "import urllib.request; urllib.request.urlopen('http://localhost:50051/health', timeout=5)"]

ENTRYPOINT ["/cowabungaai/.venv/bin/python", "-m", "cowabunga_sdk.cli", "--app-dir=.", "main:Model"]
