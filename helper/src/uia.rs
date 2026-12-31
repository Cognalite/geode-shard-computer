use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Variant::VT_BSTR;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_MULTITHREADED,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationCacheRequest, IUIAutomationElement,
    TreeScope_Children, TreeScope_Element, UIA_AutomationIdPropertyId, UIA_BoundingRectanglePropertyId,
    UIA_ButtonControlTypeId, UIA_CheckBoxControlTypeId, UIA_ComboBoxControlTypeId,
    UIA_ControlTypePropertyId, UIA_CustomControlTypeId, UIA_DataItemControlTypeId,
    UIA_DocumentControlTypeId, UIA_EditControlTypeId, UIA_ExpandCollapseExpandCollapseStatePropertyId,
    UIA_GroupControlTypeId, UIA_HasKeyboardFocusPropertyId, UIA_HeaderItemControlTypeId,
    UIA_HyperlinkControlTypeId, UIA_ImageControlTypeId, UIA_IsControlElementPropertyId,
    UIA_IsEnabledPropertyId, UIA_IsOffscreenPropertyId, UIA_ListItemControlTypeId,
    UIA_MenuBarControlTypeId, UIA_MenuItemControlTypeId, UIA_NamePropertyId,
    UIA_PaneControlTypeId, UIA_RadioButtonControlTypeId, UIA_ScrollBarControlTypeId,
    UIA_SelectionItemIsSelectedPropertyId, UIA_SliderControlTypeId, UIA_SpinnerControlTypeId,
    UIA_SplitButtonControlTypeId, UIA_TabItemControlTypeId, UIA_TextControlTypeId,
    UIA_ThumbControlTypeId, UIA_ToggleToggleStatePropertyId, UIA_ToolBarControlTypeId,
    UIA_TreeItemControlTypeId, UIA_ValueValuePropertyId, UIA_WindowControlTypeId,
    UIA_CONTROLTYPE_ID,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsWindow};

use crate::protocol::{normalize_point, normalize_rect, Rect, UiaElement};
use crate::windows::{window_pid, window_rect, window_title};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiaSnapshotResult {
    pub hwnd: isize,
    pub pid: u32,
    pub title: String,
    pub window_rect: Rect,
    pub elements: Vec<UiaElement>,
    pub visited_nodes: usize,
    pub truncated: bool,
    pub elapsed_ms: u64,
}

struct UiaRequest {
    hwnd: Option<isize>,
    frame_rect: Rect,
    max_elements: usize,
    max_depth: usize,
    reply: Sender<Result<UiaSnapshotResult, (String, String)>>,
}

/// Persistent dedicated MTA COM worker holding one `IUIAutomation` instance across calls.
pub struct UiaEngine {
    tx: Sender<UiaRequest>,
}

impl UiaEngine {
    pub fn start() -> Self {
        let (tx, rx): (Sender<UiaRequest>, Receiver<UiaRequest>) = mpsc::channel();
        thread::Builder::new()
            .name("geode-uia-mta".to_string())
            .spawn(move || uia_worker_loop(rx))
            .expect("spawn UIA MTA thread");
        Self { tx }
    }

    pub fn snapshot(
        &self,
        hwnd: Option<isize>,
        frame_rect: Rect,
        max_elements: usize,
        max_depth: usize,
    ) -> Result<UiaSnapshotResult, (String, String)> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.tx
            .send(UiaRequest {
                hwnd,
                frame_rect,
                max_elements: max_elements.clamp(20, 400),
                max_depth: max_depth.clamp(2, 16),
                reply: reply_tx,
            })
            .map_err(|_| ("uia_unavailable".into(), "UIA COM thread stopped.".into()))?;
        reply_rx
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| ("uia_timeout".into(), "UIA snapshot timed out.".into()))?
    }
}

