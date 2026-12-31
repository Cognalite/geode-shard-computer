use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::mem::size_of;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use windows::core::{BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT, TRUE, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromWindow, HDC, HMONITOR, MONITORINFOEXW,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::RemoteDesktop::{
    WTSFreeMemory, WTSQuerySessionInformationW, WTSSessionInfoEx, WTSINFOEXW,
    WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION,
};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, OpenInputDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS,
};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId, OpenProcess, OpenProcessToken,
    QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, EnumWindows, GetAncestor,
    GetClassNameW, GetCursorPos, GetForegroundWindow, GetSystemMetrics, GetWindowLongW,
    GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
    IsWindow, IsWindowVisible, IsZoomed, PostMessageW, SetForegroundWindow, SetWindowPos,
    ShowWindow, SwitchToThisWindow, WindowFromPoint, ASFW_ANY, GA_ROOT, GWL_EXSTYLE,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_NOACTIVATE,
    SWP_NOZORDER, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOW, SW_SHOWNORMAL, WM_CLOSE,
    WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};

const DESKTOP_SWITCHDESKTOP_ACCESS: u32 = 0x0100;
const WTS_SESSIONSTATE_LOCK_VAL: i32 = 0;

/// Returns true when the interactive user desktop is locked (Windows 10/11 Lock Screen via
/// `WTSSessionInfoEx`) or switched to the secure Winlogon/UAC desktop (`OpenInputDesktop`).
pub fn is_desktop_locked() -> bool {
    unsafe {
        let mut buf: PWSTR = PWSTR::null();
        let mut bytes: u32 = 0;
        if WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut buf,
            &mut bytes,
        )
        .is_ok()
        {
            let locked = if !buf.0.is_null() && (bytes as usize) >= size_of::<WTSINFOEXW>() {
                let info = &*(buf.0 as *const WTSINFOEXW);
                info.Level == 1 && info.Data.WTSInfoExLevel1.SessionFlags == WTS_SESSIONSTATE_LOCK_VAL
            } else {
                false
            };
            if !buf.0.is_null() {
                WTSFreeMemory(buf.0 as *mut _);
            }
            if locked {
                return true;
            }
        }

        match OpenInputDesktop(
            DESKTOP_CONTROL_FLAGS(0),
            false,
            DESKTOP_ACCESS_FLAGS(DESKTOP_SWITCHDESKTOP_ACCESS),
        ) {
            Ok(hdesk) => {
                let _ = CloseDesktop(hdesk);
                false
            }
            Err(_) => true,
        }
    }
}

use crate::protocol::{MonitorInfo, Point, Rect, WindowInfo};

static AUTO_MINIMIZED_GEODE: Mutex<Vec<isize>> = Mutex::new(Vec::new());

pub fn virtual_desktop_rect() -> Rect {
    unsafe {
        Rect {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            width: GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
            height: GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
        }
    }
}

pub fn cursor_position() -> Point {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    Point { x: pt.x, y: pt.y }
}

