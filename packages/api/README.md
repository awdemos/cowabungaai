# CowabungaAI API

A Rust API built on Axum that exposes OpenAI-compatible HTTP endpoints backed by OpenAI-compatible HTTP or gRPC model backends.

## Usage

### Pre-Requisites

See the CowabungaAI documentation website for [system requirements](https://docs.leapfrog.ai/docs/local-deploy-guide/requirements/) and [dependencies](https://docs.leapfrog.ai/docs/local-deploy-guide/dependencies/).

#### Dependent Components

- A [UDS Kubernetes cluster](../k3d-gpu/README.md) bootstrapped with UDS Core (or Core Slim Dev) for Istio Service Mesh and MetalLB service advertisement
- Local libSQL file storage on the chart `dataStorage` PVC at `/data/cowabunga.db` (`TURSO_URL=/data/cowabunga.db` by default); a remote `libsql://` or `https://` Turso/libSQL URL via `TURSO_URL` is also supported by the binary (see [packages/turso](../turso/README.md))
- [Text Embeddings](../text-embeddings/README.md) if RAG features are needed by platform workloads
- [LLaMA C++ Python](../llama-cpp-python/README.md) or [vLLM](../vllm/README.md) for gRPC model serving (port `50051`), or a separate reachable OpenAI-compatible HTTP `/v1` endpoint

### Deployment

To build and deploy the API Zarf package into an existing UDS Kubernetes cluster:

> [!IMPORTANT]
> Execute the following commands from the root of the CowabungaAI repository

Before deploying, create the `api-auth` Kubernetes Secret (key `token`) in the API release namespace `cowabungaai`. The Deployment references it with `optional: false` and `secretKeyRef` for `COWABUNGA_API_KEY`, so pods stay in `CreateContainerConfigError` without it. The command below is idempotent:

```bash
kubectl -n cowabungaai create secret generic api-auth --from-literal=token='<api-key>' --dry-run=client -o yaml | kubectl apply -f -
```

This token becomes an accepted API bearer key in non-dev mode (`COWABUNGA_DEV_MODE=0`). API conversation and key data persist in the local libSQL database `/data/cowabunga.db` on the shared `dataStorage` PVC mounted at `/data` (Deployment runs with `replicaCount: 1` and `strategy: Recreate`). The chart runs the migration Job as a Helm `pre-install,pre-upgrade` hook before rolling out the API Deployment, and Zarf waits for Deployment `cowabunga-api` to be `Available`.

Build and deploy the upstream flavor:

```bash
make build-api LOCAL_VERSION=dev FLAVOR=upstream
uds zarf package deploy packages/api/zarf-package-cowabunga-api-*-upstream.tar.zst --confirm
```

For the `registry1` flavor, pass `FLAVOR=registry1` to build and select the `-registry1` flavor archive suffix on deploy:

```bash
make build-api FLAVOR=registry1 LOCAL_VERSION=dev
uds zarf package deploy packages/api/zarf-package-cowabunga-api-*-registry1.tar.zst --confirm
```

Zarf `package create -o packages/api` names archives `zarf-package-cowabunga-api-<arch>-<version>-<flavor>.tar.zst` (for example `zarf-package-cowabunga-api-amd64-dev-upstream.tar.zst`). `make silent-deploy-api-package LOCAL_VERSION=dev` uses the matching `${ARCH}`/`${LOCAL_VERSION}` pattern with a flavor wildcard.

### Model Backend Configuration

Bare chart defaults do not point at any pre-existing HTTP model server: `MODEL_BASE_URL` defaults to `""` and `GRPC_MODELS` defaults to `""`. Configure one of these paths per deployment or bundle so a model is actually served:

- **gRPC model backends (`GRPC_MODELS` Zarf variable -> Helm `api.grpcModels` -> container env `COWABUNGA_GRPC_MODELS`):**
  - Format: `name=http://host:port,...` (comma-separated pairs). Every endpoint value must be a full URI with an `http://` or `https://` scheme; bare `host:port` values are invalid and skipped by the binary with a config warning.
  - Public name semantics: `name` is the client-facing model ID registered in `model_registry` and used by clients in chat `model` requests (`GrpcBackend` looks up channels by `request.model`). It is independent of internal model weight paths.
  - Set `MODEL` (`COWABUNGA_MODEL`) and the paired UI `MODEL` (`DEFAULT_MODEL`) to the same public model name key used in `GRPC_MODELS` so requests route to the gRPC backend.
  - The binary also accepts single-endpoint env vars `COWABUNGA_GRPC_MODEL_ENDPOINT` with `COWABUNGA_GRPC_MODEL` (default model name `llama-cpp-python` if unset).
- **Optional HTTP override (`MODEL_BASE_URL` Zarf variable -> Helm `api.modelBaseUrl` -> env `COWABUNGA_MODEL_BASE_URL`):**
  - Format: an OpenAI-compatible HTTP base URL such as `http://host:port/v1` (backend calls `{base_url}/chat/completions` via HTTP, not gRPC `:50051`).
  - Default is `""` (empty) and `prompt: false`. Leave empty for gRPC-only bundle deployments once gRPC-only model ownership support is enabled; when set to a real HTTP URL, non-gRPC models use `OpenAiCompatBackend` and `/ready` probes that HTTP endpoint.

Bundled UDS bundle overrides in `bundles/<channel>/<cpu|gpu>/uds-config.yaml` wire `cowabunga-api` variables (`model`, `model_base_url`, `grpc_models`) and `cowabunga-ui` `model` consistently:

| Bundle type | Model backend Service (gRPC port `50051`) | Public model name in `grpc_models`, `model`, and UI `model` |
|-------------|------------------------------------------|------------------------------------------------------------|
| `cpu` (`llama-cpp-python` package, namespace `cowabungaai`, release `llama-cpp-python-model`) | `http://llama-cpp-python-model.cowabungaai.svc.cluster.local:50051` | `ThinkingCap-Qwen4-35B-A3B-Q4_K_M` |
| `gpu` (`vllm` package, namespace `cowabunga`, release `<NAME_OVERRIDE>-model` default `vllm-model`) | `http://vllm-model.cowabunga.svc.cluster.local:50051` | `ThinkingCap-Qwen4-35B-A3B-Q4_K_M` |

If you override vLLM `NAME_OVERRIDE` (lowercase `name_override` at package create), the GPU Service name and gRPC host become `<NAME_OVERRIDE>-model` instead of `vllm-model`; update `grpc_models` accordingly.

### Local Development

See the [Rust API source code](../../rust/crates/api) for running the API from the Rust workspace.
