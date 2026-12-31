#!/usr/bin/env bash
set -euo pipefail
export PATH="/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:$PATH"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
cd "$SCRIPT_DIR"

NETWORK="cowabungaai-net"
DATA_DIR="${COWABUNGA_PODMAN_DATA_DIR:-$HOME/.local/share/cowabungaai-podman}"
ENV_FILE="$SCRIPT_DIR/.env"
TURSO_IMAGE="ghcr.io/tursodatabase/libsql-server@sha256:6dd3eb276d9d3604e4a48ac4a999a2e267814732d57d7e94c04ba71482333a67"

REBUILD=0
SKIP_BUILD=0
BUILD_BACKEND="${BUILD_BACKEND:-dagger}"
TPM_SECRETS="${COWABUNGA_TPM_SECRETS:-auto}"
for arg in "$@"; do
  case "$arg" in
    --rebuild) REBUILD=1 ;;
    --no-build) SKIP_BUILD=1 ;;
    --dagger) BUILD_BACKEND="dagger" ;;
    --podman-build) BUILD_BACKEND="podman" ;;
    --build-backend=*) BUILD_BACKEND="${arg#--build-backend=}" ;;
    --tpm-secrets) TPM_SECRETS=1 ;;
    --no-tpm-secrets) TPM_SECRETS=0 ;;
    *) echo "Unknown arg: $arg" >&2; exit 2 ;;
  esac
done

SECRETS_DIR="${COWABUNGA_SECRETS_DIR:-$SCRIPT_DIR/secrets}"
if [ "$TPM_SECRETS" = "auto" ] && [ -f "$SECRETS_DIR/API_KEY.priv" ]; then
  TPM_SECRETS=1
fi

if [ "$TPM_SECRETS" = "1" ]; then
  if ! python3 "$SCRIPT_DIR/tpm_secrets.py" status >/dev/null 2>&1; then
    echo "TPM 2.0 is not accessible on ${COWABUNGA_TPM_TCTI:-device:/dev/tpmrm0} for user $(id -un)." >&2
    echo "Run once with sudo: sudo $SCRIPT_DIR/setup-tpm-access.sh" >&2
    echo "Or pass --no-tpm-secrets to use a plaintext .env file." >&2
    exit 1
  fi
  python3 "$SCRIPT_DIR/tpm_secrets.py" import-env --env-file "$ENV_FILE" >/dev/null
  if [ ! -f "$SECRETS_DIR/API_KEY.priv" ]; then
    python3 - <<'PY' | python3 "$SCRIPT_DIR/tpm_secrets.py" set API_KEY >/dev/null
import hashlib, secrets
unique = secrets.token_hex(32)
checksum = hashlib.sha256(unique.encode()).hexdigest()[:8]
print(f"lfai_{unique}_{checksum}", end="")
PY
  fi
  if [ -f "$ENV_FILE" ]; then
    set -a
    source "$ENV_FILE"
    set +a
  fi
  API_KEY="$(python3 "$SCRIPT_DIR/tpm_secrets.py" get API_KEY)"
  export API_KEY
  if [ -z "$API_KEY" ]; then
    echo "TPM unseal of API_KEY returned an empty value" >&2
    exit 1
  fi
  echo ">>> Secrets loaded from TPM 2.0 store ($SECRETS_DIR)"
else
  if [ ! -f "$ENV_FILE" ]; then
    python3 - "$ENV_FILE" <<'PY'
import hashlib, secrets, sys
unique = secrets.token_hex(32)
checksum = hashlib.sha256(unique.encode()).hexdigest()[:8]
lines = {
    "API_KEY": f"lfai_{unique}_{checksum}",
}
with open(sys.argv[1], "w") as f:
    for k, v in lines.items():
        f.write(f"{k}={v}\n")
PY
    chmod 0600 "$ENV_FILE"
  fi
  set -a
  source "$ENV_FILE"
  set +a
  if [ -z "${API_KEY:-}" ]; then
    API_KEY="$(python3 - <<'PY'
