//! PRD R4 spike: hotkey capture + text injection as direct platform bindings,
//! standalone -- no Tauri. Answers "does this even work reliably" before the
//! bigger Tauri shell build (§9.6/§9.7, R4's mitigation).
//!
//! Modes:
//!   hotkey_inject.exe
//!       Installs a WH_KEYBOARD_LL hook. Hold Right Ctrl = push-to-talk;
//!       double-tap Right Shift = toggle. On release/toggle-off, injects a
//!       test payload (alternating English/Thai) into whatever window has
//!       focus, via clipboard+synthetic-paste (§9.7 strategy A).
//!
//!   hotkey_inject.exe --simulate-after-ms 1500
//!       Same as above, but after installing the hook this same process also
//!       sends itself a synthetic Right Ctrl down+up via SendInput after the
//!       given delay -- global LL hooks see synthetic SendInput events same
//!       as real ones, so this end-to-ends the whole path with no human at
//!       the keyboard. Useful for scripted testing: launch this, focus
//!       Notepad, and it self-triggers.
//!
//!   hotkey_inject.exe --test-inject "<text>"
//!       Skips the hook entirely; just runs the clipboard+paste injection
//!       once against the current foreground window and exits. Fastest way
//!       to test the injection path (incl. Thai round-trip) in isolation.
//!
//!   hotkey_inject.exe --focus-click-inject "<window title substring>" "<text>"
//!       For scripted testing without a human at the keyboard: finds a window
//!       by title substring, sends a real synthetic mouse click into it (not
//!       SetForegroundWindow -- Windows' foreground-lock protection silently
//!       ignores that API when called from an unrelated process with no
//!       recent input association; a genuine click is treated as real input
//!       and actually changes focus), then runs the injection.

#![allow(unsafe_op_in_unsafe_fn)]

mod sidecar;

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use sidecar::Sidecar;

use windows::Win32::Foundation::{HANDLE, HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Diagnostics::Debug::Beep;
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, SetFocus, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT,
    MOUSE_EVENT_FLAGS, VIRTUAL_KEY, VK_CONTROL, VK_RCONTROL, VK_RSHIFT, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DispatchMessageW, EnumWindows, GetMessageW,
    GetWindowRect, GetWindowTextW, IsWindowVisible, RegisterClassW, SetCursorPos,
    SetWindowsHookExW, ShowWindow, TranslateMessage, CW_USEDEFAULT, HHOOK,
    KBDLLHOOKSTRUCT, MSG, SW_SHOW, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WNDCLASSW,
    WS_BORDER, WS_CHILD, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};
use windows::core::w;

static RECORDING: AtomicBool = AtomicBool::new(false);
static PAYLOAD_INDEX: AtomicU32 = AtomicU32::new(0);
static LAST_RSHIFT_TAP_MS: AtomicU32 = AtomicU32::new(0);
// Timestamp of the most recent VK_RCONTROL keydown (including auto-repeat).
// A pending key-up checks this after a short delay to tell "genuinely
// released" apart from "release+press blip from a virtual/remote input path".
static LAST_RCONTROL_DOWN_MS: AtomicU32 = AtomicU32::new(0);
// When the current hold genuinely started, and when the last genuine stop
// happened -- purely for the diagnostic gap logging below.
static HOLD_STARTED_AT_MS: AtomicU32 = AtomicU32::new(0);
static LAST_STOP_AT_MS: AtomicU32 = AtomicU32::new(0);

// Set once in main() before the hook is installed. None means no sidecar was
// wired up (e.g. Python isn't available) -- falls back to the alternating test
// payloads so the hotkey/injection mechanism can still be exercised on its own.
static SIDECAR: Mutex<Option<Sidecar>> = Mutex::new(None);

// Kept process-relative so we don't need a real clock in the hook callback path.
static START: Mutex<Option<Instant>> = Mutex::new(None);

const DOUBLE_TAP_WINDOW_MS: u32 = 400;
// Some virtual/remote keyboard input (observed: a real-world case likely involving
// Steam-style remote input passthrough) emulates a "held" key as repeated release+
// press pairs rather than true OS auto-repeat -- each pair looks identical to a
// real tap-and-release unless we bridge the gap. Bumped up from an initial 80ms,
// which wasn't enough to bridge whatever gap this specific input path uses --
// see the "[hotkey] gap since last stop" log line to measure the real value and
// tune this further if 250ms still isn't enough.
const RELEASE_DEBOUNCE_MS: u32 = 250;

