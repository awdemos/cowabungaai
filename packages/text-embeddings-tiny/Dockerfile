# syntax=docker/dockerfile:1
# Tiny text-embeddings: ONNX MiniLM + onnxruntime-cpu (no torch).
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

COPY --from=sdk /cowabungaai/${SDK_DEST} ${SDK_DEST}
COPY packages/text-embeddings-tiny packages/text-embeddings-tiny

RUN uv python install 3.11 >/dev/null && \
    uv venv --seed --python 3.11 /cowabungaai/.venv >/dev/null

ENV PATH="/cowabungaai/.venv/bin:$PATH"

RUN --mount=type=cache,target=/root/.cache/pip,sharing=locked \
    mkdir -p /runtime-root && \
    apk add --root /runtime-root --initdb --no-cache \
      --keys-dir /etc/apk/keys --repositories-file /etc/apk/repositories \
      libstdc++ libgomp ca-certificates >/dev/null && \
    python -m pip install "onnxruntime==1.18.1" "numpy==1.26.4" "tokenizers==0.19.1" "huggingface_hub==0.25.1" && \
    python -m pip wheel packages/text-embeddings-tiny -w packages/text-embeddings-tiny/build --find-links=${SDK_DEST} && \
    pip install packages/text-embeddings-tiny/build/lfai_text_embeddings_tiny*.whl --no-index --find-links=packages/text-embeddings-tiny/build/

FROM cgr.dev/chainguard/python:latest AS runtime

ENV UV_PYTHON_INSTALL_DIR=/opt/uv-python \
    LD_LIBRARY_PATH="/usr/lib" \
    PATH="/cowabungaai/.venv/bin:$PATH"

USER root
COPY --from=builder /runtime-root /
COPY --from=builder /opt/uv-python /opt/uv-python
COPY --from=builder /cowabungaai/.venv/ /cowabungaai/.venv/

WORKDIR /cowabungaai

# Add CowabungaAI labels
LABEL org.opencontainers.image.title="CowabungaAI Text Embeddings Backend (Tiny)"
LABEL org.opencontainers.image.description="MiniLM ONNX embedding backend for CowabungaAI (~400MB, no torch)"
LABEL org.opencontainers.image.vendor="CowabungaAI"
LABEL org.opencontainers.image.authors="CowabungaAI Team"
LABEL org.opencontainers.image.source="https://github.com/awdemos/cowabungaai"
LABEL org.opencontainers.image.documentation="https://github.com/awdemos/cowabungaai"
LABEL org.opencontainers.image.licenses="BSL-1.1"
LABEL org.opencontainers.image.version="0.14.0"
LABEL maintainer="CowabungaAI Team"

COPY --chmod=644 --chown=65532:65532 packages/text-embeddings-tiny/main_tiny.py .

ENV COWABUNGA_MODEL_PATH=/data/.model

USER 65532:65532

EXPOSE 50051

HEALTHCHECK --interval=30s --timeout=10s --start-period=5s --retries=3 \
    CMD ["/cowabungaai/.venv/bin/python", "-c", "import urllib.request; urllib.request.urlopen('http://localhost:50051/health', timeout=5)"]

ENTRYPOINT ["/cowabungaai/.venv/bin/python", "-u", "main_tiny.py"]
