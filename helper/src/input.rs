use std::collections::HashSet;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
    GetClipboardSequenceNumber, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE,
    KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
    MOUSEEVENTF_WHEEL, MOUSEINPUT, MOUSE_EVENT_FLAGS, VIRTUAL_KEY, VK_BACK, VK_CAPITAL,
    VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F10, VK_F11, VK_F12, VK_F2, VK_F3, VK_F4,
    VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_HOME, VK_INSERT, VK_LCONTROL, VK_LEFT, VK_LMENU,
    VK_LSHIFT, VK_LWIN, VK_NEXT, VK_OEM_1, VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5,
    VK_OEM_6, VK_OEM_7, VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_PAUSE,
    VK_PRIOR, VK_RCONTROL, VK_RETURN, VK_RIGHT, VK_RMENU, VK_RSHIFT, VK_RWIN,
    VK_SNAPSHOT, VK_SPACE, VK_TAB, VK_UP,
};

use crate::protocol::pixel_to_virtual_desktop_abs;
use crate::windows::{is_desktop_locked, virtual_desktop_rect};

const CF_TEXT: u32 = 1;
const CF_OEMTEXT: u32 = 7;
const CF_UNICODETEXT: u32 = 13;
const CF_HDROP: u32 = 15;
const CF_LOCALE: u32 = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

#[derive(Default)]
struct HeldState {
    keys: HashSet<u16>,
    buttons: HashSet<MouseButton>,
}

static HELD_STATE: Mutex<Option<HeldState>> = Mutex::new(None);

fn with_held<F, R>(f: F) -> R
where
    F: FnOnce(&mut HeldState) -> R,
{
    let mut guard = HELD_STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = guard.get_or_insert_with(HeldState::default);
    f(state)
}

fn is_extended_vk(vk: u16) -> bool {
    matches!(
        VIRTUAL_KEY(vk),
        VK_INSERT
            | VK_DELETE
            | VK_HOME
            | VK_END
            | VK_PRIOR
            | VK_NEXT
            | VK_LEFT
            | VK_RIGHT
            | VK_UP
            | VK_DOWN
            | VK_RCONTROL
            | VK_RMENU
            | VK_LWIN
            | VK_RWIN
            | VK_SNAPSHOT
    )
}

