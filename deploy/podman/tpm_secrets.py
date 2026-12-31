#!/usr/bin/env python3
"""TPM 2.0-backed secret store for CowabungaAI's rootless Podman deployment.

Uses tpm2-tools to seal data objects under the TPM's Storage Root Key (owner
hierarchy). Only sealed TPM blobs (<KEY>.pub, <KEY>.priv) and non-secret policy
metadata (<KEY>.json) are stored on disk. Default TCTI is device:/dev/tpmrm0
(kernel TPM resource manager, which isolates and frees per-process handles).
COWABUNGA_TPM_TCTI can override the TCTI (used by tests with a TPM2 emulator).
"""

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
DEFAULT_SECRETS_DIR = HERE / "secrets"
DEFAULT_ENV_FILE = HERE / ".env"
DEFAULT_TCTI = "device:/dev/tpmrm0"
DEFAULT_SECRET_KEYS = (
    "API_KEY",
    "TURSO_AUTH_TOKEN",
    "LOCAL_AUTH_USER",
    "LOCAL_AUTH_PASSWORD",
)

KEY_RE = re.compile(r"^[A-Z][A-Z0-9_]{0,63}$")
PCRS_RE = re.compile(r"^[0-9]+(,[0-9]+)*$")


class TpmSecretError(RuntimeError):
    pass


def secrets_dir() -> Path:
    return Path(os.environ.get("COWABUNGA_SECRETS_DIR", str(DEFAULT_SECRETS_DIR)))


def tcti() -> str:
    return os.environ.get("COWABUNGA_TPM_TCTI", DEFAULT_TCTI)


def validate_key(key: str) -> str:
    if not KEY_RE.match(key):
        raise TpmSecretError(
            f"Invalid secret name {key!r}: expected uppercase [A-Z][A-Z0-9_]{{0,63}}"
        )
    return key


def validate_pcrs(pcrs: str | None) -> str | None:
    if pcrs is None or pcrs.strip() == "" or pcrs.strip().lower() == "none":
        return None
    pcrs = pcrs.strip()
    if pcrs.startswith("sha256:"):
        pcrs = pcrs[len("sha256:"):]
    if not PCRS_RE.match(pcrs):
        raise TpmSecretError(
            f"Invalid TPM PCR specification {pcrs!r}: expected comma-separated PCR numbers, e.g. 7 or 0,7"
        )
    return pcrs


def pcr_bank_spec(pcrs: str) -> str:
    return f"sha256:{pcrs}"


def _check_tool(name: str) -> str:
    path = shutil.which(name)
    if not path:
        raise TpmSecretError(f"{name} not found on PATH (install tpm2-tools)")
    return path


def tpm_status() -> tuple[bool, str]:
    try:
        _check_tool("tpm2_getrandom")
    except TpmSecretError as exc:
        return False, str(exc)
    proc = subprocess.run(
        ["tpm2_getrandom", "8", "--hex", "-T", tcti()],
        capture_output=True,
        text=True,
        timeout=20,
    )
    detail = f"TCTI={tcti()}"
    if proc.returncode != 0:
        err = proc.stderr.decode(errors="replace").strip() if isinstance(proc.stderr, bytes) else proc.stderr.strip()
        return False, f"{detail} failed: {err.splitlines()[-1] if err else 'tpm2_getrandom failed'}"
    return True, detail


def _run_tpm(args: list[str]) -> bytes:
    proc = subprocess.run(
        args + ["-T", tcti()], capture_output=True, timeout=60
    )
    if proc.returncode != 0:
        err = proc.stderr.decode(errors="replace").strip().splitlines()
        raise TpmSecretError(f"{Path(args[0]).name} failed: {err[-1] if err else proc.returncode}")
    return proc.stdout


def _handle_set(cap: str) -> set[str]:
    try:
        out = _run_tpm(["tpm2_getcap", cap]).decode(errors="replace")
    except Exception:
        return set()
    return set(re.findall(r"0x[0-9a-fA-F]+", out))


def _snapshot_handles() -> tuple[set[str], set[str]]:
    return _handle_set("handles-transient"), _handle_set("handles-loaded-session")


def _cleanup_new_handles(before: tuple[set[str], set[str]]) -> None:
    now_t = _handle_set("handles-transient") - before[0]
    now_s = _handle_set("handles-loaded-session") - before[1]
    for handle in sorted(now_t | now_s):
        subprocess.run(
            ["tpm2_flushcontext", handle, "-T", tcti()],
            capture_output=True,
            timeout=20,
        )


def _meta_path(sdir: Path, key: str) -> Path:
    return sdir / f"{key}.json"