fn beep_start() {
    std::thread::spawn(|| unsafe { let _ = Beep(880, 90); });
}
fn beep_stop() {
    std::thread::spawn(|| unsafe { let _ = Beep(440, 130); });
}

// Alternating test payloads: plain English, then Thai with combining vowels/tone
// marks (PRD's own round-trip example strings, §7.1's FR-1.5 acceptance criterion).
const PAYLOADS: [&str; 2] = ["the ADS-B feed is dropping packets", "เชี่ยวชาญ ก็ได้"];

fn now_ms() -> u32 {
    let mut guard = START.lock().unwrap();
    let start = guard.get_or_insert_with(Instant::now);
    start.elapsed().as_millis() as u32
}

fn next_payload() -> &'static str {
    let i = PAYLOAD_INDEX.fetch_add(1, Ordering::SeqCst) as usize;
    PAYLOADS[i % PAYLOADS.len()]
}

/// Real recording start: tell the sidecar to start capturing mic audio. Runs on
/// its own thread since writing to the child's stdin, while normally fast, must
/// never risk blocking the LL hook callback.
fn sidecar_notify_start() {
    std::thread::spawn(|| {
        if let Some(sc) = SIDECAR.lock().unwrap().as_mut() {
            sc.start();
        }
    });
}

/// Real recording stop: get the actual transcription from the sidecar and inject
/// it. Falls back to the alternating test payload if there's no sidecar wired up
/// or it failed to respond, so the hotkey/injection mechanism alone can still be
/// exercised without Python running (PRD §10.3: no failure should be silent).
fn sidecar_notify_stop_and_inject() {
    std::thread::spawn(|| {
        let text = SIDECAR.lock().unwrap().as_mut().and_then(Sidecar::stop_and_get_text);
        let text = match text {
            Some(t) if !t.trim().is_empty() => t,
            Some(_) => {
                eprintln!("[inject] sidecar returned an empty transcription (silence during the hold?) -- nothing to inject");
                return;
            }
            None => {
                eprintln!("[inject] no sidecar response -- falling back to the test payload");
                next_payload().to_string()
            }
        };
        match inject_text(&text) {
            Ok(elapsed) => eprintln!("[inject] OK  {:>4}ms  {:?}", elapsed.as_millis(), text),
            Err(e) => eprintln!("[inject] FAILED: {e}"),
        }
    });
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        let vk = VIRTUAL_KEY(kb.vkCode as u16);
        let msg = wparam.0 as u32;

        if vk == VK_RCONTROL {
            if msg == WM_KEYDOWN {
                let t = now_ms();
                LAST_RCONTROL_DOWN_MS.store(t, Ordering::SeqCst);
                if !RECORDING.swap(true, Ordering::SeqCst) {
                    HOLD_STARTED_AT_MS.store(t, Ordering::SeqCst);
                    let last_stop = LAST_STOP_AT_MS.load(Ordering::SeqCst);
                    let gap = if last_stop == 0 { None } else { Some(t.saturating_sub(last_stop)) };
                    eprintln!("[hotkey] push-to-talk: recording START  (gap since last stop: {gap:?} ms)");
                    beep_start();
                    sidecar_notify_start();
                }
            } else if msg == WM_KEYUP {
                let release_t = now_ms();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(RELEASE_DEBOUNCE_MS as u64));
                    if LAST_RCONTROL_DOWN_MS.load(Ordering::SeqCst) > release_t {
                        // A new keydown arrived after this keyup -- was a repeat/remote-input
                        // blip, not a real release. Still recording; do nothing.
                        eprintln!("[hotkey] (debounced a release+press blip, still recording)");
                        return;
                    }
                    if RECORDING.swap(false, Ordering::SeqCst) {
                        let t = now_ms();
                        LAST_STOP_AT_MS.store(t, Ordering::SeqCst);
                        let held_for = t.saturating_sub(HOLD_STARTED_AT_MS.load(Ordering::SeqCst));
                        eprintln!("[hotkey] push-to-talk: recording STOP -> injecting  (held for {held_for} ms)");
                        beep_stop();
                        sidecar_notify_stop_and_inject();
                    }
                });
            }
        } else if vk == VK_RSHIFT && msg == WM_KEYDOWN {
            let t = now_ms();
            let last = LAST_RSHIFT_TAP_MS.swap(t, Ordering::SeqCst);
            if t.saturating_sub(last) <= DOUBLE_TAP_WINDOW_MS && last != 0 {
                let now_recording = !RECORDING.load(Ordering::SeqCst);
                RECORDING.store(now_recording, Ordering::SeqCst);
                if now_recording {
                    eprintln!("[hotkey] toggle: recording START");
                    beep_start();
                    sidecar_notify_start();
                } else {
                    eprintln!("[hotkey] toggle: recording STOP -> injecting");
                    beep_stop();
                    sidecar_notify_stop_and_inject();
                }
                LAST_RSHIFT_TAP_MS.store(0, Ordering::SeqCst);
            }
        }
    }
    CallNextHookEx(HHOOK(std::ptr::null_mut()), code, wparam, lparam)
}

