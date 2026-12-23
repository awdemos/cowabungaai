ARG LOCAL_VERSION=0bf35225

FROM cgr.dev/chainguard/python:latest-dev@sha256:9e1aef22e92535315e6789dfbb15e74909c8d85e6ed4b3c21d579753fda744c6 AS builder
USER 0:0

ENV PIP_NO_CACHE_DIR=1 \
    PIP_DISABLE_PIP_VERSION_CHECK=1

RUN /usr/bin/python -m venv /opt/venv

# cp315-verified Python 3.15 wheels (Chainguard public python is 3.15).
RUN /opt/venv/bin/pip install --no-cache-dir \
      setuptools==84.2.1 \
      grpcio==1.86.1 \
      protobuf==7.37.1 \
      grpcio-health-checking==1.86.1 \
      grpcio-reflection==1.86.1 \
      grpcio-tools==1.86.1 \
      confz==2.1.0 \
      click==8.5.1 \
      pydantic==2.14.4

# pyproject.toml uses where=["../"], so parent dir must be named cowabunga_sdk's parent.
COPY legacy/cowabunga_sdk /tmp/build/cowabunga_sdk
RUN /opt/venv/bin/pip install --no-deps --no-build-isolation /tmp/build/cowabunga_sdk

FROM cgr.dev/chainguard/python:latest@sha256:e4f5806c31dcca9ad007ed4a938c2631db164e0e8947a20e086607ca772c668f AS runtime

LABEL org.opencontainers.image.title="CowabungaAI LLM Stub Backend"
LABEL org.opencontainers.image.description="TensorZero-backed CowabungaAI gRPC LLM backend on Chainguard Python 3.15"
LABEL org.opencontainers.image.vendor="CowabungaAI"
LABEL org.opencontainers.image.licenses="BSL-1.1"

WORKDIR /app
ENV PATH="/opt/venv/bin:$PATH" \
    COWABUNGA_CONFIG_FILE=/app/config.yaml \
    COWABUNGA_APP=/app/main.py

COPY --from=builder --chown=65532:65532 /opt/venv /opt/venv
COPY --chown=65532:65532 --chmod=644 packages/llm-stub/main.py /app/main.py
COPY --chown=65532:65532 --chmod=644 packages/llm-stub/config.yaml /app/config.yaml

EXPOSE 50051
USER 65532:65532

# import_app needs a "module:object" spec and a sys.path entry (--app-dir),
# not a filesystem path.
ENTRYPOINT ["/opt/venv/bin/lfai-cli", "--app-dir=/app", "main:Model"]
