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
import os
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


def get_downloads_dir() -> str:
    user_home = os.path.expanduser("~")
    dl = os.path.join(user_home, "Downloads")
    os.makedirs(dl, exist_ok=True)
    return dl


def run_one_utterance(backend, tokenizer, cfg, args, cmd_q: "queue.Queue[str]"):
    """Capture audio until a STOP/QUIT arrives, chunking every N seconds to file to prevent RAM crash."""
    mic = make_stream(args.source)
    mic.start()
    session = StreamingSession(
        backend, tokenizer, dictionary_context=args.context, language=args.language, config=cfg
    )
    t_start = time.perf_counter()

    timestamp_str = time.strftime("%Y%m%d_%H%M%S")
    txt_filename = f"transcript_{timestamp_str}.txt"

    dl_dir = get_downloads_dir()
    downloads_path = os.path.join(dl_dir, txt_filename)

    os.makedirs("transcripts", exist_ok=True)
    local_path = os.path.join("transcripts", txt_filename)

    f_dl = open(downloads_path, "a", encoding="utf-8")
    f_local = open(local_path, "a", encoding="utf-8")

    header = f"=== Transcription Session Started {time.strftime('%Y-%m-%d %H:%M:%S')} ===\n"
    f_dl.write(header)
    f_dl.flush()
    f_local.write(header)
    f_local.flush()

    print(f"[sidecar] START (source={args.source}, saving .txt to {os.path.abspath(downloads_path)})", file=sys.stderr, flush=True)

    last_rms_emit_t = 0.0
    chunk_start_t = time.perf_counter()
    chunk_index = 1
    accumulated_chunks = []

    quit_requested = False
    while True:
        got_any = mic.poll()
        now = time.perf_counter()

        # Emit RMS every ~40ms for the visualizer
        if now - last_rms_emit_t >= 0.04:
            last_rms_emit_t = now
            rms = getattr(mic, "last_rms", 0.0)
            scaled_rms = min(1.0, float(rms) * 5.0)
            print(json.dumps({"type": "rms", "rms": round(scaled_rms, 4)}), flush=True)

        if mic.speech_active:
            session.notify_speech_onset(mic.speech_onset_t)
            session.notify_silence_ms(0)
        else:
            session.notify_silence_ms(mic._silence_run_ms)

        buf = mic.snapshot()
        session.tick(buf)

        if session.window_start_sample > 0:
            mic.reset_buffer_from(session.window_start_sample)
            session.window_start_sample = 0

        # Check if N-second chunk limit reached (prevents RAM / VRAM explosion on 30-min runs)
        elapsed_chunk = now - chunk_start_t
        if elapsed_chunk >= args.chunk_duration_s:
            chunk_text = session.finalize(buf)
            if chunk_text.strip():
                clean_chunk = chunk_text.strip()
                accumulated_chunks.append(clean_chunk)

                chunk_entry = f"[{time.strftime('%H:%M:%S')}] Chunk {chunk_index} ({elapsed_chunk:.1f}s):\n{clean_chunk}\n\n"
                f_dl.write(chunk_entry)
                f_dl.flush()
                f_local.write(chunk_entry)
                f_local.flush()

                print(f"[sidecar] CHUNK {chunk_index} ({elapsed_chunk:.1f}s) -> saved .txt: {downloads_path}", file=sys.stderr, flush=True)

                combined_so_far = " ".join(accumulated_chunks)
                print(json.dumps({"type": "chunk", "text": combined_so_far, "file": downloads_path}, ensure_ascii=False), flush=True)

            # Reset audio buffer and session for next chunk to keep RAM strictly bounded
            mic.reset_buffer_from(len(buf))
            session = StreamingSession(
                backend, tokenizer, dictionary_context=args.context, language=args.language, config=cfg
            )
            chunk_index += 1
            chunk_start_t = time.perf_counter()

            try:
                import torch
                if torch.cuda.is_available():
                    torch.cuda.empty_cache()
            except Exception:
                pass
            import gc
            gc.collect()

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
    tail_text = session.finalize(open_tail_audio)
    if tail_text.strip():
        clean_tail = tail_text.strip()
        accumulated_chunks.append(clean_tail)
        tail_entry = f"[{time.strftime('%H:%M:%S')}] Chunk {chunk_index} (Final tail):\n{clean_tail}\n\n"
        f_dl.write(tail_entry)
        f_dl.flush()
        f_local.write(tail_entry)
        f_local.flush()

    footer = f"=== Session Ended {time.strftime('%Y-%m-%d %H:%M:%S')} ===\n\n"
    f_dl.write(footer)
    f_dl.close()
    f_local.write(footer)
    f_local.close()

    final_text = " ".join(accumulated_chunks).strip()
    elapsed = time.perf_counter() - t_start
    print(f"[sidecar] STOP  held={elapsed:.2f}s  saved_txt={downloads_path}  final={final_text!r}", file=sys.stderr, flush=True)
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
    p.add_argument("--chunk-duration-s", type=float, default=30.0, help="Cut transcription into N-second chunks to bound RAM/VRAM usage and write to transcript file.")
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