pub fn list_monitors() -> Vec<MonitorInfo> {
    struct EnumState {
        raw: Vec<(HMONITOR, MONITORINFOEXW)>,
    }

    unsafe extern "system" fn callback(
        hmonitor: HMONITOR,
        _hdc: HDC,
        _lprect: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        let state = &mut *(lparam.0 as *mut EnumState);
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(hmonitor, &mut info.monitorInfo as *mut _).as_bool() {
            state.raw.push((hmonitor, info));
        }
        TRUE
    }

    let mut state = EnumState { raw: Vec::new() };
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(callback),
            LPARAM(&mut state as *mut EnumState as isize),
        );
    }

    // Sort primary first, then left-to-right, top-to-bottom for deterministic display indices.
    state.raw.sort_by(|(_, a), (_, b)| {
        let ap = (a.monitorInfo.dwFlags & 1) != 0;
        let bp = (b.monitorInfo.dwFlags & 1) != 0;
        bp.cmp(&ap)
            .then_with(|| a.monitorInfo.rcMonitor.left.cmp(&b.monitorInfo.rcMonitor.left))
            .then_with(|| a.monitorInfo.rcMonitor.top.cmp(&b.monitorInfo.rcMonitor.top))
    });

    state
        .raw
        .into_iter()
        .enumerate()
        .map(|(idx, (hmon, info))| {
            let rc = info.monitorInfo.rcMonitor;
            let wa = info.monitorInfo.rcWork;
            let primary = (info.monitorInfo.dwFlags & 1) != 0;
            let dev_len = info
                .szDevice
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(info.szDevice.len());
            let device_name = OsString::from_wide(&info.szDevice[..dev_len])
                .to_string_lossy()
                .into_owned();
            let mut dpi_x: u32 = 96;
            let mut dpi_y: u32 = 96;
            unsafe {
                let _ = GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
            }
            let dpi = dpi_x.max(96);
            let scale_percent = ((dpi as f64 / 96.0) * 100.0).round() as u32;
            let short_dev = device_name
                .trim_start_matches(r"\\.\")
                .to_string();
            let id = format!("display-{}", idx + 1);
            let width = (rc.right - rc.left).max(1);
            let height = (rc.bottom - rc.top).max(1);
            let name = if primary {
                format!("Display {} ({}x{}, Primary)", idx + 1, width, height)
            } else {
                format!("Display {} ({}x{}, {})", idx + 1, width, height, short_dev)
            };
            MonitorInfo {
                id,
                index: idx,
                name,
                device_name,
                primary,
                rect: Rect {
                    x: rc.left,
                    y: rc.top,
                    width,
                    height,
                },
                work_area: Rect {
                    x: wa.left,
                    y: wa.top,
                    width: (wa.right - wa.left).max(1),
                    height: (wa.bottom - wa.top).max(1),
                },
                dpi,
                scale_percent,
            }
        })
        .collect()
}

pub fn monitor_for_hwnd(hwnd: HWND, monitors: &[MonitorInfo]) -> Option<MonitorInfo> {
    if monitors.is_empty() {
        return None;
    }
    let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    if unsafe { GetMonitorInfoW(hmon, &mut info.monitorInfo as *mut _).as_bool() } {
        let rc = info.monitorInfo.rcMonitor;
        if let Some(found) = monitors.iter().find(|m| {
            m.rect.x == rc.left
                && m.rect.y == rc.top
                && m.rect.right() == rc.right
                && m.rect.bottom() == rc.bottom
        }) {
            return Some(found.clone());
        }
    }
    monitors
        .iter()
        .find(|m| m.primary)
        .or_else(|| monitors.first())
        .cloned()
}

/// Snapshot process parent/child relationships + executable basenames to accurately detect
/// Geode's own desktop shell windows (ancestry + geode-app process names).
fn build_process_tree() -> (HashMap<u32, u32>, HashMap<u32, String>) {
    let mut parents = HashMap::new();
    let mut names = HashMap::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return (parents, names);
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let exe = OsString::from_wide(&entry.szExeFile[..len])
                    .to_string_lossy()
                    .into_owned();
                parents.insert(entry.th32ProcessID, entry.th32ParentProcessID);
                names.insert(entry.th32ProcessID, exe);
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    (parents, names)
}

