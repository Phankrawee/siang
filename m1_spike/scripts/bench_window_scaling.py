"""One-off: measure decode_ms as a function of window length, isolated from the streaming loop.

Run from m1_spike/: python scripts/bench_window_scaling.py [0.6B|1.7B]
Expects fixtures/en_test.wav (see README.md for how to generate it).
"""
import os
import sys
import time

import numpy as np
import soundfile as sf
import torch
from qwen_asr import Qwen3ASRModel

tier = sys.argv[1] if len(sys.argv) > 1 else "0.6B"
model_id = f"Qwen/Qwen3-ASR-{tier}"

wav_path = os.path.join(os.path.dirname(__file__), "..", "fixtures", "en_test.wav")
data, sr = sf.read(wav_path, dtype="float32", always_2d=True)
mono = data.mean(axis=1)
if sr != 16000:
    n_out = int(round(len(mono) * 16000 / sr))
    idx = np.linspace(0, len(mono) - 1, n_out)
    mono = np.interp(idx, np.arange(len(mono)), mono).astype(np.float32)

model = Qwen3ASRModel.from_pretrained(model_id, device_map="cuda:0", dtype=torch.bfloat16)
model.transcribe(audio=(np.zeros(16000, dtype=np.float32), 16000))  # warmup

print(f"tier={tier}")
for secs in [1, 2, 4, 6, 8, 10, 12, 15, 18]:
    n = int(secs * 16000)
    window = mono[:n]
    t0 = time.perf_counter()
    res = model.transcribe(audio=(window, 16000))[0]
    dt = (time.perf_counter() - t0) * 1000
    rtf = (dt / 1000) / secs
    print(f"  window={secs:>3}s  decode_ms={dt:7.0f}  rtf={rtf:.3f}  text={res.text[:50]!r}")
