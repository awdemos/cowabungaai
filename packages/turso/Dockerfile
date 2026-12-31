# syntax=docker/dockerfile:1
# Turso/libSQL Server for CowabungaAI
# Simplified version using SQLite with HTTP API on Chainguard Wolfi.

FROM cgr.dev/chainguard/python:latest-dev

USER root
ENV UV_PYTHON_INSTALL_DIR=/opt/uv-python \
    UV_CACHE_DIR=/root/.cache/uv \
    PATH="/opt/venv/bin:$PATH"

RUN --mount=type=cache,target=/root/.cache/uv,sharing=locked \
    apk add --no-cache sqlite curl >/dev/null && \
    uv python install 3.11 >/dev/null && \
    uv venv --python 3.11 /opt/venv >/dev/null && \
    uv pip install --python /opt/venv/bin/python aiosqlite fastapi uvicorn

RUN mkdir -p /data /migrations /scripts

COPY migrations/ /migrations/
COPY --chmod=755 scripts/init-db.sh /scripts/init-db.sh
COPY --chmod=644 api.py /app.py

RUN chown -R 65532:65532 /data /migrations /scripts /app.py /opt/venv /opt/uv-python

USER 65532:65532

ENV TURSO_DATABASE_PATH=/data/cowabunga.db \
    TURSO_LISTEN_ADDR=0.0.0.0:8080 \
    TURSO_AUTH_ENABLED=true

EXPOSE 8080

ENTRYPOINT ["/bin/bash", "-c", "/scripts/init-db.sh && exec /opt/venv/bin/python /app.py"]
