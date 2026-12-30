#!/usr/bin/env python3
"""Dagger-only CI gate for CowabungaAI. No GitHub Actions.

Runs clippy, unit tests, and Chainguard runtime smoke imports in parallel
containers with isolated target cache volumes so cargo locks never serialize them.
With --tpm2 (or Makefile TPM2=1), also runs the TPM 2.0 secret-store unit tests
against a swtpm TPM 2.0 emulator (no host TPM device or hardware access needed).
--tpm2-only runs just that TPM2 gate.

Usage (from repo root):
  PYTHONPATH= .venv/bin/python ci/dagger/ci.py [--tpm2 | --tpm2-only]
"""

import argparse
import asyncio
import sys
import time

import dagger

from common import (
    RUST_IMAGE,
    ensure_podman_docker_host,
    host_src,
    run_logged,
)
from images import api_image, repeater_image


async def rust_gate(conn, src, name: str, cache_name: str, target_dir: str, cmd: str):
    t0 = time.monotonic()
    c = (
        conn.container()
        .from_(RUST_IMAGE)
        .with_user("root")
        .with_env_variable("CARGO_HOME", "/usr/local/cargo")
        .with_env_variable("CARGO_TARGET_DIR", target_dir)
        .with_env_variable("CARGO_BUILD_JOBS", "4")
        .with_mounted_cache("/usr/local/cargo/registry", conn.cache_volume("cb-cargo-registry"))
        .with_mounted_cache("/usr/local/cargo/git", conn.cache_volume("cb-cargo-git"))
        .with_mounted_cache(target_dir, conn.cache_volume(cache_name))
        .with_directory("/src/rust", src.directory("rust"))
        .with_workdir("/src/rust")
        .with_exec([
            "bash", "-c",
            "apk update -q >/dev/null && apk add --no-cache protoc protobuf-dev >/dev/null",
        ])
        .with_exec([
            "bash", "-c",
            f"({cmd}) > /tmp/gate.log 2>&1; rc=$?; tail -n 40 /tmp/gate.log; echo __GATE_RC=$rc",
        ])
    )
    out = await c.stdout()
    lines = out.splitlines()
    rc = 1
    for i in range(len(lines) - 1, -1, -1):
        if lines[i].startswith("__GATE_RC="):
            rc = int(lines[i].split("=", 1)[1].strip())
            del lines[i]
            break
    dt = time.monotonic() - t0
    ok = rc == 0
    print(f"{'[PASS]' if ok else '[FAIL]'} {name} ({dt:.1f}s, exit {rc})", flush=True)
    if not ok:
        print("\n".join(lines[-30:]), flush=True)
    return ok


async def runtime_import_gate(conn, src, name: str, factory, check_cmd: list[str]):
    t0 = time.monotonic()
    try:
        img = await factory()
        ran = img.with_exec(check_cmd)
        out = (await ran.stdout()).strip()
        dt = time.monotonic() - t0
        print(f"[PASS] {name} ({dt:.1f}s): {out.splitlines()[-1] if out else 'ok'}", flush=True)
        return True
    except Exception as e:
        dt = time.monotonic() - t0
        print(f"[FAIL] {name} ({dt:.1f}s): {str(e)[-1200:]}", flush=True)
        return False


FEDORA_TEST_IMAGE = "docker.io/library/fedora:43"


async def tpm2_secret_gate(conn, src) -> bool:
    """Run deploy/podman/test_tpm_secrets.py against swtpm inside a container.

    Uses a test-only Fedora image because Chainguard Wolfi's public repo packages
    tpm2-tss libraries but not tpm2-tools or swtpm. Production images stay on
    Chainguard bases. Only the two test scripts are mounted into the container.
    """
    t0 = time.monotonic()
    name = "TPM2 secret store (swtpm emulator)"
    cont = (
        conn.container()
        .from_(FEDORA_TEST_IMAGE)
        .without_entrypoint()
        .with_user("root")
        .with_env_variable("PYTHONDONTWRITEBYTECODE", "1")
        .with_file("/opt/tpm-tests/tpm_secrets.py", src.file("deploy/podman/tpm_secrets.py"))
        .with_file("/opt/tpm-tests/test_tpm_secrets.py", src.file("deploy/podman/test_tpm_secrets.py"))
    )
    try:
        ran = await run_logged(
            cont,
            "dnf install -y -q tpm2-tools swtpm python3 >/tmp/dnf.log 2>&1 || { tail -40 /tmp/dnf.log; exit 1; } "
            "&& python3 /opt/tpm-tests/test_tpm_secrets.py -v",
            log_path="/tmp/tpm2-test.log",
            tail=40,
        )
        out = (await ran.stdout()).strip()
        dt = time.monotonic() - t0
        lines = [l for l in out.splitlines() if l.strip() and not l.startswith("__CB_RC=")]
        summary = lines[-1] if lines else "ok"
        print(f"[PASS] {name} ({dt:.1f}s): {summary}", flush=True)
        return True
    except Exception as e:
        dt = time.monotonic() - t0
        print(f"[FAIL] {name} ({dt:.1f}s): {str(e)[-1500:]}", flush=True)
        return False


async def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--tpm2", action="store_true", help="Also run the TPM2 secret-store gate")
    group.add_argument("--tpm2-only", action="store_true", help="Run only the TPM2 secret-store gate")
    args = parser.parse_args()

    ensure_podman_docker_host()
    t_start = time.monotonic()
    async with dagger.Connection(dagger.Config()) as conn:
        src = host_src(conn)
        if args.tpm2_only:
            results = [await tpm2_secret_gate(conn, src)]
        else:
            tasks = [
                rust_gate(
                    conn, src, "cargo clippy (workspace)",
                    "cb-ci-clippy-target", "/target-clippy",
                    "cargo clippy --workspace --all-targets --no-deps -- -D warnings",
                ),
                rust_gate(
                    conn, src, "cargo test -p cowabunga-ui",
                    "cb-ci-test-target", "/target-test",
                    "cargo test -p cowabunga-ui",
                ),
                runtime_import_gate(
                    conn, src, "Chainguard FastAPI runtime import",
                    lambda: api_image(conn, src),
                    ["/opt/venv/bin/python", "-c", "import cowabunga_api.main; print('API runtime import OK')"],
                ),
                runtime_import_gate(
                    conn, src, "Chainguard repeater runtime import",
                    lambda: repeater_image(conn, src),
                    ["/opt/venv/bin/python", "-c", "import cowabunga_sdk, sys; sys.path.insert(0, '/app'); import main; print('repeater runtime import OK')"],
                ),
            ]
            if args.tpm2:
                tasks.append(tpm2_secret_gate(conn, src))
            results = await asyncio.gather(*tasks)
    dt = time.monotonic() - t_start
    label = "DAGGER CI (TPM2-only)" if args.tpm2_only else "DAGGER CI"
    print(f"\n{label} {'PASS' if all(results) else 'FAIL'} ({dt:.1f}s wall)", flush=True)
    return 0 if all(results) else 1


if __name__ == "__main__":
    sys.exit(asyncio.run(main()))
