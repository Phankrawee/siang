# M2 spike — hotkey capture + text injection (PRD risk R4)

**What this is:** a standalone Rust binary (`m2_spike/hotkey_inject/`), no Tauri,
testing the two PRD R4 mechanisms directly per its own mitigation ("write hotkey +
injection as direct platform bindings from day one... spike both before the bigger
build"): global low-level keyboard hook (§9.6) and clipboard+paste text injection
(§9.7). Windows only, per current scope.

## Results

**Clipboard encode/decode (CF_UNICODETEXT round-trip, no target app involved):**
100% pass across English, Thai (combining vowels/tone marks), and EN/TH
code-switch text — `--clipboard-roundtrip`. This is the part most likely to
mangle Thai (UTF-16 surrogate/combining-mark handling) and it's clean.

**Paste-into-a-real-app, byte-identical Thai round-trip:** confirmed. Tested via
a self-contained Win32 EDIT control the tool creates itself (`--gui-selftest`,
added after Notepad testing turned out to be an unreliable target — see below).
15 repeated runs of `เชี่ยวชาญ ก็ได้`: 14 passed byte-identical, 1 came back empty
(no corruption, no garbled text — just nothing landed that one time). Same
result pattern on `the ADS-B feed is dropping packets` and the code-switch
string `ต้อง deploy ก่อน แล้วค่อย check log`.

**Global keyboard hook:** installs cleanly (`WH_KEYBOARD_LL`), no admin
elevation needed. Push-to-talk (Right Ctrl) and toggle (double-tap Right
Shift) logic is implemented per Appendix A's Windows defaults. Verified the
hook *fires* via self-triggered synthetic `SendInput` events
(`--simulate-after-ms`); **not yet verified against a real human keypress** --
that needs you to actually hold the key, see the "How to try it" section below.

## The one real finding worth carrying into the Tauri build

**`SetForegroundWindow` doesn't reliably work, including on your own
just-created window, called from a process with no recent-input association.**
This isn't a bug in the spike -- it's a documented Windows security behavior
(foreground-lock timeout): the OS only lets a process steal foreground focus
if it *itself* is already foreground, was launched by the foreground process,
or has otherwise received recent real input. A freshly-launched background
process calling `SetForegroundWindow` on any window -- even one it just
created -- gets silently ignored.

I hit this twice: once calling it from PowerShell targeting Notepad (paste
landed nowhere, confirmed via UI Automation readback), and again inside this
same Rust binary targeting its own freshly-created test window. Both times,
switching to a **genuine synthetic mouse click** (`SendInput` mouse
down/up at the window's screen coordinates) fixed it immediately --
Windows treats that as real input and activates whatever's under it.

**Why this doesn't block the real product:** in actual dictation use, the
target app is *already* focused -- the user is looking at Cursor/Slack/a
terminal, holds the hotkey, speaks, releases. Siang's injection code never
needs to steal foreground focus; it only needs to paste into whatever already
has it. This finding matters for **testing** the Tauri app (any automated
end-to-end test that needs to force focus onto a target app has to use a real
synthetic click, not `SetForegroundWindow`), not for the app's runtime
behavior.

## A confound, also worth knowing

Windows 11's modern Notepad is single-instance with tabs and auto-restores
your previous unsaved session on launch. Running `notepad.exe <path>` when you
already have Notepad open does **not** open a new window -- it opens (or
switches to) a tab inside your *existing* Notepad process, alongside whatever
you already had unsaved there. I hit this directly: my first "fresh" test
window turned out to share a process with a real unsaved document of yours
(pilot/controller connection records). No data was touched -- verified via
readback before doing anything further -- but it's why I stopped trusting
Notepad as an automated test target and switched to a self-contained EDIT
control (`--gui-selftest`) that this binary owns end-to-end. Worth remembering
for real M2 testing too: don't assume `notepad.exe` gives you a clean slate.

## Not yet tested

- Real human keypress on the actual global hook (push-to-talk hold, toggle
  double-tap) -- see below for how to try this yourself.
- Injection into the PRD's actual target app list (Chrome, VS Code/Cursor,
  Slack, Notion, Word, Terminal/PowerShell, a native Thai app) -- only tested
  against a plain Win32 EDIT control so far.
- The ~1-in-15 empty-paste flake's root cause. Plausible cause: my test
  harness's fixed 150ms delay between click and paste is sometimes too short
  under rapid repeated process launches; this delay doesn't exist in real
  usage (target app is already settled/focused before the user presses the
  hotkey), so it may be a test-harness artifact rather than a product risk --
  but it should be re-checked once this is wired into the real Tauri shell,
  and the product should follow §10.3's "no injection failure is silent" and
  detect/retry rather than assume success.
- macOS (`CGEventTap`, `CGEventKeyboardSetUnicodeString`) -- out of scope per
  current session.

## How to try the real hotkey yourself

```bash
cd m2_spike/hotkey_inject
cargo build
./target/debug/hotkey_inject.exe
```

Then click into any text field (Notepad, a browser address bar, this
terminal won't work since it's not a text field) and:
- **Hold Right Ctrl**, say nothing (there's no ASR wired up yet, this is just
  the hotkey+injection spike) -- on release it pastes an alternating
  English/Thai test string.
- **Double-tap Right Shift** quickly (within 400ms) to toggle instead --
  tap again to stop and inject.
- `Ctrl+C` in the terminal to exit.

Watch the terminal for `[hotkey]`/`[inject]` log lines as you press keys.
