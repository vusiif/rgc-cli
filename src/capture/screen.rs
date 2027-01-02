use image::DynamicImage;
use log::debug;
use xcap::Monitor;

use crate::capture::crop::resolve_crop_region_with_origin;
use crate::capture::types::{CaptureError, CaptureMethod, CapturedScreen, MonitorInfo};
use crate::cli::{CoordMode, Region};
use crate::coords::platform_screen_coord_space;

/// Normalize `xcap::Monitor` bounds into physical pixels.
///
/// On Windows, `xcap::Monitor` already reports physical pixels.
/// On macOS (`CGDisplayBounds`) and Linux (`xcap` X11 RandR division by `scale_factor`),
/// `Monitor::x/y/width/height` are reported in logical units while `Monitor::capture_image()`
/// produces physical pixels (`logical * scale_factor`).
#[cfg_attr(target_os = "windows", allow(unused_variables))]
pub(crate) fn monitor_bounds_to_physical(
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    scale_factor: f32,
) -> (i64, i64, u32, u32) {
    #[cfg(target_os = "windows")]
    {
        (x as i64, y as i64, width, height)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor as f64
        } else {
            1.0
        };
        let phys_x = (x as f64 * scale).round() as i64;
        let phys_y = (y as f64 * scale).round() as i64;
        let phys_w = ((width as f64) * scale).round().clamp(1.0, u32::MAX as f64) as u32;
        let phys_h = ((height as f64) * scale)
            .round()
            .clamp(1.0, u32::MAX as f64) as u32;
        (phys_x, phys_y, phys_w, phys_h)
    }
}

/// Normalize `xcap::Monitor` origin into the platform's [`crate::coords::ScreenCoordSpace`].
///
/// - Windows: already physical.
/// - macOS: already logical (`ScreenCoordSpace::Logical`).
/// - Linux: `xcap::Monitor::x/y` are logical while `Window::x/y` and X11 cursor are physical
///   (`ScreenCoordSpace::Physical`), so scale monitor origin to physical pixels.
#[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
pub(crate) fn monitor_origin_in_screen_space(x: i32, y: i32, scale_factor: f32) -> (i32, i32) {
    #[cfg(target_os = "linux")]
    {
        let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor as f64
        } else {
            1.0
        };
        let ox = (x as f64 * scale)
            .round()
            .clamp(i32::MIN as f64, i32::MAX as f64) as i32;
        let oy = (y as f64 * scale)
            .round()
            .clamp(i32::MIN as f64, i32::MAX as f64) as i32;
        (ox, oy)
    }
    #[cfg(not(target_os = "linux"))]
    {
        (x, y)
    }
}

/// Normalize `xcap::Monitor` bounds for `MonitorInfo` (`--list-monitors` / MCP `list_monitors`)
/// so reported display coordinates match each platform's [`crate::coords::ScreenCoordSpace`].
///
/// - Windows: already physical pixels (`scale_to_physical = false`).
/// - macOS: logical points matching `ScreenCoordSpace::Logical` (`scale_to_physical = false`).
/// - Linux: `xcap` divides physical RandR bounds by `scale_factor`, while `ScreenCoordSpace::Physical`,
///   `Monitor::capture_image()`, `Window::x/y`, and X11 cursor coordinates are all physical pixels;
///   multiply back by `scale_factor` (`scale_to_physical = true`) to restore consistent physical units.
pub(crate) fn normalize_monitor_info_bounds(
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    scale_factor: f32,
    scale_to_physical: bool,
) -> (i32, i32, u32, u32) {
    if !scale_to_physical {
        return (x, y, width, height);
    }
    let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor as f64
    } else {
        1.0
    };
    let phys_x = (x as f64 * scale)
        .round()
        .clamp(i32::MIN as f64, i32::MAX as f64) as i32;
    let phys_y = (y as f64 * scale)
        .round()
        .clamp(i32::MIN as f64, i32::MAX as f64) as i32;
    let phys_w = ((width as f64) * scale).round().clamp(1.0, u32::MAX as f64) as u32;
    let phys_h = ((height as f64) * scale)
        .round()
        .clamp(1.0, u32::MAX as f64) as u32;
    (phys_x, phys_y, phys_w, phys_h)
}

/// Retrieve all connected monitors from the system.
pub fn get_monitors() -> Result<Vec<Monitor>, CaptureError> {
    Monitor::all().map_err(CaptureError::ListMonitorsFailed)
}

