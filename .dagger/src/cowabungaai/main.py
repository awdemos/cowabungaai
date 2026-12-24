"""First-class Dagger build and verification module for CowabungaAI.

Builds and tests CowabungaAI inside pinned Chainguard containers with a cached
CI-matching Rust 1.85 toolchain, runs the Rust, clippy, JS syntax, and eval-gate
suites, builds Dockerfiles from repository context, and runs Dagger-native
service smoke tests.
"""

import asyncio
import re
from typing import Annotated

import dagger
from dagger import dag, function, object_type
from dagger.mod import DefaultPath

RUST_IMG = "cgr.dev/chainguard/rust:latest-dev@sha256:7452caa52b29b5594d20481ec9808b36bc2e7fc7c97b60e6d90dbead8811db73"
PY_IMG = "cgr.dev/chainguard/python:latest-dev@sha256:9e1aef22e92535315e6789dfbb15e74909c8d85e6ed4b3c21d579753fda744c6"
PY_VERIFIED_IMG = PY_IMG

DOCKERFILE_TARGETS = {
    "api": "packages/api/Dockerfile",
    "ui": "packages/ui/Dockerfile",
    "migrations": "Dockerfile.migrations",
    "repeater": "packages/repeater/Dockerfile",
    "llm-stub": "packages/llm-stub/Dockerfile",
}

RUST_PACKAGES = (
    "cowabunga-db",
    "cowabunga-api",
    "cowabunga-ui",
    "cowabunga-sdk",
    "cowabunga-repeater",
)

RUST_SETUP = (
    "set -e\n"
    "export RUSTUP_HOME=/opt/rustup CARGO_HOME=/tmp/rustup-cargo-home\n"
    "export PATH=/usr/bin:/bin\n"
    "unset RUSTC RUSTFMT RUSTUP_TOOLCHAIN\n"
    "for _ in 1 2 3 4 5; do\n"
    "  if apk add --no-cache --timeout 20 protoc protobuf-dev openssl-dev curl python-3 nodejs npm && "
    "protoc --version >/dev/null 2>&1 && python3 --version >/dev/null 2>&1 && node --version >/dev/null 2>&1 && "
    "test -f /usr/include/google/protobuf/empty.proto && test -f /usr/include/openssl/ssl.h; then break; fi\n"
    "  sleep 3\n"
    "done\n"
    "protoc --version\n"
    "test -f /usr/include/google/protobuf/empty.proto\n"
    "test -f /usr/include/openssl/ssl.h\n"
    'tc_dir="/opt/rustup/toolchains/1.85-$(uname -m)-unknown-linux-gnu"\n'
    'if [ ! -x "$tc_dir/bin/rustc" ] || [ ! -x "$tc_dir/bin/clippy-driver" ]; then\n'
    "  ok=0\n"
    "  for _ in 1 2 3 4 5 6; do\n"
    "    if curl -fsSL --connect-timeout 20 --max-time 120 https://sh.rustup.rs -o /tmp/rustup-init.sh && "
    "sh /tmp/rustup-init.sh -y --no-modify-path --profile minimal --default-toolchain 1.85 --component rustfmt,clippy; then\n"
    "      ok=1\n"
    "      break\n"
    "    fi\n"
    "    sleep 5\n"
    "  done\n"
    '  [ "$ok" = "1" ]\n'
    "fi\n"
    'ln -sfn "$tc_dir" /opt/rust-1.85\n'
    "rm -rf /tmp/rustup-cargo-home /tmp/rustup-init.sh\n"
    "/opt/rust-1.85/bin/rustc --version\n"
    "/opt/rust-1.85/bin/rustfmt --version\n"
    "/opt/rust-1.85/bin/clippy-driver --version\n"
)

NODE_SETUP = (
    "set -e\n"
    "for _ in 1 2 3 4 5; do\n"
    "  if apk add --no-cache --timeout 20 nodejs; then break; fi\n"
    "  sleep 3\n"
    "done\n"
    'if ! command -v node >/dev/null 2>&1; then ln -sf "$(command -v nodejs)" /usr/local/bin/node; fi\n'
    "node --version\n"
    "/usr/bin/python --version\n"
)