/// §9.7 strategy A: save clipboard, set new text, synthetic Ctrl+V, restore clipboard.
fn inject_text(text: &str) -> windows::core::Result<Duration> {
    let t0 = Instant::now();
    unsafe {
        let saved = get_clipboard_text();

        set_clipboard_text(text)?;
        send_ctrl_v();
        std::thread::sleep(Duration::from_millis(80)); // let the target app consume the paste

        match saved {
            Some(s) => {
                set_clipboard_text(&s)?;
            }
            None => {
                // Nothing to restore -- leave our text rather than risk an empty
                // OpenClipboard/EmptyClipboard cycle racing the target app's own
                // clipboard access right after the paste.
            }
        }
    }
    Ok(t0.elapsed())
}

unsafe fn get_clipboard_text() -> Option<String> {
    if OpenClipboard(HWND(std::ptr::null_mut())).is_err() {
        return None;
    }
    let result = (|| {
        let handle = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
        let ptr = GlobalLock(HGLOBAL(handle.0));
        if ptr.is_null() {
            return None;
        }
        let wide_ptr = ptr as *const u16;
        let mut len = 0usize;
        while *wide_ptr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(wide_ptr, len);
        let s = String::from_utf16_lossy(slice);
        let _ = GlobalUnlock(HGLOBAL(handle.0));
        Some(s)
    })();
    let _ = CloseClipboard();
    result
}

unsafe fn set_clipboard_text(text: &str) -> windows::core::Result<()> {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    let bytes = wide.len() * std::mem::size_of::<u16>();

    let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes)?;
    let ptr = GlobalLock(hmem);
    if ptr.is_null() {
        return Err(windows::core::Error::from_win32());
    }
    std::ptr::copy_nonoverlapping(wide.as_ptr() as *const c_void, ptr, bytes);
    let _ = GlobalUnlock(hmem);

    OpenClipboard(HWND(std::ptr::null_mut()))?;
    let _ = EmptyClipboard();
    SetClipboardData(CF_UNICODETEXT.0 as u32, HANDLE(hmem.0))?;
    let _ = CloseClipboard();
    Ok(())
}