/// Retrieve friendly display information for all connected monitors.
pub fn get_monitor_infos() -> Result<Vec<MonitorInfo>, CaptureError> {
    let monitors = get_monitors()?;
    let mut infos = Vec::with_capacity(monitors.len());

    for (index, monitor) in monitors.iter().enumerate() {
        let name = monitor
            .name()
            .unwrap_or_else(|_| format!("Monitor #{index}"));
        let is_primary = monitor.is_primary().unwrap_or(false);
        let raw_x = monitor.x().unwrap_or(0);
        let raw_y = monitor.y().unwrap_or(0);
        let raw_width = monitor
            .width()
            .map_err(CaptureError::MonitorPropertyFailed)?;
        let raw_height = monitor
            .height()
            .map_err(CaptureError::MonitorPropertyFailed)?;
        let scale_factor = monitor.scale_factor().unwrap_or(1.0);
        let (x, y, width, height) = normalize_monitor_info_bounds(
            raw_x,
            raw_y,
            raw_width,
            raw_height,
            scale_factor,
            cfg!(target_os = "linux"),
        );

        infos.push(MonitorInfo {
            index,
            name,
            is_primary,
            x,
            y,
            width,
            height,
            scale_factor,
        });
    }

    Ok(infos)
}

/// Find the primary monitor index, falling back to index 0 if not explicitly designated.
pub fn find_primary_monitor_index(monitors: &[Monitor]) -> usize {
    for (idx, m) in monitors.iter().enumerate() {
        if m.is_primary().unwrap_or(false) {
            return idx;
        }
    }
    0
}