fn uia_worker_loop(rx: Receiver<UiaRequest>) {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        let com_inited = hr.is_ok();
        let automation: Option<IUIAutomation> =
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok();
        let cache_request = automation.as_ref().and_then(|auto| build_cache_request(auto).ok());

        while let Ok(req) = rx.recv() {
            let res = match (&automation, &cache_request) {
                (Some(auto), Some(cache)) => run_snapshot(auto, cache, &req),
                _ => Err((
                    "uia_unavailable".into(),
                    "Failed to initialize Windows UI Automation COM interface.".into(),
                )),
            };
            let _ = req.reply.send(res);
        }

        drop(cache_request);
        drop(automation);
        if com_inited {
            CoUninitialize();
        }
    }
}

unsafe fn build_cache_request(auto: &IUIAutomation) -> windows::core::Result<IUIAutomationCacheRequest> {
    let req = auto.CreateCacheRequest()?;
    req.SetTreeScope(TreeScope_Element)?;
    for prop in [
        UIA_ControlTypePropertyId,
        UIA_NamePropertyId,
        UIA_AutomationIdPropertyId,
        UIA_BoundingRectanglePropertyId,
        UIA_IsEnabledPropertyId,
        UIA_IsOffscreenPropertyId,
        UIA_HasKeyboardFocusPropertyId,
        UIA_IsControlElementPropertyId,
        UIA_ValueValuePropertyId,
        UIA_ToggleToggleStatePropertyId,
        UIA_SelectionItemIsSelectedPropertyId,
        UIA_ExpandCollapseExpandCollapseStatePropertyId,
    ] {
        req.AddProperty(prop)?;
    }
    Ok(req)
}

#[allow(non_upper_case_globals)]
pub fn control_type_role(ct: UIA_CONTROLTYPE_ID) -> (&'static str, bool, bool) {
    // Returns (role_name, is_interactive, is_decorative_wrapper)
    match ct {
        UIA_ButtonControlTypeId => ("button", true, false),
        UIA_SplitButtonControlTypeId => ("button", true, false),
        UIA_EditControlTypeId => ("textbox", true, false),
        UIA_ComboBoxControlTypeId => ("combobox", true, false),
        UIA_CheckBoxControlTypeId => ("checkbox", true, false),
        UIA_RadioButtonControlTypeId => ("radio", true, false),
        UIA_MenuItemControlTypeId => ("menuitem", true, false),
        UIA_TabItemControlTypeId => ("tab", true, false),
        UIA_ListItemControlTypeId => ("listitem", true, false),
        UIA_TreeItemControlTypeId => ("treeitem", true, false),
        UIA_HyperlinkControlTypeId => ("link", true, false),
        UIA_SliderControlTypeId => ("slider", true, false),
        UIA_SpinnerControlTypeId => ("spinbutton", true, false),
        UIA_DataItemControlTypeId => ("row", true, false),
        UIA_HeaderItemControlTypeId => ("columnheader", true, false),
        UIA_ThumbControlTypeId => ("thumb", true, false),
        UIA_ToolBarControlTypeId => ("toolbar", false, true),
        UIA_MenuBarControlTypeId => ("menubar", false, true),
        UIA_ScrollBarControlTypeId => ("scrollbar", false, true),
        UIA_TextControlTypeId => ("text", false, false),
        UIA_DocumentControlTypeId => ("document", true, false),
        UIA_ImageControlTypeId => ("image", false, true),
        UIA_PaneControlTypeId => ("pane", false, true),
        UIA_GroupControlTypeId => ("group", false, true),
        UIA_CustomControlTypeId => ("custom", false, true),
        UIA_WindowControlTypeId => ("window", false, true),
        _ => ("element", false, true),
    }
}

fn truncate_clean(s: &str, max_chars: usize) -> String {
    let collapsed: String = s
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if collapsed.chars().count() <= max_chars {
        collapsed
    } else {
        let mut out: String = collapsed.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('\u{2026}');
        out
    }
}

