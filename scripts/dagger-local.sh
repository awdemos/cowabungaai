#!/usr/bin/env bash
# Manage a local Dagger engine reached over a host unix socket.
# Avoids rootless Podman docker exec stdio tunnel hangs and container DNS issues.
#
# Usage:
#   scripts/dagger-local.sh                 # ensure engine, print export lines
#   eval "$(scripts/dagger-local.sh)"       # export into current shell
#   scripts/dagger-local.sh call ci         # run dagger CLI args with env set
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

RUNTIME="${COWABUNGA_DAGGER_RUNTIME:-}"
if [[ -z $RUNTIME ]]; then
	if command -v podman >/dev/null 2>&1; then
		RUNTIME=podman
	else
		RUNTIME=docker
	fi
fi

ENGINE_VERSION="$(python3 -c 'import json; print(json.load(open("dagger.json"))["engineVersion"])')"
ENGINE_NAME="${COWABUNGA_DAGGER_ENGINE_NAME:-cowabunga-dagger-engine}"
STATE_VOLUME="${COWABUNGA_DAGGER_STATE_VOLUME:-cowabunga-dagger-state}"
SOCK_DIR="${COWABUNGA_DAGGER_SOCK_DIR:-/tmp/cowabunga-dagger-$(id -u)}"
ENGINE_IMG="registry.dagger.io/engine:${ENGINE_VERSION}"

mkdir -p "$SOCK_DIR"

if ! "$RUNTIME" ps --format '{{.Names}}' | grep -Fx "$ENGINE_NAME" >/dev/null; then
	if "$RUNTIME" ps -a --format '{{.Names}}' | grep -Fx "$ENGINE_NAME" >/dev/null; then
		"$RUNTIME" rm -f "$ENGINE_NAME" >/dev/null
	fi
	"$RUNTIME" run -d --name "$ENGINE_NAME" \
		--label ai.cowabungaai.dagger=1 \
		--privileged \
		-e DAGGER_NO_CLOUD=1 \
		-e DAGGER_CLOUD_TOKEN= \
		-v "$SOCK_DIR:/run/dagger" \
		-v "$STATE_VOLUME:/var/lib/dagger" \
		"$ENGINE_IMG" >/dev/null
fi

for _ in $(seq 1 60); do
	[[ -S "$SOCK_DIR/engine.sock" ]] && break
	sleep 1
done
if [[ ! -S "$SOCK_DIR/engine.sock" ]]; then
	echo "engine socket did not appear at $SOCK_DIR/engine.sock" >&2
	exit 1
fi

# Replace Dagger's link-local dnsmasq upstreams with reachable resolvers.
DNS_SERVERS="$({
	if command -v resolvectl >/dev/null 2>&1; then
		resolvectl dns 2>/dev/null || true
	fi
	echo "1.1.1.1 8.8.8.8"
} | tr ' ' '\n' | grep -E '^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$' | grep -vE '^(127\.|10\.|169\.254\.)' | awk '!seen[$0]++' | head -4 | awk '{printf "nameserver %s\\n", $1}')"

"$RUNTIME" exec "$ENGINE_NAME" sh -c "printf '$DNS_SERVERS' > /etc/dnsmasq-resolv.conf"

export _EXPERIMENTAL_DAGGER_RUNNER_HOST="unix://${SOCK_DIR}/engine.sock"
export DAGGER_NO_CLOUD=1
export DAGGER_NO_NAG=1
unset DAGGER_CLOUD_TOKEN

if [[ $# -gt 0 ]]; then
	exec dagger "$@"
fi

echo "export _EXPERIMENTAL_DAGGER_RUNNER_HOST=$_EXPERIMENTAL_DAGGER_RUNNER_HOST"
echo "export DAGGER_NO_CLOUD=1"
echo "export DAGGER_NO_NAG=1"
