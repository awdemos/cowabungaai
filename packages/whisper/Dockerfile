ARG LOCAL_VERSION
ARG SDK_REGISTRY=ghcr.io
ARG CG_PYTHON_DEV=cgr.dev/chainguard/python:latest-dev@sha256:d810424026be55b9c07a3fa366a0910c3c2d27a90e8c81b4cd1f64c80b8d037d
ARG CG_PYTHON=cgr.dev/chainguard/python:latest@sha256:e4f5806c31dcca9ad007ed4a938c2631db164e0e8947a20e086607ca772c668f

FROM ${SDK_REGISTRY}/awdemos/cowabungaai/cowabunga-sdk:${LOCAL_VERSION} AS sdk

FROM ${CG_PYTHON_DEV} AS builder

USER root
ARG SDK_DEST=src/cowabunga_sdk/build

WORKDIR /cowabungaai

RUN P315=$(apk info -q | grep -E "^(python-3\.15|py3\.15)" || true); \
    apk update -q && { [ -z "$P315" ] || apk del $P315; } && \
    for _ in 1 2 3 4 5; do \
      if apk add --no-cache --timeout 30 python-3.11 python-3.11-dev py3.11-pip build-base libgomp && \
          /usr/bin/python3.11 --version; then break; fi; \
      sleep 3; \
    done && /usr/bin/python3.11 --version

# create virtual environment for light-weight portability and minimal libraries
RUN python3.11 -m venv .venv
ENV PATH="/cowabungaai/.venv/bin:/usr/bin:$PATH"
RUN pip install --upgrade "pip<24" "setuptools<71" wheel pybind11 Cython

COPY --from=sdk /cowabungaai/${SDK_DEST} ${SDK_DEST}
COPY packages/whisper packages/whisper

# WHISPER_EXTRAS: wheel extras to build with. Default [dev] preserves the original
# GPU/CI build; pass WHISPER_EXTRAS= (empty) for a CPU image without the torch dev stack.
ARG WHISPER_EXTRAS="[dev]"
RUN rm -f packages/whisper/build/*.whl &&\
    python -m pip wheel "packages/whisper${WHISPER_EXTRAS}" -w packages/whisper/build --find-links=${SDK_DEST} --no-build-isolation &&\
    pip install packages/whisper/build/lfai_whisper*.whl --no-index --find-links=packages/whisper/build/ &&\
    python -m pip uninstall -y pip setuptools wheel Cython pybind11

FROM ${CG_PYTHON} AS runtime

USER root
ENV PATH="/cowabungaai/.venv/bin:/usr/bin:$PATH"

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
COPY --from=builder /usr/bin/python3.11 /usr/bin/python3.11
COPY --from=builder /usr/lib/libpython3.11.so.1.0 /usr/lib/libpython3.11.so.1.0
COPY --from=builder /usr/lib/python3.11 /usr/lib/python3.11
COPY --from=builder /usr/lib/libgomp.so.1 /usr/lib/libgomp.so.1
COPY --from=builder /usr/lib/libgomp.so.1.0.0 /usr/lib/libgomp.so.1.0.0
COPY --from=builder /cowabungaai/.venv/ /cowabungaai/.venv/

# set the path to the cuda 11.8 dependencies
ENV LD_LIBRARY_PATH=\
/cowabungaai/.venv/lib64/python3.11/site-packages/nvidia/cublas/lib:\
/cowabungaai/.venv/lib64/python3.11/site-packages/nvidia/cudnn/lib

# --chmod: build contexts with a restrictive umask (e.g. 0077 checkouts) would
# otherwise preserve 0600 modes and the non-root runtime user couldn't read these.
COPY --chmod=644 packages/whisper/main.py .

USER 65532:65532

EXPOSE 50051

HEALTHCHECK --interval=30s --timeout=10s --start-period=5s --retries=3 \
    CMD ["/cowabungaai/.venv/bin/python", "-c", "import urllib.request; urllib.request.urlopen('http://localhost:50051/health', timeout=5)"]

ENTRYPOINT ["/cowabungaai/.venv/bin/python", "-u", "main.py"]
