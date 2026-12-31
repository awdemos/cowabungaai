"""Image assembly functions shared by build.py and ci.py (Chainguard bases only)."""

import asyncio
from pathlib import Path

from common import (
    STATIC_RUNTIME_IMAGE,
    py_builder_base,
    py_runtime_container,
    run_logged,
    rust_builder_base,
)


def rust_bin_image(conn, bins_dir, bin_name: str, port: int, env: dict[str, str]):
    c = (
        conn.container()
        .from_(STATIC_RUNTIME_IMAGE)
        .without_entrypoint()
        .with_user("root")
        .with_file(f"/usr/local/bin/{bin_name}", bins_dir.file(bin_name), permissions=0o755)
        .with_user("65532:65532")
        .with_exposed_port(port)
        .with_entrypoint([f"/usr/local/bin/{bin_name}"])
    )
    for k, v in env.items():
        c = c.with_env_variable(k, v)
    return c


async def build_rust_bins_dir(conn, src, jobs: int):
    base = rust_builder_base(conn, src, jobs=jobs)
    built = await run_logged(
        base,
        "cargo build --release -p cowabunga-api -p cowabunga-ui -p cowabunga-repeater --bins && "
        "mkdir -p /out && "
        "cp /target/release/cowabunga-ui /target/release/cowabunga-repeater "
        "/target/release/cowabunga-api /target/release/migrate /out/ && "
        "chmod 0755 /out/cowabunga-* /out/migrate",
        log_path="/tmp/rust-build.log",
        tail=60,
    )
    return built.directory("/out")


async def sdk_venv_builder(conn, src):
    base = py_builder_base(conn)
    sdk_src = src.directory("legacy/cowabunga_sdk")
    return await run_logged(
        base.with_directory("/deps/cowabunga_sdk", sdk_src).with_workdir("/deps"),
        "uv pip install --python /opt/venv/bin/python /deps/cowabunga_sdk",
        log_path="/tmp/sdk-venv.log",
    )


async def api_image(conn, src):
    sdk_venv = await sdk_venv_builder(conn, src)
    api_src = src.directory("legacy/cowabunga_api")
    api_builder = await run_logged(
        sdk_venv.with_directory("/deps/cowabunga_api", api_src).with_workdir("/deps"),
        "uv pip install --python /opt/venv/bin/python /deps/cowabunga_api && "
        "/opt/venv/bin/python -c 'import cowabunga_api.main'",
        log_path="/tmp/api-venv.log",
    )
    return py_runtime_container(
        conn, api_builder,
        ["/opt/venv/bin/python", "-m", "uvicorn", "cowabunga_api.main:app",
         "--host", "0.0.0.0", "--port", "8080"],
        user="0:0", port=8080, workdir="/app",
    )


async def repeater_image(conn, src):
    sdk_venv = await sdk_venv_builder(conn, src)
    return (
        py_runtime_container(
            conn, sdk_venv,
            ["/opt/venv/bin/python", "-m", "cowabunga_sdk.cli", "--app-dir=/app", "main:Model"],
            user="65532:65532", port=50051, workdir="/app",
        )
        .with_user("root")
        .with_file("/app/main.py", src.file("packages/repeater/main.py"), permissions=0o644)
        .with_file("/app/config.yaml", src.file("packages/repeater/config.yaml"), permissions=0o644)
        .with_user("65532:65532")
    )


async def podman_image_exists(tag: str) -> bool:
    proc = await asyncio.create_subprocess_exec(
        "podman", "image", "exists", tag,
        stdout=asyncio.subprocess.DEVNULL,
        stderr=asyncio.subprocess.DEVNULL,
    )
    return (await proc.wait()) == 0


async def podman_build(context: str, dockerfile: str, tag: str) -> bool:
    log_dir = Path(context) / "deploy/podman/build"
    log_dir.mkdir(parents=True, exist_ok=True)
    log_name = tag.split("/")[-1].split(":")[0]
    log_path = log_dir / f"gpu-{log_name}.log"
    cmd = [
        "podman", "build", "--security-opt", "label=disable",
        "-f", str(Path(context) / dockerfile),
        "-t", tag, context,
    ]
    with open(log_path, "wb") as log_f:
        proc = await asyncio.create_subprocess_exec(
            *cmd,
            stdout=log_f,
            stderr=asyncio.subprocess.STDOUT,
        )
        rc = await proc.wait()
    return rc == 0
