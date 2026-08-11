# Siang — M1 de-risk spike

This is Milestone 1 from the [PRD](docs/PRD.md): prove or kill the custom
streaming ASR layer (§9.4) *before* any UI/Tauri work, because it's the
highest-severity risk (R1) in the project.

Qwen3-ASR's official streaming requires vLLM, which doesn't run natively on
Windows or macOS (§2.1) — so this reimplements a LocalAgreement-N rolling-window
re-decode on top of the offline `transcribe()` API.

## Layout

```
m1_spike/siang_stream/
  asr_backend.py   ASRBackend interface + transformers/CUDA implementation
  audio.py         mic capture -> 16kHz mono ring buffer + energy VAD
  streaming.py     rolling-window re-decode / LocalAgreement commit loop (§9.4)
  cli.py           headless CLI: mic -> streaming -> stdout (the M1 deliverable)
```

## Setup

```bash
pip install -r requirements.txt
```

Requires an NVIDIA GPU with CUDA. First run downloads the model weights from
Hugging Face (`Qwen/Qwen3-ASR-0.6B` or `-1.7B`) — the only network activity.

## Run

```bash
python -m siang_stream.cli --tier 1.7B --duration 12 --json-log runs/latest.json
```

Omit `--duration` to run interactively (press ENTER to stop). Add
`--language Thai` to force language, or `--context "AEROTHAI, ADS-B"` to bias
decoding toward dictionary terms.

### System audio (`--source`)

An early look at PRD §7.2/FR-2.1 (Capture Mode) — the real thing (transcript
panel, export, `[You]`/`[Them]` UI) is scoped for M3; this just wires WASAPI
loopback into the same single-stream pipeline to confirm it works before
that's built.

```bash
python -m siang_stream.cli --tier 1.7B --source system --duration 15   # speaker output only
python -m siang_stream.cli --tier 1.7B --source both --duration 15     # mic + system, independently
```

`--source system`/`both` uses `soundcard` for WASAPI loopback capture — no
virtual audio device (BlackHole/VB-Cable) needed, matching FR-2.2. Stock
`sounddevice`'s bundled PortAudio doesn't expose WASAPI's loopback flag on
this machine, which is why this is a separate dependency rather than reusing
`MicStream`'s backend.

`--source both` runs two fully independent `StreamingSession`s (mic vs.
system), not audio mixing — matching FR-2.1's "dual-channel, each transcribed
independently" design. Both share the one loaded GPU model, so decode calls
for the two sources queue behind each other rather than running concurrently;
expect each source's effective decode interval to roughly double.

## Test fixtures

No live mic input is available in an automated/headless run, so speech is
synthesized locally for testing (`m1_spike/fixtures/`, gitignored):

```bash
# English — Windows SAPI (fully local, ships with Windows)
python -c "
import pyttsx3
engine = pyttsx3.init()
engine.save_to_file('...', 'fixtures/en_test.wav')
engine.runAndWait()
"

# Thai / code-switch — no local Thai voice available on this machine, so this
# used edge-tts (cloud) as a one-time test-fixture generator only, not part
# of the product's runtime.
python -m edge_tts --voice th-TH-PremwadeeNeural --text "..." --write-media fixtures/th.mp3
```

Then replay through the real pipeline with `--input-wav`:

```bash
python -m siang_stream.cli --tier 1.7B --input-wav fixtures/en_test.wav --json-log runs/latest.json
```

## What this is de-risking

- **R1** — is first-partial latency anywhere near the PRD's 400ms p50 / 800ms
  kill-criterion target on real hardware, using offline re-decode instead of
  native streaming?
- **R2** — does token-level LocalAgreement produce visible garbage on Thai,
  where the tokenizer may split mid-syllable and there are no word delimiters?

Findings go in `docs/M1_FINDINGS.md`.
