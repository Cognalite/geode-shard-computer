use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const HELPER_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub fn right(&self) -> i32 {
        self.x + self.width
    }

    pub fn bottom(&self) -> i32 {
        self.y + self.height
    }

    pub fn contains_point(&self, px: i32, py: i32) -> bool {
        self.width > 0
            && self.height > 0
            && px >= self.x
            && px < self.right()
            && py >= self.y
            && py < self.bottom()
    }

    pub fn intersect(&self, other: &Rect) -> Option<Rect> {
        let left = self.x.max(other.x);
        let top = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        if right > left && bottom > top {
            Some(Rect {
                x: left,
                y: top,
                width: right - left,
                height: bottom - top,
            })
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MonitorInfo {
    pub id: String,
    pub index: usize,
    pub name: String,
    pub device_name: String,
    pub primary: bool,
    pub rect: Rect,
    pub work_area: Rect,
    pub dpi: u32,
    pub scale_percent: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowInfo {
    pub id: String,
    pub hwnd: isize,
    pub title: String,
    pub process_name: String,
    pub pid: u32,
    pub class_name: String,
    pub rect: Rect,
    pub monitor_id: String,
    pub active: bool,
    pub minimized: bool,
    pub maximized: bool,
    pub elevated: bool,
    pub is_geode: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiaElement {
    pub role: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub automation_id: Option<String>,
    pub rect: Rect,
    pub norm_center: [i32; 2],
    pub norm_bounds: [i32; 4],
    pub enabled: bool,
    pub focused: bool,
    pub interactive: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub toggle_state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expand_state: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnnotationBox {
    pub label: String,
    pub rect: Rect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopHotkey {
    #[default]
    DoubleEsc,
    CtrlAltBackspace,
    CtrlAltS,
    Pause,
}

impl StopHotkey {
    pub fn short_label(self) -> &'static str {
        match self {
            Self::DoubleEsc => "Esc\u{00D7}2",
            Self::CtrlAltBackspace => "Ctrl+Alt+Bksp",
            Self::CtrlAltS => "Ctrl+Alt+S",
            Self::Pause => "Pause",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayState {
    Acting,
    Thinking,
}

#[derive(Debug, Deserialize)]
pub struct RpcRequest {
    pub id: Value,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Serialize)]
pub struct RpcResponse {
    pub id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

#[derive(Debug, Serialize)]
pub struct RpcError {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

#[derive(Debug, Serialize)]
pub struct RpcEvent {
    pub event: String,
    pub data: Value,
}

impl RpcResponse {
    pub fn ok(id: Value, result: Value) -> Self {
        Self {
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: Value, code: impl Into<String>, message: impl Into<String>, data: Option<Value>) -> Self {
        Self {
            id,
            result: None,
            error: Some(RpcError {
                code: code.into(),
                message: message.into(),
                data,
            }),
        }
    }
}

/// Project a physical desktop coordinate `(px, py)` into the `0..1000` normalized frame
/// relative to `frame`. Clamped to `[0, 1000]`.
pub fn normalize_point(px: i32, py: i32, frame: Rect) -> [i32; 2] {
    if frame.width <= 0 || frame.height <= 0 {
        return [0, 0];
    }
    let nx = (((px - frame.x) as f64) * 1000.0 / (frame.width as f64)).round() as i32;
    let ny = (((py - frame.y) as f64) * 1000.0 / (frame.height as f64)).round() as i32;
    [nx.clamp(0, 1000), ny.clamp(0, 1000)]
}

/// Project a physical rectangle into `[x1, y1, x2, y2]` in `0..1000` normalized space.
pub fn normalize_rect(rect: Rect, frame: Rect) -> [i32; 4] {
    let [x1, y1] = normalize_point(rect.x, rect.y, frame);
    let [x2, y2] = normalize_point(rect.right(), rect.bottom(), frame);
    [x1.min(x2), y1.min(y2), x1.max(x2), y1.max(y2)]
}

/// Map a `0..1000` normalized point back to a physical desktop pixel coordinate inside `frame`.
#[cfg(test)]
pub fn denormalize_point(nx: f64, ny: f64, frame: Rect) -> Point {
    if frame.width <= 0 || frame.height <= 0 {
        return Point {
            x: frame.x,
            y: frame.y,
        };
    }
    let clamped_x = nx.clamp(0.0, 1000.0);
    let clamped_y = ny.clamp(0.0, 1000.0);
    let max_dx = (frame.width - 1).max(0) as f64;
    let max_dy = (frame.height - 1).max(0) as f64;
    let px = frame.x + ((clamped_x / 1000.0) * (frame.width as f64)).floor().clamp(0.0, max_dx) as i32;
    let py = frame.y + ((clamped_y / 1000.0) * (frame.height as f64)).floor().clamp(0.0, max_dy) as i32;
    Point { x: px, y: py }
}

/// Map a physical virtual-desktop pixel `(px, py)` to the `0..65535` range expected by
/// `SendInput` with `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`.
pub fn pixel_to_virtual_desktop_abs(px: i32, py: i32, virtual_desktop: Rect) -> (i32, i32) {
    let vw = virtual_desktop.width.max(1) as f64;
    let vh = virtual_desktop.height.max(1) as f64;
    let rel_x = ((px - virtual_desktop.x) as f64 + 0.5) / vw;
    let rel_y = ((py - virtual_desktop.y) as f64 + 0.5) / vh;
    let abs_x = (rel_x * 65535.0).round().clamp(0.0, 65535.0) as i32;
    let abs_y = (rel_y * 65535.0).round().clamp(0.0, 65535.0) as i32;
    (abs_x, abs_y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_and_denormalize_round_trip_single_monitor_1080p() {
        let frame = Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        assert_eq!(normalize_point(0, 0, frame), [0, 0]);
        assert_eq!(normalize_point(960, 540, frame), [500, 500]);
        assert_eq!(normalize_point(1920, 1080, frame), [1000, 1000]);

        let center = denormalize_point(500.0, 500.0, frame);
        assert_eq!(center, Point { x: 960, y: 540 });

        let bottom_right = denormalize_point(1000.0, 1000.0, frame);
        assert_eq!(bottom_right, Point { x: 1919, y: 1079 });
    }

    #[test]
    fn normalize_and_denormalize_mixed_dpi_negative_origin_second_monitor() {
        // Left secondary 4K monitor at (-3840, -200), primary 1080p at (0, 0).
        let left_4k = Rect {
            x: -3840,
            y: -200,
            width: 3840,
            height: 2160,
        };
        let px = -1920;
        let py = 880;
        let norm = normalize_point(px, py, left_4k);
        assert_eq!(norm, [500, 500]);
        let back = denormalize_point(norm[0] as f64, norm[1] as f64, left_4k);
        assert!((back.x - px).abs() <= 4);
        assert!((back.y - py).abs() <= 3);

        // Virtual desktop spans x: -3840..1920 (w=5760), y: -200..1960 (h=2160).
        let vdesk = Rect {
            x: -3840,
            y: -200,
            width: 5760,
            height: 2160,
        };
        let (ax0, ay0) = pixel_to_virtual_desktop_abs(-3840, -200, vdesk);
        assert!(ax0 <= 12);
        assert!(ay0 <= 32);
        let (ax1, ay1) = pixel_to_virtual_desktop_abs(1919, 1959, vdesk);
        assert!(ax1 >= 65520);
        assert!(ay1 >= 65500);
        let (ax_mid, _) = pixel_to_virtual_desktop_abs(0, 0, vdesk);
        // x=0 is 2/3 across virtual desktop => ~43690
        assert!((ax_mid - 43690).abs() <= 15);
    }
}