import hashlib, secrets
unique = secrets.token_hex(32)
checksum = hashlib.sha256(unique.encode()).hexdigest()[:8]
print(f"lfai_{unique}_{checksum}")
PY
)"
    export API_KEY
    printf 'API_KEY=%s\n' "$API_KEY" >> "$ENV_FILE"
    chmod 0600 "$ENV_FILE"
  fi
fi

mkdir -p "$SCRIPT_DIR/models/lfm3" "$SCRIPT_DIR/models/lfm-embed"
if [ ! -f "$SCRIPT_DIR/models/lfm3/model.gguf" ]; then
  echo ">>> Downloading LiquidAI LFM3-1.7B Q4_K_M GGUF"
  curl -L --fail --retry 3 -o "$SCRIPT_DIR/models/lfm3/model.gguf" \
    https://huggingface.co/LiquidAI/LFM3-1.7B-GGUF/resolve/main/LFM3-1.7B-Q4_K_M.gguf
fi
if [ ! -f "$SCRIPT_DIR/models/lfm-embed/model.gguf" ]; then
  echo ">>> Downloading LiquidAI LFM2.5-Embedding-350M Q8_0 GGUF"
  curl -L --fail --retry 3 -o "$SCRIPT_DIR/models/lfm-embed/model.gguf" \
    https://huggingface.co/LiquidAI/LFM2.5-Embedding-350M-GGUF/resolve/main/LFM2.5-Embedding-350M-Q8_0.gguf
fi

if [ "$BUILD_BACKEND" != "dagger" ] && [ "$BUILD_BACKEND" != "podman" ]; then
  echo "Invalid BUILD_BACKEND: $BUILD_BACKEND (expected dagger or podman)" >&2
  exit 2
fi

if [ "$BUILD_BACKEND" = "dagger" ] && [ "$SKIP_BUILD" != "1" ]; then
  export DOCKER_HOST="${DOCKER_HOST:-unix:///run/user/$(id -u)/podman/podman.sock}"
  DAGGER_PY="$REPO_ROOT/.venv/bin/python"
  if ! "$DAGGER_PY" -c "import dagger" >/dev/null 2>&1; then
    if command -v uv >/dev/null 2>&1; then
      echo ">>> Setting up Dagger Python venv (.venv)"
      uv venv "$REPO_ROOT/.venv" --python 3.12 >/dev/null && \
        VIRTUAL_ENV="$REPO_ROOT/.venv" uv pip install -r "$REPO_ROOT/ci/dagger/requirements.txt"
    fi
  fi
  if ! "$DAGGER_PY" -c "import dagger" >/dev/null 2>&1; then
    echo ">>> Dagger SDK unavailable; falling back to parallel podman builds"
    BUILD_BACKEND="podman"
  fi
fi

NEEDED_DAGGER=()
NEEDED_PODMAN=()

queue_build() {
  local key="$1" tag="$2" dockerfile="$3"
  if [ "$SKIP_BUILD" = "1" ]; then
    return 0
  fi
  # Rust UI and rust-repeater share one cached Dagger cargo build and are kept
  # up to date on every run so source edits never reuse stale images.
  local always=0
  if [ "$key" = "ui" ] || [ "$key" = "rust-repeater" ]; then
    always=1
  fi
  if [ "$always" = "1" ] || [ "$REBUILD" = "1" ] || ! podman image exists "$tag"; then
    NEEDED_DAGGER+=("$key")
    NEEDED_PODMAN+=("$tag|$dockerfile")
  else
    echo ">>> Using existing image $tag"
  fi
}

