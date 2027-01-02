use image::{imageops::FilterType, DynamicImage, RgbaImage};
use log::debug;
use xcap::Monitor;

use crate::capture::crop::resolve_crop_region_with_origin;
use crate::capture::screen::{capture_screen_with_details, get_monitors};
use crate::capture::types::{CaptureError, CaptureMethod, CapturedScreen};
use crate::cli::{CoordMode, Region};
use crate::coords::platform_screen_coord_space;

const MAX_PANORAMA_DIMENSION: i64 = 16384;
const MAX_PANORAMA_PIXELS: u64 = 67_108_864;

/// Validate virtual desktop axis spans (`i64`) explicitly against `[1, 16384]` and the 64 MP
/// canvas pixel budget, returning `CanvasTooLarge` instead of silently clamping/truncating monitors.
fn validate_panorama_dimensions(diff_w: i64, diff_h: i64) -> Result<(u32, u32), CaptureError> {
    if diff_w <= 0 || diff_h <= 0 {
        return Err(CaptureError::NoMonitorsFound);
    }
    if diff_w > MAX_PANORAMA_DIMENSION || diff_h > MAX_PANORAMA_DIMENSION {
        return Err(CaptureError::CanvasTooLarge {
            width: diff_w.clamp(1, u32::MAX as i64) as u32,
            height: diff_h.clamp(1, u32::MAX as i64) as u32,
        });
    }
    let total_w = diff_w as u32;
    let total_h = diff_h as u32;
    if (total_w as u64).saturating_mul(total_h as u64) > MAX_PANORAMA_PIXELS {
        return Err(CaptureError::CanvasTooLarge {
            width: total_w,
            height: total_h,
        });
    }
    Ok((total_w, total_h))
}

#[derive(Debug, Clone, Copy)]
struct MonitorLayoutInput {
    raw_x: i32,
    raw_y: i32,
    raw_w: u32,
    raw_h: u32,
    scale_factor: f32,
    is_primary: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MonitorCanvasSlot {
    rel_x: i64,
    rel_y: i64,
    width: u32,
    height: u32,
}

#[derive(Debug, Clone)]
struct PanoramaLayout {
    total_w: u32,
    total_h: u32,
    layout_scale: f32,
    min_canvas_x: i64,
    min_canvas_y: i64,
    min_logical_x: i32,
    min_logical_y: i32,
    slots: Vec<MonitorCanvasSlot>,
}

/// Coordinate space convention of `xcap::Monitor::x/y/width/height` when stitching panoramas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PanoramaCoordMode {
    /// Windows: `xcap::Monitor` bounds are already in a single shared physical pixel space.
    DirectPhysical,
    /// Linux/X11: `xcap` divides each monitor's physical RandR bounds by that monitor's own
    /// `scale_factor`. Multiplying each monitor back by its own `scale_factor` recovers the
    /// true shared physical desktop layout matching `Monitor::capture_image()`, `Window::x/y`,
    /// `--list-monitors`, and X11 physical cursor coordinates.
    PerMonitorPhysical,
    /// macOS: `CGDisplayBounds` live in a single unified logical desktop space; project all
    /// monitors with `max(scale_factor)` and scale lower-DPI captures into their slots.
    UnifiedLogical,
}

