"""gRPC embeddings backend serving LiquidAI LFM2.5-Embedding-350M on CUDA via llama.cpp."""

import asyncio
import logging
import os

import llama_cpp
from llama_cpp import Llama

from cowabunga_sdk import (
    Embedding,
    EmbeddingRequest,
    EmbeddingResponse,
    GrpcContext,
    serve,
)

logging.basicConfig(
    level=os.getenv("COWABUNGA_LOG_LEVEL", logging.INFO),
    format="%(name)s: %(asctime)s | %(levelname)s | %(filename)s:%(lineno)s >>> %(message)s",
)
logger = logging.getLogger(__name__)

model_path = os.getenv("LFM_MODEL_PATH", "/data/.model/model.gguf")
n_ctx = int(os.getenv("COWABUNGA_LFM_CTX", "1024"))
prefix = os.getenv("COWABUNGA_EMBED_PREFIX", "")

llm = Llama(
    model_path=model_path,
    embedding=True,
    n_ctx=n_ctx,
    n_batch=int(os.getenv("COWABUNGA_LFM_BATCH", "1024")),
    n_ubatch=int(os.getenv("COWABUNGA_LFM_UBATCH", "1024")),
    n_gpu_layers=int(os.getenv("COWABUNGA_N_GPU_LAYERS", "-1")),
    pooling_type=llama_cpp.LLAMA_POOLING_TYPE_CLS,
    verbose=os.getenv("COWABUNGA_LLAMA_VERBOSE", "false").lower() in ("1", "true", "yes"),
)


def _compute(texts: list[str]) -> list[list[float]]:
    inputs = [(prefix + t) if prefix else t for t in texts]
    out = []
    for item in inputs:
        vec = llm.embed(item, normalize=True)
        out.append([float(x) for x in vec])
    return out


class LfmEmbedding:
    async def CreateEmbedding(
        self, request: EmbeddingRequest, context: GrpcContext
    ) -> EmbeddingResponse:
        texts = list(request.inputs)
        vecs = await asyncio.to_thread(_compute, texts)
        logger.info(f"embedded {len(texts)} inputs -> dim {len(vecs[0]) if vecs else 0}")
        return EmbeddingResponse(embeddings=[Embedding(embedding=v) for v in vecs])


async def main():
    logger.info("Starting LFM2.5-Embedding-350M CUDA gRPC server on :50051")
    await serve(LfmEmbedding(), host="0.0.0.0", port=50051)


if __name__ == "__main__":
    asyncio.run(main())
