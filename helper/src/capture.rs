use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine as _;
use jpeg_encoder::{ColorType, Encoder};
use serde::Serialize;
use windows::core::Interface;
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_INVALID_CALL, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, SRCCOPY,
};

use crate::protocol::{AnnotationBox, MonitorInfo, Point, Rect};
use crate::windows::{cursor_position, is_desktop_locked, list_monitors};

struct OutputDup {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    staging: Option<ID3D11Texture2D>,
    rect: Rect,
    width: u32,
    height: u32,
    last_bgra: Vec<u8>,
}

pub struct CaptureEngine {
    outputs: HashMap<String, OutputDup>,
}

#[derive(Debug, Clone)]
pub struct RawFrame {
    pub bgra: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub source_rect: Rect,
    pub monitor_id: String,
    pub dpi: u32,
    pub backend: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureResult {
    pub width: u32,
    pub height: u32,
    pub source_rect: Rect,
    pub dpi: u32,
    pub monitor_id: String,
    pub frame_hash: String,
    pub unchanged: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jpeg_base64: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<usize>,
    pub cursor: Point,
    pub backend: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettleResult {
    pub settled: bool,
    pub changed: bool,
    pub elapsed_ms: u64,
    pub final_hash: String,
}

impl CaptureEngine {
    pub fn new() -> Self {
        Self {
            outputs: HashMap::new(),
        }
    }

    pub fn invalidate_all(&mut self) {
        self.outputs.clear();
    }

    fn init_dxgi_for_monitor(&mut self, monitor: &MonitorInfo) -> Option<()> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
            let mut adapter_idx = 0u32;
            while let Ok(adapter) = factory.EnumAdapters1(adapter_idx) {
                adapter_idx += 1;
                let mut output_idx = 0u32;
                while let Ok(output) = adapter.EnumOutputs(output_idx) {
                    output_idx += 1;
                    let Ok(desc) = output.GetDesc() else {
                        continue;
                    };
                    let rc = desc.DesktopCoordinates;
                    let matches = rc.left == monitor.rect.x
                        && rc.top == monitor.rect.y
                        && (rc.right - rc.left) == monitor.rect.width
                        && (rc.bottom - rc.top) == monitor.rect.height;
                    if !matches {
                        continue;
                    }
                    let output1: IDXGIOutput1 = output.cast().ok()?;
                    let feature_levels = [D3D_FEATURE_LEVEL_11_0];
                    let mut device = None;
                    let mut context = None;
                    D3D11CreateDevice(
                        &adapter,
                        D3D_DRIVER_TYPE_UNKNOWN,
                        HMODULE::default(),
                        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                        Some(&feature_levels),
                        D3D11_SDK_VERSION,
                        Some(&mut device),
                        None,
                        Some(&mut context),
                    )
                    .ok()?;
                    let device = device?;
                    let context = context?;
                    let duplication = output1.DuplicateOutput(&device).ok()?;
                    let width = monitor.rect.width.max(1) as u32;
                    let height = monitor.rect.height.max(1) as u32;
                    self.outputs.insert(
                        monitor.device_name.clone(),
                        OutputDup {
                            device,
                            context,
                            duplication,
                            staging: None,
                            rect: monitor.rect,
                            width,
                            height,
                            last_bgra: Vec::new(),
                        },
                    );
                    return Some(());
                }
            }
        }
        None
    }