pub fn discover_geode_pids(extra_pids: &[u32]) -> HashSet<u32> {
    let (parents, names) = build_process_tree();
    let mut geode_pids = HashSet::new();
    let self_pid = unsafe { GetCurrentProcessId() };
    // Do NOT insert self_pid: the helper's own WDA_EXCLUDEFROMCAPTURE Stop pill and border
    // overlays are not Geode's app window and must never trigger false geode_self_exclusion.
    for &p in extra_pids {
        if p != 0 && p != self_pid {
            geode_pids.insert(p);
        }
    }

    // Walk up from our own helper process to find Geode server / Geode desktop app ancestors.
    let mut cur = self_pid;
    let mut visited = HashSet::new();
    while visited.insert(cur) {
        if let Some(exe) = names.get(&cur) {
            let lower = exe.to_ascii_lowercase();
            if lower == "geode-app.exe"
                || lower == "geode.exe"
                || lower == "geode-process-host.exe"
            {
                geode_pids.insert(cur);
            }
        }
        match parents.get(&cur).copied() {
            Some(parent) if parent != 0 && parent != cur => cur = parent,
            _ => break,
        }
    }

    // Also include any running `geode-app.exe` or `geode.exe` processes and their WebView2 children.
    let mut roots: Vec<u32> = Vec::new();
    for (&pid, exe) in &names {
        let lower = exe.to_ascii_lowercase();
        if lower == "geode-app.exe" || lower == "geode.exe" {
            geode_pids.insert(pid);
            roots.push(pid);
        }
    }
    for &p in extra_pids {
        if p != 0 {
            roots.push(p);
        }
    }

    // Mark direct/transitive WebView2 children of Geode desktop app roots so embedded webview HWNDs
    // are also recognized as Geode.
    if !roots.is_empty() {
        let root_set: HashSet<u32> = roots.into_iter().collect();
        for (&pid, exe) in &names {
            let lower = exe.to_ascii_lowercase();
            if lower.contains("webview2") || lower == "msedgewebview2.exe" {
                let mut walk = pid;
                let mut seen = HashSet::new();
                while seen.insert(walk) {
                    if root_set.contains(&walk) {
                        geode_pids.insert(pid);
                        break;
                    }
                    match parents.get(&walk).copied() {
                        Some(p) if p != 0 && p != walk => walk = p,
                        _ => break,
                    }
                }
            }
        }
    }

    geode_pids
}

pub fn process_name_for_pid(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok || len == 0 {
            return String::new();
        }
        let full = OsString::from_wide(&buf[..len as usize])
            .to_string_lossy()
            .into_owned();
        full.rsplit(['\\', '/']).next().unwrap_or(&full).to_string()
    }
}

/// Detect whether `pid` runs with an elevated (Administrator / UIPI-protected) token.
/// If `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` fails with ACCESS_DENIED (5), the
/// target process is at a higher integrity level than our non-elevated helper -> return `true`.
pub fn is_process_elevated(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    unsafe {
        let handle = match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(h) => h,
            Err(err) => {
                // ERROR_ACCESS_DENIED (0x80070005) on a real process usually indicates higher integrity/PPL.
                return err.code().0 as u32 == 0x80070005;
            }
        };
        let mut token = windows::Win32::Foundation::HANDLE::default();
        let token_ok = OpenProcessToken(handle, TOKEN_QUERY, &mut token).is_ok();
        let _ = CloseHandle(handle);
        if !token_ok {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut returned_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut _),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned_len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

pub fn window_rect(hwnd: HWND) -> Rect {
    let mut rc = RECT::default();
    unsafe {
        let dwm_ok = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rc as *mut _ as *mut _,
            size_of::<RECT>() as u32,
        )
        .is_ok();
        if !dwm_ok || rc.right <= rc.left || rc.bottom <= rc.top {
            let _ = GetWindowRect(hwnd, &mut rc);
        }
    }
    Rect {
        x: rc.left,
        y: rc.top,
        width: (rc.right - rc.left).max(0),
        height: (rc.bottom - rc.top).max(0),
    }
}

pub fn window_title(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        let copied = GetWindowTextW(hwnd, &mut buf);
        if copied <= 0 {
            return String::new();
        }
        OsString::from_wide(&buf[..copied as usize])
            .to_string_lossy()
            .into_owned()
    }
}

pub fn window_class(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let copied = unsafe { GetClassNameW(hwnd, &mut buf) };
    if copied <= 0 {
        return String::new();
    }
    OsString::from_wide(&buf[..copied as usize])
        .to_string_lossy()
        .into_owned()
}

pub fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe {
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    pid
}

fn is_window_cloaked(hwnd: HWND) -> bool {
    let mut cloaked: u32 = 0;
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut _ as *mut _,
            size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
    }
}

