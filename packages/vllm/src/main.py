import inspect
import logging
import os
import uuid
from typing import Any, AsyncGenerator

from dotenv import load_dotenv

from config import AppConfig
from cowabunga_sdk import BackendConfig
from cowabunga_sdk.llm import GenerationConfig, LLM

load_dotenv()
AppConfig()
for _wrapper_env in (
    "VLLM_TENSOR_PARALLEL_SIZE",
    "VLLM_TRUST_REMOTE_CODE",
    "VLLM_ENFORCE_EAGER",
    "VLLM_QUANTIZATION",
    "VLLM_GPU_MEMORY_UTILIZATION",
    "VLLM_DISTRIBUTED_EXECUTOR_BACKEND",
    "VLLM_LOAD_FORMAT",
):
    os.environ.pop(_wrapper_env, None)

from vllm import SamplingParams  # noqa: E402
from vllm.engine.arg_utils import AsyncEngineArgs  # noqa: E402
from vllm.sampling_params import RequestOutputKind  # noqa: E402
from vllm.v1.engine.async_llm import AsyncLLM  # noqa: E402

logging.basicConfig(
    level=os.getenv("COWABUNGA_LOG_LEVEL", logging.INFO),
    format="%(name)s: %(asctime)s | %(levelname)s | %(filename)s:%(lineno)s >>> %(message)s",
)
logger = logging.getLogger(__name__)


def build_sampling_params(
    config: GenerationConfig, default_stop: list[str] | None = None
) -> SamplingParams:
    max_new_tokens = (
        config.max_new_tokens
        if config.max_new_tokens and config.max_new_tokens > 0
        else 256
    )
    temperature = max(0.0, float(config.temperature or 0.0))

    top_p = float(config.top_p) if config.top_p is not None else 1.0
    if not 0.0 < top_p <= 1.0:
        top_p = 1.0

    repetition_penalty = (
        float(config.repetition_penalty) if config.repetition_penalty else 1.0
    )
    if repetition_penalty <= 0.0:
        repetition_penalty = 1.0

    stops: list[str] = []
    for token in list(config.stop or []) + list(default_stop or []):
        if token and token not in stops:
            stops.append(token)

    params: dict[str, Any] = {
        "max_tokens": max_new_tokens,
        "temperature": temperature,
        "top_p": top_p,
        "top_k": max(0, int(config.top_k or 0)),
        "n": int(config.n) if config.n and config.n > 0 else 1,
        "repetition_penalty": repetition_penalty,
        "presence_penalty": (
            float(config.presence_penalty)
            if config.presence_penalty is not None
            else 0.0
        ),
        "output_kind": RequestOutputKind.DELTA,
    }
    if config.frequency_penalty is not None:
        params["frequency_penalty"] = float(config.frequency_penalty)
    if config.seed:
        params["seed"] = int(config.seed)
    if stops:
        params["stop"] = stops
    if config.logit_bias:
        params["logit_bias"] = {int(k): float(v) for k, v in config.logit_bias.items()}

    return SamplingParams(**params)


@LLM
class Model:
    """vLLM inference backend running on the SDK's single grpc.aio event loop."""

    def __init__(self):
        opts = AppConfig().backend_options
        backend_cfg = BackendConfig()

        quantization = opts.quantization
        if quantization in ("", "None", "none"):
            quantization = None

        engine_kwargs: dict[str, Any] = {
            "model": backend_cfg.model.source,
            "enforce_eager": opts.enforce_eager,
            "quantization": quantization,
            "load_format": opts.load_format,
            "tensor_parallel_size": opts.tensor_parallel_size,
            "gpu_memory_utilization": opts.gpu_memory_utilization,
            "trust_remote_code": opts.trust_remote_code,
            "distributed_executor_backend": opts.distributed_executor_backend,
        }
        if backend_cfg.max_context_length and backend_cfg.max_context_length > 0:
            engine_kwargs["max_model_len"] = backend_cfg.max_context_length

        self.default_stop = list(backend_cfg.stop_tokens or [])
        self.engine_args = AsyncEngineArgs(**engine_kwargs)
        self.engine = AsyncLLM.from_engine_args(self.engine_args)
        logger.info("Initialized vLLM engine for model %s", backend_cfg.model.source)

    async def generate(
        self, prompt: str, config: GenerationConfig
    ) -> AsyncGenerator[str, Any]:
        request_id = uuid.uuid4().hex
        params = build_sampling_params(config, self.default_stop)
        logger.info("Begin generation for request %s", request_id)

        async for request_output in self.engine.generate(prompt, params, request_id):
            for completion in request_output.outputs:
                if completion.text:
                    yield completion.text

        logger.info("Finished request %s", request_id)

    async def count_tokens(self, raw_text: str) -> int:
        tokenizer = self.engine.get_tokenizer()
        if inspect.isawaitable(tokenizer):
            tokenizer = await tokenizer
        return len(tokenizer.encode(raw_text, add_special_tokens=False))