def _clean_source(source: dagger.Directory) -> dagger.Directory:
    return source.filter(
        exclude=[
            ".git",
            "rust/target",
            ".dagger/sdk",
            ".dagger/.venv",
            "**/__pycache__",
            "**/node_modules",
        ]
    )


@object_type
class Cowabungaai:
    """CowabungaAI containerized build, test, and image smoke pipeline."""

    def _rust_toolchain_base(self) -> dagger.Container:
        return (
            dag.container()
            .from_(RUST_IMG)
            .with_user("0:0")
            .with_env_variable("TMPDIR", "/tmp")
            .with_exec(["/bin/sh", "-c", RUST_SETUP])
        )

    def _rust_container(
        self, source: dagger.Directory, target_cache: str
    ) -> dagger.Container:
        return (
            self._rust_toolchain_base()
            .with_directory("/src", _clean_source(source))
            .with_mounted_cache(
                "/cargo-home", dag.cache_volume("cowabunga-dagger-cargo-home")
            )
            .with_mounted_cache("/target-cache", dag.cache_volume(target_cache))
            .with_env_variable("CARGO_HOME", "/cargo-home")
            .with_env_variable("CARGO_TARGET_DIR", "/target-cache")
            .with_env_variable("RUSTC", "/opt/rust-1.85/bin/rustc")
            .with_env_variable("RUSTFMT", "/opt/rust-1.85/bin/rustfmt")
            .with_env_variable("PATH", "/opt/rust-1.85/bin:/usr/bin:/bin")
            .with_workdir("/src/rust")
        )

    def _node_python_container(self, source: dagger.Directory) -> dagger.Container:
        return (
            dag.container()
            .from_(PY_VERIFIED_IMG)
            .with_user("0:0")
            .with_directory("/src", _clean_source(source))
            .with_workdir("/src")
            .with_exec(["/bin/sh", "-c", NODE_SETUP])
        )

    async def _test_one_crate(self, source: dagger.Directory, pkg: str) -> str:
        cmd = (
            "unset OTEL_EXPORTER_OTLP_ENDPOINT OTEL_EXPORTER_OTLP_TRACES_ENDPOINT "
            "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT; "
            f"/opt/rust-1.85/bin/cargo test --locked -p {pkg} "
            f"> /tmp/test-{pkg}.log 2>&1; "
            f"rc=$?; cat /tmp/test-{pkg}.log; echo CARGO_TEST_EXIT=$rc"
        )
        out = (
            await self._rust_container(source, f"cowabunga-dagger-target-{pkg}")
            .with_exec(["/bin/sh", "-c", cmd])
            .stdout()
        )
        matches = re.findall(r"test result: ok\. (\d+) passed; (\d+) failed", out)
        total_passed = sum(int(m[0]) for m in matches)
        failed = sum(int(m[1]) for m in matches)
        if "CARGO_TEST_EXIT=0" not in out or failed or not matches:
            idx = out.rfind("---- ")
            tail = (
                out[max(0, idx) : idx + 2400].splitlines()
                if idx != -1
                else out.strip().splitlines()[-25:]
            )
            raise RuntimeError(f"{pkg} tests failed: " + " | ".join(tail)[:3500])
        return f"{pkg}: {total_passed} passed across {len(matches)} test targets (0 failed)"

    @function
    async def lint(
        self,
        source: Annotated[dagger.Directory, DefaultPath(".")],
    ) -> str:
        """Run cargo fmt check, clippy (--locked --keep-going), and JS syntax checks."""
        fmt_ctr = self._rust_container(source, "cowabunga-dagger-target-fmt").with_exec(
            ["/opt/rust-1.85/bin/cargo", "fmt", "--all", "--", "--check"]
        )
        clippy_ctr = self._rust_container(
            source, "cowabunga-dagger-target-clippy"
        ).with_exec(
            [
                "/opt/rust-1.85/bin/cargo",
                "clippy",
                "--locked",
                "--keep-going",
                "-p",
                "cowabunga-api",
                "-p",
                "cowabunga-ui",
                "-p",
                "cowabunga-db",
                "--all-targets",
            ]
        )
        js_script = (
            "count=0\n"
            "for f in $(find /src/rust /src/scripts /src/packages -type f \\( -name '*.js' -o -name '*.mjs' \\) -not -path '*/node_modules/*' 2>/dev/null); do\n"
            '  node --input-type=module --check < "$f" || exit 1\n'
            "  count=$((count + 1))\n"
            "done\n"
            'echo "JS syntax check OK ($count files)"\n'
        )
        js_ctr = self._node_python_container(source).with_exec(
            ["/bin/sh", "-c", js_script]
        )

        _, clippy_out, js_out = await asyncio.gather(
            fmt_ctr.stdout(), clippy_ctr.stdout(), js_ctr.stdout()
        )
        clippy_tail = (
            " | ".join(clippy_out.strip().splitlines()[-2:])
            if clippy_out.strip()
            else "0 warnings"
        )
        return f"cargo fmt: clean; clippy: clean ({clippy_tail}); {js_out.strip()}"

    @function
    async def test_python(
        self,
        source: Annotated[dagger.Directory, DefaultPath(".")],
    ) -> str:
        """Run eval-gate Python/Node parity tests and offline fixture gate."""
        cmd = (
            "/usr/bin/python scripts/test_run_eval_gates.py 2>&1 && "
            "/usr/bin/python scripts/run_eval_gates.py "
            "--suite-file scripts/fixtures/eval_suite_sample.json "
            "--offline-fixture scripts/fixtures/eval_fixture.json "
            "--min-pass-rate 1.0 --max-regressions 0 2>&1"
        )
        out = (
            await self._node_python_container(source)
            .with_exec(["/bin/sh", "-c", cmd])
            .stdout()
        )
        lines = [
            ln
            for ln in out.splitlines()
            if ln.startswith(("Ran ", "OK", "PASS gate")) or "tests in" in ln
        ]
        return "eval-gates Python suite: " + " | ".join(lines[-5:])

    @function
    async def test_rust(
        self,
        source: Annotated[dagger.Directory, DefaultPath(".")],
        package: str = "all",
    ) -> str:
        """Run Rust 1.85 tests for one crate or all core crates."""
        if package == "all":
            pkgs = ["cowabunga-db", "cowabunga-api", "cowabunga-ui"]
        elif package in RUST_PACKAGES:
            pkgs = [package]
        else:
            raise ValueError(
                f"Unknown package '{package}'. Allowed: all, {', '.join(RUST_PACKAGES)}"
            )
        results = await asyncio.gather(
            *(self._test_one_crate(source, p) for p in pkgs),
            return_exceptions=True,
        )
        report = "\n".join(f"{p}: {res}" for p, res in zip(pkgs, results))
        if any(isinstance(res, BaseException) for res in results):
            raise RuntimeError(report)
        return report

    @function
    def build_image(
        self,
        source: Annotated[dagger.Directory, DefaultPath(".")],
        target: str = "api",
    ) -> dagger.Container:
        """Build a Chainguard Dockerfile from repo context and return the Container."""
        if target not in DOCKERFILE_TARGETS:
            raise ValueError(
                f"Unknown target '{target}'. Allowed: {', '.join(sorted(DOCKERFILE_TARGETS))}"
            )
        return _clean_source(source).docker_build(dockerfile=DOCKERFILE_TARGETS[target])

    @function
    async def smoke_image(
        self,
        source: Annotated[dagger.Directory, DefaultPath(".")],
        target: str = "api",
    ) -> str:
        """Build a Dockerfile and smoke-test it with Dagger service bindings."""
        if target not in DOCKERFILE_TARGETS:
            raise ValueError(
                f"Unknown target '{target}'. Allowed: {', '.join(sorted(DOCKERFILE_TARGETS))}"
            )
        ctr = _clean_source(source).docker_build(dockerfile=DOCKERFILE_TARGETS[target])
        if target == "migrations":
            out = (
                await ctr.with_env_variable("TURSO_URL", "/tmp/smoke.db")
                .with_exec(["/usr/local/bin/migrate"])
                .stdout()
            )
            return "migrations smoke exited 0: " + " | ".join(
                out.strip().splitlines()[-2:]
            )

        if target == "api":
            ctr = ctr.with_env_variable("COWABUNGA_DEV_MODE", "1").with_env_variable(
                "COWABUNGA_BIND", "0.0.0.0:8080"
            )
            svc = ctr.as_service(args=["/usr/local/bin/cowabunga-api"])
            probe = (
                "import time, urllib.request\n"
                "last = None\n"
                "for _ in range(45):\n"
                "    try:\n"
                "        r = urllib.request.urlopen('http://app:8080/healthz', timeout=3)\n"
                "        body = r.read().decode()\n"
                "        if r.status == 200 and 'healthy' in body:\n"
                "            print('api healthz ok:', body)\n"
                "            raise SystemExit(0)\n"
                "    except Exception as e:\n"
                "        last = e\n"
                "    time.sleep(2)\n"
                "raise SystemExit(f'api smoke failed: {last}')\n"
            )
        elif target == "ui":
            ctr = (
                ctr.with_env_variable("COWABUNGA_UI_BIND", "0.0.0.0:3000")
                .with_env_variable("COWABUNGA_API_BASE_URL", "http://127.0.0.1:9")
                .with_env_variable("COWABUNGA_UI_ALLOWED_HOSTS", "app")
            )
            svc = ctr.as_service(args=["/usr/local/bin/cowabunga-ui"])
            probe = (
                "import time, urllib.request\n"
                "last = None\n"
                "for _ in range(45):\n"
                "    try:\n"
                "        r = urllib.request.urlopen('http://app:3000/healthz', timeout=3)\n"
                "        body = r.read().decode()\n"
                "        if r.status == 200 and 'ok' in body:\n"
                "            html = urllib.request.urlopen('http://app:3000/login', timeout=3).read().decode()\n"
                "            assert 'login-form' in html\n"
                "            print('ui healthz and login ok')\n"
                "            raise SystemExit(0)\n"
                "    except Exception as e:\n"
                "        last = e\n"
                "    time.sleep(2)\n"
                "raise SystemExit(f'ui smoke failed: {last}')\n"
            )
        elif target == "repeater":
            svc = ctr.as_service(args=["/usr/local/bin/cowabunga-repeater"])
            probe = (
                "import socket, time\n"
                "last = None\n"
                "for _ in range(30):\n"
                "    try:\n"
                "        s = socket.create_connection(('app', 50051), timeout=3)\n"
                "        s.close()\n"
                "        print('repeater tcp 50051 ok')\n"
                "        raise SystemExit(0)\n"
                "    except Exception as e:\n"
                "        last = e\n"
                "    time.sleep(2)\n"
                "raise SystemExit(f'repeater smoke failed: {last}')\n"
            )
        else:
            raise ValueError(
                f"smoke_image does not support target '{target}' (no service defined)"
            )

        out = (
            await dag.container()
            .from_(PY_VERIFIED_IMG)
            .with_service_binding("app", svc)
            .with_exec(["/usr/bin/python", "-c", probe])
            .stdout()
        )
        return out.strip()

    @function
    async def ci(
        self,
        source: Annotated[dagger.Directory, DefaultPath(".")],
    ) -> str:
        """Run lint, eval-gate Python tests, and core Rust test suites concurrently."""
        results = await asyncio.gather(
            self.lint(source),
            self.test_python(source),
            self.test_rust(source, "all"),
            return_exceptions=True,
        )
        labels = ["lint", "test-python", "test-rust"]
        report = "\n".join(f"{label}: {res}" for label, res in zip(labels, results))
        if any(isinstance(res, BaseException) for res in results):
            raise RuntimeError("Dagger CI failed:\n" + report)
        return report