def _atomic_write(path: Path, data: bytes, mode: int = 0o600) -> None:
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    os.chmod(path.parent, 0o700)
    fd, tmp = tempfile.mkstemp(dir=path.parent, prefix=f".{path.name}.")
    try:
        with os.fdopen(fd, "wb") as fh:
            fh.write(data)
        os.chmod(tmp, mode)
        os.replace(tmp, path)
    finally:
        if os.path.exists(tmp):
            os.unlink(tmp)


def seal(key: str, value: str | bytes, pcrs: str | None = None) -> Path:
    key = validate_key(key)
    if isinstance(value, str):
        value = value.encode("utf-8")
    if not value:
        raise TpmSecretError(f"Refusing to seal empty value for {key}")

    sdir = secrets_dir()
    meta_file = _meta_path(sdir, key)
    if pcrs is None and meta_file.exists():
        pcrs = json.loads(meta_file.read_text()).get("pcrs")
    pcrs = validate_pcrs(pcrs)

    before = _snapshot_handles()
    try:
        with tempfile.TemporaryDirectory(prefix=".tpm-work.") as work:
            work_path = Path(work)
            os.chmod(work, 0o700)
            p_ctx = work_path / "primary.ctx"
            in_file = work_path / "plaintext"
            pub = work_path / "key.pub"
            priv = work_path / "key.priv"

            _run_tpm(["tpm2_createprimary", "-C", "o", "-c", str(p_ctx), "-R"])
            in_file.write_bytes(value)
            try:
                create_args = [
                    "tpm2_create", "-C", str(p_ctx), "-g", "sha256",
                    "-u", str(pub), "-r", str(priv), "-i", str(in_file),
                    "-R",
                ]
                if pcrs:
                    pol_file = work_path / "policy.bin"
                    _run_tpm([
                        "tpm2_createpolicy", "--policy-pcr", "-l",
                        pcr_bank_spec(pcrs), "-L", str(pol_file),
                    ])
                    create_args += ["-L", str(pol_file)]
                _run_tpm(create_args)
            finally:
                if in_file.exists():
                    in_file.unlink()

            pub_bytes = pub.read_bytes()
            priv_bytes = priv.read_bytes()
            meta_bytes = (json.dumps({"pcrs": pcrs}) + "\n").encode()

            _atomic_write(sdir / f"{key}.pub", pub_bytes)
            _atomic_write(sdir / f"{key}.priv", priv_bytes)
            _atomic_write(meta_file, meta_bytes)
    finally:
        _cleanup_new_handles(before)

    return sdir / f"{key}.priv"


def unseal(key: str) -> bytes:
    key = validate_key(key)
    sdir = secrets_dir()
    pub = sdir / f"{key}.pub"
    priv = sdir / f"{key}.priv"
    meta_file = _meta_path(sdir, key)
    if not pub.exists() or not priv.exists():
        raise TpmSecretError(f"No sealed secret found for {key} in {sdir}")

    pcrs = None
    if meta_file.exists():
        pcrs = validate_pcrs(json.loads(meta_file.read_text()).get("pcrs"))

    before = _snapshot_handles()
    try:
        with tempfile.TemporaryDirectory(prefix=".tpm-work.") as work:
            work_path = Path(work)
            os.chmod(work, 0o700)
            p_ctx = work_path / "primary.ctx"
            k_ctx = work_path / "key.ctx"

            _run_tpm(["tpm2_createprimary", "-C", "o", "-c", str(p_ctx), "-R"])
            _run_tpm([
                "tpm2_load", "-C", str(p_ctx), "-u", str(pub), "-r", str(priv),
                "-c", str(k_ctx), "-R",
            ])

            unseal_args = ["tpm2_unseal", "-c", str(k_ctx)]
            if pcrs:
                sess_ctx = work_path / "session.ctx"
                _run_tpm(["tpm2_startauthsession", "--policy-session", "-S", str(sess_ctx)])
                _run_tpm([
                    "tpm2_policypcr", "-l", pcr_bank_spec(pcrs), "-S", str(sess_ctx),
                ])
                unseal_args += ["-p", f"session:{sess_ctx}"]
            return _run_tpm(unseal_args)
    finally:
        _cleanup_new_handles(before)


def sealed_keys() -> list[str]:
    sdir = secrets_dir()
    if not sdir.exists():
        return []
    return sorted(p.stem for p in sdir.glob("*.pub"))


def has_sealed(key: str) -> bool:
    try:
        key = validate_key(key)
    except TpmSecretError:
        return False
    return (secrets_dir() / f"{key}.pub").exists() and (secrets_dir() / f"{key}.priv").exists()


