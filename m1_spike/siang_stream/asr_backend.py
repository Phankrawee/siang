"""
ASRBackend interface (PRD R11) and the transformers+CUDA implementation.

We deliberately do NOT use qwen_asr.Qwen3ASRModel.streaming_transcribe() —
that path is vLLM-only (PRD §2.1). Instead we call the offline transcribe()
API repeatedly from siang_stream.streaming's rolling-window loop.
"""
import time
from dataclasses import dataclass
from typing import Optional

import numpy as np
import torch
from qwen_asr import Qwen3ASRModel

MODEL_IDS = {
    "0.6B": "Qwen/Qwen3-ASR-0.6B",
    "1.7B": "Qwen/Qwen3-ASR-1.7B",
}


@dataclass
class DecodeResult:
    text: str
    language: str
    decode_ms: float


class ASRBackend:
    """Minimal interface every backend (transformers/CUDA, MLX, CPU-C) implements."""

    def decode(self, pcm16k: np.ndarray, context: str = "", language: Optional[str] = None) -> DecodeResult:
        raise NotImplementedError

    def unload(self) -> None:
        raise NotImplementedError


class TransformersCudaBackend(ASRBackend):
    def __init__(self, tier: str = "1.7B", device: str = "cuda:0"):
        model_id = MODEL_IDS[tier]
        t0 = time.perf_counter()
        self._model = Qwen3ASRModel.from_pretrained(
            model_id,
            device_map=device,
            dtype=torch.bfloat16,
        )
        self.load_ms = (time.perf_counter() - t0) * 1000
        self.tier = tier
        self.device = device

    def decode(self, pcm16k: np.ndarray, context: str = "", language: Optional[str] = None) -> DecodeResult:
        t0 = time.perf_counter()
        result = self._model.transcribe(
            audio=(pcm16k, 16000),
            context=context,
            language=language,
        )[0]
        decode_ms = (time.perf_counter() - t0) * 1000
        return DecodeResult(text=result.text, language=result.language, decode_ms=decode_ms)

    def unload(self) -> None:
        del self._model
        torch.cuda.empty_cache()

    def vram_mb(self) -> float:
        return torch.cuda.memory_allocated(self.device) / (1024 * 1024)
