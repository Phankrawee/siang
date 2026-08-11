"""
Persistent ASR sidecar: load the model once, then serve repeated START/STOP
dictation requests over stdin/stdout. This is what turns the M1 streaming
spike and the M2 hotkey/injection spike into one actual working dictation
loop, instead of two things that were each independently tested.

Protocol (line-based, simplified version of PRD §9.8's IPC sketch):
  stdin  "START"  -> begin capturing mic audio for a new utterance
  stdin  "STOP"   -> stop capturing, run the final clean decode, respond
  stdin  "QUIT"   -> exit
  stdout "READY"                          once, after the model finishes loading
  stdout {"type":"final","text":...}\n    once per STOP, then flush

Everything else (progress, timing, errors) goes to stderr so stdout stays
parseable by the Rust side.

Usage:
    python -m siang_stream.sidecar --tier 0.6B
"""
import argparse
import json
import queue
import sys
import threading
import time

import numpy as np

from .asr_backend import TransformersCudaBackend
from .audio import MicStream, SystemAudioStream, VADConfig
from .streaming import StreamingConfig, StreamingSession


def make_stream(source: str):
    if source == "system":
        return SystemAudioStream(vad=VADConfig())
    return MicStream(vad=VADConfig())


def stdin_reader(q: "queue.Queue[str]"):
    for line in sys.stdin:
        line = line.strip()
        if line:
            q.put(line)
    q.put("QUIT")  # stdin closed -- treat like an explicit quit


def run_one_utterance(backend, tokenizer, cfg, args, cmd_q: "queue.Queue[str]"):
    """Capture audio until a STOP/QUIT arrives, then return (final_text, quit_requested)."""
    mic = make_stream(args.source)
    mic.start()
    session = StreamingSession(
        backend, tokenizer, dictionary_context=args.context, language=args.language, config=cfg
    )
    t_start = time.perf_counter()
    print("[sidecar] START", file=sys.stderr, flush=True)

    quit_requested = False
    while True:
        mic.poll()
        if mic.speech_active:
            session.notify_speech_onset(mic.speech_onset_t)
            session.notify_silence_ms(0)
        else:
            session.notify_silence_ms(mic._silence_run_ms)

        buf = mic.snapshot()
        session.tick(buf)
        # Same memory-bounding fix as the M1 CLI: trim committed audio out of the
        # buffer right after each commit instead of letting it grow with hold length.
        if session.window_start_sample > 0:
            mic.reset_buffer_from(session.window_start_sample)
            session.window_start_sample = 0

        try:
            cmd = cmd_q.get_nowait()
            if cmd == "STOP":
                break
            if cmd == "QUIT":
                quit_requested = True
                break
        except queue.Empty:
            pass

        time.sleep(0.02)

    mic.stop()
    open_tail_audio = mic.snapshot()
    final_text = session.finalize(open_tail_audio)
    elapsed = time.perf_counter() - t_start
    print(f"[sidecar] STOP  held={elapsed:.2f}s  final={final_text!r}", file=sys.stderr, flush=True)
    return final_text, elapsed, quit_requested


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    sys.stderr.reconfigure(encoding="utf-8")

    p = argparse.ArgumentParser()
    p.add_argument("--tier", choices=["0.6B", "1.7B"], default="0.6B")
    p.add_argument("--language", default=None)
    p.add_argument("--context", default="")
    p.add_argument("--decode-interval-ms", type=float, default=600)
    p.add_argument("--max-window-s", type=float, default=22.0)
    p.add_argument("--silence-commit-ms", type=float, default=700)
    p.add_argument("--agreement-depth", type=int, default=2)
    p.add_argument(
        "--source",
        choices=["mic", "system"],
        default="mic",
        help="mic = microphone (default). system = WASAPI loopback of speaker output (PRD FR-2.2).",
    )
    args = p.parse_args()

    print(f"[sidecar] source={args.source}", file=sys.stderr, flush=True)
    print(f"[sidecar] loading Qwen3-ASR-{args.tier} on CUDA...", file=sys.stderr, flush=True)
    backend = TransformersCudaBackend(tier=args.tier)
    print(f"[sidecar] model loaded in {backend.load_ms:.0f} ms, VRAM {backend.vram_mb():.0f} MB", file=sys.stderr, flush=True)
    backend.decode(np.zeros(16000, dtype=np.float32), context="")  # warmup, keeps it off the first-hold path
    tokenizer = backend._model.processor.tokenizer

    cfg = StreamingConfig(
        decode_interval_ms=args.decode_interval_ms,
        max_window_s=args.max_window_s,
        silence_commit_ms=args.silence_commit_ms,
        agreement_depth=args.agreement_depth,
    )

    cmd_q: "queue.Queue[str]" = queue.Queue()
    threading.Thread(target=stdin_reader, args=(cmd_q,), daemon=True).start()

    print("READY", flush=True)
    print("[sidecar] waiting for START", file=sys.stderr, flush=True)

    while True:
        try:
            cmd = cmd_q.get(timeout=0.1)
        except queue.Empty:
            continue

        if cmd == "QUIT":
            break
        if cmd != "START":
            continue  # ignore stray STOP/unknown commands with nothing active

        final_text, elapsed, quit_requested = run_one_utterance(backend, tokenizer, cfg, args, cmd_q)
        print(json.dumps({"type": "final", "text": final_text, "duration_s": elapsed}, ensure_ascii=False), flush=True)
        if quit_requested:
            break

    print("[sidecar] exiting", file=sys.stderr, flush=True)


if __name__ == "__main__":
    main()
