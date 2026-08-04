# PRD — Siang (เสียง)
**A local-first, cross-platform voice dictation app: Wispr Flow's UX, Qwen3-ASR's brain, nothing leaves the machine.**
| Field | Value |
|---|---|
| Codename | Siang (เสียง — "voice/sound") — placeholder, rename before launch |
| Version | 1.0 (PRD) |
| Date | 2026-08-04 |
| Owner | Warit |
| Status | Draft for review |
| Reference product | Wispr Flow (macOS / Windows / iOS / Android) |
| Target platforms (v1) | macOS 14+ (Apple Silicon), Windows 11 (x64, NVIDIA) |
| Languages (v1) | English, Thai, and EN↔TH code-switching |
---
## 1. TL;DR
Siang clones Wispr Flow's interaction model — hold a hotkey, speak, get clean text at your cursor in any app — but replaces the cloud transcription service with **Qwen3-ASR running locally** on the user's GPU (CUDA on Windows, MPS/MLX on Apple Silicon). It adds two things Wispr Flow does not have:
1. **System audio capture** — transcribe what's coming *out* of the machine (meetings, videos, calls), not just the microphone.
2. **Live partial results** — text appears as you speak, not after you release the key.
The wedge is privacy plus Thai. Wispr Flow is cloud-only with no offline mode, requiring a constant internet connection because all speech recognition happens on remote servers, priced at $15/month, and it captures screenshots of the screen to power AI features, which many users find intrusive. Siang is offline, one-time-cost, and screenshot-free — and Qwen3-ASR's Thai is meaningfully better than what generic multilingual cloud ASR gives Thai speakers today.
---
## 2. Why this is buildable now (validated assumptions)
Everything below was verified rather than assumed, because the whole design hangs on it.
| Assumption | Status | Detail |
|---|---|---|
| Qwen3-ASR has open weights | ✅ Confirmed | Released January 30, 2026 under Apache 2.0. Two ASR sizes: `Qwen3-ASR-0.6B` and `Qwen3-ASR-1.7B`, plus `Qwen3-ForcedAligner-0.6B`. |
| Thai is supported | ✅ Confirmed | Thai (`th`) is one of the 30 supported languages. The two ASR models support 52 languages and dialects, comprising 30 languages and 22 Chinese dialects. |
| Code-switching works | ✅ Confirmed | The model handles multilingual code-switching within a single utterance without manual language selection. |
| Streaming is supported | ⚠️ Confirmed **with a critical caveat** | Both models support streaming/offline unified inference and single speech up to 20 minutes — but in the official toolkit, streaming inference is only available with the vLLM backend, and does not support batch inference or returning timestamps. |
| vLLM runs on Windows | ❌ **No** | vLLM does not officially support Windows, has never had it, and there is no public roadmap. The working paths are WSL2, Docker Model Runner with a WSL2 backend, and a community fork (SystemPanic/vllm-windows). None is acceptable as a hard dependency for a consumer desktop app. |
| Apple Silicon path exists | ✅ Confirmed | `qwen3-asr-mlx` on PyPI: on-device via MLX, no server and no network during inference, no PyTorch or transformers dependency, with context and hotwords through Qwen3-ASR's official system-prompt format and automatic chunking for long audio up to 20 minutes. Weights at `mlx-community/Qwen3-ASR-1.7B-bf16`. |
| CPU fallback exists | ✅ Confirmed | `antirez/qwen-asr`: pure C implementation needing only BLAS (Accelerate on macOS, OpenBLAS on Linux), with a streaming mode for incremental output on live audio and memory-mapped BF16 weights. |
### 2.1 The load-bearing architectural consequence
**We cannot use Qwen3-ASR's official streaming implementation.** It requires vLLM; vLLM requires Linux. Shipping WSL2 as a prerequisite on Windows and having no path at all on macOS is a non-starter.
**Therefore Siang implements its own streaming layer** (§9.4) on top of the *offline* inference APIs — the transformers backend on CUDA, MLX on Apple Silicon. This is a rolling-window re-decode with a token-agreement commit policy. It is more work, but it makes streaming behavior *identical* on both platforms and removes vLLM from the dependency tree entirely.
Optional escape hatch: power users on Linux or WSL2 can point Siang at a `qwen-asr-serve` endpoint for true native streaming. This is a settings toggle, not the default (FR-11.4).
---
## 3. Problem statement
Voice dictation is finally good enough to beat typing, but every good product is a subscription that ships your voice to someone else's servers.
**Three concrete user problems:**
1. **Confidentiality blocks adoption.** Anyone under NDA, handling patient data, working on unreleased product, or in a regulated state enterprise cannot pipe internal conversation to a US SaaS. Wispr Flow's screenshot-based context feature makes this worse, not better.
2. **Thai speakers are second-class.** Cloud dictation tools nominally support 100+ languages, but Thai quality is inconsistent, and EN↔TH code-switching — the actual way bilingual Thai professionals speak — is usually mangled.
3. **Nobody transcribes the other direction.** Every dictation tool captures the mic. None of them capture system audio, so the entire "what did that person on the call just say" use case is unserved by dictation tools and served only by heavyweight meeting-notetaker SaaS.
---
## 4. Goals and non-goals
### 4.1 Goals
| # | Goal | Success metric |
|---|---|---|
| G1 | Match Wispr Flow's core dictation loop | Hotkey → speak → polished text at cursor, in any app, with no context switch |
| G2 | 100% local inference | Zero network egress during transcription, provable via packet capture in QA |
| G3 | Live partial results | First partial token visible ≤ 400 ms after speech onset |
| G4 | Perceptibly instant commit | p50 ≤ 500 ms from hotkey release to text injected (15 s utterance) |
| G5 | Genuine cross-platform parity | Same feature set, same UI, same latency class on Windows/CUDA and macOS/MPS |
| G6 | Thai as a first-class language | Thai-aware formatting, segmentation, and injection — not English rules applied to Thai text |
| G7 | System audio transcription | Capture and live-transcribe output audio with no virtual audio device install |
### 4.2 Non-goals (v1)
- Mobile apps (iOS/Android). Wispr Flow has them; we don't need them to prove the thesis.
- Cloud sync of dictionary/history across devices. Local-first is the point; sync is a v3 conversation and must be E2E-encrypted if it ever happens.
- Speaker diarization. Deliberately deferred — see §9.9.
- Languages beyond EN/TH. The model supports 30; we only *test and tune* two. Others ship as "unsupported, may work."
- Real-time translation.
- Any telemetry beyond a local, user-viewable, opt-in-to-share crash log.
- Screenshot-based context. Explicitly rejected on privacy grounds.
---
## 5. Users
**P1 — Warit-type engineer (primary).** Works at a state enterprise or on client code. Bilingual, code-switches constantly ("ต้อง deploy ก่อน แล้วค่อย check log"). Has an RTX GPU on the work desktop and an M-series MacBook. Cannot use cloud tools for internal work. Wants to dictate into Cursor, Slack, Notion, and a terminal. Values the local-only guarantee more than polish.
**P2 — The privacy-constrained professional.** Lawyer, clinician, journalist, therapist. Dictates notes containing information that legally may not be transmitted. Non-technical: needs one-click install, needs the model download to just happen, needs to never see the word "backend."
**P3 — The meeting attendee.** Sits in Zoom/Meet/Teams calls in mixed Thai and English. Wants a live transcript panel of the call — both their mic and the incoming audio — that stays on their laptop. This persona is served entirely by Capture Mode (§7.2) and would not otherwise buy a dictation app.
---
## 9. Technical architecture (excerpt — full detail in the working PRD shared in chat)
Three processes: Tauri 2 shell (Rust core + WebView UI), in-shell Rust audio capture, and a Python ASR sidecar (Qwen3-ASR + streaming orchestrator + optional ForcedAligner/cleanup LLM). See §9.4 for the streaming design this repo's M1 spike (`m1_spike/`) validates, and [M1_FINDINGS.md](M1_FINDINGS.md) for results.

**Full PRD text (all sections, milestones, risk register, and appendices) was provided in-conversation and is the source of truth; this file is a working excerpt for repo context, not a replacement.**
