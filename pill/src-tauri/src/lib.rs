//! Pill overlay shell (PRD §8.2). Positions itself bottom-center of the work
//! area (excludes the taskbar, per §8.2's "detect and adjust" note), never
//! steals focus or activation, and exposes a click-through toggle so the
//! frontend can switch between idle (click-through) and interactive
//! (transcribing -- click text to open transcript, click X to cancel) states.

mod hook;
mod inject;
mod sidecar;

use tauri::Manager;

// The native window is always the full expanded size (tauri.conf.json) --
// the pill's *visual* idle size (180x44, §8.2) is achieved by CSS inside a
// transparent window, not by resizing the OS window. Centering math must use
// this window size, not the idle pill size, or the window (and the pill
// centered within it via CSS) ends up off-screen-center.
const PILL_WINDOW_WIDTH: f64 = 720.0;
const PILL_WINDOW_HEIGHT: f64 = 200.0;
const BOTTOM_MARGIN: f64 = 32.0;
// SPI_GETWORKAREA's coordinate space didn't reliably line up with Tauri's own
// monitor().position()/size() on this multi-monitor, mixed-DPI setup (produced
// wildly-off window placement) -- rather than fight that coordinate-space
// mismatch, use Tauri's own monitor API consistently end to end and just
// reserve a heuristic taskbar allowance instead of querying the real work area.
const TASKBAR_ALLOWANCE: f64 = 48.0;

#[tauri::command]
fn set_click_through(window: tauri::WebviewWindow, ignore: bool) -> Result<(), String> {
    window.set_ignore_cursor_events(ignore).map_err(|e| e.to_string())
}

#[tauri::command]
fn cancel_dictation() {
    hook::cancel();
}

#[cfg(target_os = "windows")]
fn harden_window(window: &tauri::WebviewWindow) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, SetWindowLongPtrW, GWL_EXSTYLE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    };

    let Ok(raw) = window.hwnd() else { return };
    let hwnd = HWND(raw.0 as *mut _);
    unsafe {
        let cur = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        // NOACTIVATE: clicking the pill never gives it keyboard focus / steals it
        // from whatever the user is dictating into (§8.2: "losing focus mid-
        // dictation is the single most damaging possible bug"). TOOLWINDOW: no
        // taskbar/alt-tab entry, on top of skipTaskbar in tauri.conf.json.
        let new = cur | (WS_EX_NOACTIVATE.0 as isize) | (WS_EX_TOOLWINDOW.0 as isize);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new);
    }
}

#[cfg(not(target_os = "windows"))]
fn harden_window(_window: &tauri::WebviewWindow) {}

fn position_bottom_center(window: &tauri::WebviewWindow) {
    let scale = window.scale_factor().unwrap_or(1.0);

    // primary_monitor() first for predictable placement on launch; current_monitor()
    // as a fallback (its meaning before the window has ever been positioned varies
    // by platform, so it's not the primary choice here).
    let monitor = window
        .primary_monitor()
        .ok()
        .flatten()
        .or_else(|| window.current_monitor().ok().flatten());

    let (mon_x, mon_y, mon_w, mon_h) = match monitor {
        Some(m) => {
            let p = m.position();
            let s = m.size();
            (p.x as f64, p.y as f64, s.width as f64, s.height as f64)
        }
        None => (0.0, 0.0, 1920.0, 1080.0),
    };

    let x = mon_x + (mon_w - PILL_WINDOW_WIDTH * scale) / 2.0;
    let y = mon_y + mon_h - PILL_WINDOW_HEIGHT * scale - (BOTTOM_MARGIN + TASKBAR_ALLOWANCE) * scale;

    let _ = window.set_position(tauri::PhysicalPosition::new(x, y));
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![set_click_through, cancel_dictation])
        .setup(|app| {
            let window = app
                .get_webview_window("pill")
                .expect("the 'pill' window must be defined in tauri.conf.json");
            harden_window(&window);
            position_bottom_center(&window);
            window.show().ok();

            // Relative to pill/src-tauri (this process's cwd under `tauri dev`/the
            // built exe's directory): ../../m1_spike is siang/m1_spike.
            hook::install(app.handle().clone(), "../../m1_spike".to_string(), "0.6B".to_string(), "mic".to_string());

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
