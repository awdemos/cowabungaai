FROM cgr.dev/chainguard/wolfi-base@sha256:0832f44406b8c9adac5783a829e2cae1daa7a7f32f56e61135f13151995385fc AS dirs
USER 0:0
RUN mkdir -p /data && chown 65532:65532 /data

FROM cgr.dev/chainguard/python:latest@sha256:e4f5806c31dcca9ad007ed4a938c2631db164e0e8947a20e086607ca772c668f

LABEL org.opencontainers.image.title="CowabungaAI Turso HTTP API Wrapper"
LABEL org.opencontainers.image.vendor="CowabungaAI"
LABEL org.opencontainers.image.source="https://github.com/awdemos/cowabungaai"
LABEL org.opencontainers.image.licenses="BSL-1.1"

COPY --chown=65532:65532 api.py /app.py
COPY --chown=65532:65532 migrations/ /migrations/
COPY --from=dirs --chown=65532:65532 /data /data

ENV TURSO_DATABASE_PATH=/data/cowabunga.db \
    TURSO_LISTEN_ADDR=0.0.0.0:8080

EXPOSE 8080

USER 65532:65532

HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 \
    CMD ["/usr/bin/python", "-c", "import urllib.request;urllib.request.urlopen('http://127.0.0.1:8080/health', timeout=3)"]

ENTRYPOINT ["/usr/bin/python", "-u", "/app.py"]
