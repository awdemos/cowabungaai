#!/usr/bin/env python3
"""Parallel, cached Chainguard image builds via Dagger into local Podman.

Usage (from repo root):
  PYTHONPATH= .venv/bin/python ci/dagger/build.py
  PYTHONPATH= .venv/bin/python ci/dagger/build.py --only ui,rust-repeater,api,repeater
  PYTHONPATH= .venv/bin/python ci/dagger/build.py --include-gpu

Non-GPU images are built natively in Dagger and exported into the Podman store
pointed to by DOCKER_HOST. GPU images run parallel podman builds with Chainguard
runtimes and cached CUDA base layers, concurrently with the Dagger branches.
"""

import argparse
import asyncio
import sys
import time

import dagger

from common import ROOT, ensure_podman_docker_host, export_to_podman, host_src
from images import (
    api_image,
    build_rust_bins_dir,
    podman_build,
    podman_image_exists,
    repeater_image,
    rust_bin_image,
)

DEFAULT_ALL = ("ui", "rust-repeater", "api", "repeater")
GPU_ALL = ("llama-cpp-gpu", "embeddings-lfm")

# Target name -> local Podman tag expected by deploy/podman/up.sh.
IMAGE_TAGS = {
    "ui": "localhost/cowabungaai/cowabunga-ui:podman",
    "rust-repeater": "localhost/cowabungaai/rust-repeater:podman",
    "api": "localhost/cowabungaai/api:podman",
    "repeater": "localhost/cowabungaai/repeater:podman",
    "llama-cpp-gpu": "localhost/cowabungaai/llama-cpp-gpu:podman",
    "embeddings-lfm": "localhost/cowabungaai/embeddings-gpu:podman",
}


async def run_branch(name: str, factory):
    t0 = time.monotonic()
    tag = IMAGE_TAGS[name]
    try:
        img = await factory()
        await export_to_podman(img, tag)
        dt = time.monotonic() - t0
        print(f"[OK] {name} ({dt:.1f}s) -> {tag}", flush=True)
        return name, True, dt
    except Exception as e:
        dt = time.monotonic() - t0
        err = str(e)
        print(f"[FAIL] {name} ({dt:.1f}s)\n{err[-2000:]}", flush=True)
        return name, False, dt


async def run_gpu_chain(context: str, selected: list[str]):
    out = []
    need_llama = "llama-cpp-gpu" in selected or (
        "embeddings-lfm" in selected and not await podman_image_exists(IMAGE_TAGS["llama-cpp-gpu"])
    )
    ok_llama = True
    if need_llama:
        t0 = time.monotonic()
        ok_llama = await podman_build(
            context, "deploy/podman/Dockerfile.llama-cpp-gpu",
            IMAGE_TAGS["llama-cpp-gpu"],
        )
        dt = time.monotonic() - t0
        if "llama-cpp-gpu" in selected:
            out.append(("llama-cpp-gpu", ok_llama, dt))
            print(f"[{'OK' if ok_llama else 'FAIL'}] llama-cpp-gpu ({dt:.1f}s) via podman GPU build", flush=True)
    if "embeddings-lfm" in selected:
        if ok_llama:
            t1 = time.monotonic()
            ok_emb = await podman_build(
                context, "deploy/podman/Dockerfile.embeddings-lfm",
                IMAGE_TAGS["embeddings-lfm"],
            )
            dt1 = time.monotonic() - t1
            out.append(("embeddings-lfm", ok_emb, dt1))
            print(f"[{'OK' if ok_emb else 'FAIL'}] embeddings-lfm ({dt1:.1f}s) via podman GPU build", flush=True)
        else:
            out.append(("embeddings-lfm", False, 0.0))
    return out


async def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--only", default="",
        help=f"Comma-separated targets from {DEFAULT_ALL + GPU_ALL}. Default: non-GPU set.",
    )
    parser.add_argument(
        "--include-gpu", action="store_true",
        help="Include llama-cpp-gpu and embeddings-lfm in the default set.",
    )
    parser.add_argument("--jobs", type=int, default=8, help="Cargo build parallelism.")
    args = parser.parse_args()

    ensure_podman_docker_host()
    selected = [x.strip() for x in args.only.split(",") if x.strip()]
    if not selected:
        selected = list(DEFAULT_ALL)
        if args.include_gpu:
            selected += list(GPU_ALL)
    valid = set(DEFAULT_ALL + GPU_ALL)
    bad = [x for x in selected if x not in valid]
    if bad:
        parser.error(f"unknown targets: {bad} (valid: {sorted(valid)})")

    t_start = time.monotonic()
    gpu_task = None
    if "llama-cpp-gpu" in selected or "embeddings-lfm" in selected:
        # Dagger's internal Docker Hub pull of the multi-GB nvidia/cuda layer
        # stalled on this host; run the CUDA nvcc stage via podman build using
        # the host-cached base image and BuildKit cache mounts, concurrently
        # with native Dagger branches. Embeddings layers onto llama-cpp-gpu.
        gpu_task = asyncio.create_task(run_gpu_chain(str(ROOT), selected))

    results_list = []
    native_targets = [k for k in selected if k not in GPU_ALL]
    if native_targets:
        async with dagger.Connection(dagger.Config()) as conn:
            src = host_src(conn)
            factories = {}

            if "ui" in selected or "rust-repeater" in selected:
                rust_bins_future = asyncio.create_task(build_rust_bins_dir(conn, src, args.jobs))

                async def f_ui():
                    return rust_bin_image(
                        conn, await rust_bins_future, "cowabunga-ui", 3000,
                        {"LEPTOS_SITE_ADDR": "0.0.0.0:3000", "LEPTOS_OUTPUT_NAME": "cowabunga-ui"},
                    )

                async def f_rr():
                    return rust_bin_image(
                        conn, await rust_bins_future, "cowabunga-repeater", 50051,
                        {"REPEATER_BIND": "0.0.0.0:50051"},
                    )

                if "ui" in selected:
                    factories["ui"] = f_ui
                if "rust-repeater" in selected:
                    factories["rust-repeater"] = f_rr

            if "api" in selected:
                factories["api"] = lambda: api_image(conn, src)
            if "repeater" in selected:
                factories["repeater"] = lambda: repeater_image(conn, src)

            results_list = list(await asyncio.gather(*(run_branch(k, f) for k, f in factories.items())))

    if gpu_task is not None:
        results_list.extend(await gpu_task)

    total = time.monotonic() - t_start
    print("\n=== Dagger build summary ===", flush=True)
    for name, ok, dt in results_list:
        print(f"  {'PASS' if ok else 'FAIL'} {name:20s} {dt:7.1f}s", flush=True)
    print(f"Total wall time: {total:.1f}s (parallel branches)", flush=True)
    return 0 if all(r[1] for r in results_list) else 1


if __name__ == "__main__":
    sys.exit(asyncio.run(main()))