queue_build "api" "localhost/cowabungaai/api:podman" "$SCRIPT_DIR/Dockerfile.api"
queue_build "repeater" "localhost/cowabungaai/repeater:podman" "$SCRIPT_DIR/Dockerfile.repeater"
queue_build "embeddings-lfm" "localhost/cowabungaai/embeddings-gpu:podman" "$SCRIPT_DIR/Dockerfile.embeddings-lfm"
queue_build "llama-cpp-gpu" "localhost/cowabungaai/llama-cpp-gpu:podman" "$SCRIPT_DIR/Dockerfile.llama-cpp-gpu"
queue_build "ui" "localhost/cowabungaai/cowabunga-ui:podman" "$SCRIPT_DIR/Dockerfile.cowabunga-ui"
queue_build "rust-repeater" "localhost/cowabungaai/rust-repeater:podman" "$SCRIPT_DIR/Dockerfile.rust-repeater"

if [ "${#NEEDED_DAGGER[@]}" -gt 0 ]; then
  if [ "$BUILD_BACKEND" = "dagger" ]; then
    IFS=,
    DAGGER_ONLY="${NEEDED_DAGGER[*]}"
    unset IFS
    echo ">>> Building via Dagger (parallel, cached): $DAGGER_ONLY"
    (cd "$REPO_ROOT" && PYTHONPATH= "$DAGGER_PY" ci/dagger/build.py --only "$DAGGER_ONLY")
  else
    mkdir -p "$SCRIPT_DIR/build"
    if [ "$REBUILD" = "1" ] || [ ! -f "$SCRIPT_DIR/cowabunga-ui-bin" ] || \
       printf '%s\n' "${NEEDED_DAGGER[@]}" | grep -qx ui; then
      (cd "$REPO_ROOT/rust" && cargo build -p cowabunga-ui -p cowabunga-repeater --release)
      cp "$REPO_ROOT/rust/target/release/cowabunga-ui" "$SCRIPT_DIR/cowabunga-ui-bin"
      cp "$REPO_ROOT/rust/target/release/cowabunga-repeater" "$SCRIPT_DIR/rust-repeater-bin"
    fi
    echo ">>> Running parallel podman builds"
    PIDS=()
    SHORTS=()
    for entry in "${NEEDED_PODMAN[@]}"; do
      tag="${entry%%|*}"
      dockerfile="${entry#*|}"
      short="${tag##*/}"
      short="${short%%:*}"
      context="$REPO_ROOT"
      if [ "$short" = "cowabunga-ui" ] || [ "$short" = "rust-repeater" ]; then
        context="$SCRIPT_DIR"
      fi
      echo "    podman build $tag (log: $SCRIPT_DIR/build/podman-$short.log)"
      podman build --security-opt label=disable -f "$dockerfile" -t "$tag" "$context" \
        >"$SCRIPT_DIR/build/podman-$short.log" 2>&1 &
      PIDS+=("$!")
      SHORTS+=("$short")
    done
    FAILED=0
    for i in "${!PIDS[@]}"; do
      if ! wait "${PIDS[$i]}"; then
        echo "Build failed for ${SHORTS[$i]}:" >&2
        tail -n 40 "$SCRIPT_DIR/build/podman-${SHORTS[$i]}.log" >&2 || true
        FAILED=1
      fi
    done
    if [ "$FAILED" != "0" ]; then
      exit 1
    fi
  fi
fi

if ! podman image exists "localhost/cowabungaai/turso:podman"; then
  podman tag "$TURSO_IMAGE" localhost/cowabungaai/turso:podman
fi

podman network inspect "$NETWORK" >/dev/null 2>&1 || podman network create "$NETWORK" >/dev/null
mkdir -p "$DATA_DIR/turso"

start_gpu_container() {
  local name="$1"
  shift
  podman rm -f "$name" >/dev/null 2>&1 || true
  podman run -d --name "$name" --pull=never --restart=on-failure:5 \
    --network "$NETWORK" --network-alias "${name#cowabungaai-}" \
    --device nvidia.com/gpu=all --security-opt label=disable \
    "$@" >/dev/null
}