/// Capture a screenshot with complete display metrics, origin coordinates, and crop offsets.
pub fn capture_screen_with_details(
    monitor_index: Option<usize>,
    region: Option<&Region>,
    coords: CoordMode,
) -> Result<CapturedScreen, CaptureError> {
    let monitors = get_monitors()?;
    if monitors.is_empty() {
        return Err(CaptureError::NoMonitorsFound);
    }

    let origin_space = platform_screen_coord_space();
    let target_idx = match monitor_index {
        Some(idx) => {
            if idx >= monitors.len() {
                return Err(CaptureError::MonitorNotFound(idx, monitors.len()));
            }
            idx
        }
        None => {
            let mut matched_idx = None;
            if let Some(reg) = region {
                if reg.x < 0 || reg.y < 0 {
                    for (idx, m) in monitors.iter().enumerate() {
                        let scale = m.scale_factor().unwrap_or(1.0);
                        let raw_x = m.x().unwrap_or(0);
                        let raw_y = m.y().unwrap_or(0);
                        let origin = monitor_origin_in_screen_space(raw_x, raw_y, scale);
                        if origin.0 >= 0 && origin.1 >= 0 {
                            continue;
                        }
                        if let (Ok(raw_w), Ok(raw_h)) = (m.width(), m.height()) {
                            let (_, _, phys_w, phys_h) =
                                monitor_bounds_to_physical(raw_x, raw_y, raw_w, raw_h, scale);
                            if resolve_crop_region_with_origin(
                                reg,
                                coords,
                                scale,
                                origin,
                                origin_space,
                                phys_w,
                                phys_h,
                            )
                            .is_ok()
                            {
                                matched_idx = Some(idx);
                                break;
                            }
                        }
                    }
                }
            }
            matched_idx.unwrap_or_else(|| find_primary_monitor_index(&monitors))
        }
    };

    let target_monitor = &monitors[target_idx];
    let scale_factor = target_monitor.scale_factor().unwrap_or(1.0);
    let raw_mon_x = target_monitor.x().unwrap_or(0);
    let raw_mon_y = target_monitor.y().unwrap_or(0);
    let (mon_x, mon_y) = monitor_origin_in_screen_space(raw_mon_x, raw_mon_y, scale_factor);

    debug!(
        "Selected monitor #{}: name={:?}, primary={:?}, scale_factor={}, origin=({}, {})",
        target_idx,
        target_monitor.name(),
        target_monitor.is_primary(),
        scale_factor,
        mon_x,
        mon_y
    );

    // Fast pre-validation: validate crop region against physical monitor bounds before taking
    // full screenshot to avoid unnecessary GPU/desktop capture and 30-50MB frame allocation.
    let resolved_crop = if let Some(reg) = region {
        let raw_w = target_monitor
            .width()
            .map_err(CaptureError::MonitorPropertyFailed)?;
        let raw_h = target_monitor
            .height()
            .map_err(CaptureError::MonitorPropertyFailed)?;
        let (_, _, phys_w, phys_h) =
            monitor_bounds_to_physical(raw_mon_x, raw_mon_y, raw_w, raw_h, scale_factor);
        Some(resolve_crop_region_with_origin(
            reg,
            coords,
            scale_factor,
            (mon_x, mon_y),
            origin_space,
            phys_w,
            phys_h,
        )?)
    } else {
        None
    };

    let raw_image = target_monitor
        .capture_image()
        .map_err(CaptureError::CaptureFailed)?;

    let (image, crop_offset) = if let Some((x, y, w, h)) = resolved_crop {
        let actual_w = raw_image.width();
        let actual_h = raw_image.height();
        if x >= actual_w || y >= actual_h || w > actual_w - x || h > actual_h - y {
            return Err(CaptureError::RegionOutOfBounds {
                x: x as i32,
                y: y as i32,
                width: w,
                height: h,
                monitor_w: actual_w,
                monitor_h: actual_h,
            });
        }

        if x == 0 && y == 0 && w == actual_w && h == actual_h {
            (DynamicImage::ImageRgba8(raw_image), (0, 0))
        } else {
            debug!(
                "Cropping image to physical region: x={}, y={}, w={}, h={}",
                x, y, w, h
            );
            let cropped = image::imageops::crop_imm(&raw_image, x, y, w, h).to_image();
            (DynamicImage::ImageRgba8(cropped), (x, y))
        }
    } else {
        (DynamicImage::ImageRgba8(raw_image), (0, 0))
    };

    Ok(CapturedScreen {
        image,
        scale_factor,
        crop_offset,
        monitor_origin: (mon_x, mon_y),
        capture_method: CaptureMethod::DirectMonitor,
        warnings: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires graphical desktop session / physical monitor"]
    fn test_list_and_capture_primary() {
        let monitors = get_monitors().expect("Should query monitors");
        assert!(!monitors.is_empty());

        let infos = get_monitor_infos().expect("Should query monitor info");
        assert_eq!(infos.len(), monitors.len());

        let primary_img = capture_screen_with_details(None, None, CoordMode::Logical)
            .expect("Capture primary monitor should succeed")
            .image;
        assert!(primary_img.width() > 0);
        assert!(primary_img.height() > 0);
    }

    #[test]
    #[ignore = "requires graphical desktop session / physical monitor"]
    fn test_capture_screen_with_region() {
        let region = Region {
            x: 0,
            y: 0,
            width: 100,
            height: 100,
        };

        let captured = capture_screen_with_details(Some(0), Some(&region), CoordMode::Logical)
            .expect("Capture with region should succeed")
            .image;
        assert!(captured.width() >= 100);
        assert!(captured.height() >= 100);
    }

    #[test]
    fn test_capture_screen_invalid_monitor_index() {
        match capture_screen_with_details(Some(9999), None, CoordMode::Logical) {
            Err(CaptureError::MonitorNotFound(idx, _)) => assert_eq!(idx, 9999),
            Err(CaptureError::NoMonitorsFound) | Err(CaptureError::ListMonitorsFailed(_)) => {
                // In headless CI environments (e.g. GitHub Actions), no physical displays are connected.
            }
            Ok(_) => {
                panic!("Expected capture_screen_with_details to fail with invalid monitor index")
            }
            Err(other) => panic!("Expected MonitorNotFound or NoMonitorsFound, got: {other:?}"),
        }
    }

    #[test]
    fn test_normalize_monitor_info_bounds_linux_vs_windows() {
        // Linux: xcap divides RandR physical (1920, 0, 3840x2160) by 2.0 -> (960, 0, 1920x1080)
        assert_eq!(
            normalize_monitor_info_bounds(960, 0, 1920, 1080, 2.0, true),
            (1920, 0, 3840, 2160)
        );
        // Negative secondary display on Linux at 1.5x: logical (-1280, 0, 1280x720) -> physical (-1920, 0, 1920x1080)
        assert_eq!(
            normalize_monitor_info_bounds(-1280, 0, 1280, 720, 1.5, true),
            (-1920, 0, 1920, 1080)
        );
        // Windows / macOS: pass-through without rescaling
        assert_eq!(
            normalize_monitor_info_bounds(1920, 0, 3840, 2160, 2.0, false),
            (1920, 0, 3840, 2160)
        );
    }
}
