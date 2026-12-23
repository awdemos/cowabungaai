# Turso Database Package for CowabungaAI

## Overview

This package provides `libsql-server` Helm chart and Zarf packaging for CowabungaAI persistence. The Rust API (`cowabunga-api`) also supports embedded local-file libSQL directly through `TURSO_URL` without needing a separate database server container.

## Deployment Modes

### 1. Embedded libSQL file (native Rust or Kubernetes PVC)

For single-replica deployments, point `TURSO_URL` at a local file path on a persistent volume:

- Local native run: `TURSO_URL=/var/lib/cowabunga/cowabunga.db`
- Kubernetes PVC: mount the PVC at `/data` and set `TURSO_URL=/data/cowabunga.db` (chart default).

The Rust API runs embedded SQL migrations from `rust/migrations/refinery/` (`V1` through `V4`) in version-checked transactions.

### 2. libSQL server Helm chart

The chart in `chart/` deploys `ghcr.io/tursodatabase/libsql-server` (pinned by digest) with a `ClusterIP` service on port `8080`, an RWO PVC, and a migration hook job.

- The migration hook job runs a Chainguard `curl` image (`latest-dev`, pinned by digest) that waits for `libsql-server` HTTP health and applies mounted SQL migrations.
- For air-gapped or Zarf installs, `zarf.yaml` pins the `libsql-server` and Chainguard `curl` images in its `images` list.

## Standalone HTTP Wrapper (Optional Legacy Image)

`Dockerfile` and `api.py` build a lightweight non-root container based on `cgr.dev/chainguard/python` (pinned by digest).

- Uses only the Python standard library (`http.server` and `sqlite3`), with zero pip dependencies and no shell or `sqlite3` CLI required in the runtime image.
- Initializes `/data/cowabunga.db` on startup and applies `migrations/001_initial_schema.sql` (all `CREATE TABLE IF NOT EXISTS` and `INSERT OR IGNORE` statements, safe on restart).
- Serves `GET /health` and `POST /query` (`{"query": "...", "params": [...]}` -> `{"data": [...]}`), with a 1 MB body cap and JSON error details on invalid SQL.
- Handles SIGTERM cleanly as PID 1.

Run it locally:

```bash
docker build -t cowabunga-turso-http packages/turso
docker run --rm -p 8080:8080 -v turso-data:/data cowabunga-turso-http
curl http://localhost:8080/health
```

## Helm Values Summary

The chart's `values.yaml` configures:

- `image.repository`, `image.digest`, `image.pullPolicy`: `libsql-server` image reference.
- `service.port`: HTTP port (`8080`).
- `persistence.size`, `persistence.storageClass`, `persistence.accessModes`: RWO storage for database files.
- `turso.auth`: server authentication settings when using `libsql-server`.
- `migrations`: migration hook configuration (`migrations.sql` list).

For API-side database environment variables (`TURSO_URL`, `TURSO_AUTH_TOKEN`, storage fail-closed behavior), see the root `README.md` and `AGENTS.md`.

## Resources

- [Turso Documentation](https://docs.turso.tech/)
- [libSQL GitHub](https://github.com/tursodatabase/libsql)
- [Migration Guide](./MIGRATION.md)