echo ">>> Starting turso (sqld)"
start_gpu_container cowabungaai-turso \
  -p 127.0.0.1:18082:8080 \
  -e SQLD_DB_PATH=/data -e SQLD_HTTP_LISTEN_ADDR=0.0.0.0:8080 \
  -v "$DATA_DIR/turso:/data" \
  localhost/cowabungaai/turso:podman

echo ">>> Waiting for turso HTTP pipeline"
for i in $(seq 1 120); do
  if python3 - <<'PY' >/dev/null 2>&1
import json, urllib.request
req = urllib.request.Request(
    "http://127.0.0.1:18082/v2/pipeline",
    data=json.dumps({"requests": [{"type": "execute", "stmt": {"sql": "SELECT 1"}}]}).encode(),
    headers={"Content-Type": "application/json"},
)
with urllib.request.urlopen(req, timeout=3) as r:
    body = json.load(r)
assert body["results"][0]["type"] == "ok", body
PY
  then
    break
  fi
  if [ "$i" = "120" ]; then
    echo "turso did not become ready" >&2
    podman logs --tail 40 cowabungaai-turso >&2
    exit 1
  fi
  sleep 1
done

echo ">>> Applying Turso schema and bootstrap API key"
python3 - "$SCRIPT_DIR/turso/init.sql" "$API_KEY" <<'PY'
import hashlib, json, sys, time, urllib.request

sql_text = open(sys.argv[1]).read()
api_key = sys.argv[2]
parts = api_key.split("_")
unique, checksum = parts[1], parts[2]

stmts = [s.strip() for s in sql_text.split(";") if s.strip()]
now = int(time.time())
stmts.append(
    "INSERT INTO api_keys (id, user_id, api_key, key_hash, name, created_at, expires_at, is_active, checksum) "
    f"VALUES ('seed-podman-key', 'andrew', '{unique}', '{hashlib.sha256(unique.encode()).hexdigest()}', "
    f"'podman-bootstrap', {now}, {now + 90*86400}, 1, '{checksum}') "
    "ON CONFLICT(id) DO UPDATE SET api_key=excluded.api_key, checksum=excluded.checksum, expires_at=excluded.expires_at"
)

for start in range(0, len(stmts), 25):
    chunk = stmts[start:start + 25]
    payload = {"requests": [{"type": "execute", "stmt": {"sql": s}} for s in chunk]}
    req = urllib.request.Request(
        "http://127.0.0.1:18082/v2/pipeline",
        data=json.dumps(payload).encode(),
        headers={"Content-Type": "application/json"},
    )
    with urllib.request.urlopen(req, timeout=30) as r:
        body = json.load(r)
    for idx, res in enumerate(body.get("results", [])):
        if res.get("type") == "error":
            raise SystemExit(f"SQL failed: {chunk[idx]}\n{res}")
print(f"Applied {len(stmts)} SQL statements")
PY

echo ">>> Starting model backend nodes"
start_gpu_container cowabungaai-llama-cpp \
  -p 127.0.0.1:50061:50051 \
  -e COWABUNGA_N_GPU_LAYERS=-1 \
  -e COWABUNGA_LLAMA_VERBOSE=false \
  -e COWABUNGA_LLAMA_WARMUP=true \
  -e COWABUNGA_N_BATCH=128 \
  -e COWABUNGA_N_UBATCH=128 \
  -e COWABUNGA_FLASH_ATTN=true \
  -e COWABUNGA_DEFAULT_TOP_K=50 \
  -e COWABUNGA_DEFAULT_TOP_P=1.0 \
  -e COWABUNGA_DEFAULT_REPEAT_PENALTY=1.1 \
  -e OMP_NUM_THREADS=4 \
  -v "$SCRIPT_DIR/models/lfm3/model.gguf:/data/.model/model.gguf:ro" \
  localhost/cowabungaai/llama-cpp-gpu:podman

