//! Pill overlay shell (PRD §8.2). Positions itself bottom-center of the work
//! area (excludes the taskbar, per §8.2's "detect and adjust" note), never
//! steals focus or activation, and exposes a click-through toggle so the
//! frontend can switch between idle (click-through) and interactive
//! (transcribing -- click text to open transcript, click X to cancel) states.

mod hook;
mod inject;
mod sidecar;

use tauri::Manager;

// Physical-pixel gap above the taskbar-excluded work area (§8.2's "32px above
// the bottom edge"). Left un-scaled/approximate -- the point of the rewrite
// below is to get x/y right, this is a small cosmetic margin.
const BOTTOM_MARGIN_PX: f64 = 40.0;

#[tauri::command]
fn set_click_through(window: tauri::WebviewWindow, ignore: bool) -> Result<(), String> {
    window.set_ignore_cursor_events(ignore).map_err(|e| e.to_string())
}

#[tauri::command]
fn cancel_dictation() {
    hook::cancel();
}

/// Lets the webview surface its own console into the terminal log. The pill runs
/// in a frameless transparent window with no devtools open in normal use, so
/// without this a frontend-side failure (like the capability bug that silently
/// denied `listen()` and made the pill never appear) is invisible.
#[tauri::command]
fn frontend_log(message: String) {
    eprintln!("[js] {message}");
}

#[tauri::command]
fn set_audio_source(source: String) {
    hook::set_source(source);
}

#[tauri::command]
fn set_chunk_duration(duration: u64) {
    hook::set_chunk_duration(duration);
}

#[tauri::command]
fn start_drag(window: tauri::WebviewWindow) {
    let _ = window.start_dragging();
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

/// Rewritten after the first attempt (Tauri's monitor API mixed with a
/// SPI_GETWORKAREA call) was never actually confirmed on a real screen and
/// the user reported seeing no window at all on a 4-monitor mixed-DPI rig.
/// This version stays in ONE coordinate system throughout -- raw Win32
/// physical pixels -- instead of mixing Tauri's monitor API (whose scale
/// reporting didn't line up) with a separate Win32 work-area query. It also
/// targets the monitor under the *cursor*, not "the primary monitor", since
/// on an unusual multi-monitor layout "primary" is not a safe proxy for
/// "the screen the user is actually looking at".
#[cfg(target_os = "windows")]
fn position_bottom_center(window: &tauri::WebviewWindow) {
    use windows::Win32::Foundation::{HWND, POINT, RECT};
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

    let size = window.inner_size().unwrap_or(tauri::PhysicalSize::new(720, 420));
    let (win_w, win_h) = (size.width as f64, size.height as f64);

    let mut cursor = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut cursor);
    }

    let work: RECT = unsafe {
        let hmon = MonitorFromPoint(cursor, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(hmon, &mut mi);
        mi.rcWork // excludes the taskbar already, unlike rcMonitor
    };

    let work_w = (work.right - work.left) as f64;
    let x = work.left as f64 + (work_w - win_w) / 2.0;
    let y = work.bottom as f64 - win_h - BOTTOM_MARGIN_PX;

    eprintln!(
        "[pill] cursor=({},{}) work_area={{left:{},top:{},right:{},bottom:{}}} window_size={win_w}x{win_h} -> placing at ({x},{y})",
        cursor.x, cursor.y, work.left, work.top, work.right, work.bottom
    );

    let _ = window.set_position(tauri::PhysicalPosition::new(x, y));
    let hwnd_dbg: HWND = window.hwnd().map(|h| HWND(h.0 as *mut _)).unwrap_or(HWND(std::ptr::null_mut()));
    eprintln!("[pill] hwnd={hwnd_dbg:?}");
}

#[cfg(not(target_os = "windows"))]
fn position_bottom_center(_window: &tauri::WebviewWindow) {}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![set_click_through, cancel_dictation, frontend_log, set_audio_source, set_chunk_duration, start_drag])
        .setup(|app| {
            let window = app
                .get_webview_window("pill")
                .expect("the 'pill' window must be defined in tauri.conf.json");
            harden_window(&window);
            position_bottom_center(&window);
            window.show().ok();

            // Defaults to system audio (WASAPI loopback) rather than mic: the mic
            // path picks the OS default input device, which on this machine is a
            // virtual "Steam Streaming Mic" that returns pure silence -- every
            // transcription came back empty until this was switched. Override with
            // SIANG_SOURCE=mic / SIANG_TIER=0.6B.
            let tier = std::env::var("SIANG_TIER").unwrap_or_else(|_| "1.7B".to_string());
            let source = std::env::var("SIANG_SOURCE").unwrap_or_else(|_| "system".to_string());

            // Relative to pill/src-tauri (this process's cwd under `tauri dev`/the
            // built exe's directory): ../../m1_spike is siang/m1_spike.
            hook::install(app.handle().clone(), "../../m1_spike".to_string(), tier, source);

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
