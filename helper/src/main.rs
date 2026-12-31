mod capture;
mod hotkey;
mod input;
mod overlay;
mod protocol;
mod uia;
mod windows;

use std::io::{self, BufRead, BufWriter, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::{json, Value};

use crate::capture::CaptureEngine;
use crate::input::MouseButton;
use crate::overlay::{OverlayConfig, OverlayController};
use crate::protocol::{
    AnnotationBox, OverlayState, Point, Rect, RpcEvent, RpcRequest, RpcResponse, StopHotkey,
    HELPER_VERSION,
};
use crate::uia::UiaEngine;
use crate::windows::{
    check_point, focus_window, list_monitors, list_windows, minimize_geode_windows, open_app,
    restore_geode_windows, virtual_desktop_rect, window_op, WindowOpKind,
};

struct OutputWriter {
    writer: Mutex<BufWriter<io::Stdout>>,
}

impl OutputWriter {
    fn new() -> Self {
        Self {
            writer: Mutex::new(BufWriter::new(io::stdout())),
        }
    }

    fn send_response(&self, resp: &RpcResponse) {
        if let Ok(line) = serde_json::to_string(resp) {
            if let Ok(mut w) = self.writer.lock() {
                let _ = w.write_all(line.as_bytes());
                let _ = w.write_all(b"\n");
                let _ = w.flush();
            }
        }
    }

    fn send_event(&self, event: &str, data: Value) {
        let ev = RpcEvent {
            event: event.to_string(),
            data,
        };
        if let Ok(line) = serde_json::to_string(&ev) {
            if let Ok(mut w) = self.writer.lock() {
                let _ = w.write_all(line.as_bytes());
                let _ = w.write_all(b"\n");
                let _ = w.flush();
            }
        }
    }
}

fn enable_dpi_awareness() -> bool {
    unsafe {
        use ::windows::Win32::UI::HiDpi::{
            AreDpiAwarenessContextsEqual, GetThreadDpiAwarenessContext,
            SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        };
        if SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).is_ok() {
            return true;
        }
        // When the embedded PE manifest already declared PerMonitorV2, SetProcessDpiAwarenessContext
        // returns ERROR_ACCESS_DENIED because awareness is immutable; verify the active context!
        let ctx = GetThreadDpiAwarenessContext();
        AreDpiAwarenessContextsEqual(ctx, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).as_bool()
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CaptureParams {
    monitor_id: Option<String>,
    rect: Option<Rect>,
    #[serde(default = "default_max_edge")]
    max_edge: u32,
    #[serde(default = "default_quality")]
    quality: u8,
    #[serde(default = "default_true")]
    cursor: bool,
    last_click: Option<Point>,
    #[serde(default)]
    annotations: Vec<AnnotationBox>,
    skip_encode_if_hash: Option<String>,
}

fn default_max_edge() -> u32 {
    1280
}
fn default_quality() -> u8 {
    78
}
fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UiaParams {
    hwnd: Option<isize>,
    frame_rect: Rect,
    #[serde(default = "default_max_elements")]
    max_elements: usize,
    #[serde(default = "default_max_depth")]
    max_depth: usize,
}
fn default_max_elements() -> usize {
    180
}
fn default_max_depth() -> usize {
    12
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GeodeFilterParams {
    #[serde(default)]
    geode_pids: Vec<u32>,
    #[serde(default)]
    geode_hwnds: Vec<isize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CheckPointParams {
    x: i32,
    y: i32,
    expected_hwnd: Option<isize>,
    allowed_rect: Option<Rect>,
    #[serde(default)]
    geode_pids: Vec<u32>,
    #[serde(default)]
    geode_hwnds: Vec<isize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SettleParams {
    monitor_id: Option<String>,
    rect: Option<Rect>,
    baseline_hash: String,
    #[serde(default = "default_onset_ms")]
    onset_ms: u64,
    #[serde(default = "default_stable_ms")]
    stable_ms: u64,
    #[serde(default = "default_max_wait_ms")]
    max_wait_ms: u64,
    #[serde(default = "default_poll_ms")]
    poll_ms: u64,
}
fn default_onset_ms() -> u64 {
    250
}
fn default_stable_ms() -> u64 {
    170
}
fn default_max_wait_ms() -> u64 {
    2000
}
fn default_poll_ms() -> u64 {
    25
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OverlayShowParams {
    state: OverlayState,
    #[serde(default)]
    monitor_rects: Vec<Rect>,
    primary_rect: Option<Rect>,
    #[serde(default)]
    hotkey: StopHotkey,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InputActionParams {
    op: String,
    x: Option<i32>,
    y: Option<i32>,
    x2: Option<i32>,
    y2: Option<i32>,
    dx: Option<i32>,
    dy: Option<i32>,
    text: Option<String>,
    combo: Option<String>,
    #[serde(default)]
    modifiers: Vec<String>,
    #[serde(default)]
    clear_first: bool,
    #[serde(default)]
    press_enter: bool,
    button: Option<String>,
    steps: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FocusWindowParams {
    hwnd: isize,
    #[serde(default)]
    geode_pids: Vec<u32>,
    #[serde(default)]
    geode_hwnds: Vec<isize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WindowOpParams {
    hwnd: isize,
    op: WindowOpKind,
    rect: Option<Rect>,
    #[serde(default)]
    geode_pids: Vec<u32>,
    #[serde(default)]
    geode_hwnds: Vec<isize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenAppParams {
    target: String,
    args: Option<String>,
}

fn main() {
    let dpi_aware = enable_dpi_awareness();
    let out = Arc::new(OutputWriter::new());
    let stop_flag = Arc::new(AtomicBool::new(false));
    let current_hotkey = Arc::new(Mutex::new(StopHotkey::DoubleEsc));

    let stop_for_cb = stop_flag.clone();
    let out_for_cb = out.clone();
    let hotkey_for_cb = current_hotkey.clone();
    let overlay = Arc::new(Mutex::new(OverlayController::start(Arc::new(move |source| {
        let already = stop_for_cb.swap(true, Ordering::SeqCst);
        input::release_all_held();
        let _ = restore_geode_windows();
        if !already {
            let hk = hotkey_for_cb
                .lock()
                .map(|g| *g)
                .unwrap_or(StopHotkey::DoubleEsc);
            out_for_cb.send_event(
                "stopped_by_user",
                json!({
                    "source": source,
                    "hotkey": hk,
                    "timestampMs": now_ms(),
                }),
            );
        }
    }))));

    let (work_tx, work_rx) = mpsc::channel::<RpcRequest>();
    let worker_out = out.clone();
    let worker_stop = stop_flag.clone();
    let worker_overlay = overlay.clone();
    let worker_hotkey = current_hotkey.clone();

    let worker = thread::Builder::new()
        .name("geode-computer-worker".to_string())
        .spawn(move || {
            let mut capture = CaptureEngine::new();
            let uia = UiaEngine::start();

            while let Ok(req) = work_rx.recv() {
                let resp = handle_worker_request(
                    &req,
                    &mut capture,
                    &uia,
                    &worker_stop,
                    &worker_overlay,
                    &worker_hotkey,
                    dpi_aware,
                );
                worker_out.send_response(&resp);
            }
        })
        .expect("spawn computer worker thread");

    // Read NDJSON lines from stdin. High-priority control commands (abort, overlay_hide,
    // clear_stop, ping, shutdown) execute immediately without waiting behind in-flight actions.
    let stdin = io::stdin();
    for line_res in stdin.lock().lines() {
        let Ok(line) = line_res else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: RpcRequest = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(e) => {
                out.send_response(&RpcResponse::err(
                    Value::Null,
                    "invalid_json",
                    format!("Malformed JSON-RPC request: {e}"),
                    None,
                ));
                continue;
            }
        };

        match req.method.as_str() {
            "ping" => {
                let monitors = list_monitors();
                out.send_response(&RpcResponse::ok(
                    req.id,
                    json!({
                        "version": HELPER_VERSION,
                        "platform": "windows",
                        "pid": std::process::id(),
                        "dpiAware": dpi_aware,
                        "monitorsCount": monitors.len(),
                        "stopped": stop_flag.load(Ordering::SeqCst),
                    }),
                ));
            }
            "abort" => {
                stop_flag.store(true, Ordering::SeqCst);
                input::release_all_held();
                if let Ok(ov) = overlay.lock() {
                    ov.hide();
                }
                let restored = restore_geode_windows();
                out.send_response(&RpcResponse::ok(
                    req.id,
                    json!({ "aborted": true, "restoredGeodeHwnds": restored }),
                ));
            }
            "clear_stop" => {
                stop_flag.store(false, Ordering::SeqCst);
                out.send_response(&RpcResponse::ok(req.id, json!({ "cleared": true })));
            }
            "overlay_show" => {
                match serde_json::from_value::<OverlayShowParams>(req.params) {
                    Ok(p) => {
                        let monitors = list_monitors();
                        let rects = if p.monitor_rects.is_empty() {
                            monitors.iter().map(|m| m.rect).collect()
                        } else {
                            p.monitor_rects
                        };
                        let primary = p
                            .primary_rect
                            .or_else(|| monitors.iter().find(|m| m.primary).map(|m| m.rect))
                            .or_else(|| rects.first().copied())
                            .unwrap_or(Rect {
                                x: 0,
                                y: 0,
                                width: 1920,
                                height: 1080,
                            });
                        if let Ok(mut hk) = current_hotkey.lock() {
                            *hk = p.hotkey;
                        }
                        if let Ok(ov) = overlay.lock() {
                            ov.show(OverlayConfig {
                                state: p.state,
                                monitor_rects: rects,
                                primary_rect: primary,
                                hotkey: p.hotkey,
                            });
                        }
                        out.send_response(&RpcResponse::ok(req.id, json!({ "shown": true })));
                    }
                    Err(e) => out.send_response(&RpcResponse::err(
                        req.id,
                        "invalid_params",
                        format!("Invalid overlay_show params: {e}"),
                        None,
                    )),
                }
            }
            "overlay_hide" => {
                if let Ok(ov) = overlay.lock() {
                    ov.hide();
                }
                out.send_response(&RpcResponse::ok(req.id, json!({ "hidden": true })));
            }
            "shutdown" => {
                stop_flag.store(true, Ordering::SeqCst);
                input::release_all_held();
                if let Ok(mut ov) = overlay.lock() {
                    ov.shutdown();
                }
                let _ = restore_geode_windows();
                out.send_response(&RpcResponse::ok(req.id, json!({ "ok": true })));
                break;
            }
            _ => {
                if work_tx.send(req).is_err() {
                    break;
                }
            }
        }
    }

    drop(work_tx);
    stop_flag.store(true, Ordering::SeqCst);
    input::release_all_held();
    if let Ok(mut ov) = overlay.lock() {
        ov.shutdown();
    }
    let _ = restore_geode_windows();
    let _ = worker.join();
}

fn with_overlay_passthrough<F, R>(overlay: &Arc<Mutex<OverlayController>>, f: F) -> R
where
    F: FnOnce() -> R,
{
    struct Reset<'a>(&'a Arc<Mutex<OverlayController>>);
    impl Drop for Reset<'_> {
        fn drop(&mut self) {
            if let Ok(ov) = self.0.lock() {
                ov.set_passthrough(false);
            }
        }
    }
    if let Ok(ov) = overlay.lock() {
        ov.set_passthrough(true);
    }
    let _guard = Reset(overlay);
    f()
}

fn handle_worker_request(
    req: &RpcRequest,
    capture: &mut CaptureEngine,
    uia: &UiaEngine,
    stop: &AtomicBool,
    overlay: &Arc<Mutex<OverlayController>>,
    _hotkey: &Arc<Mutex<StopHotkey>>,
    dpi_aware: bool,
) -> RpcResponse {
    match req.method.as_str() {
        "list_monitors" => {
            let monitors = list_monitors();
            let vdesk = virtual_desktop_rect();
            RpcResponse::ok(
                req.id.clone(),
                json!({
                    "monitors": monitors,
                    "virtualDesktop": vdesk,
                    "dpiAware": dpi_aware,
                }),
            )
        }
        "list_windows" => {
            let p: GeodeFilterParams =
                serde_json::from_value(req.params.clone()).unwrap_or(GeodeFilterParams {
                    geode_pids: vec![],
                    geode_hwnds: vec![],
                });
            let (windows, foreground_hwnd, geode_hwnds) =
                list_windows(&p.geode_pids, &p.geode_hwnds);
            RpcResponse::ok(
                req.id.clone(),
                json!({
                    "windows": windows,
                    "foregroundHwnd": foreground_hwnd,
                    "geodeHwnds": geode_hwnds,
                }),
            )
        }
        "capture" => {
            let p: CaptureParams = match serde_json::from_value(req.params.clone()) {
                Ok(v) => v,
                Err(e) => {
                    return RpcResponse::err(
                        req.id.clone(),
                        "invalid_params",
                        format!("Invalid capture params: {e}"),
                        None,
                    );
                }
            };
            match capture.capture_encoded(
                p.monitor_id.as_deref(),
                p.rect,
                p.max_edge,
                p.quality,
                p.cursor,
                p.last_click,
                &p.annotations,
                p.skip_encode_if_hash.as_deref(),
            ) {
                Ok(res) => RpcResponse::ok(req.id.clone(), serde_json::to_value(res).unwrap()),
                Err((code, msg)) => RpcResponse::err(req.id.clone(), code, msg, None),
            }
        }
        "frame_hash" => {
            let monitor_id = req
                .params
                .get("monitorId")
                .and_then(|v| v.as_str());
            let rect: Option<Rect> = req
                .params
                .get("rect")
                .and_then(|v| serde_json::from_value(v.clone()).ok());
            match capture.grab_hash(monitor_id, rect) {
                Ok(hash) => RpcResponse::ok(req.id.clone(), json!({ "frameHash": hash })),
                Err((code, msg)) => RpcResponse::err(req.id.clone(), code, msg, None),
            }
        }
        "wait_settle" => {
            let p: SettleParams = match serde_json::from_value(req.params.clone()) {
                Ok(v) => v,
                Err(e) => {
                    return RpcResponse::err(
                        req.id.clone(),
                        "invalid_params",
                        format!("Invalid wait_settle params: {e}"),
                        None,
                    );
                }
            };
            match capture.wait_settle(
                p.monitor_id.as_deref(),
                p.rect,
                &p.baseline_hash,
                p.onset_ms,
                p.stable_ms,
                p.max_wait_ms,
                p.poll_ms,
                stop,
            ) {
                Ok(res) => RpcResponse::ok(req.id.clone(), serde_json::to_value(res).unwrap()),
                Err((code, msg)) => RpcResponse::err(req.id.clone(), code, msg, None),
            }
        }
        "uia_snapshot" => {
            let p: UiaParams = match serde_json::from_value(req.params.clone()) {
                Ok(v) => v,
                Err(e) => {
                    return RpcResponse::err(
                        req.id.clone(),
                        "invalid_params",
                        format!("Invalid uia_snapshot params: {e}"),
                        None,
                    );
                }
            };
            match uia.snapshot(p.hwnd, p.frame_rect, p.max_elements, p.max_depth) {
                Ok(res) => RpcResponse::ok(req.id.clone(), serde_json::to_value(res).unwrap()),
                Err((code, msg)) => RpcResponse::err(req.id.clone(), code, msg, None),
            }
        }
        "check_point" => {
            let p: CheckPointParams = match serde_json::from_value(req.params.clone()) {
                Ok(v) => v,
                Err(e) => {
                    return RpcResponse::err(
                        req.id.clone(),
                        "invalid_params",
                        format!("Invalid check_point params: {e}"),
                        None,
                    );
                }
            };
            let res = with_overlay_passthrough(overlay, || {
                check_point(
                    p.x,
                    p.y,
                    p.expected_hwnd,
                    p.allowed_rect,
                    &p.geode_pids,
                    &p.geode_hwnds,
                )
            });
            RpcResponse::ok(req.id.clone(), serde_json::to_value(res).unwrap())
        }
        "input_action" => {
            let p: InputActionParams = match serde_json::from_value(req.params.clone()) {
                Ok(v) => v,
                Err(e) => {
                    return RpcResponse::err(
                        req.id.clone(),
                        "invalid_params",
                        format!("Invalid input_action params: {e}"),
                        None,
                    );
                }
            };
            let res: Result<Value, (String, String)> = match p.op.as_str() {
                "click" => {
                    let (Some(x), Some(y)) = (p.x, p.y) else {
                        return RpcResponse::err(req.id.clone(), "invalid_params", "click requires x and y.", None);
                    };
                    with_overlay_passthrough(overlay, || {
                        input::click_mouse(x, y, MouseButton::Left, false, &p.modifiers, stop)
                    })
                    .map(|()| json!({ "ok": true }))
                }
                "dblclick" => {
                    let (Some(x), Some(y)) = (p.x, p.y) else {
                        return RpcResponse::err(req.id.clone(), "invalid_params", "dblclick requires x and y.", None);
                    };
                    with_overlay_passthrough(overlay, || {
                        input::click_mouse(x, y, MouseButton::Left, true, &p.modifiers, stop)
                    })
                    .map(|()| json!({ "ok": true }))
                }
                "right_click" => {
                    let (Some(x), Some(y)) = (p.x, p.y) else {
                        return RpcResponse::err(req.id.clone(), "invalid_params", "right_click requires x and y.", None);
                    };
                    with_overlay_passthrough(overlay, || {
                        input::click_mouse(x, y, MouseButton::Right, false, &p.modifiers, stop)
                    })
                    .map(|()| json!({ "ok": true }))
                }
                "middle_click" => {
                    let (Some(x), Some(y)) = (p.x, p.y) else {
                        return RpcResponse::err(req.id.clone(), "invalid_params", "middle_click requires x and y.", None);
                    };
                    with_overlay_passthrough(overlay, || {
                        input::click_mouse(x, y, MouseButton::Middle, false, &p.modifiers, stop)
                    })
                    .map(|()| json!({ "ok": true }))
                }
                "move" => {
                    let (Some(x), Some(y)) = (p.x, p.y) else {
                        return RpcResponse::err(req.id.clone(), "invalid_params", "move requires x and y.", None);
                    };
                    with_overlay_passthrough(overlay, || input::move_mouse(x, y, stop))
                        .map(|()| json!({ "ok": true }))
                }
                "drag" => {
                    let (Some(x1), Some(y1), Some(x2), Some(y2)) = (p.x, p.y, p.x2, p.y2) else {
                        return RpcResponse::err(req.id.clone(), "invalid_params", "drag requires x, y, x2, y2.", None);
                    };
                    let btn = match p.button.as_deref() {
                        Some("right") => MouseButton::Right,
                        Some("middle") => MouseButton::Middle,
                        _ => MouseButton::Left,
                    };
                    with_overlay_passthrough(overlay, || {
                        input::drag_mouse(x1, y1, x2, y2, btn, p.steps.unwrap_or(10), stop)
                    })
                    .map(|()| json!({ "ok": true }))
                }
                "scroll" => {
                    let (Some(x), Some(y)) = (p.x, p.y) else {
                        return RpcResponse::err(req.id.clone(), "invalid_params", "scroll requires x and y.", None);
                    };
                    with_overlay_passthrough(overlay, || {
                        input::scroll_mouse(x, y, p.dx.unwrap_or(0), p.dy.unwrap_or(0), stop)
                    })
                    .map(|()| json!({ "ok": true }))
                }
                "type" => {
                    let text = p.text.as_deref().unwrap_or("");
                    input::type_text(text, p.clear_first, p.press_enter, stop)
                        .map(|method| json!({ "ok": true, "method": method }))
                }
                "key" => {
                    let Some(combo) = p.combo.as_deref() else {
                        return RpcResponse::err(req.id.clone(), "invalid_params", "key requires combo.", None);
                    };
                    input::send_key_combo(combo, stop).map(|()| json!({ "ok": true }))
                }
                "release_all" => {
                    input::release_all_held();
                    Ok(json!({ "ok": true }))
                }
                other => Err((
                    "unknown_op".into(),
                    format!("Unsupported input_action op: \"{other}\"."),
                )),
            };
            match res {
                Ok(v) => RpcResponse::ok(req.id.clone(), v),
                Err((code, msg)) => RpcResponse::err(req.id.clone(), code, msg, None),
            }
        }
        "focus_window" => {
            let p: FocusWindowParams = match serde_json::from_value(req.params.clone()) {
                Ok(v) => v,
                Err(e) => {
                    return RpcResponse::err(req.id.clone(), "invalid_params", format!("Invalid focus_window params: {e}"), None);
                }
            };
            match focus_window(p.hwnd, &p.geode_pids, &p.geode_hwnds) {
                Ok(win) => RpcResponse::ok(req.id.clone(), serde_json::to_value(win).unwrap()),
                Err((code, msg)) => RpcResponse::err(req.id.clone(), code, msg, None),
            }
        }
        "window_op" => {
            let p: WindowOpParams = match serde_json::from_value(req.params.clone()) {
                Ok(v) => v,
                Err(e) => {
                    return RpcResponse::err(req.id.clone(), "invalid_params", format!("Invalid window_op params: {e}"), None);
                }
            };
            match window_op(p.hwnd, p.op, p.rect, &p.geode_pids, &p.geode_hwnds) {
                Ok(()) => RpcResponse::ok(req.id.clone(), json!({ "ok": true })),
                Err((code, msg)) => RpcResponse::err(req.id.clone(), code, msg, None),
            }
        }
        "open_app" => {
            let p: OpenAppParams = match serde_json::from_value(req.params.clone()) {
                Ok(v) => v,
                Err(e) => {
                    return RpcResponse::err(req.id.clone(), "invalid_params", format!("Invalid open_app params: {e}"), None);
                }
            };
            match open_app(&p.target, p.args.as_deref()) {
                Ok(()) => RpcResponse::ok(req.id.clone(), json!({ "ok": true })),
                Err((code, msg)) => RpcResponse::err(req.id.clone(), code, msg, None),
            }
        }
        "minimize_geode" => {
            let p: GeodeFilterParams =
                serde_json::from_value(req.params.clone()).unwrap_or(GeodeFilterParams {
                    geode_pids: vec![],
                    geode_hwnds: vec![],
                });
            let minimized = minimize_geode_windows(&p.geode_pids, &p.geode_hwnds);
            RpcResponse::ok(req.id.clone(), json!({ "minimizedHwnds": minimized }))
        }
        "restore_geode" => {
            let restored = restore_geode_windows();
            RpcResponse::ok(req.id.clone(), json!({ "restoredHwnds": restored }))
        }
        "invalidate_capture" => {
            capture.invalidate_all();
            RpcResponse::ok(req.id.clone(), json!({ "ok": true }))
        }
        other => RpcResponse::err(
            req.id.clone(),
            "unknown_method",
            format!("Unknown RPC method: \"{other}\"."),
            None,
        ),
    }
}

#[cfg(test)]
mod integration_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn live_windows_monitors_capture_uia_and_overlay_exclusion() {
        use ::windows::Win32::UI::WindowsAndMessaging::WDA_EXCLUDEFROMCAPTURE;

        let _ = enable_dpi_awareness();
        let monitors = list_monitors();
        assert!(!monitors.is_empty(), "Expected at least one Windows monitor");
        let primary = monitors
            .iter()
            .find(|m| m.primary)
            .unwrap_or(&monitors[0])
            .clone();
        assert!(primary.rect.width >= 320 && primary.rect.height >= 240);

        let locked = crate::windows::is_desktop_locked();

        // 1. Show WDA_EXCLUDEFROMCAPTURE border + floating pill overlay and verify Win32
        // display affinity is enforced on BOTH border and pill windows!
        let mut engine = CaptureEngine::new();
        let pill_band_height = 64.min(primary.work_area.height);
        let pill_band = Rect {
            x: primary.rect.x + (primary.rect.width - 420) / 2,
            y: (primary.work_area.bottom() - pill_band_height).max(primary.rect.y),
            width: 420.min(primary.rect.width),
            height: pill_band_height,
        };
        let band_before = if !locked {
            let before = engine
                .capture_encoded(Some(&primary.id), None, 1280, 78, true, None, &[], None)
                .expect("capture primary monitor");
            assert!(before.width <= 1280 && before.height <= 1280);
            assert!(!before.unchanged);
            let bytes = before.bytes.unwrap_or(0);
            assert!(bytes > 1000 && bytes <= 512 * 1024, "unexpected jpeg bytes: {bytes}");
            assert_eq!(before.frame_hash.len(), 16);
            Some(
                engine
                    .capture_encoded(Some(&primary.id), Some(pill_band), 640, 80, false, None, &[], None)
                    .expect("capture pill band before"),
            )
        } else {
            eprintln!("Desktop is locked (LogonUI active): verifying WDA_EXCLUDEFROMCAPTURE affinity, UIA, windows & guards without live screen pixel grab.");
            let err = engine
                .capture_encoded(Some(&primary.id), None, 1280, 78, true, None, &[], None)
                .unwrap_err();
            assert_eq!(err.0, "desktop_locked");
            None
        };

        let stop_hit = Arc::new(AtomicBool::new(false));
        let stop_hit_cb = stop_hit.clone();
        let mut ov = OverlayController::start(Arc::new(move |_| {
            stop_hit_cb.store(true, Ordering::SeqCst);
        }));
        ov.show(OverlayConfig {
            state: OverlayState::Acting,
            monitor_rects: vec![primary.rect],
            primary_rect: primary.rect,
            hotkey: StopHotkey::DoubleEsc,
        });
        thread::sleep(Duration::from_millis(120));

        let (pill_aff, border_aff) = overlay::verified_display_affinities();
        assert_eq!(pill_aff, WDA_EXCLUDEFROMCAPTURE.0, "Pill must enforce WDA_EXCLUDEFROMCAPTURE");
        assert_eq!(border_aff, WDA_EXCLUDEFROMCAPTURE.0, "Border must enforce WDA_EXCLUDEFROMCAPTURE");

        if let Some(before_band) = band_before {
            let band_during = engine
                .capture_encoded(Some(&primary.id), Some(pill_band), 640, 80, false, None, &[], None)
                .expect("capture pill band during overlay");
            assert_eq!(
                before_band.frame_hash, band_during.frame_hash,
                "WDA_EXCLUDEFROMCAPTURE overlay must be invisible to desktop capture!"
            );
        }
        if let Some(pill_r) = overlay::last_pill_rect() {
            // Pill sits near bottom of work area (not over top browser tab bar).
            assert!(
                pill_r.y > primary.rect.y + primary.rect.height / 2,
                "Expected bottom-center pill placement, got y={}",
                pill_r.y
            );
            // With passthrough active, check_point over the pill center must pass through to
            // the window underneath rather than falsely reporting self-exclusion on the helper pill.
            let pcx = pill_r.x + pill_r.width / 2;
            let pcy = pill_r.y + pill_r.height / 2;
            let under_pill = ov.with_passthrough(|| {
                check_point(pcx, pcy, None, Some(primary.rect), &[], &[])
            });
            assert_ne!(
                under_pill.target_pid,
                unsafe { ::windows::Win32::System::Threading::GetCurrentProcessId() },
                "Passthrough check_point must look through the helper's own Stop pill"
            );
        }
        ov.hide();
        ov.shutdown();

        // 2. Live UIA snapshot on a visible window completes quickly, finds real elements, and projects into 0..1000.
        let (wins, _fg, _geode) = list_windows(&[], &[]);
        let uia_target = wins.iter().find(|w| !w.minimized && !w.is_geode).map(|w| w.hwnd);
        let uia = UiaEngine::start();
        let snap = uia
            .snapshot(uia_target, primary.rect, 120, 10)
            .expect("uia snapshot");
        assert!(snap.elapsed_ms < 2000, "UIA walk too slow: {}ms", snap.elapsed_ms);
        if !locked && uia_target.is_some() {
            assert!(
                !snap.elements.is_empty(),
                "Expected UIA snapshot on visible window {:?} to return >0 elements (visited_nodes={})",
                snap.title,
                snap.visited_nodes
            );
        }
        for el in &snap.elements {
            assert!((0..=1000).contains(&el.norm_center[0]));
            assert!((0..=1000).contains(&el.norm_center[1]));
            assert!(el.norm_bounds[0] <= el.norm_bounds[2]);
            assert!(el.norm_bounds[1] <= el.norm_bounds[3]);
        }

        // 3. Elevation, allowed-monitor, & Geode self-exclusion point check sanity.
        if let Some(first) = wins.first() {
            let cx = first.rect.x + first.rect.width / 2;
            let cy = first.rect.y + first.rect.height / 2;
            let refused = check_point(cx, cy, None, Some(primary.rect), &[], &[first.hwnd]);
            if refused.target_hwnd == first.hwnd {
                assert!(!refused.ok);
                assert_eq!(refused.error_code.as_deref(), Some("geode_self_exclusion"));
            }
        }
        let outside = check_point(primary.rect.right() + 500, primary.rect.bottom() + 500, None, Some(primary.rect), &[], &[]);
        assert!(!outside.ok);
        assert_eq!(outside.error_code.as_deref(), Some("outside_allowed_monitor"));
    }
}
