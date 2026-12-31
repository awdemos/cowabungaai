#!/usr/bin/env bash
set -euo pipefail

for c in cowabungaai-ui cowabungaai-api cowabungaai-llama-cpp cowabungaai-embeddings \
         cowabungaai-repeater cowabungaai-rust-repeater cowabungaai-turso; do
  podman rm -f "$c" >/dev/null 2>&1 || true
done

RUNTIME_BASE="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
for d in "$RUNTIME_BASE/cowabungaai-secrets" "/dev/shm/cowabungaai-secrets"; do
  if [ -d "$d" ] && [ -O "$d" ]; then
    rm -rf "$d"
  fi
done

if [ "${1:-}" = "--remove-network" ]; then
  podman network rm cowabungaai-net >/dev/null 2>&1 || true
fi

echo "CowabungaAI Podman containers stopped and removed. Data volume preserved."
