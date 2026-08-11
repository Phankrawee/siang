//! Text injection (PRD §9.7 strategy A): save clipboard, set new text, synthetic
//! Ctrl+V, restore clipboard. Moved here verbatim from the m2_spike/hotkey_inject
//! spike once it was verified working (byte-identical Thai round-trip, real
//! paste-into-a-real-app confirmed) -- see docs/M2_R4_FINDINGS.md in the repo root.

use std::ffi::c_void;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP,
    VIRTUAL_KEY, VK_CONTROL, VK_V,
};

pub fn inject_text(text: &str) -> windows::core::Result<Duration> {
    let t0 = Instant::now();
    unsafe {
        let saved = get_clipboard_text();

        set_clipboard_text(text)?;
        send_ctrl_v();
        std::thread::sleep(Duration::from_millis(80)); // let the target app consume the paste

        if let Some(s) = saved {
            set_clipboard_text(&s)?;
        }
        // else: nothing to restore -- leave our text rather than risk an empty
        // OpenClipboard/EmptyClipboard cycle racing the target app's own
        // clipboard access right after the paste.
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
            ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 },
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
