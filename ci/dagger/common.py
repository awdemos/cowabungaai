"""Shared Chainguard bases, cache volumes, and execution helpers for CowabungaAI Dagger jobs."""

import os
from pathlib import Path

import dagger

ROOT = Path(__file__).resolve().parents[2]

RUST_IMAGE = "cgr.dev/chainguard/rust:latest-dev"
PY_DEV_IMAGE = "cgr.dev/chainguard/python:latest-dev"
PY_RUNTIME_IMAGE = "cgr.dev/chainguard/python:latest"
STATIC_RUNTIME_IMAGE = "cgr.dev/chainguard/glibc-dynamic:latest"
PY_VERSION = "3.11"

EXCLUDES = [
    ".git",
    "rust/target",
    ".venv",
    ".litho",
    ".wrangler",
    ".desloppify",
    ".logs",
    "**/*.tar.zst",
    "**/*.whl",
    "**/*.gguf",
    "website",
    "docs",
    "adr",
    "bundles",
    "node_modules",
    "**/node_modules",
    "deploy/podman/models",
    "deploy/podman/build",
    "deploy/podman/.env",
    "deploy/podman/secrets",
    "deploy/podman/*.bin",
    "deploy/podman/turso",
    "**/__pycache__",
    "**/*.egg-info",
    "packages/*/zarf-*",
    "legacy/*/*.egg-info",
]

API_RUNTIME_APK = "libmagic glib libxml2 libxslt ca-certificates libstdc++ libgomp"


class StepError(RuntimeError):
    pass


def ensure_podman_docker_host() -> None:
    os.environ.setdefault("DAGGER_NO_NAG", "1")
    if "DOCKER_HOST" not in os.environ:
        sock = Path(f"/run/user/{os.getuid()}/podman/podman.sock")
        if sock.exists():
            os.environ["DOCKER_HOST"] = f"unix://{sock}"


def host_src(conn: dagger.Connection) -> dagger.Directory:
    return conn.host().directory(str(ROOT), exclude=EXCLUDES)


async def run_logged(
    cont: dagger.Container,
    cmd: str,
    log_path: str = "/tmp/cb-step.log",
    tail: int = 120,
) -> dagger.Container:
    script = (
        f"( {cmd} ) > {log_path} 2>&1; rc=$?; "
        f"tail -n {tail} {log_path}; echo __CB_RC=$rc"
    )
    ran = cont.with_exec(["bash", "-c", script])
    out = await ran.stdout()
    lines = out.splitlines()
    rc = 1
    for i in range(len(lines) - 1, -1, -1):
        if lines[i].startswith("__CB_RC="):
            rc = int(lines[i].split("=", 1)[1].strip())
            del lines[i]
            break
    if rc != 0:
        raise StepError(f"exit code {rc}:\n" + "\n".join(lines))
    return ran


def rust_builder_base(conn: dagger.Connection, src: dagger.Directory, jobs: int = 0):
    envs = [
        ("CARGO_HOME", "/usr/local/cargo"),
        ("CARGO_TARGET_DIR", "/target"),
        ("RUST_BACKTRACE", "1"),
    ]
    if jobs > 0:
        envs.append(("CARGO_BUILD_JOBS", str(jobs)))
    c = conn.container().from_(RUST_IMAGE).with_user("root")
    for k, v in envs:
        c = c.with_env_variable(k, v)
    return (
        c.with_mounted_cache("/usr/local/cargo/registry", conn.cache_volume("cb-cargo-registry"))
        .with_mounted_cache("/usr/local/cargo/git", conn.cache_volume("cb-cargo-git"))
        .with_mounted_cache("/target", conn.cache_volume("cb-cargo-target"))
        .with_directory("/src/rust", src.directory("rust"))
        .with_workdir("/src/rust")
        .with_exec([
            "bash", "-c",
            "apk update -q >/dev/null && apk add --no-cache protoc protobuf-dev >/dev/null && protoc --version",
        ])
    )


def py_builder_base(conn: dagger.Connection):
    return (
        conn.container()
        .from_(PY_DEV_IMAGE)
        .with_user("root")
        .with_env_variable("UV_PYTHON_INSTALL_DIR", "/opt/uv-python")
        .with_env_variable("UV_CACHE_DIR", "/root/.cache/uv")
        .with_env_variable("PIP_CACHE_DIR", "/root/.cache/pip")
        .with_env_variable("PYTHONUNBUFFERED", "1")
        .with_env_variable("PYTHONDONTWRITEBYTECODE", "1")
        .with_mounted_cache("/root/.cache/uv", conn.cache_volume("cb-uv-cache"))
        .with_mounted_cache("/root/.cache/pip", conn.cache_volume("cb-pip-cache"))
        .with_exec([
            "bash", "-c",
            "set -e; apk update -q >/dev/null && "
            f"apk add --no-cache {API_RUNTIME_APK} >/dev/null && "
            "mkdir -p /runtime-root && "
            "apk add --root /runtime-root --initdb --no-cache "
            "--keys-dir /etc/apk/keys --repositories-file /etc/apk/repositories "
            f"{API_RUNTIME_APK} >/dev/null && "
            f"uv python install {PY_VERSION} >/dev/null && "
            f"uv venv --python {PY_VERSION} /opt/venv >/dev/null",
        ])
    )


def py_runtime_container(
    conn: dagger.Connection,
    builder: dagger.Container,
    entrypoint: list[str],
    user: str,
    port: int,
    workdir: str,
):
    return (
        conn.container()
        .from_(PY_RUNTIME_IMAGE)
        .without_entrypoint()
        .with_user("root")
        .with_directory("/", builder.directory("/runtime-root"))
        .with_directory("/opt/uv-python", builder.directory("/opt/uv-python"))
        .with_directory("/opt/venv", builder.directory("/opt/venv"))
        .with_workdir(workdir)
        .with_env_variable("PATH", "/opt/venv/bin:/usr/bin:/bin")
        .with_env_variable("LD_LIBRARY_PATH", "/usr/lib")
        .with_env_variable("PYTHONUNBUFFERED", "1")
        .with_env_variable("PYTHONDONTWRITEBYTECODE", "1")
        .with_user(user)
        .with_exposed_port(port)
        .with_entrypoint(entrypoint)
    )


async def export_to_podman(cont: dagger.Container, tag: str) -> None:
    # dagger-io 0.21.12 returns None from export_image against a dagger.Void return
    # annotation, which fails beartype after the export; bypass the wrapper.
    raw = getattr(dagger.Container.export_image, "__wrapped__", None)
    if raw is not None:
        await raw(cont, tag)
    else:
        await cont.export_image(tag)