fn make_key_input(vk: u16, up: bool) -> INPUT {
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) as u16 };
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if scan != 0 {
        flags |= KEYEVENTF_SCANCODE;
    }
    if is_extended_vk(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: if scan != 0 { VIRTUAL_KEY(0) } else { VIRTUAL_KEY(vk) },
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn send_inputs(inputs: &[INPUT]) -> Result<(), (String, String)> {
    if inputs.is_empty() {
        return Ok(());
    }
    let sent = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
    if sent == 0 {
        return Err((
            "send_input_failed".into(),
            "SendInput returned 0 (blocked by UIPI or desktop lock).".into(),
        ));
    }
    Ok(())
}

pub fn release_all_held() {
    let (keys, buttons) = with_held(|state| {
        let keys: Vec<u16> = state.keys.drain().collect();
        let buttons: Vec<MouseButton> = state.buttons.drain().collect();
        (keys, buttons)
    });
    let mut inputs = Vec::new();
    for b in buttons {
        let flag = match b {
            MouseButton::Left => MOUSEEVENTF_LEFTUP,
            MouseButton::Right => MOUSEEVENTF_RIGHTUP,
            MouseButton::Middle => MOUSEEVENTF_MIDDLEUP,
        };
        inputs.push(INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: 0,
                    dwFlags: flag,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
    for vk in keys {
        inputs.push(make_key_input(vk, true));
    }
    if !inputs.is_empty() {
        let _ = send_inputs(&inputs);
    }
}

fn check_stop(stop: &AtomicBool) -> Result<(), (String, String)> {
    if stop.load(Ordering::SeqCst) {
        release_all_held();
        return Err((
            "stopped_by_user".into(),
            "Desktop control was stopped by the user.".into(),
        ));
    }
    Ok(())
}

fn sleep_interruptible(total_ms: u64, stop: &AtomicBool) -> Result<(), (String, String)> {
    let mut remaining = total_ms;
    while remaining > 0 {
        check_stop(stop)?;
        let slice = remaining.min(10);
        thread::sleep(Duration::from_millis(slice));
        remaining -= slice;
    }
    check_stop(stop)
}

pub fn move_mouse(px: i32, py: i32, stop: &AtomicBool) -> Result<(), (String, String)> {
    check_stop(stop)?;
    let vdesk = virtual_desktop_rect();
    let (ax, ay) = pixel_to_virtual_desktop_abs(px, py, vdesk);
    let inp = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: ax,
                dy: ay,
                mouseData: 0,
                dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    send_inputs(&[inp])
}

fn mouse_button_flags(button: MouseButton) -> (MOUSE_EVENT_FLAGS, MOUSE_EVENT_FLAGS) {
    match button {
        MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
    }
}

pub fn click_mouse(
    px: i32,
    py: i32,
    button: MouseButton,
    double: bool,
    modifiers: &[String],
    stop: &AtomicBool,
) -> Result<(), (String, String)> {
    let mod_vks = parse_modifiers(modifiers)?;
    press_keys(&mod_vks)?;
    let res = (|| {
        move_mouse(px, py, stop)?;
        sleep_interruptible(12, stop)?;
        let (down_flag, up_flag) = mouse_button_flags(button);
        let clicks = if double { 2 } else { 1 };
        for i in 0..clicks {
            check_stop(stop)?;
            with_held(|s| {
                s.buttons.insert(button);
            });
            let down = INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: 0,
                        dwFlags: down_flag,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            send_inputs(&[down])?;
            sleep_interruptible(15, stop)?;
            let up = INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: 0,
                        dwFlags: up_flag,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            send_inputs(&[up])?;
            with_held(|s| {
                s.buttons.remove(&button);
            });
            if i + 1 < clicks {
                sleep_interruptible(40, stop)?;
            }
        }
        Ok(())
    })();
    release_keys(&mod_vks);
    if res.is_err() {
        release_all_held();
    }
    res
}

pub fn drag_mouse(
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
    button: MouseButton,
    steps: u32,
    stop: &AtomicBool,
) -> Result<(), (String, String)> {
    move_mouse(x1, y1, stop)?;
    sleep_interruptible(15, stop)?;
    let (down_flag, up_flag) = mouse_button_flags(button);
    with_held(|s| {
        s.buttons.insert(button);
    });
    let res = (|| {
        send_inputs(&[INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: 0,
                    dwFlags: down_flag,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }])?;
        sleep_interruptible(25, stop)?;
        let n = steps.clamp(4, 30);
        for i in 1..=n {
            check_stop(stop)?;
            let t = i as f64 / n as f64;
            let cx = (x1 as f64 + (x2 - x1) as f64 * t).round() as i32;
            let cy = (y1 as f64 + (y2 - y1) as f64 * t).round() as i32;
            move_mouse(cx, cy, stop)?;
            sleep_interruptible(12, stop)?;
        }
        send_inputs(&[INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: 0,
                    dwFlags: up_flag,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }])?;
        with_held(|s| {
            s.buttons.remove(&button);
        });
        Ok(())
    })();
    if res.is_err() {
        release_all_held();
    }
    res
}

pub fn scroll_mouse(px: i32, py: i32, dx: i32, dy: i32, stop: &AtomicBool) -> Result<(), (String, String)> {
    move_mouse(px, py, stop)?;
    sleep_interruptible(10, stop)?;
    let mut inputs = Vec::new();
    if dy != 0 {
        // Positive dy in caller means scroll down -> Windows WHEEL_DELTA negative = scroll down.
        let wheel_delta = (-dy).clamp(-20, 20) * 120;
        inputs.push(INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: wheel_delta as u32,
                    dwFlags: MOUSEEVENTF_WHEEL,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
    if dx != 0 {
        let hwheel_delta = dx.clamp(-20, 20) * 120;
        inputs.push(INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: hwheel_delta as u32,
                    dwFlags: MOUSEEVENTF_HWHEEL,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
    send_inputs(&inputs)
}

pub fn parse_key_name(raw: &str) -> Result<u16, (String, String)> {
    let token = raw.trim();
    if token.is_empty() {
        return Err(("invalid_key".into(), "Empty key name.".into()));
    }
    let lower = token.to_ascii_lowercase();
    let vk = match lower.as_str() {
        "ctrl" | "control" | "lctrl" => VK_LCONTROL.0,
        "rctrl" => VK_RCONTROL.0,
        "alt" | "lalt" | "option" => VK_LMENU.0,
        "ralt" | "altgr" => VK_RMENU.0,
        "shift" | "lshift" => VK_LSHIFT.0,
        "rshift" => VK_RSHIFT.0,
        "win" | "meta" | "super" | "cmd" | "lwin" => VK_LWIN.0,
        "rwin" => VK_RWIN.0,
        "enter" | "return" => VK_RETURN.0,
        "tab" => VK_TAB.0,
        "esc" | "escape" => VK_ESCAPE.0,
        "space" | "spacebar" => VK_SPACE.0,
        "backspace" | "bksp" => VK_BACK.0,
        "delete" | "del" => VK_DELETE.0,
        "insert" | "ins" => VK_INSERT.0,
        "home" => VK_HOME.0,
        "end" => VK_END.0,
        "pageup" | "pgup" => VK_PRIOR.0,
        "pagedown" | "pgdn" => VK_NEXT.0,
        "up" | "arrowup" => VK_UP.0,
        "down" | "arrowdown" => VK_DOWN.0,
        "left" | "arrowleft" => VK_LEFT.0,
        "right" | "arrowright" => VK_RIGHT.0,
        "capslock" => VK_CAPITAL.0,
        "pause" => VK_PAUSE.0,
        "printscreen" | "prtsc" => VK_SNAPSHOT.0,
        "f1" => VK_F1.0,
        "f2" => VK_F2.0,
        "f3" => VK_F3.0,
        "f4" => VK_F4.0,
        "f5" => VK_F5.0,
        "f6" => VK_F6.0,
        "f7" => VK_F7.0,
        "f8" => VK_F8.0,
        "f9" => VK_F9.0,
        "f10" => VK_F10.0,
        "f11" => VK_F11.0,
        "f12" => VK_F12.0,
        "-" | "minus" => VK_OEM_MINUS.0,
        "=" | "equal" | "plus" => VK_OEM_PLUS.0,
        "," | "comma" => VK_OEM_COMMA.0,
        "." | "period" => VK_OEM_PERIOD.0,
        ";" | "semicolon" => VK_OEM_1.0,
        "/" | "slash" => VK_OEM_2.0,
        "`" | "backquote" | "grave" => VK_OEM_3.0,
        "[" | "bracketleft" => VK_OEM_4.0,
        "\\" | "backslash" => VK_OEM_5.0,
        "]" | "bracketright" => VK_OEM_6.0,
        "'" | "quote" => VK_OEM_7.0,
        _ => {
            let mut chars = lower.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if c.is_ascii_alphanumeric() => c.to_ascii_uppercase() as u16,
                _ => {
                    return Err((
                        "invalid_key".into(),
                        format!("Unsupported key name: \"{raw}\"."),
                    ));
                }
            }
        }
    };
    Ok(vk)
}

fn parse_modifiers(mods: &[String]) -> Result<Vec<u16>, (String, String)> {
    let mut out = Vec::with_capacity(mods.len());
    for m in mods {
        let vk = parse_key_name(m)?;
        if !out.contains(&vk) {
            out.push(vk);
        }
    }
    Ok(out)
}

fn press_keys(vks: &[u16]) -> Result<(), (String, String)> {
    for &vk in vks {
        with_held(|s| {
            s.keys.insert(vk);
        });
        send_inputs(&[make_key_input(vk, false)])?;
    }
    Ok(())
}

fn release_keys(vks: &[u16]) {
    for &vk in vks.iter().rev() {
        let _ = send_inputs(&[make_key_input(vk, true)]);
        with_held(|s| {
            s.keys.remove(&vk);
        });
    }
}

pub fn send_key_combo(combo: &str, stop: &AtomicBool) -> Result<(), (String, String)> {
    check_stop(stop)?;
    let parts: Vec<&str> = combo
        .split('+')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return Err(("invalid_key".into(), "Key combo cannot be empty.".into()));
    }
    let mut vks = Vec::with_capacity(parts.len());
    for p in parts {
        vks.push(parse_key_name(p)?);
    }

    let res = (|| {
        for &vk in &vks {
            check_stop(stop)?;
            with_held(|s| {
                s.keys.insert(vk);
            });
            send_inputs(&[make_key_input(vk, false)])?;
            sleep_interruptible(8, stop)?;
        }
        sleep_interruptible(15, stop)?;
        for &vk in vks.iter().rev() {
            let _ = send_inputs(&[make_key_input(vk, true)]);
            with_held(|s| {
                s.keys.remove(&vk);
            });
        }
        Ok(())
    })();
    if res.is_err() {
        release_all_held();
    }
    res
}

fn open_clipboard_retry() -> bool {
    for _ in 0..10 {
        if unsafe { OpenClipboard(None).is_ok() } {
            return true;
        }
        thread::sleep(Duration::from_millis(8));
    }
    false
}

/// Snapshot global-memory clipboard formats (UTF-16 text, ANSI/OEM text, HDROP, HTML/RTF registered
/// formats). Skips non-HGLOBAL GDI handle formats (`CF_BITMAP`, `CF_ENHMETAFILE`, etc.) so
/// `GlobalLock` is always memory-safe.
pub struct ClipboardSnapshot {
    formats: Vec<(u32, Vec<u8>)>,
}

fn is_safe_hglobal_format(fmt: u32) -> bool {
    matches!(fmt, CF_TEXT | CF_OEMTEXT | CF_UNICODETEXT | CF_HDROP | CF_LOCALE) || fmt >= 0xC000
}

pub fn snapshot_clipboard() -> Option<ClipboardSnapshot> {
    if !open_clipboard_retry() {
        return None;
    }
    let mut formats = Vec::new();
    unsafe {
        let mut fmt = EnumClipboardFormats(0);
        while fmt != 0 {
            if is_safe_hglobal_format(fmt) {
                if let Ok(handle) = GetClipboardData(fmt) {
                    let hglobal = HGLOBAL(handle.0);
                    let size = GlobalSize(hglobal);
                    if size > 0 && size <= 16 * 1024 * 1024 {
                        let ptr = GlobalLock(hglobal);
                        if !ptr.is_null() {
                            let slice = std::slice::from_raw_parts(ptr as *const u8, size);
                            formats.push((fmt, slice.to_vec()));
                            let _ = GlobalUnlock(hglobal);
                        }
                    }
                }
            }
            fmt = EnumClipboardFormats(fmt);
        }
        let _ = CloseClipboard();
    }
    Some(ClipboardSnapshot { formats })
}

pub fn set_clipboard_unicode_text(text: &str) -> Result<u32, (String, String)> {
    if !open_clipboard_retry() {
        if is_desktop_locked() {
            return Err((
                "desktop_locked".into(),
                "The Windows desktop is currently locked; clipboard access is unavailable.".into(),
            ));
        }
        return Err(("clipboard_busy".into(), "Could not open Windows clipboard.".into()));
    }
    let utf16: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = utf16.len() * size_of::<u16>();
    let result = unsafe {
        let _ = EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len)
            .map_err(|e| ("clipboard_alloc".into(), format!("GlobalAlloc failed: {e}")))?;
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            let _ = GlobalFree(Some(hmem));
            return Err(("clipboard_lock".into(), "GlobalLock returned null.".into()));
        }
        std::ptr::copy_nonoverlapping(utf16.as_ptr() as *const u8, ptr as *mut u8, byte_len);
        let _ = GlobalUnlock(hmem);
        if SetClipboardData(CF_UNICODETEXT, Some(HANDLE(hmem.0))).is_err() {
            let _ = GlobalFree(Some(hmem));
            return Err(("clipboard_set".into(), "SetClipboardData failed.".into()));
        }
        Ok(GetClipboardSequenceNumber())
    };
    unsafe {
        let _ = CloseClipboard();
    }
    result
}

pub fn restore_clipboard(snapshot: ClipboardSnapshot, expected_seq: u32) {
    // Only restore if no other application modified the clipboard after our write.
    if unsafe { GetClipboardSequenceNumber() } != expected_seq {
        return;
    }
    if !open_clipboard_retry() {
        return;
    }
    unsafe {
        let _ = EmptyClipboard();
        for (fmt, bytes) in snapshot.formats {
            if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes.len()) {
                let ptr = GlobalLock(hmem);
                if !ptr.is_null() {
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
                    let _ = GlobalUnlock(hmem);
                    if SetClipboardData(fmt, Some(HANDLE(hmem.0))).is_err() {
                        let _ = GlobalFree(Some(hmem));
                    }
                } else {
                    let _ = GlobalFree(Some(hmem));
                }
            }
        }
        let _ = CloseClipboard();
    }
}