unsafe fn run_snapshot(
    auto: &IUIAutomation,
    cache_request: &IUIAutomationCacheRequest,
    req: &UiaRequest,
) -> Result<UiaSnapshotResult, (String, String)> {
    let start = Instant::now();
    let deadline = start + Duration::from_millis(280);

    let hwnd = match req.hwnd {
        Some(raw) if raw != 0 => HWND(raw as *mut _),
        _ => GetForegroundWindow(),
    };
    if hwnd.0.is_null() || !IsWindow(Some(hwnd)).as_bool() {
        return Ok(UiaSnapshotResult {
            hwnd: 0,
            pid: 0,
            title: String::new(),
            window_rect: Rect {
                x: 0,
                y: 0,
                width: 0,
                height: 0,
            },
            elements: Vec::new(),
            visited_nodes: 0,
            truncated: false,
            elapsed_ms: start.elapsed().as_millis() as u64,
        });
    }

    let w_rect = window_rect(hwnd);
    let w_title = window_title(hwnd);
    let pid = window_pid(hwnd);

    let root = auto
        .ElementFromHandleBuildCache(hwnd, cache_request)
        .map_err(|e| ("uia_root_failed".into(), format!("ElementFromHandle failed: {e}")))?;

    let true_cond = auto
        .CreateTrueCondition()
        .map_err(|e| ("uia_cond_failed".into(), format!("CreateTrueCondition failed: {e}")))?;

    let mut elements = Vec::with_capacity(req.max_elements.min(180));
    let mut text_count = 0usize;
    let mut visited_nodes = 0usize;
    let mut truncated = false;
    let max_visited = 900usize;

    let mut queue: VecDeque<(IUIAutomationElement, usize)> = VecDeque::new();
    queue.push_back((root, 0));

    while let Some((node, depth)) = queue.pop_front() {
        if Instant::now() >= deadline || visited_nodes >= max_visited || elements.len() >= req.max_elements {
            truncated = true;
            break;
        }
        if depth >= req.max_depth {
            continue;
        }
        let Ok(children) = node.FindAllBuildCache(TreeScope_Children, &true_cond, cache_request) else {
            continue;
        };
        let len = children.Length().unwrap_or(0).max(0) as usize;
        for i in 0..len {
            if Instant::now() >= deadline || visited_nodes >= max_visited || elements.len() >= req.max_elements {
                truncated = true;
                break;
            }
            let Ok(child) = children.GetElement(i as i32) else {
                continue;
            };
            visited_nodes += 1;

            let is_offscreen = child.CachedIsOffscreen().map(|b| b.as_bool()).unwrap_or(false);
            let ct = child.CachedControlType().unwrap_or(UIA_PaneControlTypeId);
            let (role, is_interactive, is_wrapper) = control_type_role(ct);

            let raw_rect = child.CachedBoundingRectangle().ok();
            let elem_rect = raw_rect.map(|r| Rect {
                x: r.left,
                y: r.top,
                width: (r.right - r.left).max(0),
                height: (r.bottom - r.top).max(0),
            });

            // Always descend into non-offscreen containers even if the wrapper itself is pruned.
            let visible_in_frame = elem_rect.and_then(|er| er.intersect(&req.frame_rect));
            let has_area = visible_in_frame.is_some_and(|r| r.width >= 2 && r.height >= 2);

            if !is_offscreen && depth + 1 < req.max_depth {
                // Skip descending into zero-area completely off-frame containers unless it's a wrapper with unknown rect.
                if has_area || elem_rect.is_none() || (is_wrapper && elem_rect.is_some_and(|r| r.width == 0 && r.height == 0)) {
                    queue.push_back((child.clone(), depth + 1));
                }
            }

            if is_offscreen || !has_area {
                continue;
            }
            let clipped = visible_in_frame.unwrap();

            let raw_name = child
                .CachedName()
                .map(|b| b.to_string())
                .unwrap_or_default();
            let name = truncate_clean(&raw_name, 100);
            let enabled = child.CachedIsEnabled().map(|b| b.as_bool()).unwrap_or(true);
            let focused = child
                .CachedHasKeyboardFocus()
                .map(|b| b.as_bool())
                .unwrap_or(false);
            let automation_id = child
                .CachedAutomationId()
                .ok()
                .map(|b| truncate_clean(&b.to_string(), 64))
                .filter(|s| !s.is_empty());

            // Extract cached pattern values cleanly from VARIANTs without extra IPC!
            let value = extract_cached_string(&child, UIA_ValueValuePropertyId, 120);
            let toggle_state = extract_cached_i32(&child, UIA_ToggleToggleStatePropertyId).map(|v| {
                match v {
                    0 => "off",
                    1 => "on",
                    _ => "indeterminate",
                }
                .to_string()
            });
            let selected = extract_cached_bool(&child, UIA_SelectionItemIsSelectedPropertyId);
            let expand_state = extract_cached_i32(&child, UIA_ExpandCollapseExpandCollapseStatePropertyId)
                .map(|v| {
                    match v {
                        0 => "collapsed",
                        1 => "expanded",
                        2 => "partially_expanded",
                        _ => "leaf",
                    }
                    .to_string()
                });

            // Prune decorative wrappers without meaningful focus/value/state.
            if is_wrapper && !focused && value.is_none() && toggle_state.is_none() {
                continue;
            }
            // Keep static text only when non-empty and within compact budget.
            if role == "text" {
                if name.is_empty() || text_count >= 24 {
                    continue;
                }
                text_count += 1;
            }
            // Prune anonymous non-focused interactive items with no name/id/value/state unless textbox/combobox/document.
            if is_interactive
                && name.is_empty()
                && automation_id.is_none()
                && value.is_none()
                && !focused
                && !matches!(role, "textbox" | "combobox" | "document" | "checkbox" | "radio")
            {
                continue;
            }

            let cx = clipped.x + clipped.width / 2;
            let cy = clipped.y + clipped.height / 2;
            let norm_center = normalize_point(cx, cy, req.frame_rect);
            let norm_bounds = normalize_rect(clipped, req.frame_rect);

            elements.push(UiaElement {
                role: role.to_string(),
                name,
                automation_id,
                rect: clipped,
                norm_center,
                norm_bounds,
                enabled,
                focused,
                interactive: is_interactive || focused || toggle_state.is_some(),
                value,
                toggle_state,
                selected,
                expand_state,
            });
        }
    }

    Ok(UiaSnapshotResult {
        hwnd: hwnd.0 as isize,
        pid,
        title: w_title,
        window_rect: w_rect,
        elements,
        visited_nodes,
        truncated,
        elapsed_ms: start.elapsed().as_millis() as u64,
    })
}

