# syntax=docker/dockerfile:1
ARG LOCAL_VERSION=0bf35225
ARG SDK_REGISTRY=ghcr.io

# Builder: the SDK image carries the wheelhouse with cowabunga_sdk and its deps.
FROM ${SDK_REGISTRY}/defenseunicorns/cowabungaai/cowabunga-sdk:${LOCAL_VERSION} AS builder
USER root
ENV UV_PYTHON_INSTALL_DIR=/opt/uv-python \
    UV_CACHE_DIR=/root/.cache/uv \
    PIP_CACHE_DIR=/root/.cache/pip
RUN uv python install 3.11 >/dev/null && \
    uv venv --seed --python 3.11 /opt/venv >/dev/null
ENV PATH="/opt/venv/bin:$PATH"
RUN --mount=type=cache,target=/root/.cache/pip,sharing=locked \
    pip install --no-index --find-links=/cowabungaai/src/cowabunga_sdk/build cowabunga_sdk grpcio grpcio-tools protobuf grpcio-reflection grpcio-health-checking confz click

# Runtime: slim Chainguard Python image with the prebuilt venv.
FROM cgr.dev/chainguard/python:latest AS runtime
ENV UV_PYTHON_INSTALL_DIR=/opt/uv-python \
    PATH="/opt/venv/bin:$PATH"
USER root
COPY --from=builder /opt/uv-python /opt/uv-python
COPY --from=builder /opt/venv /opt/venv
# --chmod: build contexts with a restrictive umask (e.g. 0077 checkouts) would
# otherwise preserve 0600 modes and the non-root runtime user couldn't read these.
COPY --chmod=644 --chown=65532:65532 main.py /app/main.py
COPY --chmod=644 --chown=65532:65532 config.yaml /app/config.yaml
USER 65532:65532
ENV COWABUNGA_CONFIG_FILE=/app/config.yaml
ENV COWABUNGA_APP=/app/main.py
EXPOSE 50051
# import_app needs a "module:object" spec and a sys.path entry (--app-dir),
# not a filesystem path.
ENTRYPOINT ["/opt/venv/bin/lfai-cli", "--app-dir=/app", "main:Model"]