#[cfg(test)]
pub fn read_clipboard_unicode_text() -> Option<String> {
    if !open_clipboard_retry() {
        return None;
    }
    let out = unsafe {
        GetClipboardData(CF_UNICODETEXT).ok().and_then(|handle| {
            let hglobal = HGLOBAL(handle.0);
            let size = GlobalSize(hglobal);
            if size < 2 {
                return None;
            }
            let ptr = GlobalLock(hglobal);
            if ptr.is_null() {
                return None;
            }
            let words = std::slice::from_raw_parts(ptr as *const u16, size / 2);
            let len = words.iter().position(|&c| c == 0).unwrap_or(words.len());
            let s = String::from_utf16_lossy(&words[..len]);
            let _ = GlobalUnlock(hglobal);
            Some(s)
        })
    };
    unsafe {
        let _ = CloseClipboard();
    }
    out
}

pub fn type_text(
    text: &str,
    clear_first: bool,
    press_enter: bool,
    stop: &AtomicBool,
) -> Result<&'static str, (String, String)> {
    check_stop(stop)?;
    if clear_first {
        send_key_combo("Ctrl+A", stop)?;
        sleep_interruptible(20, stop)?;
        send_key_combo("Backspace", stop)?;
        sleep_interruptible(20, stop)?;
    }

    let method = if text.is_empty() {
        "noop"
    } else if text.chars().count() <= 32
        && !text.contains('\n')
        && !text.contains('\r')
        && !text.contains('\t')
    {
        // Fast direct KEYEVENTF_UNICODE typing for short single-line strings.
        let units: Vec<u16> = text.encode_utf16().collect();
        for chunk in units.chunks(8) {
            check_stop(stop)?;
            let mut batch = Vec::with_capacity(chunk.len() * 2);
            for &code_unit in chunk {
                batch.push(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(0),
                            wScan: code_unit,
                            dwFlags: KEYEVENTF_UNICODE,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                });
                batch.push(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(0),
                            wScan: code_unit,
                            dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                });
            }
            send_inputs(&batch)?;
            sleep_interruptible(4, stop)?;
        }
        "unicode"
    } else {
        // Clipboard-preserving Ctrl+V fast-paste for long or multi-line strings.
        let snapshot = snapshot_clipboard();
        let seq = set_clipboard_unicode_text(text)?;
        let paste_res = (|| {
            sleep_interruptible(15, stop)?;
            send_key_combo("Ctrl+V", stop)?;
            sleep_interruptible(60, stop)
        })();
        if let Some(snap) = snapshot {
            restore_clipboard(snap, seq);
        }
        paste_res?;
        "clipboard_paste"
    };

    if press_enter {
        sleep_interruptible(15, stop)?;
        send_key_combo("Enter", stop)?;
    }

    Ok(method)
}