fn key_input(vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

unsafe fn send_ctrl_v() {
    let inputs = [
        key_input(VK_CONTROL, KEYBD_EVENT_FLAGS(0)),
        key_input(VK_V, KEYBD_EVENT_FLAGS(0)),
        key_input(VK_V, KEYEVENTF_KEYUP),
        key_input(VK_CONTROL, KEYEVENTF_KEYUP),
    ];
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

fn mouse_input(flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// A real (SendInput-driven) left click at the given screen point. Distinct from
/// SetForegroundWindow, which Windows silently ignores when the caller has no
/// association with recent input -- this actually changes focus, the same way a
/// human clicking the window would.
unsafe fn click_at(x: i32, y: i32) {
    let _ = SetCursorPos(x, y);
    std::thread::sleep(Duration::from_millis(30));
    let inputs = [mouse_input(MOUSEEVENTF_LEFTDOWN), mouse_input(MOUSEEVENTF_LEFTUP)];
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

unsafe extern "system" fn enum_windows_proc(hwnd: windows::Win32::Foundation::HWND, lparam: LPARAM) -> windows::Win32::Foundation::BOOL {
    let ctx = &mut *(lparam.0 as *mut FindWindowCtx);
    if !IsWindowVisible(hwnd).as_bool() {
        return true.into();
    }
    let mut buf = [0u16; 512];
    let len = GetWindowTextW(hwnd, &mut buf);
    if len == 0 {
        return true.into();
    }
    let title = String::from_utf16_lossy(&buf[..len as usize]);
    if title.to_lowercase().contains(&ctx.needle) {
        ctx.found = Some(hwnd);
        return false.into(); // stop enumeration
    }
    true.into()
}

struct FindWindowCtx {
    needle: String,
    found: Option<windows::Win32::Foundation::HWND>,
}

fn find_window_by_title(substring: &str) -> Option<windows::Win32::Foundation::HWND> {
    let mut ctx = FindWindowCtx { needle: substring.to_lowercase(), found: None };
    unsafe {
        let _ = EnumWindows(Some(enum_windows_proc), LPARAM(&mut ctx as *mut _ as isize));
    }
    ctx.found
}

/// Self-contained paste-mechanism test: creates our own tiny window with a plain
/// Win32 EDIT control (no external app, no cross-process focus/tab-merging
/// surprises like modern Notepad's single-instance tabbing), gives it real focus,
/// runs the same clipboard+SendInput injection path used against any other app,
/// and reads the result straight back via GetWindowTextW.
unsafe extern "system" fn def_wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn gui_selftest(text: &str) -> windows::core::Result<()> {
    use std::sync::mpsc;
    let (tx, rx) = mpsc::channel();

    std::thread::spawn(move || unsafe {
        let hinstance = GetModuleHandleW(None).unwrap();
        let class_name = w!("SiangSelfTestWindow");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(def_wnd_proc),
            hInstance: HINSTANCE(hinstance.0),
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            Default::default(),
            class_name,
            w!("Siang self-test window"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            500,
            300,
            None,
            None,
            HINSTANCE(hinstance.0),
            None,
        )
        .unwrap();

        let edit_hwnd = CreateWindowExW(
            Default::default(),
            w!("EDIT"),
            w!(""),
            WS_CHILD | WS_VISIBLE | WS_BORDER,
            10,
            10,
            460,
            240,
            hwnd,
            None,
            HINSTANCE(hinstance.0),
            None,
        )
        .unwrap();

        let _ = ShowWindow(hwnd, SW_SHOW);

        // SetForegroundWindow is gated by which *process* is allowed to call it, not by
        // window ownership -- creating this window ourselves does NOT exempt us, and
        // the call is silently ignored here same as it was for the cross-process
        // PowerShell attempt earlier. A real synthetic mouse click is what actually
        // works (confirmed against Notepad): Windows treats SendInput-driven clicks as
        // genuine input and activates whatever window is under them.
        let mut rect = Default::default();
        let _ = GetWindowRect(edit_hwnd, &mut rect);
        let cx = (rect.left + rect.right) / 2;
        let cy = (rect.top + rect.bottom) / 2;
        click_at(cx, cy);
        let _ = SetFocus(edit_hwnd);

        tx.send(edit_hwnd.0 as usize).unwrap(); // HWND isn't Send; ship the raw pointer value instead

        // This thread's message loop must keep running for the synthetic Ctrl+V
        // keystrokes (delivered via the system input queue) to actually reach the
        // edit control -- SendInput alone doesn't deliver anything without a
        // pump on the focused window's thread.
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).into() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    });

    let edit_hwnd = HWND(rx.recv().expect("test window thread failed to start") as *mut c_void);
    std::thread::sleep(Duration::from_millis(150));

    let elapsed = inject_text(text)?;
    std::thread::sleep(Duration::from_millis(100));

    let mut buf = [0u16; 4096];
    let len = unsafe { GetWindowTextW(edit_hwnd, &mut buf) };
    let readback = String::from_utf16_lossy(&buf[..len as usize]);

    println!("[gui-selftest] injected in {}ms", elapsed.as_millis());
    if readback == text {
        println!("[gui-selftest] PASS  readback matches byte-for-byte ({} chars)", readback.chars().count());
    } else {
        println!("[gui-selftest] FAIL");
        println!("[gui-selftest]   expected={text:?}");
        println!("[gui-selftest]   actual  ={readback:?}");
    }
    Ok(())
}

fn focus_click_and_inject(title_substring: &str, text: &str) -> windows::core::Result<()> {
    let hwnd = find_window_by_title(title_substring)
        .ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?;
    unsafe {
        let mut rect = Default::default();
        GetWindowRect(hwnd, &mut rect)?;
        let cx = (rect.left + rect.right) / 2;
        let cy = (rect.top + rect.bottom) / 2;
        eprintln!("[focus-click] clicking window {hwnd:?} at ({cx}, {cy})");
        click_at(cx, cy);
        std::thread::sleep(Duration::from_millis(150));
    }
    let elapsed = inject_text(text)?;
    eprintln!("[focus-click] injected in {}ms", elapsed.as_millis());
    Ok(())
}

unsafe fn send_rcontrol(down: bool) {
    let flags = if down { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_KEYUP };
    let inputs = [key_input(VK_RCONTROL, flags)];
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

fn main() -> windows::core::Result<()> {
    let args: Vec<String> = std::env::args().collect();

    if let Some(pos) = args.iter().position(|a| a == "--gui-selftest") {
        let text = args.get(pos + 1).map(String::as_str).unwrap_or(&PAYLOADS[1]);
        return gui_selftest(text);
    }

    if let Some(pos) = args.iter().position(|a| a == "--clipboard-roundtrip") {
        let text = args.get(pos + 1).map(String::as_str).unwrap_or(&PAYLOADS[1]);
        // Isolates the CF_UNICODETEXT encode/decode path from paste-into-app timing/focus
        // concerns entirely -- no target window, no SendInput, just set_clipboard_text()
        // immediately followed by get_clipboard_text() in the same process.
        unsafe {
            set_clipboard_text(text)?;
        }
        let readback = unsafe { get_clipboard_text() };
        match readback {
            Some(r) if r == text => {
                println!("[roundtrip] PASS  {} bytes in, {} bytes out", text.len(), r.len());
            }
            Some(r) => {
                println!("[roundtrip] FAIL  input={:?}  bytes={:?}", text, text.as_bytes());
                println!("[roundtrip] FAIL  output={:?}  bytes={:?}", r, r.as_bytes());
            }
            None => println!("[roundtrip] FAIL  clipboard read returned nothing"),
        }
        return Ok(());
    }

    if let Some(pos) = args.iter().position(|a| a == "--test-inject") {
        let text = args.get(pos + 1).map(String::as_str).unwrap_or(&PAYLOADS[0]);
        eprintln!("[test-inject] injecting into current foreground window: {text:?}");
        let elapsed = inject_text(text)?;
        eprintln!("[test-inject] done in {}ms", elapsed.as_millis());
        return Ok(());
    }

    if let Some(pos) = args.iter().position(|a| a == "--focus-click-inject") {
        let title = args.get(pos + 1).expect("--focus-click-inject needs a title substring");
        let text = args.get(pos + 2).map(String::as_str).unwrap_or(&PAYLOADS[0]);
        focus_click_and_inject(title, text)?;
        return Ok(());
    }

    let simulate_after_ms: Option<u64> = args
        .iter()
        .position(|a| a == "--simulate-after-ms")
        .and_then(|pos| args.get(pos + 1))
        .and_then(|v| v.parse().ok());

    let no_sidecar = args.iter().any(|a| a == "--no-sidecar");
    let sidecar_cwd = args
        .iter()
        .position(|a| a == "--sidecar-cwd")
        .and_then(|pos| args.get(pos + 1))
        .cloned()
        .unwrap_or_else(|| "../../m1_spike".to_string());
    let tier = args
        .iter()
        .position(|a| a == "--tier")
        .and_then(|pos| args.get(pos + 1))
        .cloned()
        .unwrap_or_else(|| "0.6B".to_string());
    let source = args
        .iter()
        .position(|a| a == "--source")
        .and_then(|pos| args.get(pos + 1))
        .cloned()
        .unwrap_or_else(|| "mic".to_string());

    if no_sidecar {
        eprintln!("[hotkey] --no-sidecar: hotkey+injection only, alternating test payload on release");
    } else {
        eprintln!("[hotkey] spawning ASR sidecar (cwd={sidecar_cwd}, tier={tier}, source={source})...");
        match Sidecar::spawn(&sidecar_cwd, &tier, &source) {
            Ok(sc) => *SIDECAR.lock().unwrap() = Some(sc),
            Err(e) => {
                eprintln!("[hotkey] failed to start sidecar ({e}) -- falling back to test payload on release");
                eprintln!("[hotkey] (pass --sidecar-cwd <path to m1_spike> if it's not at ../../m1_spike, or --no-sidecar to silence this)");
            }
        }
    }

    unsafe {
        let hinstance = GetModuleHandleW(None)?;
        let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), HINSTANCE(hinstance.0), 0)?;
        eprintln!("[hotkey] WH_KEYBOARD_LL installed. Hold Right Ctrl (push-to-talk) or double-tap Right Shift (toggle).");
        eprintln!("[hotkey] Ctrl+C to exit.");

        if let Some(ms) = simulate_after_ms {
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(ms));
                eprintln!("[simulate] sending synthetic Right Ctrl down+up (self-test, no human input)");
                send_rcontrol(true);
                std::thread::sleep(Duration::from_millis(300));
                send_rcontrol(false);
            });
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).into() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = windows::Win32::UI::WindowsAndMessaging::UnhookWindowsHookEx(hook);
    }
    Ok(())
}