unsafe fn extract_cached_string(
    el: &IUIAutomationElement,
    prop_id: windows::Win32::UI::Accessibility::UIA_PROPERTY_ID,
    max_chars: usize,
) -> Option<String> {
    let var = el.GetCachedPropertyValueEx(prop_id, true).ok()?;
    if var.vt() != VT_BSTR {
        return None;
    }
    let s = (*var.Anonymous.Anonymous.Anonymous.bstrVal).to_string();
    let trimmed = truncate_clean(&s, max_chars);
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

unsafe fn extract_cached_i32(
    el: &IUIAutomationElement,
    prop_id: windows::Win32::UI::Accessibility::UIA_PROPERTY_ID,
) -> Option<i32> {
    let var = el.GetCachedPropertyValueEx(prop_id, true).ok()?;
    i32::try_from(&var).ok()
}

unsafe fn extract_cached_bool(
    el: &IUIAutomationElement,
    prop_id: windows::Win32::UI::Accessibility::UIA_PROPERTY_ID,
) -> Option<bool> {
    let var = el.GetCachedPropertyValueEx(prop_id, true).ok()?;
    bool::try_from(&var).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_type_classification_marks_interactive_vs_decorative_wrappers() {
        assert_eq!(control_type_role(UIA_ButtonControlTypeId), ("button", true, false));
        assert_eq!(control_type_role(UIA_EditControlTypeId), ("textbox", true, false));
        assert_eq!(control_type_role(UIA_CheckBoxControlTypeId), ("checkbox", true, false));
        assert_eq!(control_type_role(UIA_PaneControlTypeId), ("pane", false, true));
        assert_eq!(control_type_role(UIA_GroupControlTypeId), ("group", false, true));
        assert_eq!(control_type_role(UIA_CustomControlTypeId), ("custom", false, true));
        assert_eq!(control_type_role(UIA_TextControlTypeId), ("text", false, false));
    }
}