/// Compute unified canvas coordinates for multi-monitor stitching.
fn compute_panorama_layout(
    inputs: &[MonitorLayoutInput],
    mode: PanoramaCoordMode,
) -> Result<PanoramaLayout, CaptureError> {
    if inputs.is_empty() {
        return Err(CaptureError::NoMonitorsFound);
    }

    let mut primary_scale: Option<f32> = None;
    let mut fallback_scale: Option<f32> = None;
    let mut max_scale: f32 = 1.0;

    for m in inputs {
        if m.scale_factor.is_finite() && m.scale_factor > 0.0 {
            if fallback_scale.is_none() {
                fallback_scale = Some(m.scale_factor);
            }
            if m.is_primary {
                primary_scale = Some(m.scale_factor);
            }
            if m.scale_factor > max_scale {
                max_scale = m.scale_factor;
            }
        }
    }

    let layout_scale = match mode {
        PanoramaCoordMode::UnifiedLogical => max_scale,
        PanoramaCoordMode::DirectPhysical | PanoramaCoordMode::PerMonitorPhysical => {
            primary_scale.or(fallback_scale).unwrap_or(1.0)
        }
    };

    let mut abs_slots = Vec::with_capacity(inputs.len());
    let mut min_x = i64::MAX;
    let mut min_y = i64::MAX;
    let mut max_x = i64::MIN;
    let mut max_y = i64::MIN;
    let mut min_logical_x = i32::MAX;
    let mut min_logical_y = i32::MAX;

    for m in inputs {
        let coord_scale = match mode {
            PanoramaCoordMode::DirectPhysical => 1.0,
            PanoramaCoordMode::PerMonitorPhysical => {
                if m.scale_factor.is_finite() && m.scale_factor > 0.0 {
                    m.scale_factor as f64
                } else {
                    1.0
                }
            }
            PanoramaCoordMode::UnifiedLogical => layout_scale as f64,
        };
        let px = (m.raw_x as f64 * coord_scale).round() as i64;
        let py = (m.raw_y as f64 * coord_scale).round() as i64;
        let pw = ((m.raw_w as f64) * coord_scale)
            .round()
            .clamp(1.0, u32::MAX as f64) as u32;
        let ph = ((m.raw_h as f64) * coord_scale)
            .round()
            .clamp(1.0, u32::MAX as f64) as u32;

        min_x = min_x.min(px);
        min_y = min_y.min(py);
        max_x = max_x.max(px.saturating_add(pw as i64));
        max_y = max_y.max(py.saturating_add(ph as i64));
        min_logical_x = min_logical_x.min(m.raw_x);
        min_logical_y = min_logical_y.min(m.raw_y);

        abs_slots.push((px, py, pw, ph));
    }

    let diff_w = max_x.saturating_sub(min_x);
    let diff_h = max_y.saturating_sub(min_y);
    let (total_w, total_h) = validate_panorama_dimensions(diff_w, diff_h)?;

    let slots = abs_slots
        .into_iter()
        .map(|(px, py, pw, ph)| MonitorCanvasSlot {
            rel_x: px.saturating_sub(min_x),
            rel_y: py.saturating_sub(min_y),
            width: pw,
            height: ph,
        })
        .collect();

    Ok(PanoramaLayout {
        total_w,
        total_h,
        layout_scale,
        min_canvas_x: min_x,
        min_canvas_y: min_y,
        min_logical_x,
        min_logical_y,
        slots,
    })
}

/// Safely blit a monitor RGBA buffer into a panorama canvas without out-of-bounds slice panics.
fn blit_monitor_into_canvas(canvas: &mut RgbaImage, raw: &RgbaImage, rel_x: i64, rel_y: i64) {
    let cw = canvas.width() as usize;
    let ch = canvas.height() as usize;
    let rw = raw.width() as usize;
    let rh = raw.height() as usize;
    if rel_x < 0 || rel_y < 0 || rw == 0 || rh == 0 {
        return;
    }
    let rx = rel_x as usize;
    let ry = rel_y as usize;
    if rx >= cw || ry >= ch {
        return;
    }

    let copy_w = rw.min(cw - rx);
    let copy_h = rh.min(ch - ry);
    if copy_w == 0 || copy_h == 0 {
        return;
    }

    let raw_slice = raw.as_raw();
    let canvas_slice = canvas.as_mut();

    for row in 0..copy_h {
        let src_start = row * rw * 4;
        let src_end = src_start + copy_w * 4;
        let dst_start = ((ry + row) * cw + rx) * 4;
        let dst_end = dst_start + copy_w * 4;
        canvas_slice[dst_start..dst_end].copy_from_slice(&raw_slice[src_start..src_end]);
    }
}

