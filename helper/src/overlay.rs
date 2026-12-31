use std::ffi::OsString;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW,
    GetDC, GetMonitorInfoW, MonitorFromPoint, ReleaseDC, SelectObject, SetBkMode, SetTextColor,
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS,
    DT_CENTER, DT_LEFT, DT_SINGLELINE, DT_VCENTER, FF_SWISS, FW_MEDIUM, FW_SEMIBOLD,
    MONITORINFO, MONITOR_DEFAULTTONEAREST, OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    GetWindowDisplayAffinity, GetWindowLongW, KillTimer, LoadCursorW, PostMessageW,
    PostQuitMessage, RegisterClassW, SendMessageW, SetCursor, SetTimer, SetWindowDisplayAffinity,
    SetWindowLongW, SetWindowPos, ShowWindow, TranslateMessage, UpdateLayeredWindow, CS_HREDRAW,
    CS_VREDRAW, GWL_EXSTYLE, HWND_TOPMOST, IDC_ARROW, IDC_HAND, MA_NOACTIVATE, MSG,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    SW_HIDE, ULW_ALPHA, WDA_EXCLUDEFROMCAPTURE, WM_APP, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_SETCURSOR, WM_TIMER, WNDCLASSW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

const WM_MOUSELEAVE_MSG: u32 = 0x02A3;

use crate::hotkey::ScopedHotkeyHook;
use crate::protocol::{OverlayState, Rect, StopHotkey};

const WM_OVERLAY_UPDATE: u32 = WM_APP + 1;
const WM_OVERLAY_HIDE: u32 = WM_APP + 2;
const WM_OVERLAY_SHUTDOWN: u32 = WM_APP + 3;
const WM_OVERLAY_SET_PASSTHROUGH: u32 = WM_APP + 4;
const PULSE_TIMER_ID: usize = 101;

const PILL_WIDTH: i32 = 388;
const PILL_HEIGHT: i32 = 40;
const STOP_BTN_LEFT: i32 = 314;
const STOP_BTN_TOP: i32 = 6;
const STOP_BTN_RIGHT: i32 = 380;
const STOP_BTN_BOTTOM: i32 = 34;

#[derive(Clone)]
pub struct OverlayConfig {
    pub state: OverlayState,
    pub monitor_rects: Vec<Rect>,
    pub primary_rect: Rect,
    pub hotkey: StopHotkey,
}

