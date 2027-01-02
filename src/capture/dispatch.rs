use std::time::{Duration, Instant};

use image::DynamicImage;

use crate::capture::types::{CaptureError, CaptureMethod, CapturedScreen, CapturedWindow};
use crate::capture::{
    capture_active_window_with_opts, capture_all_monitors_with_details,
    capture_screen_with_details, capture_window_by_selector, WindowCaptureOptions, WindowSelector,
};
use crate::cli::{CoordMode, Region};

/// Unified capture target specification for CLI, MCP tools, and recordings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureTarget {
    AllMonitors,
    ActiveWindow {
        options: WindowCaptureOptions,
    },
    Window {
        selector: WindowSelector,
        options: WindowCaptureOptions,
    },
    Monitor {
        index: Option<usize>,
    },
}

/// Unified raw capture result returning image and spatial calibration metrics.
#[derive(Debug, Clone)]
pub struct UnifiedCaptured {
    pub image: DynamicImage,
    pub scale_factor: f32,
    pub crop_offset: (u32, u32),
    pub origin: (i32, i32),
    pub capture_method: CaptureMethod,
    pub warnings: Vec<String>,
    /// Platform window ID / HWND when capturing a specific window, or `None` for monitor/panorama captures.
    pub window_id: Option<u32>,
    /// Privacy redaction rectangles already applied to `image` during a wait loop, if any.
    /// When `Some`, downstream pipeline stages skip re-redacting pixels while retaining these
    /// rectangles for UIA accessibility filtering.
    pub pre_applied_redactions: Option<Vec<crate::pipeline::RedactionRect>>,
}

impl From<CapturedScreen> for UnifiedCaptured {
    fn from(c: CapturedScreen) -> Self {
        Self {
            image: c.image,
            scale_factor: c.scale_factor,
            crop_offset: c.crop_offset,
            origin: c.monitor_origin,
            capture_method: c.capture_method,
            warnings: c.warnings,
            window_id: None,
            pre_applied_redactions: None,
        }
    }
}

impl From<CapturedWindow> for UnifiedCaptured {
    fn from(c: CapturedWindow) -> Self {
        Self {
            image: c.image,
            scale_factor: c.scale_factor,
            crop_offset: c.crop_offset,
            origin: c.window_origin,
            capture_method: c.capture_method,
            warnings: c.warnings,
            window_id: (c.window_id != 0).then_some(c.window_id),
            pre_applied_redactions: None,
        }
    }
}

/// Dispatch capture across all monitors, specific window, or single monitor.
pub fn capture_unified(
    target: CaptureTarget,
    region: Option<&Region>,
    coords: CoordMode,
) -> Result<UnifiedCaptured, CaptureError> {
    match target {
        CaptureTarget::AllMonitors => {
            capture_all_monitors_with_details(region, coords).map(Into::into)
        }
        CaptureTarget::ActiveWindow { mut options } => {
            options.coords = coords;
            capture_active_window_with_opts(region, options).map(Into::into)
        }
        CaptureTarget::Window {
            selector,
            mut options,
        } => {
            options.coords = coords;
            capture_window_by_selector(&selector, region, options).map(Into::into)
        }
        CaptureTarget::Monitor { index } => {
            capture_screen_with_details(index, region, coords).map(Into::into)
        }
    }
}

/// Wait until a target window matching `selector` appears and can be captured with explicit options.
pub fn wait_for_window_selector_capture(
    selector: &WindowSelector,
    region: Option<&Region>,
    options: WindowCaptureOptions,
    timeout: Duration,
    interval: Duration,
) -> Result<UnifiedCaptured, CaptureError> {
    crate::capture::window::wait_for_window_by_selector(
        selector, region, options, timeout, interval,
    )
    .map(Into::into)
}

fn wait_for_visual_condition<E>(
    capture_fn: &mut dyn FnMut() -> Result<UnifiedCaptured, E>,
    diff_threshold: u8,
    stable_duration: Option<Duration>,
    timeout: Duration,
    interval: Duration,
) -> Result<(UnifiedCaptured, bool), E> {
    let mut anchor = capture_fn()?;
    let mut latest = anchor.clone();
    let start_time = Instant::now();
    let poll_interval = interval.max(Duration::from_millis(10));
    let mut last_change_time = Instant::now();

    loop {
        let remaining = timeout.saturating_sub(start_time.elapsed());
        if remaining.is_zero() {
            break;
        }
        std::thread::sleep(poll_interval.min(remaining));

        let next_captured = capture_fn()?;
        let diff = crate::transform::calculate_image_diff(
            &next_captured.image,
            &anchor.image,
            diff_threshold,
        );
        let significant_change =
            diff.changed && (diff.changed_pixels >= 50 || diff.changed_percent >= 0.05);

        match stable_duration {
            None => {
                if significant_change {
                    return Ok((next_captured, true));
                }
                // Keep `anchor` fixed so gradual fades/animations accumulate delta over time.
                latest = next_captured;
            }
            Some(required_stable) => {
                if significant_change {
                    last_change_time = Instant::now();
                    anchor = next_captured.clone();
                } else if last_change_time.elapsed() >= required_stable {
                    return Ok((next_captured, true));
                }
                latest = next_captured;
            }
        }
    }

    Ok((latest, false))
}

