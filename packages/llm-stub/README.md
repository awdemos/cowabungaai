# packages/llm-stub: TensorZero-backed LLM backend (gRPC :50051)

Dev/deploy-console backend used by the legacy Python API
(`legacy/cowabunga_api`) under the model names `llama-cpp-python` and
`vllm`. It speaks the `cowabunga_sdk` LLM contract and proxies
`generate()` to the TensorZero gateway OpenAI-compatible streaming
endpoint.

## Container image (Chainguard Python 3.15)

`Dockerfile` builds from the repository root and uses two pinned
Chainguard base images (public `python`, Python 3.15.3):

- Builder: `cgr.dev/chainguard/python:latest-dev` at index digest
  `sha256:9e1aef22e92535315e6789dfbb15e74909c8d85e6ed4b3c21d579753fda744c6`
- Runtime: `cgr.dev/chainguard/python:latest` at index digest
  `sha256:e4f5806c31dcca9ad007ed4a938c2631db164e0e8947a20e086607ca772c668f`

The builder creates `/opt/venv` with `/usr/bin/python` and installs the
SDK from `legacy/cowabunga_sdk` (copied to `/tmp/build/cowabunga_sdk` to
satisfy `[tool.setuptools.packages.find] where = ["../"]`) with
`--no-deps --no-build-isolation`. Dependencies are pinned to cp315 wheels
verified on Python 3.15:

- `setuptools==84.2.1`
- `grpcio==1.86.1`
- `protobuf==7.37.1`
- `grpcio-health-checking==1.86.1`
- `grpcio-reflection==1.86.1`
- `grpcio-tools==1.86.1`
- `confz==2.1.0`
- `click==8.5.1`
- `pydantic==2.14.4`

The runtime runs as non-root `65532:65532` and executes
`["/opt/venv/bin/lfai-cli", "--app-dir=/app", "main:Model"]` listening on
port `50051`. The build context is the repository root (`.`):

```bash
docker build --platform linux/amd64 \
  -t ghcr.io/awdemos/cowabungaai/llm-stub:$V \
  -f packages/llm-stub/Dockerfile .
```

Note: `make docker-llm-stub` historically passes `packages/llm-stub` as
the build context. Because this Dockerfile copies `legacy/cowabunga_sdk`,
it requires root context `.` (`make -f` overrides or direct `docker build`
with context `.` as shown above).

### Python versions for ML backends

`llm-stub` uses Chainguard Python 3.15 with cp315 `grpcio` wheels.
ML model images (`llama-cpp-python`, `text-embeddings`,
`text-embeddings-tiny`, `whisper`) also build on Chainguard Python
(`python:latest-dev` builder and `python:latest` distroless runtime, both
pinned by digest). Because `onnxruntime==1.18.1`, `torch==2.2.2`,
`ctranslate2==4.4.0`, and `numpy==1.26.4` are pinned to CPython 3.11
(`cp311`) wheels, their builders replace preinstalled Python 3.15 packages
with Wolfi's prebuilt `python-3.11` apk packages on Chainguard's glibc 2.44 /
OpenSSL 4 `python:latest-dev` image and build a Python 3.11 venv there.
Runtimes copy `python3.11`, `libpython3.11.so.1.0`, its stdlib, `libgomp`, and
the venv into the shell-free Chainguard `python:latest` image.
GPU vLLM and k3d-gpu use vendor CUDA base images, and Turso/k3s
sidecars use vendor `libsql-server`, `kiwigrid/k8s-sidecar`, and dev
`registry:2` as documented exceptions.

## Deploy notes

- Live images use short-version tags (`llm-stub:0.14.0e`,
  `llm-stub-tzbridge:latest`); the zarf webhook rewrites to
  `<tag>-zarf-<random>` (run `ctr tag --force` on the node if importing
  manually).
- Gateway TCP proxy sidecar uses `Dockerfile.tz-bridge` and
  `tz-bridge-k8s.yaml` (creates `tensorzero-gw` ClusterIP Service on
  `:3000` forwarding to host TensorZero).

## Environment (container)

- `TZ_OPENAI_BASE_URL` (default `http://tensorzero-gw:3000/openai/v1`):
  ClusterIP Service `tensorzero-gw` routed to TensorZero on the host.
- `TZ_API_KEY`: TensorZero API key (inject from a Secret; never bake
  into the image).
- `TZ_MODEL` (default `tensorzero::model_name::glm`).
- `COWABUNGA_CONFIG_FILE=/app/config.yaml` and
  `COWABUNGA_APP=/app/main.py` (set in the Dockerfile).

## Behavior

- Assistant-path chat (UI -> legacy API -> gRPC -> TensorZero) returns
  streamed model text.
- On TensorZero failure the pod stays alive and yields a
  `Backend error: ...` message to the composer.
