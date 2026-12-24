FROM cgr.dev/chainguard/python:latest-dev@sha256:d810424026be55b9c07a3fa366a0910c3c2d27a90e8c81b4cd1f64c80b8d037d AS sdk

ARG SDK_DEST=src/cowabunga_sdk/build

USER root

RUN P315=$(apk info -q | grep -E "^(python-3\.15|py3\.15)" || true); \
    apk update -q && { [ -z "$P315" ] || apk del $P315; } && \
    for _ in 1 2 3 4 5; do \
      if apk add --no-cache --timeout 30 python-3.11 python-3.11-dev py3.11-pip && \
          /usr/bin/python3.11 --version; then break; fi; \
      sleep 3; \
    done && /usr/bin/python3.11 --version

WORKDIR /cowabungaai

COPY ./legacy/cowabunga_sdk /cowabungaai/src/cowabunga_sdk

RUN /usr/bin/python3.11 -m venv .venv
ENV PATH="/cowabungaai/.venv/bin:/usr/bin:$PATH"

RUN rm -f ${SDK_DEST}/*.whl && \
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
