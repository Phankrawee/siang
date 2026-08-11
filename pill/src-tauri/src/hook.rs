//! Global push-to-talk hotkey (PRD §9.6) wired to the real ASR sidecar and
//! real text injection -- drives the pill UI via Tauri events instead of the
//! JS-only demo harness. Moved here from the m2_spike/hotkey_inject spike
//! once hook+injection were independently verified working
//! (docs/M2_R4_FINDINGS.md).

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter};

use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_RCONTROL, VK_RSHIFT};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, SetWindowsHookExW, TranslateMessage, HHOOK,
    KBDLLHOOKSTRUCT, MSG, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP,
};

use crate::inject::inject_text;
use crate::sidecar::Sidecar;

static RECORDING: AtomicBool = AtomicBool::new(false);
static LAST_RSHIFT_TAP_MS: AtomicU32 = AtomicU32::new(0);
static LAST_RCONTROL_DOWN_MS: AtomicU32 = AtomicU32::new(0);
static HOLD_STARTED_AT_MS: AtomicU32 = AtomicU32::new(0);
static LAST_STOP_AT_MS: AtomicU32 = AtomicU32::new(0);
static START: Mutex<Option<Instant>> = Mutex::new(None);
static SIDECAR: Mutex<Option<Sidecar>> = Mutex::new(None);
static APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();

const DOUBLE_TAP_WINDOW_MS: u32 = 400;
// See docs/M2_R4_FINDINGS.md: some virtual/remote keyboard input paths emulate a
// held key as repeated release+press pairs rather than true OS auto-repeat.
const RELEASE_DEBOUNCE_MS: u32 = 250;

fn now_ms() -> u32 {
    let mut guard = START.lock().unwrap();
    let start = guard.get_or_insert_with(Instant::now);
    start.elapsed().as_millis() as u32
}

pub fn emit<P: Serialize + Clone>(event: &str, payload: P) {
    if let Some(app) = APP_HANDLE.get() {
        match app.emit(event, payload) {
            Ok(()) => {}
            Err(e) => eprintln!("[hook] FAILED to emit {event}: {e}"),
        }
    } else {
        eprintln!("[hook] no AppHandle yet, dropped event {event}");
    }
}

fn is_ready() -> bool {
    SIDECAR.lock().map(|g| g.is_some()).unwrap_or(false)
}

/// Real recording start: tell the sidecar to start capturing audio and let the
/// pill UI know. Returns false if sidecar is not ready yet.
fn on_start() -> bool {
    if !is_ready() {
        RECORDING.store(false, Ordering::SeqCst);
        emit("siang-error", "loading model".to_string());
        return false;
    }
    emit("siang-listening", ());
    std::thread::spawn(|| {
        if let Some(sc) = SIDECAR.lock().unwrap().as_mut() {
            sc.start();
        } else {
            eprintln!("[hook] START but sidecar isn't up yet");
        }
    });
    true
}

