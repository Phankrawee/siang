# siang pill overlay

The pill overlay from PRD §8.2 — a frameless, transparent, always-on-top,
non-activating Tauri window. Not wired to the real hotkey/ASR backend yet;
this is the visual/interaction layer, built and verified standalone first.

## Run

```bash
npm install
npm run tauri dev
```

## Design verification without a screenshot channel

This was built and checked without ever getting a real screenshot of it
running (the dev environment it was built in couldn't composite the Browser
pane, and a Tauri window is a native OS window regardless). Verified instead
via:
- `window.siangDemo.cycle()` (or press `D`) in a plain browser tab open on
  `src/index.html` served over HTTP — runs a scripted walkthrough of every
  state.
- DOM/computed-style inspection (`getComputedStyle`, `matches()`,
  `cssRules`) to confirm state-driven CSS actually applies, mixed Thai/English
  text gets wrapped in the right font-stack span, and geometry transitions
  hit their target values.
- `cargo build` + actually launching `pill.exe` and checking its real window
  bounds via UI Automation, which is what caught a real bug: the initial
  window-centering math used the *idle* pill width (180px) instead of the
  actual native window size (720px), and separately hit a coordinate-space
  mismatch between `SPI_GETWORKAREA` and Tauri's own monitor API on a
  4-monitor mixed-DPI setup. Fixed by using Tauri's `primary_monitor()`
  consistently instead of mixing Win32 work-area queries with Tauri's own
  physical-pixel APIs.

**Multi-monitor/DPI positioning has not been visually confirmed** on hardware
more usual than the 4-monitor mixed-scale-factor machine this was built on.
If the pill doesn't land bottom-center of your primary display, that's the
first thing to check in `src-tauri/src/lib.rs`'s `position_bottom_center()`.

## What's not done yet

- Not wired to `hotkey_inject.exe` / the ASR sidecar (`m2_spike/`, `m1_spike/`)
  -- `window.siangPill` is the intended API surface for that; next step is
  emitting Tauri events from Rust (recording state, live waveform RMS,
  streamed committed/provisional text) instead of the JS-only demo harness.
- Draggable repositioning exists (`data-tauri-drag-region`) but position
  isn't persisted per display (§8.2 asks for persistence).
- macOS not attempted.
