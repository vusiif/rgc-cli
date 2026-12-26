use image::{DynamicImage, RgbaImage};
use log::debug;
use xcap::Monitor;

use crate::capture::crop::resolve_crop_region;
use crate::capture::screen::{
    capture_screen_with_details, get_monitors, monitor_bounds_to_physical,
    monitor_origin_in_screen_space,
};
use crate::capture::types::{CaptureError, CaptureMethod, CapturedScreen};
use crate::cli::{CoordMode, Region};

const MAX_PANORAMA_DIMENSION: i64 = 16384;

/// Clamp a virtual desktop axis span (`i64`) safely into `[1, 16384]` before converting to `u32`,
/// preventing wrap-around truncation when a span exceeds `u32::MAX` or is non-positive.
#[inline]
fn clamp_panorama_dimension(span: i64) -> u32 {
    span.clamp(1, MAX_PANORAMA_DIMENSION) as u32
}

struct MonItem {
    monitor: Monitor,
    phys_x: i64,
    phys_y: i64,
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

    let mut items = Vec::with_capacity(monitors.len());
    let mut min_phys_x = i64::MAX;
    let mut min_phys_y = i64::MAX;
    let mut max_phys_x = i64::MIN;
    let mut max_phys_y = i64::MIN;
    let mut min_screen_x = i32::MAX;
    let mut min_screen_y = i32::MAX;
    let mut primary_scale: Option<f32> = None;
    let mut fallback_scale: Option<f32> = None;

    for m in monitors {
        let w = m.width().map_err(CaptureError::MonitorPropertyFailed)?;
        let h = m.height().map_err(CaptureError::MonitorPropertyFailed)?;
        if w == 0 || h == 0 {
            continue;
        }
        let raw_x = m.x().unwrap_or(0);
        let raw_y = m.y().unwrap_or(0);
        let scale = m.scale_factor().unwrap_or(1.0);
        if scale.is_finite() && scale > 0.0 {
            if fallback_scale.is_none() {
                fallback_scale = Some(scale);
            }
            if m.is_primary().unwrap_or(false) {
                primary_scale = Some(scale);
            }
        }

        let (phys_x, phys_y, phys_w, phys_h) =
            monitor_bounds_to_physical(raw_x, raw_y, w, h, scale);
        let (screen_x, screen_y) = monitor_origin_in_screen_space(raw_x, raw_y, scale);

        min_phys_x = min_phys_x.min(phys_x);
        min_phys_y = min_phys_y.min(phys_y);
        max_phys_x = max_phys_x.max(phys_x.saturating_add(phys_w as i64));
        max_phys_y = max_phys_y.max(phys_y.saturating_add(phys_h as i64));
        min_screen_x = min_screen_x.min(screen_x);
        min_screen_y = min_screen_y.min(screen_y);

        items.push(MonItem {
            monitor: m,
            phys_x,
            phys_y,
        });
    }

    if items.is_empty() {
        return Err(CaptureError::NoMonitorsFound);
    }

    let primary_scale = primary_scale.or(fallback_scale).unwrap_or(1.0);
    let diff_w = max_phys_x.saturating_sub(min_phys_x);
    let diff_h = max_phys_y.saturating_sub(min_phys_y);
    let total_w = clamp_panorama_dimension(diff_w);
    let total_h = clamp_panorama_dimension(diff_h);

    let total_pixels = (total_w as u64) * (total_h as u64);
    if total_pixels > 67_108_864 {
        return Err(CaptureError::CanvasTooLarge {
            width: total_w,
            height: total_h,
        });
    }

    // Pre-validate crop region before capturing all monitors and allocating up to 256MB.
    let prevalidated_crop = if let Some(reg) = region {
        Some(resolve_crop_region(
            reg,
            coords,
            primary_scale,
            total_w,
            total_h,
        )?)
    } else {
        None
    };

    debug!(
        "Stitching multi-monitor panorama: virtual desktop ({}, {})..({}, {}) = {}x{}, displays: {}",
        min_phys_x,
        min_phys_y,
        max_phys_x,
        max_phys_y,
        total_w,
        total_h,
        items.len()
    );

    let mut canvas = RgbaImage::new(total_w, total_h);

    for item in items {
        let raw = item
            .monitor
            .capture_image()
            .map_err(CaptureError::CaptureFailed)?;
        let rel_x = item.phys_x.saturating_sub(min_phys_x);
        let rel_y = item.phys_y.saturating_sub(min_phys_y);
        blit_monitor_into_canvas(&mut canvas, &raw, rel_x, rel_y);
    }

    let (image, crop_offset) = if let Some((crop_x, crop_y, crop_w, crop_h)) = prevalidated_crop {
        if crop_x == 0 && crop_y == 0 && crop_w == total_w && crop_h == total_h {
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
        scale_factor: primary_scale,
        crop_offset,
        monitor_origin: (min_screen_x, min_screen_y),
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
    fn test_clamp_panorama_dimension_prevents_u32_wraparound() {
        assert_eq!(clamp_panorama_dimension(i64::MIN), 1);
        assert_eq!(clamp_panorama_dimension(-100), 1);
        assert_eq!(clamp_panorama_dimension(0), 1);
        assert_eq!(clamp_panorama_dimension(1), 1);
        assert_eq!(clamp_panorama_dimension(1920), 1920);
        assert_eq!(clamp_panorama_dimension(16384), 16384);
        assert_eq!(clamp_panorama_dimension(20000), 16384);
        // Values exceeding u32::MAX must clamp to 16384 rather than wrapping around to 0..16383.
        assert_eq!(clamp_panorama_dimension(u32::MAX as i64), 16384);
        assert_eq!(clamp_panorama_dimension((u32::MAX as i64) + 1), 16384);
        assert_eq!(clamp_panorama_dimension((u32::MAX as i64) + 500), 16384);
        assert_eq!(clamp_panorama_dimension(i64::MAX), 16384);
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
}