pub fn is_geode_window(hwnd: HWND, pid: u32, title: &str, geode_pids: &HashSet<u32>, extra_hwnds: &[isize]) -> bool {
    let raw = hwnd.0 as isize;
    if extra_hwnds.contains(&raw) || geode_pids.contains(&pid) {
        return true;
    }
    let lower_title = title.trim().to_ascii_lowercase();
    if lower_title == "geode" || lower_title == "geode (dev)" {
        let proc_name = process_name_for_pid(pid).to_ascii_lowercase();
        if proc_name.contains("geode") {
            return true;
        }
    }
    false
}

pub fn list_windows(extra_geode_pids: &[u32], extra_geode_hwnds: &[isize]) -> (Vec<WindowInfo>, isize, Vec<isize>) {
    let monitors = list_monitors();
    let geode_pids = discover_geode_pids(extra_geode_pids);
    let fg = unsafe { GetForegroundWindow() };
    let fg_root = if !fg.0.is_null() {
        unsafe { GetAncestor(fg, GA_ROOT) }
    } else {
        HWND::default()
    };
    let fg_raw = fg_root.0 as isize;
    let self_pid = unsafe { GetCurrentProcessId() };

    struct EnumWindowsCtx {
        hwnds: Vec<HWND>,
    }
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut EnumWindowsCtx);
        if IsWindowVisible(hwnd).as_bool() {
            ctx.hwnds.push(hwnd);
        }
        TRUE
    }
    let mut ctx = EnumWindowsCtx { hwnds: Vec::new() };
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut _ as isize));
    }

    let mut windows = Vec::new();
    let mut geode_hwnds = Vec::new();
    let mut elevated_cache: HashMap<u32, bool> = HashMap::new();
    let mut proc_name_cache: HashMap<u32, String> = HashMap::new();

    for hwnd in ctx.hwnds {
        let pid = window_pid(hwnd);
        if pid == 0 || pid == self_pid {
            continue;
        }
        if is_window_cloaked(hwnd) {
            continue;
        }
        let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 };
        let is_tool = (ex_style & WS_EX_TOOLWINDOW.0) != 0 && (ex_style & WS_EX_APPWINDOW.0) == 0;
        if is_tool {
            continue;
        }
        let title = window_title(hwnd);
        let class_name = window_class(hwnd);
        if title.is_empty() && class_name != "ApplicationFrameWindow" {
            continue;
        }
        // Skip Windows shell background windows (Program Manager, etc.).
        if class_name == "Progman" || class_name == "WorkerW" || class_name == "Shell_TrayWnd" {
            continue;
        }
        let minimized = unsafe { IsIconic(hwnd).as_bool() };
        let maximized = unsafe { IsZoomed(hwnd).as_bool() };
        let rect = window_rect(hwnd);
        if !minimized && (rect.width < 8 || rect.height < 8) {
            continue;
        }
        let process_name = proc_name_cache
            .entry(pid)
            .or_insert_with(|| process_name_for_pid(pid))
            .clone();
        let elevated = *elevated_cache
            .entry(pid)
            .or_insert_with(|| is_process_elevated(pid));
        let is_geode = is_geode_window(hwnd, pid, &title, &geode_pids, extra_geode_hwnds);
        let raw = hwnd.0 as isize;
        if is_geode {
            geode_hwnds.push(raw);
        }
        let mon_id = monitor_for_hwnd(hwnd, &monitors)
            .map(|m| m.id)
            .unwrap_or_else(|| "display-1".to_string());
        let id = format!("w{}", windows.len() + 1);
        windows.push(WindowInfo {
            id,
            hwnd: raw,
            title,
            process_name,
            pid,
            class_name,
            rect,
            monitor_id: mon_id,
            active: raw == fg_raw,
            minimized,
            maximized,
            elevated,
            is_geode,
        });
    }

    (windows, fg_raw, geode_hwnds)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PointCheckResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    pub target_hwnd: isize,
    pub target_title: String,
    pub target_process: String,
    pub target_pid: u32,
    pub is_geode: bool,
    pub elevated: bool,
    pub occluded: bool,
}