/// Wait for a visual change between successive capture frames or until timeout.
///
/// Returns the latest captured frame and whether a significant visual change was detected.
pub fn wait_for_visual_change<F, E>(
    mut capture_fn: F,
    diff_threshold: u8,
    timeout: Duration,
    interval: Duration,
) -> Result<(UnifiedCaptured, bool), E>
where
    F: FnMut() -> Result<UnifiedCaptured, E>,
{
    wait_for_visual_condition(&mut capture_fn, diff_threshold, None, timeout, interval)
}

/// Wait until successive capture frames remain visually stable (no significant changes)
/// for at least `stable_duration`, or until `timeout` expires.
///
/// Returns the latest captured frame and whether stability was successfully achieved.
pub fn wait_for_visual_stability<F, E>(
    mut capture_fn: F,
    diff_threshold: u8,
    stable_duration: Duration,
    timeout: Duration,
    interval: Duration,
) -> Result<(UnifiedCaptured, bool), E>
where
    F: FnMut() -> Result<UnifiedCaptured, E>,
{
    wait_for_visual_condition(
        &mut capture_fn,
        diff_threshold,
        Some(stable_duration),
        timeout,
        interval,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::RgbaImage;

    #[test]
    fn test_wait_for_visual_change_detects_diff() {
        let mut count = 0;
        let capture_mock = || {
            count += 1;
            let img = if count == 1 {
                DynamicImage::ImageRgba8(RgbaImage::new(100, 100))
            } else {
                let mut rgba = RgbaImage::new(100, 100);
                for y in 0..10 {
                    for x in 0..10 {
                        rgba.put_pixel(x, y, image::Rgba([255, 0, 0, 255]));
                    }
                }
                DynamicImage::ImageRgba8(rgba)
            };
            Ok::<_, String>(UnifiedCaptured {
                image: img,
                scale_factor: 1.0,
                crop_offset: (0, 0),
                origin: (0, 0),
                capture_method: CaptureMethod::DirectMonitor,
                warnings: Vec::new(),
                window_id: None,
                pre_applied_redactions: None,
            })
        };

        let (_captured, changed) = wait_for_visual_change(
            capture_mock,
            16,
            Duration::from_millis(500),
            Duration::from_millis(10),
        )
        .unwrap();

        assert!(changed);
        assert_eq!(count, 2);
    }

    #[test]
    fn test_wait_for_visual_change_timeout_unchanged() {
        let capture_mock = || {
            Ok::<_, String>(UnifiedCaptured {
                image: DynamicImage::ImageRgba8(RgbaImage::new(50, 50)),
                scale_factor: 1.0,
                crop_offset: (0, 0),
                origin: (0, 0),
                capture_method: CaptureMethod::DirectMonitor,
                warnings: Vec::new(),
                window_id: None,
                pre_applied_redactions: None,
            })
        };

        let (_captured, changed) = wait_for_visual_change(
            capture_mock,
            16,
            Duration::from_millis(50),
            Duration::from_millis(10),
        )
        .unwrap();

        assert!(!changed);
    }

    #[test]
    fn test_wait_for_visual_stability_achieved() {
        let capture_mock = || {
            Ok::<_, String>(UnifiedCaptured {
                image: DynamicImage::ImageRgba8(RgbaImage::new(40, 40)),
                scale_factor: 1.0,
                crop_offset: (0, 0),
                origin: (0, 0),
                capture_method: CaptureMethod::DirectMonitor,
                warnings: Vec::new(),
                window_id: None,
                pre_applied_redactions: None,
            })
        };

        let (_captured, stable) = wait_for_visual_stability(
            capture_mock,
            16,
            Duration::from_millis(30),
            Duration::from_millis(200),
            Duration::from_millis(10),
        )
        .unwrap();

        assert!(stable);
    }

    #[test]
    fn test_wait_for_visual_stability_timeout_on_constant_change() {
        let mut frame_id = 0;
        let capture_mock = move || {
            frame_id += 1;
            let mut rgba = RgbaImage::new(40, 40);
            // Constantly change pixels every frame with high delta (0 vs 255)
            let color = if frame_id % 2 == 0 { 255 } else { 0 };
            for y in 0..10 {
                for x in 0..10 {
                    rgba.put_pixel(x, y, image::Rgba([color, color, color, 255]));
                }
            }
            Ok::<_, String>(UnifiedCaptured {
                image: DynamicImage::ImageRgba8(rgba),
                scale_factor: 1.0,
                crop_offset: (0, 0),
                origin: (0, 0),
                capture_method: CaptureMethod::DirectMonitor,
                warnings: Vec::new(),
                window_id: None,
                pre_applied_redactions: None,
            })
        };

        let (_captured, stable) = wait_for_visual_stability(
            capture_mock,
            10,
            Duration::from_millis(50),
            Duration::from_millis(70),
            Duration::from_millis(10),
        )
        .unwrap();

        assert!(!stable);
    }
}