/// Used in unit tests to inspect whether any synthetic keys/buttons are tracked as held.
#[cfg(test)]
pub fn held_counts() -> (usize, usize) {
    with_held(|s| (s.keys.len(), s.buttons.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_parser_handles_modifiers_arrows_and_function_keys() {
        assert_eq!(parse_key_name("Ctrl").unwrap(), VK_LCONTROL.0);
        assert_eq!(parse_key_name("Alt").unwrap(), VK_LMENU.0);
        assert_eq!(parse_key_name("Shift").unwrap(), VK_LSHIFT.0);
        assert_eq!(parse_key_name("Enter").unwrap(), VK_RETURN.0);
        assert_eq!(parse_key_name("ArrowDown").unwrap(), VK_DOWN.0);
        assert_eq!(parse_key_name("f12").unwrap(), VK_F12.0);
        assert_eq!(parse_key_name("s").unwrap(), b'S' as u16);
        assert!(parse_key_name("not_a_real_key").is_err());
        assert!(is_extended_vk(VK_DOWN.0));
        assert!(is_extended_vk(VK_DELETE.0));
        assert!(!is_extended_vk(VK_RETURN.0));
    }

    #[test]
    fn abort_releases_all_tracked_modifiers_and_buttons() {
        with_held(|s| {
            s.keys.insert(VK_LCONTROL.0);
            s.keys.insert(VK_LSHIFT.0);
            s.buttons.insert(MouseButton::Left);
        });
        assert_eq!(held_counts(), (2, 1));
        let stop = AtomicBool::new(true);
        let err = send_key_combo("Ctrl+S", &stop).unwrap_err();
        assert_eq!(err.0, "stopped_by_user");
        assert_eq!(held_counts(), (0, 0));
    }

    #[test]
    fn clipboard_snapshot_and_restore_preserves_unicode_text() {
        if is_desktop_locked() {
            eprintln!("Skipping live clipboard test: Windows desktop is currently locked.");
            return;
        }
        let sentinel = "geode-clipboard-sentinel-\u{2728}";
        let original = snapshot_clipboard();
        let seq_sentinel = set_clipboard_unicode_text(sentinel).expect("set sentinel");
        let saved = snapshot_clipboard().expect("snapshot sentinel");
        let seq_temp = set_clipboard_unicode_text("temporary paste payload").expect("set temp");
        assert_eq!(
            read_clipboard_unicode_text().as_deref(),
            Some("temporary paste payload")
        );
        restore_clipboard(saved, seq_temp);
        assert_eq!(read_clipboard_unicode_text().as_deref(), Some(sentinel));
        // Clean up back to the user's real pre-test clipboard.
        if let Some(orig) = original {
            let current_seq = unsafe { GetClipboardSequenceNumber() };
            let _ = seq_sentinel;
            restore_clipboard(orig, current_seq);
        }
    }
}
