use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_BACK, VK_CONTROL, VK_ESCAPE, VK_MENU, VK_PAUSE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT,
    LLKHF_INJECTED, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::protocol::StopHotkey;

const DOUBLE_ESC_WINDOW_MS: u64 = 400;

static ACTIVE_HOTKEY_MODE: AtomicU8 = AtomicU8::new(0);
static LAST_ESC_DOWN_MS: AtomicU64 = AtomicU64::new(0);
static ESC_IS_DOWN: AtomicBool = AtomicBool::new(false);
static HOTKEY_CALLBACK: OnceLock<Arc<dyn Fn(StopHotkey) + Send + Sync>> = OnceLock::new();

fn hotkey_to_u8(hotkey: StopHotkey) -> u8 {
    match hotkey {
        StopHotkey::DoubleEsc => 0,
        StopHotkey::CtrlAltBackspace => 1,
        StopHotkey::CtrlAltS => 2,
        StopHotkey::Pause => 3,
    }
}

fn u8_to_hotkey(v: u8) -> StopHotkey {
    match v {
        1 => StopHotkey::CtrlAltBackspace,
        2 => StopHotkey::CtrlAltS,
        3 => StopHotkey::Pause,
        _ => StopHotkey::DoubleEsc,
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Pure state-machine evaluator for double-tap Esc and combo hotkeys (unit-tested!).
#[cfg(test)]
#[derive(Debug, Default)]
pub struct HotkeyMatcher {
    pub mode: StopHotkey,
    last_esc_ms: Option<u64>,
    esc_held: bool,
}

#[cfg(test)]
impl HotkeyMatcher {
    pub fn new(mode: StopHotkey) -> Self {
        Self {
            mode,
            last_esc_ms: None,
            esc_held: false,
        }
    }

    pub fn on_event(
        &mut self,
        vk: u16,
        is_down: bool,
        injected: bool,
        ctrl: bool,
        alt: bool,
        timestamp_ms: u64,
    ) -> bool {
        // Never let Geode's own injected SendInput keystrokes trigger user stop!
        if injected {
            return false;
        }
        match self.mode {
            StopHotkey::DoubleEsc => {
                if vk != VK_ESCAPE.0 {
                    if is_down {
                        self.last_esc_ms = None;
                    }
                    return false;
                }
                if !is_down {
                    self.esc_held = false;
                    return false;
                }
                if self.esc_held {
                    // Ignore OS key-repeat while holding Esc down.
                    return false;
                }
                self.esc_held = true;
                if let Some(prev) = self.last_esc_ms {
                    if timestamp_ms.saturating_sub(prev) <= DOUBLE_ESC_WINDOW_MS {
                        self.last_esc_ms = None;
                        return true;
                    }
                }
                self.last_esc_ms = Some(timestamp_ms);
                false
            }
            StopHotkey::CtrlAltBackspace => is_down && vk == VK_BACK.0 && ctrl && alt,
            StopHotkey::CtrlAltS => is_down && vk == 0x53 && ctrl && alt,
            StopHotkey::Pause => is_down && vk == VK_PAUSE.0,
        }
    }
}

pub fn register_callback(cb: Arc<dyn Fn(StopHotkey) + Send + Sync>) {
    let _ = HOTKEY_CALLBACK.set(cb);
}

pub fn set_hotkey_mode(mode: StopHotkey) {
    ACTIVE_HOTKEY_MODE.store(hotkey_to_u8(mode), Ordering::SeqCst);
    LAST_ESC_DOWN_MS.store(0, Ordering::SeqCst);
    ESC_IS_DOWN.store(false, Ordering::SeqCst);
}

/// Must be called on the dedicated Win32 UI thread that pumps messages.
pub struct ScopedHotkeyHook {
    hhook: Option<HHOOK>,
}

impl ScopedHotkeyHook {
    pub fn new() -> Self {
        Self { hhook: None }
    }

    pub fn install(&mut self, mode: StopHotkey) {
        set_hotkey_mode(mode);
        if self.hhook.is_some() {
            return;
        }
        unsafe {
            if let Ok(hook) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(low_level_kbd_proc), None, 0) {
                self.hhook = Some(hook);
            }
        }
    }

    pub fn uninstall(&mut self) {
        if let Some(hook) = self.hhook.take() {
            unsafe {
                let _ = UnhookWindowsHookEx(hook);
            }
        }
        LAST_ESC_DOWN_MS.store(0, Ordering::SeqCst);
        ESC_IS_DOWN.store(false, Ordering::SeqCst);
    }
}

impl Drop for ScopedHotkeyHook {
    fn drop(&mut self) {
        self.uninstall();
    }
}

unsafe extern "system" fn low_level_kbd_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && lparam.0 != 0 {
        let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        let injected = (kb.flags.0 & LLKHF_INJECTED.0) != 0;
        let msg = wparam.0 as u32;
        let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
        let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;

        if !injected && (is_down || is_up) {
            let vk = kb.vkCode as u16;
            let mode = u8_to_hotkey(ACTIVE_HOTKEY_MODE.load(Ordering::Relaxed));
            let triggered = match mode {
                StopHotkey::DoubleEsc => {
                    if vk == VK_ESCAPE.0 {
                        if is_up {
                            ESC_IS_DOWN.store(false, Ordering::SeqCst);
                            false
                        } else if ESC_IS_DOWN.swap(true, Ordering::SeqCst) {
                            // Auto-repeat while held.
                            false
                        } else {
                            let now = now_ms();
                            let prev = LAST_ESC_DOWN_MS.swap(now, Ordering::SeqCst);
                            if prev > 0 && now.saturating_sub(prev) <= DOUBLE_ESC_WINDOW_MS {
                                LAST_ESC_DOWN_MS.store(0, Ordering::SeqCst);
                                true
                            } else {
                                false
                            }
                        }
                    } else {
                        if is_down {
                            LAST_ESC_DOWN_MS.store(0, Ordering::SeqCst);
                        }
                        false
                    }
                }
                StopHotkey::CtrlAltBackspace => {
                    let ctrl = (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
                    let alt = (GetAsyncKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
                    is_down && vk == VK_BACK.0 && ctrl && alt
                }
                StopHotkey::CtrlAltS => {
                    let ctrl = (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
                    let alt = (GetAsyncKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
                    is_down && vk == 0x53 && ctrl && alt
                }
                StopHotkey::Pause => is_down && vk == VK_PAUSE.0,
            };

            if triggered {
                if let Some(cb) = HOTKEY_CALLBACK.get() {
                    cb(mode);
                }
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_esc_triggers_within_window_and_ignores_repeat_and_injected() {
        let mut m = HotkeyMatcher::new(StopHotkey::DoubleEsc);
        // Injected Esc presses from SendInput never trigger stop.
        assert!(!m.on_event(VK_ESCAPE.0, true, true, false, false, 100));
        assert!(!m.on_event(VK_ESCAPE.0, false, true, false, false, 120));
        assert!(!m.on_event(VK_ESCAPE.0, true, true, false, false, 200));

        // Real first press + auto-repeat should not trigger.
        assert!(!m.on_event(VK_ESCAPE.0, true, false, false, false, 1000));
        assert!(!m.on_event(VK_ESCAPE.0, true, false, false, false, 1100));
        assert!(!m.on_event(VK_ESCAPE.0, false, false, false, false, 1120));

        // Second press within 400ms triggers!
        assert!(m.on_event(VK_ESCAPE.0, true, false, false, false, 1250));
        assert!(!m.on_event(VK_ESCAPE.0, false, false, false, false, 1280));

        // Slow double-press (>400ms) does not trigger.
        assert!(!m.on_event(VK_ESCAPE.0, true, false, false, false, 2000));
        assert!(!m.on_event(VK_ESCAPE.0, false, false, false, false, 2050));
        assert!(!m.on_event(VK_ESCAPE.0, true, false, false, false, 2500));
    }

    #[test]
    fn combo_hotkeys_require_modifiers_and_ignore_injected() {
        let mut m = HotkeyMatcher::new(StopHotkey::CtrlAltBackspace);
        assert!(!m.on_event(VK_BACK.0, true, false, false, false, 10));
        assert!(!m.on_event(VK_BACK.0, true, true, true, true, 20));
        assert!(m.on_event(VK_BACK.0, true, false, true, true, 30));

        let mut s = HotkeyMatcher::new(StopHotkey::CtrlAltS);
        assert!(!s.on_event(0x53, true, false, true, false, 40));
        assert!(s.on_event(0x53, true, false, true, true, 50));

        let mut p = HotkeyMatcher::new(StopHotkey::Pause);
        assert!(!p.on_event(VK_PAUSE.0, true, true, false, false, 60));
        assert!(p.on_event(VK_PAUSE.0, true, false, false, false, 70));
    }
}