pub fn check_point(
    x: i32,
    y: i32,
    expected_hwnd: Option<isize>,
    allowed_rect: Option<Rect>,
    extra_geode_pids: &[u32],
    extra_geode_hwnds: &[isize],
) -> PointCheckResult {
    if let Some(allowed) = allowed_rect {
        if !allowed.contains_point(x, y) {
            return PointCheckResult {
                ok: false,
                reason: Some(format!(
                    "Target point ({x}, {y}) lies outside the allowed monitor bounds ({},{} {}x{}).",
                    allowed.x, allowed.y, allowed.width, allowed.height
                )),
                error_code: Some("outside_allowed_monitor".to_string()),
                target_hwnd: 0,
                target_title: String::new(),
                target_process: String::new(),
                target_pid: 0,
                is_geode: false,
                elevated: false,
                occluded: false,
            };
        }
    }

    let hwnd_at = unsafe { WindowFromPoint(POINT { x, y }) };
    let root = if !hwnd_at.0.is_null() {
        let anc = unsafe { GetAncestor(hwnd_at, GA_ROOT) };
        if !anc.0.is_null() { anc } else { hwnd_at }
    } else {
        HWND::default()
    };

    let raw_root = root.0 as isize;
    let pid = if !root.0.is_null() { window_pid(root) } else { 0 };
    let title = if !root.0.is_null() { window_title(root) } else { String::new() };
    let proc_name = process_name_for_pid(pid);
    let geode_pids = discover_geode_pids(extra_geode_pids);
    let is_geode = !root.0.is_null() && is_geode_window(root, pid, &title, &geode_pids, extra_geode_hwnds);
    if is_geode {
        return PointCheckResult {
            ok: false,
            reason: Some("Refused: target point falls inside Geode's own window (self-exclusion guard).".to_string()),
            error_code: Some("geode_self_exclusion".to_string()),
            target_hwnd: raw_root,
            target_title: title,
            target_process: proc_name,
            target_pid: pid,
            is_geode: true,
            elevated: false,
            occluded: false,
        };
    }

    let elevated = is_process_elevated(pid);
    if elevated {
        return PointCheckResult {
            ok: false,
            reason: Some(format!(
                "Elevated window requires user input: \"{}\" ({}) is running as Administrator and cannot receive non-elevated input.",
                if title.is_empty() { "Administrator window" } else { &title },
                if proc_name.is_empty() { "elevated" } else { &proc_name }
            )),
            error_code: Some("elevated_window".to_string()),
            target_hwnd: raw_root,
            target_title: title,
            target_process: proc_name,
            target_pid: pid,
            is_geode: false,
            elevated: true,
            occluded: false,
        };
    }

    if let Some(exp) = expected_hwnd {
        if exp != 0 && raw_root != exp {
            // Allow same-PID popup menus / tooltips / dropdowns belonging to the expected window.
            let exp_hwnd = HWND(exp as *mut _);
            let exp_pid = if unsafe { IsWindow(Some(exp_hwnd)).as_bool() } {
                window_pid(exp_hwnd)
            } else {
                0
            };
            if exp_pid == 0 || exp_pid != pid {
                let cover_label = if !title.is_empty() {
                    format!("\"{title}\" ({proc_name})")
                } else if !proc_name.is_empty() {
                    proc_name.clone()
                } else {
                    format!("window 0x{raw_root:x}")
                };
                return PointCheckResult {
                    ok: false,
                    reason: Some(format!(
                        "Target element is occluded at ({x}, {y}) by {cover_label}. Focus the target window or dismiss the covering window first."
                    )),
                    error_code: Some("occluded".to_string()),
                    target_hwnd: raw_root,
                    target_title: title,
                    target_process: proc_name,
                    target_pid: pid,
                    is_geode: false,
                    elevated: false,
                    occluded: true,
                };
            }
        }
    }

    PointCheckResult {
        ok: true,
        reason: None,
        error_code: None,
        target_hwnd: raw_root,
        target_title: title,
        target_process: proc_name,
        target_pid: pid,
        is_geode: false,
        elevated: false,
        occluded: false,
    }
}

