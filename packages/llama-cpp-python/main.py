import logging
import os
from typing import Any, AsyncGenerator

from llama_cpp import Llama

from cowabunga_sdk import BackendConfig
from cowabunga_sdk.llm import LLM, GenerationConfig

logging.basicConfig(
    level=os.getenv("COWABUNGA_LOG_LEVEL", logging.INFO),
    format="%(name)s: %(asctime)s | %(levelname)s | %(filename)s:%(lineno)s >>> %(message)s",
)
logger = logging.getLogger(__name__)


@LLM
class Model:
    backend_config = BackendConfig()

    if not os.path.exists(backend_config.model.source):
        raise ValueError(f"Model path ({backend_config.model.source}) does not exist")

    llm = Llama(
        model_path=backend_config.model.source,
        n_ctx=backend_config.max_context_length,
        n_gpu_layers=int(os.getenv("COWABUNGA_N_GPU_LAYERS", "0")),
        n_batch=int(os.getenv("COWABUNGA_N_BATCH", "512")),
        n_ubatch=int(os.getenv("COWABUNGA_N_UBATCH", "512")),
        flash_attn=os.getenv("COWABUNGA_FLASH_ATTN", "false").lower() in ("1", "true", "yes"),
        verbose=os.getenv("COWABUNGA_LLAMA_VERBOSE", "false").lower() in ("1", "true", "yes"),
    )

    if os.getenv("COWABUNGA_LLAMA_WARMUP", "false").lower() in ("1", "true", "yes"):
        logger.info("Running LLM warmup decode to pre-allocate CUDA compute pools")
        for _ in llm("Hello", max_tokens=8, temperature=0.0):
            pass

    async def generate(
        self, prompt: str, config: GenerationConfig
    ) -> AsyncGenerator[str, Any]:
        logger.info("Begin generating streamed response")
        top_k = config.top_k if config.top_k else int(os.getenv("COWABUNGA_DEFAULT_TOP_K", "0"))
        top_p = config.top_p if config.top_p else float(os.getenv("COWABUNGA_DEFAULT_TOP_P", "1.0"))
        rep_pen = (
            config.repetition_penalty
            if config.repetition_penalty
            else float(os.getenv("COWABUNGA_DEFAULT_REPEAT_PENALTY", "1.0"))
        )
        for res in self.llm(
            prompt,
            stream=True,
            temperature=config.temperature,
            max_tokens=config.max_new_tokens,
            top_p=top_p,
            top_k=top_k,
            repeat_penalty=rep_pen,
            stop=self.backend_config.stop_tokens,
        ):
            yield res["choices"][0]["text"]  # type: ignore
        logger.info("Streamed response complete")

    async def count_tokens(self, raw_text: str) -> int:
        string_bytes: bytes = bytes(raw_text, "utf-8")
        tokens: list[int] = self.llm.tokenize(string_bytes)
        return len(tokens)
