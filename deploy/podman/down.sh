#!/usr/bin/env bash
set -euo pipefail

for c in cowabungaai-ui cowabungaai-api cowabungaai-llama-cpp cowabungaai-embeddings \
         cowabungaai-repeater cowabungaai-rust-repeater cowabungaai-turso; do
  podman rm -f "$c" >/dev/null 2>&1 || true
done

if [ "${1:-}" = "--remove-network" ]; then
  podman network rm cowabungaai-net >/dev/null 2>&1 || true
fi

echo "CowabungaAI Podman containers stopped and removed. Data volume preserved."
