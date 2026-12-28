import asyncio
import logging
import os
from typing import Any, Dict

import numpy as np
import onnxruntime as ort
from tokenizers import Tokenizer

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

# Model files arrive via zarf dataInjection into COWABUNGA_MODEL_PATH.
model_dir = os.environ.get("COWABUNGA_MODEL_PATH", ".model")
model_path = os.path.join(model_dir, "model.onnx")
tokenizer_path = os.path.join(model_dir, "tokenizer.json")

if not os.path.exists(model_path):
    raise FileNotFoundError(f"ONNX model not found at {model_path} (_ONNX_MODEL_MISSING)")
if not os.path.exists(tokenizer_path):
    raise FileNotFoundError(f"tokenizer.json not found at {tokenizer_path} (_TOKENIZER_MISSING)")

tokenizer = Tokenizer.from_file(tokenizer_path)

session_options = ort.SessionOptions()
session_options.intra_op_num_threads = int(os.environ.get("COWABUNGA_ORT_THREADS", "2"))
providers = os.environ.get(
    "COWABUNGA_ORT_PROVIDERS", "CPUExecutionProvider"
).split(",")
session = ort.InferenceSession(
    model_path, sess_options=session_options, providers=providers
)
logger.info(f"ONNX Runtime active providers: {session.get_providers()}")
input_names = {x.name for x in session.get_inputs()}
max_len = int(os.environ.get("COWABUNGA_MAX_SEQ_LEN", "512"))
tokenizer.no_padding()
tokenizer.enable_truncation(max_length=max_len)
pad_id = tokenizer.token_to_id("[PAD]")
if pad_id is None:
    pad_id = 0


def _encode_batch(texts):
    encodings = tokenizer.encode_batch(texts)
    max_batch_len = max(1, max(len(e.ids) for e in encodings))
    input_ids = np.full((len(encodings), max_batch_len), pad_id, dtype=np.int64)
    attention = np.zeros((len(encodings), max_batch_len), dtype=np.int64)
    for row, enc in enumerate(encodings):
        seq_len = len(enc.ids)
        input_ids[row, :seq_len] = enc.ids
        attention[row, :seq_len] = enc.attention_mask

    feed: Dict[str, np.ndarray] = {"input_ids": input_ids, "attention_mask": attention}
    if "token_type_ids" in input_names:
        feed["token_type_ids"] = np.zeros_like(input_ids, dtype=np.int64)

    output = session.run(None, feed)[0]

    if output.ndim == 3:
        mask = attention[:, :, None].astype(np.float32)
        summed = (output * mask).sum(axis=1)
        counts = np.clip(mask.sum(axis=1), 1e-9, None)
        output = summed / counts

    norms = np.linalg.norm(output, axis=1, keepdims=True)
    return output / np.clip(norms, 1e-12, None)


class TinyEmbedding:
    async def CreateEmbedding(self, request: EmbeddingRequest, context: GrpcContext):
        logger.info(
            f"processing CreateEmbedding request: char-length: {len(str(request.inputs))} word-count: {len(str(request.inputs).split())}"
        )

        # Run the CPU-intensive encoding in a separate thread
        vectors = await asyncio.to_thread(_encode_batch, request.inputs)
        embeddings = [Embedding(embedding=vec) for vec in vectors]

        logger.info(
            f"finished processing CreateEmbedding request, created {len(embeddings)} embeddings"
        )
        return EmbeddingResponse(embeddings=embeddings)


if __name__ == "__main__":
    asyncio.run(serve(TinyEmbedding()))