/// Capture all connected monitors stitched together into a unified virtual desktop panorama.
pub fn capture_all_monitors_with_details(
    region: Option<&Region>,
    coords: CoordMode,
) -> Result<CapturedScreen, CaptureError> {
    let monitors = get_monitors()?;
    if monitors.is_empty() {
        return Err(CaptureError::NoMonitorsFound);
    }

    if monitors.len() == 1 {
        return capture_screen_with_details(Some(0), region, coords);
    }

    let mut active_monitors: Vec<Monitor> = Vec::with_capacity(monitors.len());
    let mut layout_inputs: Vec<MonitorLayoutInput> = Vec::with_capacity(monitors.len());

    for m in monitors {
        let w = m.width().map_err(CaptureError::MonitorPropertyFailed)?;
        let h = m.height().map_err(CaptureError::MonitorPropertyFailed)?;
        if w == 0 || h == 0 {
            continue;
        }
        let raw_x = m.x().unwrap_or(0);
        let raw_y = m.y().unwrap_or(0);
        let scale = m.scale_factor().unwrap_or(1.0);
        let is_primary = m.is_primary().unwrap_or(false);

        layout_inputs.push(MonitorLayoutInput {
            raw_x,
            raw_y,
            raw_w: w,
            raw_h: h,
            scale_factor: scale,
            is_primary,
        });
        active_monitors.push(m);
    }

    let coord_mode = if cfg!(target_os = "windows") {
        PanoramaCoordMode::DirectPhysical
    } else if cfg!(target_os = "linux") {
        PanoramaCoordMode::PerMonitorPhysical
    } else {
        PanoramaCoordMode::UnifiedLogical
    };
    let layout = compute_panorama_layout(&layout_inputs, coord_mode)?;

    let monitor_origin = if coord_mode == PanoramaCoordMode::UnifiedLogical {
        (layout.min_logical_x, layout.min_logical_y)
    } else {
        (
            layout.min_canvas_x.clamp(i32::MIN as i64, i32::MAX as i64) as i32,
            layout.min_canvas_y.clamp(i32::MIN as i64, i32::MAX as i64) as i32,
        )
    };

    // Pre-validate crop region before capturing all monitors and allocating up to 256MB.
    let prevalidated_crop = if let Some(reg) = region {
        Some(resolve_crop_region_with_origin(
            reg,
            coords,
            layout.layout_scale,
            monitor_origin,
            platform_screen_coord_space(),
            layout.total_w,
            layout.total_h,
        )?)
    } else {
        None
    };

    debug!(
        "Stitching multi-monitor panorama: canvas origin ({}, {}), size={}x{}, scale={}, mode={:?}, displays={}",
        layout.min_canvas_x,
        layout.min_canvas_y,
        layout.total_w,
        layout.total_h,
        layout.layout_scale,
        coord_mode,
        active_monitors.len()
    );

    let mut canvas = RgbaImage::new(layout.total_w, layout.total_h);

    for (monitor, slot) in active_monitors.into_iter().zip(layout.slots.iter()) {
        let raw = monitor
            .capture_image()
            .map_err(CaptureError::CaptureFailed)?;
        if coord_mode == PanoramaCoordMode::UnifiedLogical
            && (raw.width() != slot.width || raw.height() != slot.height)
        {
            let scaled =
                image::imageops::resize(&raw, slot.width, slot.height, FilterType::Triangle);
            blit_monitor_into_canvas(&mut canvas, &scaled, slot.rel_x, slot.rel_y);
        } else {
            blit_monitor_into_canvas(&mut canvas, &raw, slot.rel_x, slot.rel_y);
        }
    }

    let (image, crop_offset) = if let Some((crop_x, crop_y, crop_w, crop_h)) = prevalidated_crop {
        if crop_x == 0 && crop_y == 0 && crop_w == layout.total_w && crop_h == layout.total_h {
            (DynamicImage::ImageRgba8(canvas), (0, 0))
        } else {
            let cropped =
                image::imageops::crop_imm(&canvas, crop_x, crop_y, crop_w, crop_h).to_image();
            (DynamicImage::ImageRgba8(cropped), (crop_x, crop_y))
        }
    } else {
        (DynamicImage::ImageRgba8(canvas), (0, 0))
    };

    Ok(CapturedScreen {
        image,
        scale_factor: layout.layout_scale,
        crop_offset,
        monitor_origin,
        capture_method: CaptureMethod::AllMonitorsPanorama,
        warnings: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_capture_all_monitors_headless_safe() {
        // In headless CI or graphical sessions, capture_all_monitors_with_details must either succeed or return a valid CaptureError, never panic.
        match capture_all_monitors_with_details(None, CoordMode::Logical) {
            Ok(captured) => {
                assert!(captured.image.width() > 0);
                assert!(captured.image.height() > 0);
            }
            Err(CaptureError::NoMonitorsFound)
            | Err(CaptureError::ListMonitorsFailed(_))
            | Err(CaptureError::CaptureFailed(_)) => {}
            Err(other) => {
                panic!("Unexpected error from capture_all_monitors_with_details: {other:?}")
            }
        }
    }

    #[test]
    fn test_canvas_too_large_error_mapping() {
        let err = CaptureError::CanvasTooLarge {
            width: 16384,
            height: 8192,
        };
        let api_err = crate::api::ApiError::from(err);
        assert_eq!(api_err.error_code, crate::api::ErrorCode::RegionOutOfBounds);
        assert!(api_err.message.contains("16384x8192"));
        assert!(api_err
            .message
            .contains("exceed maximum allowed allocation limit"));
    }

    #[test]
    fn test_validate_panorama_dimensions_rejects_oversized_instead_of_silent_clamping() {
        assert!(matches!(
            validate_panorama_dimensions(i64::MIN, 1080),
            Err(CaptureError::NoMonitorsFound)
        ));
        assert!(matches!(
            validate_panorama_dimensions(0, 1080),
            Err(CaptureError::NoMonitorsFound)
        ));
        assert_eq!(
            validate_panorama_dimensions(1920, 1080).unwrap(),
            (1920, 1080)
        );
        assert_eq!(
            validate_panorama_dimensions(16384, 2160).unwrap(),
            (16384, 2160)
        );

        // Width > 16384 must fail explicitly instead of silently truncating monitors beyond 16384.
        assert!(matches!(
            validate_panorama_dimensions(20000, 1080),
            Err(CaptureError::CanvasTooLarge {
                width: 20000,
                height: 1080
            })
        ));
        // Values exceeding u32::MAX must also return CanvasTooLarge without wrapping around.
        assert!(matches!(
            validate_panorama_dimensions((u32::MAX as i64) + 500, 1080),
            Err(CaptureError::CanvasTooLarge {
                width: u32::MAX,
                height: 1080
            })
        ));
        // Within 16384 per axis but exceeding 64 MP total budget.
        assert!(matches!(
            validate_panorama_dimensions(16384, 8192),
            Err(CaptureError::CanvasTooLarge {
                width: 16384,
                height: 8192
            })
        ));
    }

    #[test]
    fn test_compute_panorama_layout_mixed_dpi_logical_eliminates_gaps_and_overlaps() {
        // 1.0x left monitor adjacent to 2.0x right monitor in shared logical desktop coordinates.
        let left_1x_right_2x = [
            MonitorLayoutInput {
                raw_x: 0,
                raw_y: 0,
                raw_w: 1920,
                raw_h: 1080,
                scale_factor: 1.0,
                is_primary: true,
            },
            MonitorLayoutInput {
                raw_x: 1920,
                raw_y: 0,
                raw_w: 1920,
                raw_h: 1080,
                scale_factor: 2.0,
                is_primary: false,
            },
        ];
        let layout =
            compute_panorama_layout(&left_1x_right_2x, PanoramaCoordMode::UnifiedLogical).unwrap();
        assert_eq!(layout.layout_scale, 2.0);
        assert_eq!((layout.total_w, layout.total_h), (7680, 2160));
        assert_eq!(
            layout.slots[0],
            MonitorCanvasSlot {
                rel_x: 0,
                rel_y: 0,
                width: 3840,
                height: 2160,
            }
        );
        assert_eq!(
            layout.slots[1],
            MonitorCanvasSlot {
                rel_x: 3840,
                rel_y: 0,
                width: 3840,
                height: 2160,
            }
        );

        // Reversed order (2.0x left, 1.0x right) must also abut seamlessly with zero overlap.
        let left_2x_right_1x = [
            MonitorLayoutInput {
                raw_x: 0,
                raw_y: 0,
                raw_w: 1920,
                raw_h: 1080,
                scale_factor: 2.0,
                is_primary: true,
            },
            MonitorLayoutInput {
                raw_x: 1920,
                raw_y: 0,
                raw_w: 1920,
                raw_h: 1080,
                scale_factor: 1.0,
                is_primary: false,
            },
        ];
        let layout_rev =
            compute_panorama_layout(&left_2x_right_1x, PanoramaCoordMode::UnifiedLogical).unwrap();
        assert_eq!((layout_rev.total_w, layout_rev.total_h), (7680, 2160));
        assert_eq!(
            layout_rev.slots[0].rel_x + layout_rev.slots[0].width as i64,
            layout_rev.slots[1].rel_x
        );
    }

    #[test]
    fn test_blit_monitor_into_canvas_skips_out_of_bounds_without_panic() {
        let mut canvas = RgbaImage::new(100, 50);
        let raw = RgbaImage::from_pixel(20, 50, image::Rgba([255, 0, 0, 255]));
        // rel_x > cw previously panicked on the last row due to dst_start > canvas_slice.len().
        blit_monitor_into_canvas(&mut canvas, &raw, 120, 0);
        blit_monitor_into_canvas(&mut canvas, &raw, 0, 60);
        blit_monitor_into_canvas(&mut canvas, &raw, -10, 0);
        assert_eq!(canvas.get_pixel(0, 0), &image::Rgba([0, 0, 0, 0]));
    }

    #[test]
    fn test_compute_panorama_layout_linux_per_monitor_physical_mixed_dpi() {
        // Linux/X11 mixed DPI:
        // Left 1.0x physical (0, 0, 1920x1080) -> xcap reports (0, 0, 1920x1080)
        // Right 2.0x physical (1920, 0, 3840x2160) -> xcap divides by 2.0 -> (960, 0, 1920x1080)
        let linux_mixed = [
            MonitorLayoutInput {
                raw_x: 0,
                raw_y: 0,
                raw_w: 1920,
                raw_h: 1080,
                scale_factor: 1.0,
                is_primary: true,
            },
            MonitorLayoutInput {
                raw_x: 960,
                raw_y: 0,
                raw_w: 1920,
                raw_h: 1080,
                scale_factor: 2.0,
                is_primary: false,
            },
        ];

        let layout =
            compute_panorama_layout(&linux_mixed, PanoramaCoordMode::PerMonitorPhysical).unwrap();
        assert_eq!((layout.total_w, layout.total_h), (5760, 2160));
        assert_eq!(
            layout.slots[0],
            MonitorCanvasSlot {
                rel_x: 0,
                rel_y: 0,
                width: 1920,
                height: 1080,
            }
        );
        assert_eq!(
            layout.slots[1],
            MonitorCanvasSlot {
                rel_x: 1920,
                rel_y: 0,
                width: 3840,
                height: 2160,
            }
        );
    }
}
