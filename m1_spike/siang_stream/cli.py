"""
M1 headless spike CLI: mic/system audio -> streaming rolling-window decode -> stdout.

This is the PRD's M1 deliverable (§14): prove or kill the custom streaming
layer's latency (R1) before any UI work happens. Not a product surface.

--source system/both is an early look at PRD §7.2/FR-2.1 (Capture Mode) --
that's properly scoped for M3 with its own transcript panel/export/etc.
Here it's just wired into the same single-stream pipeline this spike already
has, one independent StreamingSession per source, to sanity-check WASAPI
loopback capture works at all before M3 builds the real thing.

Usage:
    python -m siang_stream.cli --tier 1.7B --language th --duration 12
    python -m siang_stream.cli --tier 0.6B --context "AEROTHAI, ADS-B"
    python -m siang_stream.cli --tier 1.7B --source both --duration 20
"""
import argparse
import json
import sys
import time
from dataclasses import dataclass, field

import numpy as np

from .asr_backend import TransformersCudaBackend
from .audio import FileReplayStream, MicStream, SystemAudioStream, VADConfig
from .streaming import StreamingConfig, StreamingSession

try:
    import msvcrt

    def enter_pressed() -> bool:
        return msvcrt.kbhit() and msvcrt.getch() in (b"\r", b"\n")
except ImportError:
    msvcrt = None

    def enter_pressed() -> bool:
        return False


@dataclass
class Source:
    label: str
    stream: object
    session: StreamingSession
    last_printed: str = ""
    peak_buf_samples: int = 0


def build_sources(args, backend, tokenizer, cfg) -> list:
    def new_session():
        return StreamingSession(backend, tokenizer, dictionary_context=args.context, language=args.language, config=cfg)

    if args.input_wav:
        if args.source != "mic":
            raise SystemExit("--input-wav only replaces the mic source; use --source mic (the default) with it.")
        return [Source("You", FileReplayStream(args.input_wav, vad=VADConfig()), new_session())]

    sources = []
    if args.source in ("mic", "both"):
        sources.append(Source("You", MicStream(vad=VADConfig()), new_session()))
    if args.source in ("system", "both"):
        sources.append(Source("System", SystemAudioStream(vad=VADConfig()), new_session()))
    return sources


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
    p.add_argument(
        "--source",
        choices=["mic", "system", "both"],
        default="mic",
        help="mic = microphone only (default). system = WASAPI loopback of speaker output, no "
        "virtual cable needed (PRD FR-2.2). both = independent transcription of each, labeled "
        "[You]/[System] -- matches FR-2.1's dual-channel design, not audio mixing.",
    )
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

    sources = build_sources(args, backend, tokenizer, cfg)
    multi = len(sources) > 1
    for src in sources:
        src.stream.start()
    if args.input_wav:
        print(f"[siang-m1] replaying {args.input_wav} ({sources[0].stream.duration_s():.1f}s) at real-time pace...", file=sys.stderr)
    else:
        labels = "+".join(s.label for s in sources)
        print(f"[siang-m1] capturing [{labels}]..." + ("" if args.duration else " Press ENTER to stop."), file=sys.stderr)
        if args.source in ("system", "both"):
            print(
                "[siang-m1] note: decode calls for multiple sources share one GPU model instance and "
                "run one after another, not concurrently -- each source's effective decode interval "
                "is roughly halved (or worse) in --source both vs a single source.",
                file=sys.stderr,
            )

    t_start = time.perf_counter()
    try:
        while True:
            any_live_change = False
            for src in sources:
                src.stream.poll()
                if src.stream.speech_active:
                    src.session.notify_speech_onset(src.stream.speech_onset_t)
                    src.session.notify_silence_ms(0)
                else:
                    src.session.notify_silence_ms(src.stream._silence_run_ms)

                buf = src.stream.snapshot()
                src.session.tick(buf)

                # See the M1 memory-bounding fix: trim committed audio out of the buffer
                # right after each commit so peak memory doesn't grow with dictation length.
                if src.session.window_start_sample > 0:
                    src.stream.reset_buffer_from(src.session.window_start_sample)
                    src.session.window_start_sample = 0

                src.peak_buf_samples = max(src.peak_buf_samples, len(buf))

                live = src.session.committed_text + src.session.provisional_text
                if live != src.last_printed:
                    src.last_printed = live
                    any_live_change = True

            if any_live_change:
                if multi:
                    for src in sources:
                        sys.stdout.write(f"[{src.label}] {src.last_printed}\n")
                else:
                    line = sources[0].last_printed
                    sys.stdout.write("\r" + " " * 200 + "\r")
                    sys.stdout.write(line)
                sys.stdout.flush()

            if args.duration is not None and (time.perf_counter() - t_start) >= args.duration:
                break
            if args.input_wav and sources[0].stream.is_exhausted():
                break
            if args.duration is None and not args.input_wav and enter_pressed():
                break

            time.sleep(0.02)
    except KeyboardInterrupt:
        pass

    for src in sources:
        src.stream.stop()

    print("\n[siang-m1] finalizing open-tail decode(s)...", file=sys.stderr)
    finals = {}
    for src in sources:
        open_tail_audio = src.stream.snapshot()  # only the still-open window; prior segments already committed
        finals[src.label] = src.session.finalize(open_tail_audio)

    for src in sources:
        print(f"\n=== {src.label} STREAMED (preview) ===")
        print(src.session.committed_text + src.session.provisional_text)
        print(f"\n=== {src.label} FINAL (offline re-decode, this is what would be injected) ===")
        print(finals[src.label])

    for src in sources:
        print(
            f"[siang-m1] [{src.label}] decodes={src.session.decode_count} dropped_ticks={src.session.dropped_ticks} "
            f"first_partial_ms={src.session.first_partial_latency_ms} "
            f"peak_buf_s={src.peak_buf_samples/16000:.1f} (bounded by --max-window-s={args.max_window_s})",
            file=sys.stderr,
        )

    if args.json_log:
        log = {
            "tier": args.tier,
            "load_ms": backend.load_ms,
            "vram_mb": backend.vram_mb(),
            "source": args.source,
            "sources": {
                src.label: {
                    "first_partial_latency_ms": src.session.first_partial_latency_ms,
                    "decode_count": src.session.decode_count,
                    "dropped_ticks": src.session.dropped_ticks,
                    "peak_buf_s": src.peak_buf_samples / 16000,
                    "streamed_text": src.session.committed_text + src.session.provisional_text,
                    "final_text": finals[src.label],
                    "events": [
                        {"decode_ms": e.decode_ms, "hyp": e.hyp, "agreed_len": e.agreed_len} for e in src.session.events
                    ],
                }
                for src in sources
            },
        }
        with open(args.json_log, "w", encoding="utf-8") as f:
            json.dump(log, f, ensure_ascii=False, indent=2)
        print(f"[siang-m1] wrote {args.json_log}", file=sys.stderr)


if __name__ == "__main__":
    main()
