# syntax=docker/dockerfile:1
ARG LOCAL_VERSION
ARG SDK_REGISTRY=ghcr.io
FROM ${SDK_REGISTRY}/defenseunicorns/cowabungaai/cowabunga-sdk:${LOCAL_VERSION} AS sdk

FROM cgr.dev/chainguard/python:latest-dev AS builder

USER root
ARG SDK_DEST=src/cowabunga_sdk/build
ENV UV_PYTHON_INSTALL_DIR=/opt/uv-python \
    UV_CACHE_DIR=/root/.cache/uv \
    PIP_CACHE_DIR=/root/.cache/pip

WORKDIR /cowabungaai

RUN uv python install 3.11 >/dev/null && \
    uv venv --seed --python 3.11 /cowabungaai/.venv >/dev/null

ENV PATH="/cowabungaai/.venv/bin:$PATH"

COPY --from=sdk /cowabungaai/${SDK_DEST} ${SDK_DEST}
COPY packages/whisper packages/whisper

# WHISPER_EXTRAS: wheel extras to build with. Default [dev] preserves the original
# GPU/CI build; pass WHISPER_EXTRAS= (empty) for a CPU image without the torch dev stack.
ARG WHISPER_EXTRAS="[dev]"
RUN --mount=type=cache,target=/root/.cache/pip,sharing=locked \
    mkdir -p /runtime-root && \
    apk add --root /runtime-root --initdb --no-cache \
      --keys-dir /etc/apk/keys --repositories-file /etc/apk/repositories \
      libstdc++ libgomp ca-certificates >/dev/null && \
    pip install --upgrade "pip<24" "setuptools<71" wheel pybind11 Cython && \
    rm -f packages/whisper/build/*.whl && \
    python -m pip wheel "packages/whisper${WHISPER_EXTRAS}" -w packages/whisper/build --find-links=${SDK_DEST} --no-build-isolation && \
    pip install packages/whisper/build/lfai_whisper*.whl --no-index --find-links=packages/whisper/build/

FROM cgr.dev/chainguard/python:latest AS runtime

ENV UV_PYTHON_INSTALL_DIR=/opt/uv-python \
    PATH="/cowabungaai/.venv/bin:$PATH"

USER root
COPY --from=builder /runtime-root /
COPY --from=builder /opt/uv-python /opt/uv-python
COPY --from=builder /cowabungaai/.venv/ /cowabungaai/.venv/

WORKDIR /cowabungaai

# Add CowabungaAI labels
LABEL org.opencontainers.image.title="CowabungaAI Whisper Backend"
LABEL org.opencontainers.image.description="Speech-to-text processing service using Whisper for CowabungaAI"
LABEL org.opencontainers.image.vendor="CowabungaAI"
LABEL org.opencontainers.image.authors="CowabungaAI Team"
LABEL org.opencontainers.image.source="https://github.com/awdemos/cowabungaai"
LABEL org.opencontainers.image.documentation="https://github.com/awdemos/cowabungaai"
LABEL org.opencontainers.image.licenses="BSL-1.1"
LABEL org.opencontainers.image.version="0.14.0"
LABEL maintainer="CowabungaAI Team"

# faster-whisper decodes audio through PyAV (bundled in the venv as av.libs);
# the ffmpeg/ffprobe binaries and codec libraries are not used by main.py.
ENV LD_LIBRARY_PATH=/usr/lib:\
/cowabungaai/.venv/lib/python3.11/site-packages/nvidia/cublas/lib:\
/cowabungaai/.venv/lib/python3.11/site-packages/nvidia/cudnn/lib:\
/cowabungaai/.venv/lib64/python3.11/site-packages/nvidia/cublas/lib:\
/cowabungaai/.venv/lib64/python3.11/site-packages/nvidia/cudnn/lib

COPY --chmod=644 --chown=65532:65532 packages/whisper/main.py .

USER 65532:65532

EXPOSE 50051

HEALTHCHECK --interval=30s --timeout=10s --start-period=5s --retries=3 \
    CMD ["/cowabungaai/.venv/bin/python", "-c", "import urllib.request; urllib.request.urlopen('http://localhost:50051/health', timeout=5)"]

ENTRYPOINT ["/cowabungaai/.venv/bin/python", "-u", "main.py"]