start_gpu_container cowabungaai-embeddings \
  -p 127.0.0.1:50062:50051 \
  -e COWABUNGA_N_GPU_LAYERS=-1 \
  -v "$SCRIPT_DIR/models/lfm-embed:/data/.model:ro" \
  localhost/cowabungaai/embeddings-gpu:podman

start_gpu_container cowabungaai-repeater \
  -p 127.0.0.1:50063:50051 \
  localhost/cowabungaai/repeater:podman

start_gpu_container cowabungaai-rust-repeater \
  -p 127.0.0.1:50064:50051 \
  localhost/cowabungaai/rust-repeater:podman

echo ">>> Starting api"
start_gpu_container cowabungaai-api \
  -p 127.0.0.1:18080:8080 \
  -e TURSO_URL=http://turso:8080 \
  -e COWABUNGA_CONFIG_PATH=/config \
  -e "COWABUNGA_CONFIG_FILENAME=*.yaml" \
  -e DEFAULT_EMBEDDINGS_MODEL=text-embeddings \
  -e DEV=true \
  -e COWABUNGA_LOG_LEVEL=INFO \
  -v "$SCRIPT_DIR/config:/config:ro" \
  localhost/cowabungaai/api:podman

for i in $(seq 1 90); do
  if curl -fsS -m 3 http://127.0.0.1:18080/healthz >/dev/null 2>&1; then
    break
  fi
  if [ "$i" = "90" ]; then
    echo "api did not become ready" >&2
    podman logs --tail 60 cowabungaai-api >&2
    exit 1
  fi
  sleep 2
done

UI_SECRET_ARGS=(-e "COWABUNGA_API_KEY=$API_KEY")
if [ "$TPM_SECRETS" = "1" ]; then
  RUNTIME_BASE="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
  if [ ! -d "$RUNTIME_BASE" ] || [ ! -w "$RUNTIME_BASE" ]; then
    RUNTIME_BASE="/dev/shm"
  fi
  TMPFS_SECRETS_DIR="$RUNTIME_BASE/cowabungaai-secrets"
  mkdir -p "$TMPFS_SECRETS_DIR"
  chmod 0700 "$TMPFS_SECRETS_DIR"
  printf '%s' "$API_KEY" > "$TMPFS_SECRETS_DIR/api_key"
  chmod 0644 "$TMPFS_SECRETS_DIR/api_key"
  UI_SECRET_ARGS=(-v "$TMPFS_SECRETS_DIR/api_key:/run/secrets/api_key:ro")
fi

echo ">>> Starting ui (Rust Leptos cowabunga-ui)"
start_gpu_container cowabungaai-ui \
  -p 127.0.0.1:13000:3000 \
  -e COWABUNGA_API_BASE_URL=http://api:8080 \
  -e TURSO_URL=http://turso:8080 \
  "${UI_SECRET_ARGS[@]}" \
  -e DEFAULT_MODEL=lfm3 \
  -e PUBLIC_API_DOCS_BASE=http://127.0.0.1:18080 \
  -e LEPTOS_SITE_ADDR=0.0.0.0:3000 \
  -e LEPTOS_OUTPUT_NAME=cowabunga-ui \
  localhost/cowabungaai/cowabunga-ui:podman

for i in $(seq 1 60); do
  if curl -fsS -m 3 http://127.0.0.1:13000/healthz >/dev/null 2>&1; then
    break
  fi
  if [ "$i" = "60" ]; then
    echo "ui did not become ready" >&2
    podman logs --tail 40 cowabungaai-ui >&2
    exit 1
  fi
  sleep 2
done

echo "CowabungaAI Podman stack is up."
echo "  UI:   http://127.0.0.1:13000"
echo "  API:  http://127.0.0.1:18080/docs"
echo "  DB:   http://127.0.0.1:18082"
if [ "$TPM_SECRETS" = "1" ]; then
  echo "  Secrets sealed with TPM 2.0 in $SECRETS_DIR"
else
  echo "  Credentials stored in $ENV_FILE"
fi