    fn grab_dxgi_monitor(&mut self, monitor: &MonitorInfo) -> Option<RawFrame> {
        if !self.outputs.contains_key(&monitor.device_name) {
            self.init_dxgi_for_monitor(monitor)?;
        }
        let mut recreate = false;
        let result = {
            let dup = self.outputs.get_mut(&monitor.device_name)?;
            unsafe {
                let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
                let mut resource: Option<IDXGIResource> = None;
                // Wait briefly only when we have no cached frame yet; otherwise 0ms non-blocking drain.
                let timeout = if dup.last_bgra.is_empty() { 40 } else { 0 };
                match dup.duplication.AcquireNextFrame(timeout, &mut frame_info, &mut resource) {
                    Ok(()) => {
                        let copy_res = (|| -> Option<Vec<u8>> {
                            let res = resource?;
                            let tex: ID3D11Texture2D = res.cast().ok()?;
                            let mut desc = D3D11_TEXTURE2D_DESC::default();
                            tex.GetDesc(&mut desc);
                            let need_staging = match &dup.staging {
                                Some(st) => {
                                    let mut sd = D3D11_TEXTURE2D_DESC::default();
                                    st.GetDesc(&mut sd);
                                    sd.Width != desc.Width || sd.Height != desc.Height
                                }
                                None => true,
                            };
                            if need_staging {
                                let staging_desc = D3D11_TEXTURE2D_DESC {
                                    Width: desc.Width,
                                    Height: desc.Height,
                                    MipLevels: 1,
                                    ArraySize: 1,
                                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                                    SampleDesc: desc.SampleDesc,
                                    Usage: D3D11_USAGE_STAGING,
                                    BindFlags: 0,
                                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                                    MiscFlags: 0,
                                };
                                let mut created = None;
                                dup.device
                                    .CreateTexture2D(&staging_desc, None, Some(&mut created))
                                    .ok()?;
                                dup.staging = created;
                            }
                            let staging = dup.staging.as_ref()?;
                            dup.context.CopyResource(staging, &tex);
                            let mut mapped = Default::default();
                            dup.context
                                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                                .ok()?;
                            let w = desc.Width as usize;
                            let h = desc.Height as usize;
                            let row_bytes = w * 4;
                            let pitch = mapped.RowPitch as usize;
                            let mut out = vec![0u8; row_bytes * h];
                            let src = mapped.pData as *const u8;
                            for y in 0..h {
                                std::ptr::copy_nonoverlapping(
                                    src.add(y * pitch),
                                    out.as_mut_ptr().add(y * row_bytes),
                                    row_bytes,
                                );
                            }
                            dup.context.Unmap(staging, 0);
                            dup.width = desc.Width;
                            dup.height = desc.Height;
                            Some(out)
                        })();
                        let _ = dup.duplication.ReleaseFrame();
                        if let Some(bgra) = copy_res {
                            dup.last_bgra = bgra;
                            Some(RawFrame {
                                bgra: dup.last_bgra.clone(),
                                width: dup.width,
                                height: dup.height,
                                source_rect: dup.rect,
                                monitor_id: monitor.id.clone(),
                                dpi: monitor.dpi,
                                backend: "dxgi",
                            })
                        } else {
                            None
                        }
                    }
                    Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                        if !dup.last_bgra.is_empty() {
                            Some(RawFrame {
                                bgra: dup.last_bgra.clone(),
                                width: dup.width,
                                height: dup.height,
                                source_rect: dup.rect,
                                monitor_id: monitor.id.clone(),
                                dpi: monitor.dpi,
                                backend: "dxgi",
                            })
                        } else {
                            None
                        }
                    }
                    Err(e)
                        if e.code() == DXGI_ERROR_ACCESS_LOST
                            || e.code() == DXGI_ERROR_INVALID_CALL =>
                    {
                        recreate = true;
                        None
                    }
                    Err(_) => {
                        recreate = true;
                        None
                    }
                }
            }
        };
        if recreate {
            self.outputs.remove(&monitor.device_name);
        }
        result
    }

    pub fn grab_gdi_rect(rect: Rect, monitor_id: String, dpi: u32) -> Result<RawFrame, (String, String)> {
        let width = rect.width.max(1);
        let height = rect.height.max(1);
        unsafe {
            let screen_dc = GetDC(Some(HWND::default()));
            if screen_dc.is_invalid() {
                return Err(("capture_failed".into(), "GetDC(NULL) failed.".into()));
            }
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            if mem_dc.is_invalid() {
                let _ = ReleaseDC(Some(HWND::default()), screen_dc);
                return Err(("capture_failed".into(), "CreateCompatibleDC failed.".into()));
            }
            let bitmap = CreateCompatibleBitmap(screen_dc, width, height);
            if bitmap.is_invalid() {
                let _ = DeleteDC(mem_dc);
                let _ = ReleaseDC(Some(HWND::default()), screen_dc);
                return Err(("capture_failed".into(), "CreateCompatibleBitmap failed.".into()));
            }
            let old = SelectObject(mem_dc, bitmap.into());
            let blt_ok = BitBlt(mem_dc, 0, 0, width, height, Some(screen_dc), rect.x, rect.y, SRCCOPY).is_ok();
            let mut bgra = vec![0u8; (width as usize) * (height as usize) * 4];
            if blt_ok {
                let mut bi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: width,
                        biHeight: -height, // top-down DIB
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let lines = GetDIBits(
                    mem_dc,
                    bitmap,
                    0,
                    height as u32,
                    Some(bgra.as_mut_ptr() as *mut _),
                    &mut bi,
                    DIB_RGB_COLORS,
                );
                if lines == 0 {
                    let _ = SelectObject(mem_dc, old);
                    let _ = DeleteObject(bitmap.into());
                    let _ = DeleteDC(mem_dc);
                    let _ = ReleaseDC(Some(HWND::default()), screen_dc);
                    return Err(("capture_failed".into(), "GetDIBits failed.".into()));
                }
            }
            let _ = SelectObject(mem_dc, old);
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(Some(HWND::default()), screen_dc);
            if !blt_ok {
                if is_desktop_locked() {
                    return Err((
                        "desktop_locked".into(),
                        "The Windows desktop is currently locked (or showing a UAC prompt). Unlock the screen to use Computer Use.".into(),
                    ));
                }
                return Err(("capture_failed".into(), "BitBlt failed (desktop unavailable).".into()));
            }
            Ok(RawFrame {
                bgra,
                width: width as u32,
                height: height as u32,
                source_rect: rect,
                monitor_id,
                dpi,
                backend: "gdi",
            })
        }
    }

    /// Grab a monitor or sub-rectangle using warm DXGI Desktop Duplication with seamless GDI fallback.
    pub fn grab_raw(
        &mut self,
        monitor_id: Option<&str>,
        crop_rect: Option<Rect>,
    ) -> Result<RawFrame, (String, String)> {
        let monitors = list_monitors();
        if monitors.is_empty() {
            return Err(("no_monitors".into(), "No display monitors detected.".into()));
        }
        let target_mon = if let Some(id) = monitor_id {
            monitors
                .iter()
                .find(|m| m.id == id || m.device_name == id)
                .cloned()
                .ok_or_else(|| ("monitor_not_found".into(), format!("Monitor \"{id}\" not found.")))?
        } else if let Some(r) = crop_rect {
            let cx = r.x + r.width / 2;
            let cy = r.y + r.height / 2;
            monitors
                .iter()
                .find(|m| m.rect.contains_point(cx, cy))
                .or_else(|| monitors.iter().find(|m| m.primary))
                .or_else(|| monitors.first())
                .cloned()
                .unwrap()
        } else {
            monitors
                .iter()
                .find(|m| m.primary)
                .or_else(|| monitors.first())
                .cloned()
                .unwrap()
        };

        // If a sub-rect spans across multiple monitors, use GDI directly on that rect.
        if let Some(crop) = crop_rect {
            let inside_mon = crop.x >= target_mon.rect.x
                && crop.y >= target_mon.rect.y
                && crop.right() <= target_mon.rect.right()
                && crop.bottom() <= target_mon.rect.bottom();
            if !inside_mon {
                return Self::grab_gdi_rect(crop, target_mon.id, target_mon.dpi);
            }
        }

        let mon_frame = match self.grab_dxgi_monitor(&target_mon) {
            Some(f) => f,
            None => {
                // Seed cache / fallback via GDI BitBlt.
                let gdi = Self::grab_gdi_rect(target_mon.rect, target_mon.id.clone(), target_mon.dpi)?;
                if let Some(dup) = self.outputs.get_mut(&target_mon.device_name) {
                    if dup.last_bgra.is_empty()
                        && gdi.width == dup.width
                        && gdi.height == dup.height
                    {
                        dup.last_bgra = gdi.bgra.clone();
                    }
                }
                gdi
            }
        };

        if let Some(crop) = crop_rect {
            let clipped = mon_frame
                .source_rect
                .intersect(&crop)
                .ok_or_else(|| ("invalid_crop".into(), "Requested crop rectangle does not intersect target monitor.".into()))?;
            let ox = (clipped.x - mon_frame.source_rect.x) as usize;
            let oy = (clipped.y - mon_frame.source_rect.y) as usize;
            let cw = clipped.width as usize;
            let ch = clipped.height as usize;
            let stride = mon_frame.width as usize * 4;
            let mut out = vec![0u8; cw * ch * 4];
            for row in 0..ch {
                let src_off = (oy + row) * stride + ox * 4;
                let dst_off = row * cw * 4;
                out[dst_off..dst_off + cw * 4]
                    .copy_from_slice(&mon_frame.bgra[src_off..src_off + cw * 4]);
            }
            Ok(RawFrame {
                bgra: out,
                width: cw as u32,
                height: ch as u32,
                source_rect: clipped,
                monitor_id: mon_frame.monitor_id,
                dpi: mon_frame.dpi,
                backend: mon_frame.backend,
            })
        } else {
            Ok(mon_frame)
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn capture_encoded(
        &mut self,
        monitor_id: Option<&str>,
        crop_rect: Option<Rect>,
        max_edge: u32,
        quality: u8,
        draw_cursor: bool,
        last_click: Option<Point>,
        annotations: &[AnnotationBox],
        skip_encode_if_hash: Option<&str>,
    ) -> Result<CaptureResult, (String, String)> {
        let raw = self.grab_raw(monitor_id, crop_rect)?;
        let hash = compute_frame_hash(&raw.bgra, raw.width, raw.height);
        let cursor = cursor_position();

        if skip_encode_if_hash == Some(hash.as_str()) {
            let (out_w, out_h) = scaled_dimensions(raw.width, raw.height, max_edge);
            return Ok(CaptureResult {
                width: out_w,
                height: out_h,
                source_rect: raw.source_rect,
                dpi: raw.dpi,
                monitor_id: raw.monitor_id,
                frame_hash: hash,
                unchanged: true,
                jpeg_base64: None,
                bytes: None,
                cursor,
                backend: raw.backend.to_string(),
            });
        }

        let capped_edge = max_edge.clamp(160, 1536);
        let (mut rgb, out_w, out_h) = resize_bgra_to_rgb(&raw.bgra, raw.width, raw.height, capped_edge);
        let sx = out_w as f64 / raw.width.max(1) as f64;
        let sy = out_h as f64 / raw.height.max(1) as f64;

        // Opt-in annotation boxes + numbered badges.
        if !annotations.is_empty() {
            for ann in annotations {
                let Some(clipped) = raw.source_rect.intersect(&ann.rect) else {
                    continue;
                };
                let x0 = ((clipped.x - raw.source_rect.x) as f64 * sx).round() as i32;
                let y0 = ((clipped.y - raw.source_rect.y) as f64 * sy).round() as i32;
                let x1 = ((clipped.right() - raw.source_rect.x) as f64 * sx).round() as i32;
                let y1 = ((clipped.bottom() - raw.source_rect.y) as f64 * sy).round() as i32;
                draw_rect_outline(&mut rgb, out_w, out_h, x0, y0, x1, y1, [56, 189, 248]);
                draw_badge(&mut rgb, out_w, out_h, x0, y0, &ann.label);
            }
        }

        // Subtle last-click ring.
        if let Some(lc) = last_click {
            if raw.source_rect.contains_point(lc.x, lc.y) {
                let cx = ((lc.x - raw.source_rect.x) as f64 * sx).round() as i32;
                let cy = ((lc.y - raw.source_rect.y) as f64 * sy).round() as i32;
                draw_ring(&mut rgb, out_w, out_h, cx, cy, 10, [56, 189, 248]);
                draw_ring(&mut rgb, out_w, out_h, cx, cy, 9, [255, 255, 255]);
            }
        }

        // Subtle synthetic cursor indicator.
        if draw_cursor && raw.source_rect.contains_point(cursor.x, cursor.y) {
            let cx = ((cursor.x - raw.source_rect.x) as f64 * sx).round() as i32;
            let cy = ((cursor.y - raw.source_rect.y) as f64 * sy).round() as i32;
            draw_cursor_dot(&mut rgb, out_w, out_h, cx, cy);
        }

        let mut jpeg = Vec::with_capacity((out_w as usize * out_h as usize) / 8);
        let encoder = Encoder::new(&mut jpeg, quality.clamp(40, 95));
        encoder
            .encode(&rgb, out_w as u16, out_h as u16, ColorType::Rgb)
            .map_err(|e| ("encode_failed".into(), format!("JPEG encode failed: {e}")))?;
        let bytes = jpeg.len();
        let jpeg_base64 = base64::engine::general_purpose::STANDARD.encode(&jpeg);

        Ok(CaptureResult {
            width: out_w,
            height: out_h,
            source_rect: raw.source_rect,
            dpi: raw.dpi,
            monitor_id: raw.monitor_id,
            frame_hash: hash,
            unchanged: false,
            jpeg_base64: Some(jpeg_base64),
            bytes: Some(bytes),
            cursor,
            backend: raw.backend.to_string(),
        })
    }

    pub fn grab_hash(
        &mut self,
        monitor_id: Option<&str>,
        crop_rect: Option<Rect>,
    ) -> Result<String, (String, String)> {
        let raw = self.grab_raw(monitor_id, crop_rect)?;
        Ok(compute_frame_hash(&raw.bgra, raw.width, raw.height))
    }

    /// Adaptive settle loop:
    /// 1. Poll at `poll_ms` (default 25ms) for up to `onset_ms` (default 250ms) waiting for UI change onset.
    /// 2. Once changed, wait until consecutive hashes remain identical for `stable_ms` (default 170ms),
    ///    capped at `max_wait_ms` (default 2000ms).
    ///
    /// Checks `stop` tightly so user Stop aborts in `<5ms`.
    #[allow(clippy::too_many_arguments)]
    pub fn wait_settle(
        &mut self,
        monitor_id: Option<&str>,
        crop_rect: Option<Rect>,
        baseline_hash: &str,
        onset_ms: u64,
        stable_ms: u64,
        max_wait_ms: u64,
        poll_ms: u64,
        stop: &AtomicBool,
    ) -> Result<SettleResult, (String, String)> {
        let start = Instant::now();
        let poll = poll_ms.clamp(10, 100);
        let onset = Duration::from_millis(onset_ms.clamp(50, 1500));
        let stable_target = Duration::from_millis(stable_ms.clamp(50, 1000));
        let max_wait = Duration::from_millis(max_wait_ms.clamp(200, 5000));

        let mut last_hash = baseline_hash.to_string();
        let mut saw_change = false;
        let mut stable_since: Option<Instant> = None;

        loop {
            if stop.load(Ordering::SeqCst) {
                return Err((
                    "stopped_by_user".into(),
                    "Desktop control was stopped by the user.".into(),
                ));
            }
            let current = self.grab_hash(monitor_id, crop_rect)?;
            let now = Instant::now();
            if current != last_hash {
                saw_change = true;
                last_hash = current;
                stable_since = Some(now);
            } else if saw_change {
                let since = *stable_since.get_or_insert(now);
                if now.duration_since(since) >= stable_target {
                    return Ok(SettleResult {
                        settled: true,
                        changed: true,
                        elapsed_ms: start.elapsed().as_millis() as u64,
                        final_hash: last_hash,
                    });
                }
            } else if now.duration_since(start) >= onset {
                return Ok(SettleResult {
                    settled: true,
                    changed: false,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                    final_hash: last_hash,
                });
            }

            if now.duration_since(start) >= max_wait {
                return Ok(SettleResult {
                    settled: false,
                    changed: saw_change,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                    final_hash: last_hash,
                });
            }

            // Sleep in 5ms slices so Stop aborts in <5ms.
            let mut rem = poll;
            while rem > 0 {
                if stop.load(Ordering::SeqCst) {
                    return Err((
                        "stopped_by_user".into(),
                        "Desktop control was stopped by the user.".into(),
                    ));
                }
                let s = rem.min(5);
                thread::sleep(Duration::from_millis(s));
                rem -= s;
            }
        }
    }
}

/// Fast 64-bit block-luma frame hash (~0.5–1ms on 1080p/4K BGRA):
/// Divides frame into a 48×27 grid, averages luma per cell, quantizes to 32 levels (ignoring
/// ±3-level subpixel dithering noise), and hashes with FNV-1a.
pub fn compute_frame_hash(bgra: &[u8], width: u32, height: u32) -> String {
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 || bgra.len() < w * h * 4 {
        return "0000000000000000".to_string();
    }
    const COLS: usize = 48;
    const ROWS: usize = 27;
    let mut hash: u64 = 0xcbf29ce484222325;
    for ry in 0..ROWS {
        let y0 = (ry * h) / ROWS;
        let y1 = (((ry + 1) * h) / ROWS).max(y0 + 1).min(h);
        let y_step = ((y1 - y0) / 4).max(1);
        for rx in 0..COLS {
            let x0 = (rx * w) / COLS;
            let x1 = (((rx + 1) * w) / COLS).max(x0 + 1).min(w);
            let x_step = ((x1 - x0) / 4).max(1);
            let mut sum: u64 = 0;
            let mut count: u64 = 0;
            let mut y = y0;
            while y < y1 {
                let row_off = y * w * 4;
                let mut x = x0;
                while x < x1 {
                    let off = row_off + x * 4;
                    let b = bgra[off] as u64;
                    let g = bgra[off + 1] as u64;
                    let r = bgra[off + 2] as u64;
                    let luma = (r * 77 + g * 150 + b * 29) >> 8;
                    sum += luma;
                    count += 1;
                    x += x_step;
                }
                y += y_step;
            }
            let avg = sum.checked_div(count).unwrap_or(0) as u8;
            let q = avg >> 3; // 32 levels
            hash ^= q as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
    }
    format!("{hash:016x}")
}

pub fn scaled_dimensions(width: u32, height: u32, max_edge: u32) -> (u32, u32) {
    let w = width.max(1);
    let h = height.max(1);
    let longest = w.max(h);
    if longest <= max_edge {
        return (w, h);
    }
    let scale = max_edge as f64 / longest as f64;
    let out_w = ((w as f64 * scale).round() as u32).max(1);
    let out_h = ((h as f64 * scale).round() as u32).max(1);
    (out_w, out_h)
}

pub fn resize_bgra_to_rgb(bgra: &[u8], width: u32, height: u32, max_edge: u32) -> (Vec<u8>, u32, u32) {
    let (out_w, out_h) = scaled_dimensions(width, height, max_edge);
    let sw = width as usize;
    let sh = height as usize;
    let dw = out_w as usize;
    let dh = out_h as usize;
    let mut rgb = vec![0u8; dw * dh * 3];

    if dw == sw && dh == sh {
        for i in 0..(sw * sh) {
            let s = i * 4;
            let d = i * 3;
            rgb[d] = bgra[s + 2];
            rgb[d + 1] = bgra[s + 1];
            rgb[d + 2] = bgra[s];
        }
        return (rgb, out_w, out_h);
    }

    // Crisp bilinear resampling (BGRA -> RGB).
    let x_ratio = sw as f64 / dw as f64;
    let y_ratio = sh as f64 / dh as f64;
    for dy in 0..dh {
        let fy = (dy as f64 + 0.5) * y_ratio - 0.5;
        let y0 = fy.floor().clamp(0.0, (sh - 1) as f64) as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let wy = (fy - y0 as f64).clamp(0.0, 1.0);
        let inv_wy = 1.0 - wy;
        let row0 = y0 * sw * 4;
        let row1 = y1 * sw * 4;
        let dst_row = dy * dw * 3;
        for dx in 0..dw {
            let fx = (dx as f64 + 0.5) * x_ratio - 0.5;
            let x0 = fx.floor().clamp(0.0, (sw - 1) as f64) as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let wx = (fx - x0 as f64).clamp(0.0, 1.0);
            let inv_wx = 1.0 - wx;

            let p00 = row0 + x0 * 4;
            let p10 = row0 + x1 * 4;
            let p01 = row1 + x0 * 4;
            let p11 = row1 + x1 * 4;

            let w00 = inv_wx * inv_wy;
            let w10 = wx * inv_wy;
            let w01 = inv_wx * wy;
            let w11 = wx * wy;

            let d = dst_row + dx * 3;
            rgb[d] = (bgra[p00 + 2] as f64 * w00
                + bgra[p10 + 2] as f64 * w10
                + bgra[p01 + 2] as f64 * w01
                + bgra[p11 + 2] as f64 * w11)
                .round() as u8;
            rgb[d + 1] = (bgra[p00 + 1] as f64 * w00
                + bgra[p10 + 1] as f64 * w10
                + bgra[p01 + 1] as f64 * w01
                + bgra[p11 + 1] as f64 * w11)
                .round() as u8;
            rgb[d + 2] = (bgra[p00] as f64 * w00
                + bgra[p10] as f64 * w10
                + bgra[p01] as f64 * w01
                + bgra[p11] as f64 * w11)
                .round() as u8;
        }
    }
    (rgb, out_w, out_h)
}

#[inline]
fn set_pixel(rgb: &mut [u8], w: u32, h: u32, x: i32, y: i32, color: [u8; 3]) {
    if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
        return;
    }
    let off = ((y as usize) * (w as usize) + (x as usize)) * 3;
    rgb[off] = color[0];
    rgb[off + 1] = color[1];
    rgb[off + 2] = color[2];
}

fn draw_cursor_dot(rgb: &mut [u8], w: u32, h: u32, cx: i32, cy: i32) {
    // High-contrast 5px synthetic dot: dark outer halo, bright white core, subtle cyan center.
    for dy in -5..=5 {
        for dx in -5..=5 {
            let d2 = dx * dx + dy * dy;
            if d2 <= 25 {
                let color = if d2 <= 4 {
                    [56, 189, 248]
                } else if d2 <= 13 {
                    [255, 255, 255]
                } else {
                    [15, 23, 42]
                };
                set_pixel(rgb, w, h, cx + dx, cy + dy, color);
            }
        }
    }
}

fn draw_ring(rgb: &mut [u8], w: u32, h: u32, cx: i32, cy: i32, radius: i32, color: [u8; 3]) {
    let r_min = (radius - 1) * (radius - 1);
    let r_max = radius * radius + radius;
    for dy in -radius..=radius {
        for dx in -radius..=radius {
            let d2 = dx * dx + dy * dy;
            if d2 >= r_min && d2 <= r_max {
                set_pixel(rgb, w, h, cx + dx, cy + dy, color);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_rect_outline(rgb: &mut [u8], w: u32, h: u32, x0: i32, y0: i32, x1: i32, y1: i32, color: [u8; 3]) {
    for x in x0..=x1 {
        set_pixel(rgb, w, h, x, y0, color);
        set_pixel(rgb, w, h, x, y1, color);
    }
    for y in y0..=y1 {
        set_pixel(rgb, w, h, x0, y, color);
        set_pixel(rgb, w, h, x1, y, color);
    }
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        '3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
        'e' | 'E' => [0b00000, 0b01110, 0b10001, 0b11111, 0b10000, 0b01110, 0b00000],
        'w' | 'W' => [0b00000, 0b10001, 0b10001, 0b10101, 0b10101, 0b01010, 0b00000],
        _ => [0b00000, 0b00000, 0b00000, 0b00100, 0b00000, 0b00000, 0b00000],
    }
}

fn draw_badge(rgb: &mut [u8], w: u32, h: u32, x0: i32, y0: i32, label: &str) {
    let chars: Vec<char> = label.chars().take(5).collect();
    if chars.is_empty() {
        return;
    }
    let bw = (chars.len() as i32) * 6 + 4;
    let bh = 11;
    let bx = x0.clamp(0, (w as i32 - bw).max(0));
    let by = (y0 - bh).max(0).min((h as i32 - bh).max(0));
    for py in by..by + bh {
        for px in bx..bx + bw {
            let border = py == by || py == by + bh - 1 || px == bx || px == bx + bw - 1;
            set_pixel(
                rgb,
                w,
                h,
                px,
                py,
                if border { [56, 189, 248] } else { [15, 23, 42] },
            );
        }
    }
    for (ci, ch) in chars.iter().enumerate() {
        let g = glyph_5x7(*ch);
        let gx = bx + 2 + (ci as i32) * 6;
        let gy = by + 2;
        for (ry, row) in g.iter().enumerate() {
            for rx in 0..5 {
                if (row & (1 << (4 - rx))) != 0 {
                    set_pixel(rgb, w, h, gx + rx, gy + ry as i32, [248, 250, 252]);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_hash_detects_real_ui_change_and_dedups_identical_frames() {
        let mut frame_a = vec![40u8; 320 * 180 * 4];
        let h1 = compute_frame_hash(&frame_a, 320, 180);
        let h2 = compute_frame_hash(&frame_a, 320, 180);
        assert_eq!(h1, h2);

        // Paint a button region brightly -> hash must change.
        for y in 40..80 {
            for x in 100..220 {
                let off = (y * 320 + x) * 4;
                frame_a[off] = 240;
                frame_a[off + 1] = 240;
                frame_a[off + 2] = 240;
            }
        }
        let h3 = compute_frame_hash(&frame_a, 320, 180);
        assert_ne!(h1, h3);
    }

    #[test]
    fn resize_caps_longest_edge_and_preserves_aspect() {
        let bgra = vec![128u8; 1920 * 1080 * 4];
        let (rgb, w, h) = resize_bgra_to_rgb(&bgra, 1920, 1080, 1280);
        assert_eq!((w, h), (1280, 720));
        assert_eq!(rgb.len(), 1280 * 720 * 3);
    }
}
