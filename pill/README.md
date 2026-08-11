# siang — the real app

This is it: hold the hotkey, speak, release, get real text injected wherever
you're focused. Not a demo, not a spike — hook.rs, sidecar.rs, and inject.rs
here are the actual product path, merged in from the m2_spike/m1_spike
de-risking work once each piece was independently verified.

## Run

```bash
npm install
npm run tauri dev
```

First run is slow (ASR model load, ~7-50s depending on tier/cache) — watch
the terminal for `[hook] sidecar ready`. Then: click into any real text
field, **hold Right Ctrl**, speak, release. Or **double-tap Right Shift**
to toggle instead of holding.

Defaults to mic input, the 0.6B model tier. To change source/tier, edit the
`hook::install(...)` call in `src-tauri/src/lib.rs` (not yet exposed as a
runtime setting).

## What's real vs. what's still missing

**Real:** global push-to-talk/toggle hotkey, real mic (or `--source system`
in the underlying sidecar — not yet exposed here), real Qwen3-ASR
transcription, real clipboard+paste injection, real pill state driven by
actual Tauri events (`siang-listening`/`siang-processing`/`siang-success`/
`siang-error`/`siang-hidden`) — no hardcoded text anywhere in this path.

**Missing, honestly:**
- **No live partial text in the pill.** The sidecar protocol only returns a
  transcription on STOP (see `m1_spike/siang_stream/sidecar.py`), so the pill
  goes listening → processing → success/error, never shows streaming
  committed/provisional text while you're still talking. The "transcribing"
  state and mixed-script text rendering exist in the CSS/JS and are verified
  to work (see below), but nothing feeds them live text yet — wiring that up
  means extending the sidecar to emit periodic partial-decode lines during
  the hold, not just a final one.
- No live waveform feed either, for the same reason (no data source wired to
  it yet) — the bars exist and animate correctly given real RMS values (demo
  harness proves that), just nothing real pushes them during real dictation.
- Multi-monitor/DPI window positioning is unconfirmed on real hardware beyond
  the one 4-monitor mixed-DPI machine this was built on (see `git log` for
  the centering bug that got caught and fixed there).
- Tier/source/language aren't runtime-configurable; only via editing
  `lib.rs`.
- macOS not attempted.

## Design/demo harness (not the product)

`window.siangDemo.cycle()` (or press `D`) runs a scripted walkthrough of
every pill state — but **only when there's no real Tauri backend attached**
(e.g. `src/index.html` opened standalone in a browser tab). Inside the real
app (`window.__TAURI__` present), the demo never runs automatically and `D`
does nothing; the pill is driven exclusively by real events from `hook.rs`.
This split is what let the CSS/JS get verified (mixed Thai/English rendering,
state transitions, geometry) before real backend data existed, without that
verification path leaking into the actual product behavior.