pub fn focus_window(
    hwnd_raw: isize,
    extra_geode_pids: &[u32],
    extra_geode_hwnds: &[isize],
) -> Result<WindowInfo, (String, String)> {
    let hwnd = HWND(hwnd_raw as *mut _);
    if hwnd_raw == 0 || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return Err(("window_not_found".into(), format!("Window handle {hwnd_raw} no longer exists.")));
    }
    let pid = window_pid(hwnd);
    let title = window_title(hwnd);
    let geode_pids = discover_geode_pids(extra_geode_pids);
    if is_geode_window(hwnd, pid, &title, &geode_pids, extra_geode_hwnds) {
        return Err(("geode_self_exclusion".into(), "Refused: cannot target Geode's own window.".into()));
    }
    if is_process_elevated(pid) {
        return Err((
            "elevated_window".into(),
            format!("Elevated window requires user input: \"{title}\" is running as Administrator."),
        ));
    }

    let is_foreground_root = |target: HWND| -> bool {
        let fg = unsafe { GetForegroundWindow() };
        if fg.0.is_null() {
            return false;
        }
        let fg_root = unsafe { GetAncestor(fg, GA_ROOT) };
        fg == target || fg_root == target
    };

    unsafe {
        // Avoid calling ShowWindow(SW_SHOW) on an already-visible, non-minimized window
        // (e.g. a maximized Chromium window), which is unnecessary and can disturb window state.
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        } else if !IsWindowVisible(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let cur_tid = GetCurrentThreadId();
        let fg = GetForegroundWindow();
        let fg_tid = if !fg.0.is_null() {
            GetWindowThreadProcessId(fg, None)
        } else {
            0
        };
        let target_tid = GetWindowThreadProcessId(hwnd, None);
        // Attach the helper's OWN calling thread to the current foreground thread (and target
        // thread when distinct) so SetForegroundWindow succeeds across Windows' foreground lock.
        let attached_fg =
            fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
        let attached_target = target_tid != 0
            && target_tid != cur_tid
            && target_tid != fg_tid
            && AttachThreadInput(cur_tid, target_tid, true).as_bool();
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        if attached_target {
            let _ = AttachThreadInput(cur_tid, target_tid, false);
        }
        if attached_fg {
            let _ = AttachThreadInput(cur_tid, fg_tid, false);
        }
        if !is_foreground_root(hwnd) {
            SwitchToThisWindow(hwnd, true);
        }
    }

    // Give Windows a brief window to finish activating the target before checking `active`.
    for _ in 0..10 {
        if is_foreground_root(hwnd) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }

    let monitors = list_monitors();
    let mon_id = monitor_for_hwnd(hwnd, &monitors)
        .map(|m| m.id)
        .unwrap_or_else(|| "display-1".to_string());
    Ok(WindowInfo {
        id: format!("hwnd:{hwnd_raw}"),
        hwnd: hwnd_raw,
        title: window_title(hwnd),
        process_name: process_name_for_pid(pid),
        pid,
        class_name: window_class(hwnd),
        rect: window_rect(hwnd),
        monitor_id: mon_id,
        active: is_foreground_root(hwnd),
        minimized: unsafe { IsIconic(hwnd).as_bool() },
        maximized: unsafe { IsZoomed(hwnd).as_bool() },
        elevated: false,
        is_geode: false,
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowOpKind {
    Minimize,
    Maximize,
    Restore,
    MoveResize,
    Close,
}

pub fn window_op(
    hwnd_raw: isize,
    op: WindowOpKind,
    rect: Option<Rect>,
    extra_geode_pids: &[u32],
    extra_geode_hwnds: &[isize],
) -> Result<(), (String, String)> {
    let hwnd = HWND(hwnd_raw as *mut _);
    if hwnd_raw == 0 || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return Err(("window_not_found".into(), format!("Window handle {hwnd_raw} no longer exists.")));
    }
    let pid = window_pid(hwnd);
    let title = window_title(hwnd);
    let geode_pids = discover_geode_pids(extra_geode_pids);
    if is_geode_window(hwnd, pid, &title, &geode_pids, extra_geode_hwnds) {
        return Err(("geode_self_exclusion".into(), "Refused: cannot operate on Geode's own window.".into()));
    }
    if is_process_elevated(pid) {
        return Err((
            "elevated_window".into(),
            format!("Elevated window requires user input: \"{title}\" is running as Administrator."),
        ));
    }

    unsafe {
        match op {
            WindowOpKind::Minimize => {
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
            }
            WindowOpKind::Maximize => {
                let _ = ShowWindow(hwnd, SW_MAXIMIZE);
            }
            WindowOpKind::Restore => {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            WindowOpKind::MoveResize => {
                let r = rect.ok_or_else(|| {
                    ("invalid_params".into(), "move_resize requires rect {x,y,width,height}.".into())
                })?;
                if IsIconic(hwnd).as_bool() || IsZoomed(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                SetWindowPos(
                    hwnd,
                    None,
                    r.x,
                    r.y,
                    r.width.max(80),
                    r.height.max(60),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                )
                .map_err(|e| ("window_op_failed".into(), format!("SetWindowPos failed: {e}")))?;
            }
            WindowOpKind::Close => {
                PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0))
                    .map_err(|e| ("window_op_failed".into(), format!("WM_CLOSE failed: {e}")))?;
            }
        }
    }
    Ok(())
}

fn to_wide_null(s: &str) -> Vec<u16> {
    OsString::from(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

pub fn open_app(target: &str, args: Option<&str>) -> Result<(), (String, String)> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err(("invalid_params".into(), "open_app requires a non-empty app name, path, or URI.".into()));
    }
    if trimmed.contains('\0') || args.is_some_and(|a| a.contains('\0')) {
        return Err(("invalid_params".into(), "open_app target/args must not contain NUL bytes.".into()));
    }
    let verb = to_wide_null("open");
    let file = to_wide_null(trimmed);
    let params_vec = args.map(to_wide_null);
    let params_ptr = params_vec
        .as_ref()
        .map(|v| PCWSTR(v.as_ptr()))
        .unwrap_or(PCWSTR::null());

    let res = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            params_ptr,
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (res.0 as isize) <= 32 {
        return Err((
            "open_app_failed".into(),
            format!("Failed to launch \"{trimmed}\" (ShellExecuteW code {}).", res.0 as isize),
        ));
    }
    Ok(())
}

pub fn minimize_geode_windows(extra_geode_pids: &[u32], extra_geode_hwnds: &[isize]) -> Vec<isize> {
    let (windows, _, _) = list_windows(extra_geode_pids, extra_geode_hwnds);
    let mut minimized_now = Vec::new();
    for w in windows {
        if w.is_geode && !w.minimized {
            let hwnd = HWND(w.hwnd as *mut _);
            unsafe {
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
            }
            minimized_now.push(w.hwnd);
        }
    }
    if let Ok(mut guard) = AUTO_MINIMIZED_GEODE.lock() {
        for h in &minimized_now {
            if !guard.contains(h) {
                guard.push(*h);
            }
        }
    }
    minimized_now
}

pub fn restore_geode_windows() -> Vec<isize> {
    let hwnds: Vec<isize> = match AUTO_MINIMIZED_GEODE.lock() {
        Ok(mut guard) => std::mem::take(&mut *guard),
        Err(_) => Vec::new(),
    };
    let mut restored = Vec::new();
    for raw in hwnds {
        let hwnd = HWND(raw as *mut _);
        unsafe {
            if IsWindow(Some(hwnd)).as_bool() && IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
                restored.push(raw);
            }
        }
    }
    restored
}