/// Real recording stop: get the actual transcription from the sidecar and
/// inject it. No fallback test payload here -- if the sidecar isn't available
/// or fails, that's a real error surfaced in the pill (PRD §10.3: no injection
/// failure is silent), not something papered over with fake content.
fn on_stop() {
    emit("siang-processing", ());
    std::thread::spawn(|| {
        let mut guard = SIDECAR.lock().unwrap();
        let Some(sc) = guard.as_mut() else {
            drop(guard);
            emit("siang-error", "loading model".to_string());
            return;
        };
        let result = sc.stop_and_get_text();
        drop(guard);

        match result {
            Some(text) if !text.trim().is_empty() => match inject_text(&text) {
                Ok(elapsed) => {
                    eprintln!("[inject] OK {}ms {:?}", elapsed.as_millis(), text);
                    emit("siang-success", text);
                }
                Err(e) => {
                    eprintln!("[inject] FAILED: {e}");
                    emit("siang-error", format!("Couldn't paste the text: {e}"));
                }
            },
            Some(_) => emit("siang-error", "No speech detected".to_string()),
            None => emit("siang-error", "Transcription failed -- check the sidecar log".to_string()),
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
                if !RECORDING.load(Ordering::SeqCst) {
                    if on_start() {
                        RECORDING.store(true, Ordering::SeqCst);
                        HOLD_STARTED_AT_MS.store(t, Ordering::SeqCst);
                    }
                }
            } else if msg == WM_KEYUP {
                let release_t = now_ms();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(RELEASE_DEBOUNCE_MS as u64));
                    if LAST_RCONTROL_DOWN_MS.load(Ordering::SeqCst) > release_t {
                        return; // release+press blip, not a real release -- still recording
                    }
                    if RECORDING.swap(false, Ordering::SeqCst) {
                        LAST_STOP_AT_MS.store(now_ms(), Ordering::SeqCst);
                        on_stop();
                    }
                });
            }
        } else if vk == VK_RSHIFT && msg == WM_KEYDOWN {
            let t = now_ms();
            let last = LAST_RSHIFT_TAP_MS.swap(t, Ordering::SeqCst);
            if t.saturating_sub(last) <= DOUBLE_TAP_WINDOW_MS && last != 0 {
                let now_recording = !RECORDING.load(Ordering::SeqCst);
                if now_recording {
                    if on_start() {
                        RECORDING.store(true, Ordering::SeqCst);
                    }
                } else {
                    RECORDING.store(false, Ordering::SeqCst);
                    on_stop();
                }
                LAST_RSHIFT_TAP_MS.store(0, Ordering::SeqCst);
            }
        }
    }
    CallNextHookEx(HHOOK(std::ptr::null_mut()), code, wparam, lparam)
}

pub fn set_source(source: String) {
    eprintln!("[hook] User changed audio input source to: {source}");
}

pub fn set_chunk_duration(duration: u64) {
    eprintln!("[hook] User changed chunk transcribe interval to: {duration}s");
}

/// User clicked the pill's cancel button mid-dictation: stop the sidecar's
/// capture but discard whatever it transcribed rather than injecting it.
pub fn cancel() {
    if RECORDING.swap(false, Ordering::SeqCst) {
        emit("siang-hidden", ());
        std::thread::spawn(|| {
            if let Some(sc) = SIDECAR.lock().unwrap().as_mut() {
                let _ = sc.stop_and_get_text(); // discard -- just ends the capture cleanly
            }
        });
    }
}

/// Spawns the sidecar (in the background -- model load can take 7-50s and must
/// not block hook installation) and installs the global keyboard hook on a
/// dedicated thread with its own message loop (required for a WH_KEYBOARD_LL
/// hook to actually receive events; doesn't have to be the main/UI thread).
pub fn install(app: AppHandle, sidecar_cwd: String, tier: String, source: String) {
    let _ = APP_HANDLE.set(app);

    std::thread::spawn(move || {
        eprintln!("[hook] spawning ASR sidecar (cwd={sidecar_cwd}, tier={tier}, source={source})...");
        match Sidecar::spawn(&sidecar_cwd, &tier, &source) {
            Ok(sc) => {
                *SIDECAR.lock().unwrap() = Some(sc);
                eprintln!("[hook] sidecar ready");
            }
            Err(e) => eprintln!("[hook] sidecar failed to start: {e}"),
        }
    });

    std::thread::spawn(|| unsafe {
        let hinstance = GetModuleHandleW(None).expect("GetModuleHandleW failed");
        let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), HINSTANCE(hinstance.0), 0)
            .expect("failed to install WH_KEYBOARD_LL hook");
        eprintln!("[hook] installed -- hold Right Ctrl (push-to-talk) or double-tap Right Shift (toggle)");

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).into() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = windows::Win32::UI::WindowsAndMessaging::UnhookWindowsHookEx(hook);
    });
}
