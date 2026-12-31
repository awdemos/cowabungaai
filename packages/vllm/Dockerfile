# syntax=docker/dockerfile:1
ARG LOCAL_VERSION
ARG SDK_REGISTRY=ghcr.io
FROM ${SDK_REGISTRY}/defenseunicorns/cowabungaai/cowabunga-sdk:${LOCAL_VERSION} AS sdk

FROM cgr.dev/chainguard/python:latest-dev AS builder

ARG SDK_DEST=src/cowabunga_sdk/build \
    COMPONENT_DIRECTORY="packages/vllm"

USER root
ENV UV_PYTHON_INSTALL_DIR=/opt/uv-python \
    UV_CACHE_DIR=/root/.cache/uv \
    PIP_CACHE_DIR=/root/.cache/pip

WORKDIR /home/cowabungaai
COPY --from=sdk /cowabungaai/${SDK_DEST} ./${SDK_DEST}
COPY ${COMPONENT_DIRECTORY} packages/vllm

RUN uv python install 3.11 >/dev/null && \
    uv venv --seed --python 3.11 /home/cowabungaai/.venv >/dev/null && \
    mkdir -p /runtime-root && \
    apk add --root /runtime-root --initdb --no-cache \
      --keys-dir /etc/apk/keys --repositories-file /etc/apk/repositories \
      libstdc++ libgomp glib ca-certificates >/dev/null

ENV PATH="/home/cowabungaai/.venv/bin:$PATH"

RUN --mount=type=cache,target=/root/.cache/pip,sharing=locked \
    rm -f packages/vllm/build/*.whl && \
    python -m pip wheel packages/vllm -w packages/vllm/build --find-links=${SDK_DEST} && \
    pip install packages/vllm/build/lfai_vllm*.whl --no-index --find-links=packages/vllm/build/

#################
# FINAL CONTAINER
#################

FROM cgr.dev/chainguard/python:latest

ARG SDK_DEST=src/cowabunga_sdk/build

USER root
COPY --from=builder /runtime-root /
COPY --from=builder /opt/uv-python /opt/uv-python
COPY --chown=65532:65532 --from=builder /home/cowabungaai/.venv /home/cowabungaai/.venv
COPY --chmod=644 --chown=65532:65532 --from=builder /home/cowabungaai/packages/vllm /home/cowabungaai/packages/vllm
USER 65532:65532

WORKDIR /home/cowabungaai

ENV UV_PYTHON_INSTALL_DIR=/opt/uv-python \
    LD_LIBRARY_PATH=/usr/lib \
    HOME=/tmp \
    VLLM_NO_USAGE_STATS=1 \
    PATH="/home/cowabungaai/.venv/bin:$PATH"

EXPOSE 50051

ENTRYPOINT ["/home/cowabungaai/.venv/bin/python", "-m", "cowabunga_sdk.cli", "--app-dir=packages/vllm/src/", "main:Model"]
