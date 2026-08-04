"""
M1 headless spike CLI: mic -> streaming rolling-window decode -> stdout.

This is the PRD's M1 deliverable (§14): prove or kill the custom streaming
layer's latency (R1) before any UI work happens. Not a product surface.

Usage:
    python -m siang_stream.cli --tier 1.7B --language th --duration 12
    python -m siang_stream.cli --tier 0.6B --context "AEROTHAI, ADS-B"
"""
import argparse
import json
import sys
import time

import numpy as np

from .asr_backend import TransformersCudaBackend
from .audio import FileReplayStream, MicStream, VADConfig
from .streaming import StreamingConfig, StreamingSession

try:
    import msvcrt

    def enter_pressed() -> bool:
        return msvcrt.kbhit() and msvcrt.getch() in (b"\r", b"\n")
except ImportError:
    msvcrt = None

    def enter_pressed() -> bool:
        return False


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    sys.stderr.reconfigure(encoding="utf-8")

    p = argparse.ArgumentParser()
    p.add_argument("--tier", choices=["0.6B", "1.7B"], default="1.7B")
    p.add_argument("--language", default=None, help="e.g. English, Thai. Omit for auto LID.")
    p.add_argument("--context", default="", help="Dictionary/hotword context string.")
    p.add_argument("--duration", type=float, default=None, help="Auto-stop after N seconds (for scripted runs).")
    p.add_argument("--decode-interval-ms", type=float, default=600)
    p.add_argument("--max-window-s", type=float, default=22.0)
    p.add_argument("--silence-commit-ms", type=float, default=700)
    p.add_argument("--agreement-depth", type=int, default=2)
    p.add_argument("--json-log", default=None, help="Path to dump per-decode-tick timing as JSON.")
    p.add_argument("--input-wav", default=None, help="Replay a WAV file at real-time pace instead of using the live mic.")
    args = p.parse_args()

    print(f"[siang-m1] loading Qwen3-ASR-{args.tier} on CUDA...", file=sys.stderr)
    backend = TransformersCudaBackend(tier=args.tier)
    print(f"[siang-m1] model loaded in {backend.load_ms:.0f} ms, VRAM {backend.vram_mb():.0f} MB", file=sys.stderr)

    warmup_t0 = time.perf_counter()
    backend.decode(np.zeros(16000, dtype=np.float32), context="")
    print(f"[siang-m1] warmup decode: {(time.perf_counter() - warmup_t0)*1000:.0f} ms", file=sys.stderr)

    tokenizer = backend._model.processor.tokenizer
    cfg = StreamingConfig(
        decode_interval_ms=args.decode_interval_ms,
        max_window_s=args.max_window_s,
        silence_commit_ms=args.silence_commit_ms,
        agreement_depth=args.agreement_depth,
    )
    session = StreamingSession(backend, tokenizer, dictionary_context=args.context, language=args.language, config=cfg)

    if args.input_wav:
        mic = FileReplayStream(args.input_wav, vad=VADConfig())
        mic.start()
        print(f"[siang-m1] replaying {args.input_wav} ({mic.duration_s():.1f}s) at real-time pace...", file=sys.stderr)
    else:
        mic = MicStream(vad=VADConfig())
        mic.start()
        print("[siang-m1] recording... speak now." + ("" if args.duration else " Press ENTER to stop."), file=sys.stderr)

    t_start = time.perf_counter()
    last_printed = ""
    peak_buf_samples = [0]
    try:
        while True:
            mic.poll()
            if mic.speech_active:
                session.notify_speech_onset(mic.speech_onset_t)
                session.notify_silence_ms(0)
            else:
                session.notify_silence_ms(mic._silence_run_ms)

            buf = mic.snapshot()
            session.tick(buf)

            # Every commit shrinks window_start_sample's *meaning* (it's an offset into
            # `buf`) but not `buf` itself -- without this, mic.buf / the file-replay buffer
            # grows for the entire session length even though committed audio is never
            # decoded again. Trim it out here so peak memory is bounded by max-window-s
            # (~1-2 MB), not by dictation length.
            if session.window_start_sample > 0:
                mic.reset_buffer_from(session.window_start_sample)
                session.window_start_sample = 0

            peak_buf_samples[0] = max(peak_buf_samples[0], len(buf))

            live = session.committed_text + session.provisional_text
            if live != last_printed:
                sys.stdout.write("\r" + " " * len(last_printed) + "\r")
                sys.stdout.write(live)
                sys.stdout.flush()
                last_printed = live

            if args.duration is not None and (time.perf_counter() - t_start) >= args.duration:
                break
            if args.input_wav and mic.is_exhausted():
                break
            if args.duration is None and not args.input_wav and enter_pressed():
                break

            time.sleep(0.02)
    except KeyboardInterrupt:
        pass

    mic.stop()
    open_tail_audio = mic.snapshot()  # only the still-open window; prior segments already committed
    print("\n[siang-m1] finalizing open-tail decode...", file=sys.stderr)
    final_text = session.finalize(open_tail_audio)

    print("\n=== STREAMED (preview) ===")
    print(session.committed_text + session.provisional_text)
    print("\n=== FINAL (offline re-decode, this is what would be injected) ===")
    print(final_text)

    print(
        f"\n[siang-m1] decodes={session.decode_count} dropped_ticks={session.dropped_ticks} "
        f"first_partial_ms={session.first_partial_latency_ms} "
        f"peak_buf_s={peak_buf_samples[0]/16000:.1f} (bounded by --max-window-s={args.max_window_s})",
        file=sys.stderr,
    )

    if args.json_log:
        log = {
            "tier": args.tier,
            "load_ms": backend.load_ms,
            "vram_mb": backend.vram_mb(),
            "first_partial_latency_ms": session.first_partial_latency_ms,
            "decode_count": session.decode_count,
            "dropped_ticks": session.dropped_ticks,
            "streamed_text": session.committed_text + session.provisional_text,
            "final_text": final_text,
            "events": [
                {"decode_ms": e.decode_ms, "hyp": e.hyp, "agreed_len": e.agreed_len} for e in session.events
            ],
        }
        with open(args.json_log, "w", encoding="utf-8") as f:
            json.dump(log, f, ensure_ascii=False, indent=2)
        print(f"[siang-m1] wrote {args.json_log}", file=sys.stderr)


if __name__ == "__main__":
    main()
