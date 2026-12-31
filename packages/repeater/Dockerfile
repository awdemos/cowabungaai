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

COPY --from=sdk /cowabungaai/${SDK_DEST} ${SDK_DEST}
COPY packages/repeater packages/repeater

RUN uv python install 3.11 >/dev/null && \
    uv venv --seed --python 3.11 /cowabungaai/.venv >/dev/null

ENV PATH="/cowabungaai/.venv/bin:$PATH"

RUN --mount=type=cache,target=/root/.cache/pip,sharing=locked \
    rm -f packages/repeater/build/*.whl && \
    python -m pip wheel packages/repeater -w packages/repeater/build --find-links=${SDK_DEST} && \
    pip install packages/repeater/build/lfai_repeater*.whl --no-index --find-links=packages/repeater/build/

FROM cgr.dev/chainguard/python:latest AS runtime

ENV UV_PYTHON_INSTALL_DIR=/opt/uv-python \
    PATH="/cowabungaai/.venv/bin:$PATH" \
    PYTHONUNBUFFERED=1

USER root
COPY --from=builder /opt/uv-python /opt/uv-python
COPY --from=builder /cowabungaai/.venv/ /cowabungaai/.venv/

WORKDIR /cowabungaai

# Add CowabungaAI labels
LABEL org.opencontainers.image.title="CowabungaAI Repeater Backend"
LABEL org.opencontainers.image.description="Testing/echo backend service for CowabungaAI"
LABEL org.opencontainers.image.vendor="CowabungaAI"
LABEL org.opencontainers.image.authors="CowabungaAI Team"
LABEL org.opencontainers.image.source="https://github.com/awdemos/cowabungaai"
LABEL org.opencontainers.image.documentation="https://github.com/awdemos/cowabungaai"
LABEL org.opencontainers.image.licenses="BSL-1.1"
LABEL org.opencontainers.image.version="0.14.0"
LABEL maintainer="CowabungaAI Team"

# --chmod: build contexts with a restrictive umask (e.g. 0077 checkouts) would
# otherwise preserve 0600 modes and the non-root runtime user couldn't read these.
COPY --chmod=644 --chown=65532:65532 packages/repeater/main.py .
COPY --chmod=644 --chown=65532:65532 packages/repeater/config.yaml .

USER 65532:65532

EXPOSE 50051

HEALTHCHECK --interval=30s --timeout=10s --start-period=5s --retries=3 \
    CMD ["/cowabungaai/.venv/bin/python", "-c", "import urllib.request; urllib.request.urlopen('http://localhost:50051/health', timeout=5)"]

# Run the repeater model
ENTRYPOINT ["/cowabungaai/.venv/bin/python", "-m", "cowabunga_sdk.cli", "--app-dir=.", "main:Model"]
