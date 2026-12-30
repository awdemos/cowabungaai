#!/usr/bin/env bash
# One-time root setup granting an unprivileged user access to the host TPM 2.0
# resource manager (/dev/tpmrm0) so tpm_secrets.py and up.sh can seal/unseal
# CowabungaAI secrets without polkit prompts or interactive passwords.
set -euo pipefail

if [ "$(id -u)" -ne 0 ]; then
  echo "Run this script with sudo: sudo $0 [username]" >&2
  exit 1
fi

TARGET_USER="${1:-${SUDO_USER:-}}"
if [ -z "$TARGET_USER" ] || [ "$TARGET_USER" = "root" ] || ! id "$TARGET_USER" >/dev/null 2>&1; then
  echo "Usage: sudo $0 <non-root-username>" >&2
  exit 2
fi

if [ ! -c /dev/tpmrm0 ]; then
  echo "No TPM 2.0 resource manager device /dev/tpmrm0 on this host." >&2
  exit 1
fi

SETFACL="$(command -v setfacl || echo /usr/bin/setfacl)"
RULE_FILE="/etc/udev/rules.d/60-cowabungaai-tpm.rules"

usermod -aG tss "$TARGET_USER"

cat > "$RULE_FILE" <<EOF
# Allow $TARGET_USER to use the TPM 2.0 resource manager for CowabungaAI secrets.
SUBSYSTEM=="tpmrm", ACTION=="add|change", RUN+="$SETFACL -m u:$TARGET_USER:rw /dev/%k"
EOF
chmod 0644 "$RULE_FILE"

udevadm control --reload-rules || true
"$SETFACL" -m "u:$TARGET_USER:rw" /dev/tpmrm0

# Verify as the target user using only group/ACL permissions (no root privileges).
if command -v runuser >/dev/null 2>&1; then
  runuser -u "$TARGET_USER" -- /usr/bin/tpm2_getrandom 8 --hex -T device:/dev/tpmrm0 >/dev/null
fi

echo "TPM 2.0 access configured for $TARGET_USER (persistent via $RULE_FILE)."
