# syntax=docker/dockerfile:1
FROM cgr.dev/chainguard/python:latest-dev AS builder

ARG SDK_DEST=src/cowabunga_sdk/build

USER root
ENV UV_PYTHON_INSTALL_DIR=/opt/uv-python \
    UV_CACHE_DIR=/root/.cache/uv \
    PIP_CACHE_DIR=/root/.cache/pip

RUN uv python install 3.11 >/dev/null && \
    uv venv --seed --python 3.11 /opt/venv >/dev/null

WORKDIR /cowabungaai

COPY ./legacy/cowabunga_sdk /cowabungaai/src/cowabunga_sdk

ENV PATH="/opt/venv/bin:$PATH"

RUN --mount=type=cache,target=/root/.cache/pip,sharing=locked \
    --mount=type=cache,target=/root/.cache/uv,sharing=locked \
    rm -f ${SDK_DEST}/*.whl && \
    python -m pip wheel src/cowabunga_sdk -w ${SDK_DEST}

# Add CowabungaAI labels
LABEL org.opencontainers.image.title="CowabungaAI SDK"
LABEL org.opencontainers.image.description="gRPC SDK and protocol buffers for CowabungaAI"
LABEL org.opencontainers.image.vendor="CowabungaAI"
LABEL org.opencontainers.image.authors="CowabungaAI Team"
LABEL org.opencontainers.image.source="https://github.com/awdemos/cowabungaai"
LABEL org.opencontainers.image.documentation="https://github.com/awdemos/cowabungaai"
LABEL org.opencontainers.image.licenses="BSL-1.1"
LABEL org.opencontainers.image.version="0.14.0"
LABEL maintainer="CowabungaAI Team"
