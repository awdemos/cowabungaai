FROM cgr.dev/chainguard/python:latest-dev@sha256:d810424026be55b9c07a3fa366a0910c3c2d27a90e8c81b4cd1f64c80b8d037d AS sdk

ARG SDK_DEST=src/cowabunga_sdk/build

USER root

WORKDIR /cowabungaai

ENV PIP_NO_CACHE_DIR=1 PIP_DISABLE_PIP_VERSION_CHECK=1

RUN /usr/bin/python -m venv .venv
ENV PATH="/cowabungaai/.venv/bin:$PATH"

COPY ./legacy/cowabunga_sdk /cowabungaai/src/cowabunga_sdk

RUN python -m pip install --upgrade setuptools==84.2.1 wheel && \
    rm -f ${SDK_DEST}/*.whl && \
    python -m pip wheel src/cowabunga_sdk -w ${SDK_DEST} && \
    python -m pip install --no-index --find-links=${SDK_DEST} cowabunga-sdk && \
    python -c "import cowabunga_sdk; print('cowabunga_sdk python', __import__('platform').python_version())"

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
