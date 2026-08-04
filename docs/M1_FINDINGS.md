# M1 findings — streaming ASR de-risk spike

**Hardware:** RTX 5080, 16GB VRAM, CUDA 13.0, PyTorch 2.11+cu130, Windows 11.
**Models:** `Qwen/Qwen3-ASR-0.6B`, `Qwen/Qwen3-ASR-1.7B`, transformers backend, bf16.
**Test audio:** synthesized locally — English via Windows SAPI (David voice), Thai/EN
code-switch via edge-tts (`th-TH-PremwadeeNeural`, cloud TTS used only to generate a
throwaway test fixture, not part of the product). Not human speech, not the PRD's
M0 200/200/100-utterance set. Treat these as a single reproducible data point per
condition, not a statistically powered result.

## R1 — streaming latency: **kill criterion is hit**

The PRD's mitigation for R1 (§13) is explicit: *"if first-partial p50 > 800ms on
reference hardware with the 0.6B, fall back to a chunked non-live UX."* That
threshold is exceeded, and the reason is structural, not a tuning problem.

**Controlled decode-latency-vs-window-length sweep** (single clean `transcribe()`
call per window length, no streaming-loop overhead):

| window | 0.6B decode_ms | 0.6B RTF | 1.7B decode_ms | 1.7B RTF |
|---|---|---|---|---|
| 1s | 401 | 0.40 | 398 | 0.40 |
| 2s | 465 | 0.23 | 466 | 0.23 |
| 4s | 758 | 0.19 | 730 | 0.18 |
| 6s | 1040 | 0.17 | 958 | 0.16 |
| 8s | 1287 | 0.16 | 1236 | 0.15 |
| 12s | 1695 | 0.14 | 1747 | 0.15 |
| 18s | 2259 | 0.13 | 2313 | 0.13 |

Two findings jump out:

1. **RTF looks fine (≤0.4, well inside the ≤0.35–0.6 budget in §10.1) — but RTF is the
   wrong metric for this design.** RTF measures decode-time-per-second-of-audio for a
   single decode call. The rolling-window design (§9.4) re-decodes the *entire*
   accumulated window from scratch on every tick, so the metric that actually gates
   "does this feel live" is **absolute decode_ms vs. DECODE_INTERVAL (600ms
   default)**. By ~4s into an utterance, one decode already takes longer than the
   interval; by 8s it's more than double. The system doesn't fail gracefully here —
   it falls permanently behind, because every subsequent tick has to decode an
   even-larger window than the last while already being late.

2. **Model tier barely matters.** 0.6B and 1.7B post near-identical decode_ms at every
   window length. At batch size 1 on this GPU, autoregressive generation step count
   (proportional to transcript length) dominates cost, not parameter count. This
   directly resolves PRD §9.3's tiering rationale for *this specific bottleneck*:
   picking 0.6B for streaming "speed" buys effectively nothing — the fix has to be
   architectural, not a smaller model.

**End-to-end streaming-loop run** (real pipeline, `siang_stream.cli`, 18s English
utterance, warmup decode excluded from measurement) confirms the same pattern:
tick 1 lands at 198–401ms (fine), but by tick 6–9 individual ticks take 1.2–2.3s.
`first_partial_ms` measured 708–1124ms across runs — over the 400ms p50 target and
close to or over the 800ms kill criterion depending on run.

**Root cause:** no KV-cache reuse across ticks. Each tick re-runs the audio encoder
and re-generates the full hypothesis autoregressively from scratch. This is exactly
open question §15 Q1 ("do we need to reuse KV cache from the streaming decodes?") —
the answer is **yes, this is required, not optional**, if the rolling-re-decode
approach is to hit the latency budget on hardware this fast.

### Recommendation

Do not proceed to M2's live pill overlay against the current design as specified.
Two paths, not mutually exclusive:

- **(a) Fix the architecture**: cap the re-decode window much more aggressively
  (e.g. 2–3s hard commit boundaries) and/or implement real KV-cache reuse across
  ticks (feed only the new audio chunk + cached encoder/decoder state, not the
  whole window) before building the pill UI. This is materially more engineering
  than §9.4 describes and should be re-scoped as its own spike.
- **(b) Take the PRD's own fallback**: ship a chunked non-live UX (waveform-only
  while speaking, text appears on commit/release) for v1, and revisit live partials
  once (a) is derisked separately. This matches the PRD's own stated kill-criterion
  response (§13, R1) and doesn't block the rest of M2 (hotkey, injection, overlay
  chrome) from proceeding now.

Given the M2+ milestones (hotkey capture, text injection, overlay) don't depend on
live partials being fast, recommend **(b)** now and treat KV-cache-reuse streaming
as a parallel, separately-gated spike — not a blocker for the rest of the app.

## R2 — Thai token-agreement behavior: **partially characterized, one new finding**

**The LocalAgreement-2 commit gate works as designed.** In the Thai/code-switch
test run, tick 2's hypothesis (`ต้องดิพล...`, mid-transliteration of "deploy") was
overwritten at tick 3 (`ต้องดิปลอย...` — a different consonant, พ→ป) rather than
simply extended. Because `agreed_len=0` at both ticks, nothing was committed while
the hypothesis was still unstable — the safety mechanism correctly withheld
commitment instead of leaking the garbled mid-syllable form into committed
(supposedly-permanent) text. This is the intended behavior from §9.4/R2's mitigation
and it held up on the one case tested.

**A more serious, separate issue surfaced: English technical terms are not
preserved.** FR-3.2's acceptance criterion is "no dropped or transliterated English
terms in ≥90% of utterances." In the one code-switch utterance tested
("ต้อง deploy ก่อน แล้วค่อย check log นะ เดี๋ยวเปิด pull request ให้ reviewer ดู
แล้ว commit เข้า repository ของ scraper"), **0 of 7 English technical terms were
preserved in Latin script** without context biasing — all were phonetically
transliterated into Thai script, and two ("commit" → "คือมี", "repository" →
"รูปพอร์ทัล") were transliterated to the point of being unrecognizable, not just
non-Latin.

Testing FR-5.1's dictionary/context-biasing mechanism against the same audio:
adding the 7 terms as context text preserved exactly 1 of 7 ("pull request") in
Latin script; the other 6 were transliterated identically to the no-context run.
Context biasing measurably changes output (it isn't a no-op) but is far from
sufficient on its own to hit FR-3.2/FR-5.1's ≥80–90% targets, at least on this
single data point.

Caveat: this is TTS-synthesized Thai speech from one voice, one utterance, not the
PRD's M0 50-utterance code-switch set, and TTS pronunciation of English loanwords
may not match how a real bilingual speaker code-switches. This finding should be
treated as "worth building the real M0 test set before assuming FR-3.2 is on
track," not as a final measurement.

### Recommendation

Build the real M0 Thai/code-switch test set before further streaming work depends
on FR-3.2 being solved — this looks like it needs dedicated attention (stronger
context biasing, possibly per-clause language-tag hinting, or accepting looser
targets) rather than being a side effect of getting streaming/latency right.

## What's not yet tested

- Real human speech (mic input) — this spike only validates the pipeline mechanics
  with synthesized audio; a person needs to actually speak into it.
- Sustained multi-minute sessions, memory growth, VRAM release on model switch.
- The 20 min max-duration path, hard-window-overflow commit-through-silence logic
  (implemented per §9.4 but not exercised — the 18s test utterance never hit
  `MAX_WINDOW`).
- macOS/MLX backend — Windows/CUDA only per current scope.