def read_env_lines(env_file: Path) -> list[str]:
    if not env_file.exists():
        return []
    return env_file.read_text().splitlines()


def parse_env(env_file: Path) -> dict[str, str]:
    env: dict[str, str] = {}
    for line in read_env_lines(env_file):
        stripped = line.strip()
        if not stripped or stripped.startswith("#") or "=" not in stripped:
            continue
        k, v = stripped.split("=", 1)
        env[k.strip()] = v.strip().strip('"').strip("'")
    return env


def import_env(
    env_file: Path,
    remove_from_env: bool = True,
    pcrs: str | None = None,
    keys: tuple[str, ...] = DEFAULT_SECRET_KEYS,
) -> list[str]:
    values = parse_env(env_file)
    sealed: list[str] = []
    for key in keys:
        validate_key(key)
        value = values.get(key, "")
        if value:
            seal(key, value, pcrs=pcrs)
            sealed.append(key)

    if remove_from_env and sealed:
        kept: list[str] = []
        for line in read_env_lines(env_file):
            stripped = line.strip()
            if "=" in stripped and not stripped.startswith("#"):
                k = stripped.split("=", 1)[0].strip()
                if k in sealed:
                    continue
            kept.append(line)
        has_assignments = any(
            line.strip() and not line.strip().startswith("#") and "=" in line
            for line in kept
        )
        if not has_assignments:
            kept = [
                "# Secrets sealed with host TPM 2.0 in secrets/ (tpm_secrets.py)."
            ]
        env_file.write_text("\n".join(kept).rstrip("\n") + "\n")
        os.chmod(env_file, 0o600)

    return sealed


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="cmd", required=True)

    sub.add_parser("status", help="Check TPM 2.0 device and sealing availability")
    sub.add_parser("list", help="List sealed secret names")

    p_set = sub.add_parser("set", help="Seal a secret value (from stdin by default)")
    p_set.add_argument("key")
    p_set.add_argument("--value", help="Value literal (prefer stdin to avoid shell history)")
    p_set.add_argument("--pcrs", default=os.environ.get("COWABUNGA_TPM_PCRS"))

    p_get = sub.add_parser("get", help="Unseal a secret to stdout (no trailing newline)")
    p_get.add_argument("key")

    p_del = sub.add_parser("delete", help="Delete a sealed secret")
    p_del.add_argument("key")

    p_imp = sub.add_parser("import-env", help="Seal secrets from .env and strip plaintext")
    p_imp.add_argument("--env-file", type=Path, default=DEFAULT_ENV_FILE)
    p_imp.add_argument("--keep-env", action="store_true", help="Do not strip plaintext from .env")
    p_imp.add_argument("--pcrs", default=os.environ.get("COWABUNGA_TPM_PCRS"))
    p_imp.add_argument("--key", action="append", dest="keys", help="Extra KEY in .env to seal")

    args = parser.parse_args(argv)
    try:
        if args.cmd == "status":
            ok, detail = tpm_status()
            print(f"TPM2 available: {'yes' if ok else 'no'} ({detail})")
            if not ok and tcti() == DEFAULT_TCTI:
                print(
                    "Hint: grant user TPM access once with: sudo deploy/podman/setup-tpm-access.sh",
                    file=sys.stderr,
                )
            return 0 if ok else 1

        if args.cmd == "list":
            for name in sealed_keys():
                meta_file = _meta_path(secrets_dir(), name)
                pcrs = json.loads(meta_file.read_text()).get("pcrs") if meta_file.exists() else None
                suffix = f" (pcrs={pcrs})" if pcrs else ""
                print(f"{name}{suffix}")
            return 0

        if args.cmd == "set":
            value = args.value if args.value is not None else sys.stdin.buffer.read().decode()
            path = seal(args.key, value, pcrs=args.pcrs)
            print(f"Sealed {args.key} -> {path}")
            return 0

        if args.cmd == "get":
            sys.stdout.buffer.write(unseal(args.key))
            sys.stdout.buffer.flush()
            return 0

        if args.cmd == "delete":
            key = validate_key(args.key)
            for path in (secrets_dir() / f"{key}.pub", secrets_dir() / f"{key}.priv", _meta_path(secrets_dir(), key)):
                if path.exists():
                    path.unlink()
            return 0

        if args.cmd == "import-env":
            keys = tuple(dict.fromkeys(list(DEFAULT_SECRET_KEYS) + (args.keys or [])))
            sealed = import_env(
                args.env_file,
                remove_from_env=not args.keep_env,
                pcrs=args.pcrs,
                keys=keys,
            )
            print("Sealed: " + (", ".join(sealed) if sealed else "(none)"))
            return 0
    except TpmSecretError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