static OVERLAY_CMD: Mutex<Option<OverlayConfig>> = Mutex::new(None);
static STOP_CALLBACK: OnceLock<Arc<dyn Fn(&'static str) + Send + Sync>> = OnceLock::new();
static PILL_HOVER_STOP: AtomicBool = AtomicBool::new(false);
static PILL_PULSE_PHASE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static LAST_PILL_AFFINITY: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static LAST_BORDER_AFFINITY: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static LAST_PILL_RECT: Mutex<Option<Rect>> = Mutex::new(None);

#[cfg(test)]
pub fn verified_display_affinities() -> (u32, u32) {
    (
        LAST_PILL_AFFINITY.load(Ordering::SeqCst),
        LAST_BORDER_AFFINITY.load(Ordering::SeqCst),
    )
}

#[cfg(test)]
pub fn last_pill_rect() -> Option<Rect> {
    LAST_PILL_RECT.lock().ok().and_then(|g| *g)
}

struct UiThreadState {
    control_hwnd: HWND,
    pill_hwnd: HWND,
    border_hwnds: Vec<HWND>,
    hotkey_hook: ScopedHotkeyHook,
    current_config: Option<OverlayConfig>,
    visible: bool,
}

// SAFETY: UiThreadState lives exclusively on the dedicated Win32 UI thread.
thread_local! {
    static UI_STATE: std::cell::RefCell<Option<UiThreadState>> = const { std::cell::RefCell::new(None) };
}

pub struct OverlayController {
    control_hwnd: isize,
    thread_handle: Option<thread::JoinHandle<()>>,
}

impl OverlayController {
    pub fn start(on_stop: Arc<dyn Fn(&'static str) + Send + Sync>) -> Self {
        let _ = STOP_CALLBACK.set(on_stop.clone());
        let hotkey_cb: Arc<dyn Fn(StopHotkey) + Send + Sync> = Arc::new(move |_hk| {
            on_stop("hotkey");
        });
        crate::hotkey::register_callback(hotkey_cb);

        let (tx, rx) = std::sync::mpsc::channel::<isize>();
        let handle = thread::Builder::new()
            .name("geode-overlay-ui".to_string())
            .spawn(move || overlay_thread_main(tx))
            .expect("spawn overlay UI thread");

        let control_hwnd = rx.recv().unwrap_or(0);
        Self {
            control_hwnd,
            thread_handle: Some(handle),
        }
    }

    pub fn show(&self, config: OverlayConfig) {
        if self.control_hwnd == 0 {
            return;
        }
        if let Ok(mut guard) = OVERLAY_CMD.lock() {
            *guard = Some(config);
        }
        unsafe {
            let _ = PostMessageW(
                Some(HWND(self.control_hwnd as *mut _)),
                WM_OVERLAY_UPDATE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }

    pub fn hide(&self) {
        if self.control_hwnd == 0 {
            return;
        }
        unsafe {
            let _ = PostMessageW(
                Some(HWND(self.control_hwnd as *mut _)),
                WM_OVERLAY_HIDE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }

    /// Synchronously toggle `WS_EX_TRANSPARENT` on the floating Stop pill so synthetic pointer
    /// hit-tests and `SendInput` clicks pass directly through to the target window underneath.
    pub fn set_passthrough(&self, passthrough: bool) {
        if self.control_hwnd == 0 {
            return;
        }
        unsafe {
            let _ = SendMessageW(
                HWND(self.control_hwnd as *mut _),
                WM_OVERLAY_SET_PASSTHROUGH,
                Some(WPARAM(usize::from(passthrough))),
                Some(LPARAM(0)),
            );
        }
    }

    #[cfg(test)]
    pub fn with_passthrough<F, R>(&self, f: F) -> R
    where
        F: FnOnce() -> R,
    {
        struct Reset<'a>(&'a OverlayController);
        impl Drop for Reset<'_> {
            fn drop(&mut self) {
                self.0.set_passthrough(false);
            }
        }
        self.set_passthrough(true);
        let _guard = Reset(self);
        f()
    }

    pub fn shutdown(&mut self) {
        if self.control_hwnd != 0 {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(self.control_hwnd as *mut _)),
                    WM_OVERLAY_SHUTDOWN,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
            self.control_hwnd = 0;
        }
        if let Some(h) = self.thread_handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for OverlayController {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    OsString::from(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn overlay_thread_main(ready_tx: std::sync::mpsc::Sender<isize>) {
    unsafe {
        let hinstance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let border_cls = to_wide("GeodeComputerBorderOverlay");
        let pill_cls = to_wide("GeodeComputerPillOverlay");
        let ctrl_cls = to_wide("GeodeComputerOverlayControl");

        let register = |name: &[u16], proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT| {
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(proc),
                hInstance: hinstance,
                lpszClassName: PCWSTR(name.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
        };

        register(&border_cls, border_wnd_proc);
        register(&pill_cls, pill_wnd_proc);
        register(&ctrl_cls, control_wnd_proc);

        let control_hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            PCWSTR(ctrl_cls.as_ptr()),
            PCWSTR(to_wide("GeodeOverlayCtrl").as_ptr()),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(hinstance),
            None,
        )
        .unwrap_or_default();

        let pill_hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            PCWSTR(pill_cls.as_ptr()),
            PCWSTR(to_wide("Geode Control Indicator").as_ptr()),
            WS_POPUP,
            0,
            0,
            PILL_WIDTH,
            PILL_HEIGHT,
            None,
            None,
            Some(hinstance),
            None,
        )
        .unwrap_or_default();
        if !pill_hwnd.0.is_null() {
            let _ = SetWindowDisplayAffinity(pill_hwnd, WDA_EXCLUDEFROMCAPTURE);
        }

        UI_STATE.with(|cell| {
            *cell.borrow_mut() = Some(UiThreadState {
                control_hwnd,
                pill_hwnd,
                border_hwnds: Vec::new(),
                hotkey_hook: ScopedHotkeyHook::new(),
                current_config: None,
                visible: false,
            });
        });

        let _ = ready_tx.send(control_hwnd.0 as isize);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        UI_STATE.with(|cell| {
            if let Some(mut st) = cell.borrow_mut().take() {
                st.hotkey_hook.uninstall();
                for b in st.border_hwnds.drain(..) {
                    let _ = DestroyWindow(b);
                }
                if !st.pill_hwnd.0.is_null() {
                    let _ = DestroyWindow(st.pill_hwnd);
                }
                if !st.control_hwnd.0.is_null() {
                    let _ = DestroyWindow(st.control_hwnd);
                }
            }
        });
    }
}

unsafe extern "system" fn control_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_OVERLAY_UPDATE => {
            let cfg = OVERLAY_CMD.lock().ok().and_then(|g| g.clone());
            if let Some(config) = cfg {
                apply_overlay_show(config);
            }
            LRESULT(0)
        }
        WM_OVERLAY_HIDE => {
            apply_overlay_hide();
            LRESULT(0)
        }
        WM_OVERLAY_SHUTDOWN => {
            apply_overlay_hide();
            PostQuitMessage(0);
            LRESULT(0)
        }
        WM_OVERLAY_SET_PASSTHROUGH => {
            let enable = wparam.0 != 0;
            UI_STATE.with(|cell| {
                if let Some(st) = cell.borrow().as_ref() {
                    if !st.pill_hwnd.0.is_null() {
                        let ex = GetWindowLongW(st.pill_hwnd, GWL_EXSTYLE) as u32;
                        let next = if enable {
                            ex | WS_EX_TRANSPARENT.0
                        } else {
                            ex & !WS_EX_TRANSPARENT.0
                        };
                        if next != ex {
                            let _ = SetWindowLongW(st.pill_hwnd, GWL_EXSTYLE, next as i32);
                            let _ = SetWindowPos(
                                st.pill_hwnd,
                                None,
                                0,
                                0,
                                0,
                                0,
                                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                            );
                        }
                    }
                }
            });
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == PULSE_TIMER_ID => {
            let phase = PILL_PULSE_PHASE.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
            UI_STATE.with(|cell| {
                if let Some(st) = cell.borrow().as_ref() {
                    if st.visible {
                        if let Some(cfg) = &st.current_config {
                            render_pill_window(
                                st.pill_hwnd,
                                cfg,
                                PILL_HOVER_STOP.load(Ordering::Relaxed),
                                phase,
                            );
                        }
                    }
                }
            });
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn border_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn in_stop_button(x: i32, y: i32) -> bool {
    (STOP_BTN_LEFT..=STOP_BTN_RIGHT).contains(&x) && (STOP_BTN_TOP..=STOP_BTN_BOTTOM).contains(&y)
}

unsafe extern "system" fn pill_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE => {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            let _ = TrackMouseEvent(&mut tme);
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let hover = in_stop_button(x, y);
            let prev = PILL_HOVER_STOP.swap(hover, Ordering::Relaxed);
            if prev != hover {
                redraw_pill_from_state();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE_MSG => {
            if PILL_HOVER_STOP.swap(false, Ordering::Relaxed) {
                redraw_pill_from_state();
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let hover = PILL_HOVER_STOP.load(Ordering::Relaxed);
            let cursor_id = if hover { IDC_HAND } else { IDC_ARROW };
            if let Ok(cur) = LoadCursorW(None, cursor_id) {
                SetCursor(Some(cur));
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_LBUTTONDOWN | WM_LBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            if msg == WM_LBUTTONUP && in_stop_button(x, y) {
                // Immediately hide locally and invoke <5ms stop callback.
                apply_overlay_hide();
                if let Some(cb) = STOP_CALLBACK.get() {
                    cb("pill");
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn redraw_pill_from_state() {
    UI_STATE.with(|cell| {
        if let Some(st) = cell.borrow().as_ref() {
            if st.visible {
                if let Some(cfg) = &st.current_config {
                    render_pill_window(
                        st.pill_hwnd,
                        cfg,
                        PILL_HOVER_STOP.load(Ordering::Relaxed),
                        PILL_PULSE_PHASE.load(Ordering::Relaxed),
                    );
                }
            }
        }
    });
}

unsafe fn apply_overlay_show(config: OverlayConfig) {
    let hinstance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
    let border_cls = to_wide("GeodeComputerBorderOverlay");

    UI_STATE.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(st) = borrow.as_mut() else {
            return;
        };

        // Ensure one border window per controlled monitor.
        while st.border_hwnds.len() > config.monitor_rects.len() {
            if let Some(h) = st.border_hwnds.pop() {
                let _ = DestroyWindow(h);
            }
        }
        while st.border_hwnds.len() < config.monitor_rects.len() {
            if let Ok(bh) = CreateWindowExW(
                WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE
                    | WS_EX_LAYERED
                    | WS_EX_TRANSPARENT,
                PCWSTR(border_cls.as_ptr()),
                PCWSTR(to_wide("Geode Border").as_ptr()),
                WS_POPUP,
                0,
                0,
                100,
                100,
                None,
                None,
                Some(hinstance),
                None,
            ) {
                let _ = SetWindowDisplayAffinity(bh, WDA_EXCLUDEFROMCAPTURE);
                st.border_hwnds.push(bh);
            } else {
                break;
            }
        }

        for (hwnd, rect) in st.border_hwnds.iter().zip(config.monitor_rects.iter()) {
            let _ = SetWindowDisplayAffinity(*hwnd, WDA_EXCLUDEFROMCAPTURE);
            let mut aff = 0u32;
            if GetWindowDisplayAffinity(*hwnd, &mut aff).is_ok() {
                LAST_BORDER_AFFINITY.store(aff, Ordering::SeqCst);
            }
            render_border_window(*hwnd, *rect, config.state);
            let _ = SetWindowPos(
                *hwnd,
                Some(HWND_TOPMOST),
                rect.x,
                rect.y,
                rect.width,
                rect.height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }

        // Position floating pill centered near the bottom of the primary controlled monitor's
        // work area (just above the taskbar, well away from browser tabs and window title bars).
        let center_pt = POINT {
            x: config.primary_rect.x + config.primary_rect.width / 2,
            y: config.primary_rect.y + config.primary_rect.height / 2,
        };
        let mut work_bottom = config.primary_rect.y + config.primary_rect.height - 56;
        let hmon = MonitorFromPoint(center_pt, MONITOR_DEFAULTTONEAREST);
        if !hmon.0.is_null() {
            let mut mi = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                work_bottom = mi.rcWork.bottom;
            }
        }
        let pill_x = config.primary_rect.x + (config.primary_rect.width - PILL_WIDTH) / 2;
        let min_y = config.primary_rect.y + 12;
        let max_y = (config.primary_rect.y + config.primary_rect.height - PILL_HEIGHT - 12).max(min_y);
        let pill_y = (work_bottom - PILL_HEIGHT - 12).clamp(min_y, max_y);
        if let Ok(mut guard) = LAST_PILL_RECT.lock() {
            *guard = Some(Rect {
                x: pill_x,
                y: pill_y,
                width: PILL_WIDTH,
                height: PILL_HEIGHT,
            });
        }
        let _ = SetWindowDisplayAffinity(st.pill_hwnd, WDA_EXCLUDEFROMCAPTURE);
        let mut pill_aff = 0u32;
        if GetWindowDisplayAffinity(st.pill_hwnd, &mut pill_aff).is_ok() {
            LAST_PILL_AFFINITY.store(pill_aff, Ordering::SeqCst);
        }
        render_pill_window(
            st.pill_hwnd,
            &config,
            PILL_HOVER_STOP.load(Ordering::Relaxed),
            PILL_PULSE_PHASE.load(Ordering::Relaxed),
        );
        let _ = SetWindowPos(
            st.pill_hwnd,
            Some(HWND_TOPMOST),
            pill_x,
            pill_y,
            PILL_WIDTH,
            PILL_HEIGHT,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );

        st.hotkey_hook.install(config.hotkey);
        if !st.visible {
            let _ = SetTimer(Some(st.control_hwnd), PULSE_TIMER_ID, 420, None);
        }
        st.current_config = Some(config);
        st.visible = true;
    });
}

unsafe fn apply_overlay_hide() {
    UI_STATE.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(st) = borrow.as_mut() else {
            return;
        };
        st.hotkey_hook.uninstall();
        let _ = KillTimer(Some(st.control_hwnd), PULSE_TIMER_ID);
        for b in &st.border_hwnds {
            let _ = ShowWindow(*b, SW_HIDE);
        }
        if !st.pill_hwnd.0.is_null() {
            let _ = ShowWindow(st.pill_hwnd, SW_HIDE);
        }
        PILL_HOVER_STOP.store(false, Ordering::Relaxed);
        st.visible = false;
    });
}

/// Draw a sleek 4px translucent accent border around the controlled monitor (0% interior opacity).
unsafe fn render_border_window(hwnd: HWND, rect: Rect, state: OverlayState) {
    let w = rect.width.max(1);
    let h = rect.height.max(1);
    let screen_dc = GetDC(None);
    let mem_dc = CreateCompatibleDC(Some(screen_dc));
    let bi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
    let Ok(dib) = CreateDIBSection(Some(mem_dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0) else {
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);
        return;
    };
    if bits.is_null() {
        let _ = DeleteObject(dib.into());
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);
        return;
    }

    let pixels = std::slice::from_raw_parts_mut(bits as *mut u32, (w as usize) * (h as usize));
    pixels.fill(0);

    // Subtle glowing accent ring: vibrant sky-blue when acting, softer indigo when thinking.
    let (r, g, b): (u32, u32, u32) = match state {
        OverlayState::Acting => (56, 189, 248),
        OverlayState::Thinking => (129, 140, 248),
    };
    let alphas: [u32; 4] = match state {
        OverlayState::Acting => [210, 155, 95, 42],
        OverlayState::Thinking => [140, 95, 55, 22],
    };

    let premul = |a: u32| -> u32 {
        let pr = (r * a) / 255;
        let pg = (g * a) / 255;
        let pb = (b * a) / 255;
        (a << 24) | (pr << 16) | (pg << 8) | pb
    };

    let wu = w as usize;
    let hu = h as usize;
    for (ring, &a) in alphas.iter().enumerate() {
        let px = premul(a);
        if ring >= hu / 2 || ring >= wu / 2 {
            break;
        }
        // Top & bottom edges
        for x in ring..(wu - ring) {
            pixels[ring * wu + x] = px;
            pixels[(hu - 1 - ring) * wu + x] = px;
        }
        // Left & right edges
        for y in ring..(hu - ring) {
            pixels[y * wu + ring] = px;
            pixels[y * wu + (wu - 1 - ring)] = px;
        }
    }

    let old = SelectObject(mem_dc, dib.into());
    let pt_dst = POINT {
        x: rect.x,
        y: rect.y,
    };
    let size = SIZE { cx: w, cy: h };
    let pt_src = POINT { x: 0, y: 0 };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let _ = UpdateLayeredWindow(
        hwnd,
        Some(screen_dc),
        Some(&pt_dst),
        Some(&size),
        Some(mem_dc),
        Some(&pt_src),
        COLORREF(0),
        Some(&blend),
        ULW_ALPHA,
    );
    let _ = SelectObject(mem_dc, old);
    let _ = DeleteObject(dib.into());
    let _ = DeleteDC(mem_dc);
    let _ = ReleaseDC(None, screen_dc);
}

#[inline]
fn premul_rgba(r: u8, g: u8, b: u8, a: u8) -> u32 {
    let af = a as u32;
    let pr = ((r as u32) * af) / 255;
    let pg = ((g as u32) * af) / 255;
    let pb = ((b as u32) * af) / 255;
    (af << 24) | (pr << 16) | (pg << 8) | pb
}

#[allow(clippy::too_many_arguments)]
fn fill_rounded_rect(
    pixels: &mut [u32],
    w: i32,
    h: i32,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    radius: f32,
    fill: u32,
    border: Option<u32>,
) {
    let cx0 = x0 as f32 + radius;
    let cy0 = y0 as f32 + radius;
    let cx1 = (x1 - 1) as f32 - radius;
    let cy1 = (y1 - 1) as f32 - radius;

    for y in y0.max(0)..y1.min(h) {
        for x in x0.max(0)..x1.min(w) {
            let fx = x as f32;
            let fy = y as f32;
            let dx = if fx < cx0 {
                cx0 - fx
            } else if fx > cx1 {
                fx - cx1
            } else {
                0.0
            };
            let dy = if fy < cy0 {
                cy0 - fy
            } else if fy > cy1 {
                fy - cy1
            } else {
                0.0
            };
            let dist = (dx * dx + dy * dy).sqrt();
            if dist <= radius + 0.5 {
                let off = (y as usize) * (w as usize) + (x as usize);
                if let Some(bcol) = border {
                    if dist >= radius - 1.1 || x == x0 || x == x1 - 1 || y == y0 || y == y1 - 1 {
                        pixels[off] = bcol;
                        continue;
                    }
                }
                pixels[off] = fill;
            }
        }
    }
}

fn fill_circle(pixels: &mut [u32], w: i32, h: i32, cx: i32, cy: i32, r: i32, col: u32) {
    let r2 = r * r;
    for dy in -r..=r {
        for dx in -r..=r {
            if dx * dx + dy * dy <= r2 {
                let x = cx + dx;
                let y = cy + dy;
                if x >= 0 && y >= 0 && x < w && y < h {
                    pixels[(y as usize) * (w as usize) + (x as usize)] = col;
                }
            }
        }
    }
}

/// Render the slim floating top-center pill (`"Geode is controlling your screen · [Stop] (Esc×2)"`).
unsafe fn render_pill_window(hwnd: HWND, config: &OverlayConfig, hover_stop: bool, pulse_phase: u32) {
    let w = PILL_WIDTH;
    let h = PILL_HEIGHT;
    let screen_dc = GetDC(None);
    let mem_dc = CreateCompatibleDC(Some(screen_dc));
    let bi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
    let Ok(dib) = CreateDIBSection(Some(mem_dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0) else {
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);
        return;
    };
    if bits.is_null() {
        let _ = DeleteObject(dib.into());
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);
        return;
    }

    let pixels = std::slice::from_raw_parts_mut(bits as *mut u32, (w as usize) * (h as usize));
    pixels.fill(0);

    // Outer frosted dark capsule.
    let bg = premul_rgba(18, 22, 30, 238);
    let border = premul_rgba(78, 100, 128, 210);
    fill_rounded_rect(pixels, w, h, 0, 0, w, h, 19.0, bg, Some(border));

    // Pulsing status dot.
    let pulse_bright = pulse_phase.is_multiple_of(2);
    let dot_col = match (config.state, pulse_bright) {
        (OverlayState::Acting, true) => premul_rgba(56, 189, 248, 255),
        (OverlayState::Acting, false) => premul_rgba(14, 165, 233, 220),
        (OverlayState::Thinking, true) => premul_rgba(165, 180, 252, 245),
        (OverlayState::Thinking, false) => premul_rgba(129, 140, 248, 190),
    };
    fill_circle(pixels, w, h, 20, h / 2, 5, dot_col);

    // Clickable Stop button pill.
    let stop_bg = if hover_stop {
        premul_rgba(239, 68, 68, 255)
    } else {
        premul_rgba(220, 38, 38, 238)
    };
    let stop_border = premul_rgba(248, 113, 113, 220);
    fill_rounded_rect(
        pixels,
        w,
        h,
        STOP_BTN_LEFT,
        STOP_BTN_TOP,
        STOP_BTN_RIGHT,
        STOP_BTN_BOTTOM,
        12.0,
        stop_bg,
        Some(stop_border),
    );

    // Render crisp text onto the DIB via GDI DrawTextW, then fix up GDI's zeroed alpha on drawn glyphs.
    let old_bmp = SelectObject(mem_dc, dib.into());
    let font_face = to_wide("Segoe UI");
    let font_main = CreateFontW(
        -13,
        0,
        0,
        0,
        FW_MEDIUM.0 as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET,
        OUT_DEFAULT_PRECIS,
        CLIP_DEFAULT_PRECIS,
        CLEARTYPE_QUALITY,
        (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
        PCWSTR(font_face.as_ptr()),
    );
    let font_btn = CreateFontW(
        -13,
        0,
        0,
        0,
        FW_SEMIBOLD.0 as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET,
        OUT_DEFAULT_PRECIS,
        CLIP_DEFAULT_PRECIS,
        CLEARTYPE_QUALITY,
        (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
        PCWSTR(font_face.as_ptr()),
    );

    let _ = SetBkMode(mem_dc, TRANSPARENT);
    let old_font = SelectObject(mem_dc, font_main.into());

    // Snapshot pre-text pixels to restore clean premultiplied alpha where GDI writes text.
    let before = pixels.to_vec();

    let status_text = match config.state {
        OverlayState::Acting => format!("Geode is controlling your screen  \u{00B7}  {}", config.hotkey.short_label()),
        OverlayState::Thinking => format!("Geode is thinking\u{2026}  \u{00B7}  {}", config.hotkey.short_label()),
    };
    let mut main_wide: Vec<u16> = OsString::from(&status_text).encode_wide().collect();
    let mut main_rect = RECT {
        left: 33,
        top: 0,
        right: STOP_BTN_LEFT - 6,
        bottom: h,
    };
    SetTextColor(mem_dc, COLORREF(0x00F5F2EE)); // soft crisp white (BGR)
    let _ = DrawTextW(
        mem_dc,
        &mut main_wide,
        &mut main_rect,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );

    let _ = SelectObject(mem_dc, font_btn.into());
    let mut stop_wide: Vec<u16> = OsString::from("Stop").encode_wide().collect();
    let mut stop_rect = RECT {
        left: STOP_BTN_LEFT,
        top: STOP_BTN_TOP,
        right: STOP_BTN_RIGHT,
        bottom: STOP_BTN_BOTTOM,
    };
    SetTextColor(mem_dc, COLORREF(0x00FFFFFF));
    let _ = DrawTextW(
        mem_dc,
        &mut stop_wide,
        &mut stop_rect,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );

    // GDI text drawing clears the high alpha byte to 0 on touched pixels; restore full opacity for text pixels.
    for (p, &orig) in pixels.iter_mut().zip(before.iter()) {
        if *p != orig {
            let b_ch = (*p & 0xFF) as u8;
            let g_ch = ((*p >> 8) & 0xFF) as u8;
            let r_ch = ((*p >> 16) & 0xFF) as u8;
            *p = premul_rgba(r_ch, g_ch, b_ch, 255);
        }
    }

    let _ = SelectObject(mem_dc, old_font);
    let _ = DeleteObject(font_main.into());
    let _ = DeleteObject(font_btn.into());

    let pill_x = config.primary_rect.x + (config.primary_rect.width - w) / 2;
    let pill_y = config.primary_rect.y + 12;
    let pt_dst = POINT {
        x: pill_x,
        y: pill_y,
    };
    let size = SIZE { cx: w, cy: h };
    let pt_src = POINT { x: 0, y: 0 };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let _ = UpdateLayeredWindow(
        hwnd,
        Some(screen_dc),
        Some(&pt_dst),
        Some(&size),
        Some(mem_dc),
        Some(&pt_src),
        COLORREF(0),
        Some(&blend),
        ULW_ALPHA,
    );

    let _ = SelectObject(mem_dc, old_bmp);
    let _ = DeleteObject(dib.into());
    let _ = DeleteDC(mem_dc);
    let _ = ReleaseDC(None, screen_dc);
}
