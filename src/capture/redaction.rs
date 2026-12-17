use log::{debug, warn};
use xcap::Window;

use crate::capture::types::CaptureError;
use crate::capture::window::{parse_window_id, platform_window_coord_space, WindowCoordSpace};
use crate::cli::{CoordMode, MaskEffect, MaskRegion, MaskWindow, Region};

/// Internal abstraction over `xcap::Window` so multi-window redaction logic can be unit-tested
/// headlessly without OS window handles.
trait RedactableWindow {
    fn win_id(&self) -> Result<u32, String>;
    fn win_title(&self) -> Result<String, String>;
    fn win_app_name(&self) -> Result<String, String>;
    fn win_is_minimized(&self) -> Result<bool, String>;
    fn win_x(&self) -> Result<i32, String>;
    fn win_y(&self) -> Result<i32, String>;
    fn win_width(&self) -> Result<u32, String>;
    fn win_height(&self) -> Result<u32, String>;
}

impl RedactableWindow for Window {
    fn win_id(&self) -> Result<u32, String> {
        self.id().map_err(|e| e.to_string())
    }

    fn win_title(&self) -> Result<String, String> {
        self.title().map_err(|e| e.to_string())
    }

    fn win_app_name(&self) -> Result<String, String> {
        self.app_name().map_err(|e| e.to_string())
    }

    fn win_is_minimized(&self) -> Result<bool, String> {
        self.is_minimized().map_err(|e| e.to_string())
    }

    fn win_x(&self) -> Result<i32, String> {
        self.x().map_err(|e| e.to_string())
    }

    fn win_y(&self) -> Result<i32, String> {
        self.y().map_err(|e| e.to_string())
    }

    fn win_width(&self) -> Result<u32, String> {
        self.width().map_err(|e| e.to_string())
    }

    fn win_height(&self) -> Result<u32, String> {
        self.height().map_err(|e| e.to_string())
    }
}

/// Check whether a window matches a mask query (by exact parsed numeric/hex ID if `parse_window_id`
/// succeeds, otherwise by case-insensitive substring match against window title or app name).
fn window_matches_mask_query<W: RedactableWindow>(
    win: &W,
    parsed_id: Option<u32>,
    query_lower: &str,
) -> bool {
    if let Some(target_id) = parsed_id {
        return win.win_id().ok() == Some(target_id);
    }

    if query_lower.is_empty() {
        return false;
    }

    if let Ok(title) = win.win_title() {
        if title.to_lowercase().contains(query_lower) {
            return true;
        }
    }

    if let Ok(app_name) = win.win_app_name() {
        if app_name.to_lowercase().contains(query_lower) {
            return true;
        }
    }

    false
}

/// Status of window privacy mask resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MaskResolutionStatus {
    Applied {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    },
    NotVisible {
        reason: String,
    },
    NotFound,
    Error(String),
}

/// Resolve a mask region from user coordinates (logical or physical) to physical canvas pixels.
/// Clamps to canvas dimensions. If the region is completely outside, returns None.
#[allow(dead_code)]
pub fn resolve_mask_region(
    region: &Region,
    coords: CoordMode,
    scale_factor: f32,
    canvas_w: u32,
    canvas_h: u32,
) -> Option<(u32, u32, u32, u32)> {
    let (phys_x, phys_y, phys_w, phys_h) = match coords {
        CoordMode::Physical => (
            region.x as f64,
            region.y as f64,
            region.width as f64,
            region.height as f64,
        ),
        CoordMode::Logical => {
            let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
                scale_factor as f64
            } else {
                1.0
            };
            (
                (region.x as f64 * scale).round(),
                (region.y as f64 * scale).round(),
                (region.width as f64 * scale).round(),
                (region.height as f64 * scale).round(),
            )
        }
    };

    let x0 = phys_x.clamp(0.0, canvas_w as f64) as u32;
    let y0 = phys_y.clamp(0.0, canvas_h as f64) as u32;
    let x1 = (phys_x + phys_w).clamp(0.0, canvas_w as f64) as u32;
    let y1 = (phys_y + phys_h).clamp(0.0, canvas_h as f64) as u32;

    if x0 < x1 && y0 < y1 {
        Some((x0, y0, x1 - x0, y1 - y0))
    } else {
        None
    }
}

/// Compute the intersection of a window's bounds with the target monitor's physical canvas.
/// Window coordinates from OS window servers (Win32 / macOS / Wayland) are in logical coordinates.
/// Scales window relative position and dimensions by `scale_factor` to match the physical canvas.
/// Returns (x, y, width, height) relative to the captured image canvas (after optional crop offset).
#[allow(dead_code, clippy::too_many_arguments)]
pub fn resolve_window_mask_bounds(
    win_x: i32,
    win_y: i32,
    win_w: u32,
    win_h: u32,
    mon_x: i32,
    mon_y: i32,
    scale_factor: f32,
    crop_offset_x: u32,
    crop_offset_y: u32,
    canvas_w: u32,
    canvas_h: u32,
) -> Option<(u32, u32, u32, u32)> {
    let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor as f64
    } else {
        1.0
    };
    let rel_x = ((win_x - mon_x) as f64 * scale).round() as i32 - crop_offset_x as i32;
    let rel_y = ((win_y - mon_y) as f64 * scale).round() as i32 - crop_offset_y as i32;
    let scaled_w = (win_w as f64 * scale).round() as u32;
    let scaled_h = (win_h as f64 * scale).round() as u32;

    let x0 = rel_x.clamp(0, canvas_w as i32) as u32;
    let y0 = rel_y.clamp(0, canvas_h as i32) as u32;
    let x1 = (rel_x + scaled_w as i32).clamp(0, canvas_w as i32) as u32;
    let y1 = (rel_y + scaled_h as i32).clamp(0, canvas_h as i32) as u32;

    if x0 < x1 && y0 < y1 {
        Some((x0, y0, x1 - x0, y1 - y0))
    } else {
        None
    }
}

/// Build concrete pixel redactions from manual mask regions and window masks.
/// When `allow_missing_window` is false (default fail-closed strategy), missing mask windows
/// or window enumeration errors will terminate capture to protect privacy.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn build_redactions(
    canvas_w: u32,
    canvas_h: u32,
    scale_factor: f32,
    crop_offset: (u32, u32),
    monitor_origin: Option<(i32, i32)>,
    coords: CoordMode,
    manual_masks: &[MaskRegion],
    window_masks: &[MaskWindow],
    windows: Option<&[Window]>,
    allow_missing_window: bool,
) -> Result<Vec<(u32, u32, u32, u32, MaskEffect)>, CaptureError> {
    build_redactions_generic(
        canvas_w,
        canvas_h,
        scale_factor,
        crop_offset,
        monitor_origin,
        coords,
        manual_masks,
        window_masks,
        windows,
        allow_missing_window,
    )
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn build_redactions_generic<W: RedactableWindow>(
    canvas_w: u32,
    canvas_h: u32,
    scale_factor: f32,
    crop_offset: (u32, u32),
    monitor_origin: Option<(i32, i32)>,
    coords: CoordMode,
    manual_masks: &[MaskRegion],
    window_masks: &[MaskWindow],
    windows: Option<&[W]>,
    allow_missing_window: bool,
) -> Result<Vec<(u32, u32, u32, u32, MaskEffect)>, CaptureError> {
    let mut redactions = Vec::new();

    // 1. Process manual mask regions
    for mm in manual_masks {
        let (phys_x, phys_y, phys_w, phys_h) = match coords {
            CoordMode::Physical => (
                mm.region.x as f64,
                mm.region.y as f64,
                mm.region.width as f64,
                mm.region.height as f64,
            ),
            CoordMode::Logical => {
                let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
                    scale_factor as f64
                } else {
                    1.0
                };
                (
                    (mm.region.x as f64 * scale).round(),
                    (mm.region.y as f64 * scale).round(),
                    (mm.region.width as f64 * scale).round(),
                    (mm.region.height as f64 * scale).round(),
                )
            }
        };

        let img_x = phys_x - crop_offset.0 as f64;
        let img_y = phys_y - crop_offset.1 as f64;

        let x0 = img_x.clamp(0.0, canvas_w as f64) as u32;
        let y0 = img_y.clamp(0.0, canvas_h as f64) as u32;
        let x1 = (img_x + phys_w).clamp(0.0, canvas_w as f64) as u32;
        let y1 = (img_y + phys_h).clamp(0.0, canvas_h as f64) as u32;

        if x0 < x1 && y0 < y1 {
            let w = x1 - x0;
            let h = y1 - y0;
            debug!(
                "Resolved manual mask: {:?} -> x={}, y={}, w={}, h={}, effect={:?}",
                mm.region, x0, y0, w, h, mm.effect
            );
            redactions.push((x0, y0, w, h, mm.effect));
        }
    }

    // 2. Process window masks (match ALL matching windows, never only the single top-scored one)
    if !window_masks.is_empty() {
        let (mon_x, mon_y) = match monitor_origin {
            Some(orig) => orig,
            None => {
                if !allow_missing_window {
                    return Err(CaptureError::MaskWindowNotFound(
                        window_masks[0].query.clone(),
                    ));
                } else {
                    debug!("Cannot resolve window masks: monitor origin is unknown");
                    return Ok(redactions);
                }
            }
        };

        let win_list = match windows {
            Some(list) => list,
            None => {
                if !allow_missing_window {
                    return Err(CaptureError::MaskWindowNotFound(
                        window_masks[0].query.clone(),
                    ));
                } else {
                    debug!("Window list is not available, skipping window masks");
                    return Ok(redactions);
                }
            }
        };

        let mask_scale = match platform_window_coord_space() {
            WindowCoordSpace::Physical => 1.0,
            WindowCoordSpace::Logical => scale_factor,
        };

        for wm in window_masks {
            let query_trimmed = wm.query.trim();
            let parsed_id = parse_window_id(query_trimmed);
            let query_lower = query_trimmed.to_lowercase();
            let mut matched_count = 0usize;

            for target_win in win_list {
                if !window_matches_mask_query(target_win, parsed_id, &query_lower) {
                    continue;
                }
                matched_count += 1;

                // Check minimization state
                match target_win.win_is_minimized() {
                    Ok(true) => {
                        warn!(
                            "Mask window target '{}' is confirmed minimized (not visible on screen)",
                            wm.query
                        );
                        continue;
                    }
                    Err(e) => {
                        if !allow_missing_window {
                            return Err(CaptureError::MaskWindowResolutionFailed {
                                query: wm.query.clone(),
                                reason: format!(
                                    "Failed to determine window minimization state: {e}"
                                ),
                            });
                        } else {
                            warn!(
                                "Failed to query minimization state for mask target '{}': {e}",
                                wm.query
                            );
                        }
                    }
                    Ok(false) => {}
                }

                let win_x = match target_win.win_x() {
                    Ok(x) => x,
                    Err(e) => {
                        if !allow_missing_window {
                            return Err(CaptureError::MaskWindowResolutionFailed {
                                query: wm.query.clone(),
                                reason: format!("Failed to query window X coordinate: {e}"),
                            });
                        } else {
                            warn!(
                                "Failed to query window X coordinate for '{}': {e}",
                                wm.query
                            );
                            continue;
                        }
                    }
                };

                let win_y = match target_win.win_y() {
                    Ok(y) => y,
                    Err(e) => {
                        if !allow_missing_window {
                            return Err(CaptureError::MaskWindowResolutionFailed {
                                query: wm.query.clone(),
                                reason: format!("Failed to query window Y coordinate: {e}"),
                            });
                        } else {
                            warn!(
                                "Failed to query window Y coordinate for '{}': {e}",
                                wm.query
                            );
                            continue;
                        }
                    }
                };

                let win_w = match target_win.win_width() {
                    Ok(w) => w,
                    Err(e) => {
                        if !allow_missing_window {
                            return Err(CaptureError::MaskWindowResolutionFailed {
                                query: wm.query.clone(),
                                reason: format!("Failed to query window width: {e}"),
                            });
                        } else {
                            warn!("Failed to query window width for '{}': {e}", wm.query);
                            continue;
                        }
                    }
                };

                let win_h = match target_win.win_height() {
                    Ok(h) => h,
                    Err(e) => {
                        if !allow_missing_window {
                            return Err(CaptureError::MaskWindowResolutionFailed {
                                query: wm.query.clone(),
                                reason: format!("Failed to query window height: {e}"),
                            });
                        } else {
                            warn!("Failed to query window height for '{}': {e}", wm.query);
                            continue;
                        }
                    }
                };

                if let Some((x, y, w, h)) = resolve_window_mask_bounds(
                    win_x,
                    win_y,
                    win_w,
                    win_h,
                    mon_x,
                    mon_y,
                    mask_scale,
                    crop_offset.0,
                    crop_offset.1,
                    canvas_w,
                    canvas_h,
                ) {
                    debug!(
                        "Resolved window mask '{}' [bounds {},{} {}x{}]: x={}, y={}, w={}, h={}, effect={:?}",
                        wm.query, win_x, win_y, win_w, win_h, x, y, w, h, wm.effect
                    );
                    redactions.push((x, y, w, h, wm.effect));
                } else {
                    warn!(
                        "Window mask target '{}' at ({},{}) {}x{} does not intersect captured screen area",
                        wm.query, win_x, win_y, win_w, win_h
                    );
                }
            }

            if matched_count == 0 {
                if !allow_missing_window {
                    return Err(CaptureError::MaskWindowNotFound(wm.query.clone()));
                } else {
                    warn!("Window mask target '{}' not found on desktop", wm.query);
                }
            }
        }
    }

    Ok(redactions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resolve_mask_region_dpi_150() {
        let region = Region {
            x: 100,
            y: 200,
            width: 300,
            height: 400,
        };

        // 150% DPI scale on 2560x1440 canvas
        let res = resolve_mask_region(&region, CoordMode::Logical, 1.5, 2560, 1440).unwrap();
        assert_eq!(res, (150, 300, 450, 600));

        // Physical mode: 1:1 without scaling
        let res_phys = resolve_mask_region(&region, CoordMode::Physical, 1.5, 2560, 1440).unwrap();
        assert_eq!(res_phys, (100, 200, 300, 400));
    }

    #[test]
    fn test_resolve_mask_region_clamping() {
        let out_region = Region {
            x: -50,
            y: -20,
            width: 100,
            height: 100,
        };
        // Clamped at (0, 0)
        let res = resolve_mask_region(&out_region, CoordMode::Physical, 1.0, 500, 500).unwrap();
        assert_eq!(res, (0, 0, 50, 80));

        // Completely outside -> returns None
        let far_out = Region {
            x: 600,
            y: 600,
            width: 100,
            height: 100,
        };
        assert!(resolve_mask_region(&far_out, CoordMode::Physical, 1.0, 500, 500).is_none());
    }

    #[test]
    fn test_resolve_window_mask_bounds() {
        // Monitor at (0, 0), resolution 2560x1440, no crop, scale 1.0
        let bounds =
            resolve_window_mask_bounds(100, 200, 800, 600, 0, 0, 1.0, 0, 0, 2560, 1440).unwrap();
        assert_eq!(bounds, (100, 200, 800, 600));

        // Monitor at (2560, 0), window at (2600, 100) -> relative to monitor is (40, 100), scale 1.0
        let bounds_m2 =
            resolve_window_mask_bounds(2600, 100, 500, 400, 2560, 0, 1.0, 0, 0, 1920, 1080)
                .unwrap();
        assert_eq!(bounds_m2, (40, 100, 500, 400));

        // Crop offset (50, 50) on 2560x1440, scale 1.0
        let bounds_crop =
            resolve_window_mask_bounds(100, 200, 800, 600, 0, 0, 1.0, 50, 50, 1000, 800).unwrap();
        assert_eq!(bounds_crop, (50, 150, 800, 600));

        // High-DPI scale (2.0x) on 4K canvas (3840x2160)
        // Window at logical (100, 200, 800, 600) -> physical (200, 400, 1600, 1200)
        let bounds_hidpi =
            resolve_window_mask_bounds(100, 200, 800, 600, 0, 0, 2.0, 0, 0, 3840, 2160).unwrap();
        assert_eq!(bounds_hidpi, (200, 400, 1600, 1200));

        // High-DPI scale (1.5x) with crop offset (50, 50) on 2560x1440 canvas
        // Window at logical (100, 200, 800, 600) -> scaled (150, 300, 1200, 900) - crop (50, 50) = (100, 250, 1200, 900)
        let bounds_hidpi_crop =
            resolve_window_mask_bounds(100, 200, 800, 600, 0, 0, 1.5, 50, 50, 2560, 1440).unwrap();
        assert_eq!(bounds_hidpi_crop, (100, 250, 1200, 900));

        // Window outside monitor
        let bounds_none =
            resolve_window_mask_bounds(3000, 2000, 500, 400, 0, 0, 1.0, 0, 0, 2560, 1440);
        assert!(bounds_none.is_none());
    }

    #[test]
    fn test_build_redactions_manual_and_window() {
        let manual = vec![MaskRegion {
            region: Region {
                x: 10,
                y: 20,
                width: 30,
                height: 40,
            },
            effect: MaskEffect::Transparent,
        }];
        let window_masks = Vec::new();

        let redactions = build_redactions(
            500,
            500,
            1.5,
            (0, 0),
            Some((0, 0)),
            CoordMode::Logical,
            &manual,
            &window_masks,
            None,
            false,
        )
        .unwrap();

        assert_eq!(redactions.len(), 1);
        assert_eq!(redactions[0], (15, 30, 45, 60, MaskEffect::Transparent));

        // Test fail-closed on missing mask windows
        let missing_mask = vec![MaskWindow {
            query: "NonExistentSensitiveWindow123".to_string(),
            effect: MaskEffect::Blackout,
        }];

        // Fail-closed mode (allow_missing_window = false) returns error
        let err_res = build_redactions(
            500,
            500,
            1.0,
            (0, 0),
            Some((0, 0)),
            CoordMode::Logical,
            &[],
            &missing_mask,
            Some(&[]),
            false,
        );
        assert!(matches!(err_res, Err(CaptureError::MaskWindowNotFound(_))));

        // Tolerant mode (allow_missing_window = true) skips missing window
        let ok_res = build_redactions(
            500,
            500,
            1.0,
            (0, 0),
            Some((0, 0)),
            CoordMode::Logical,
            &[],
            &missing_mask,
            Some(&[]),
            true,
        );
        assert!(ok_res.is_ok());
        assert_eq!(ok_res.unwrap().len(), 0);
    }

    #[test]
    fn test_mask_resolution_status_modeling() {
        let applied = MaskResolutionStatus::Applied {
            x: 10,
            y: 20,
            width: 100,
            height: 50,
        };
        let not_visible = MaskResolutionStatus::NotVisible {
            reason: "minimized".to_string(),
        };
        let not_found = MaskResolutionStatus::NotFound;
        let err = MaskResolutionStatus::Error("XCap failed".to_string());

        assert!(matches!(
            applied,
            MaskResolutionStatus::Applied { x: 10, .. }
        ));
        assert!(matches!(
            not_visible,
            MaskResolutionStatus::NotVisible { .. }
        ));
        assert_eq!(not_found, MaskResolutionStatus::NotFound);
        assert!(matches!(err, MaskResolutionStatus::Error(_)));
    }

    #[derive(Clone)]
    struct MockWindow {
        id: Result<u32, String>,
        title: Result<String, String>,
        app_name: Result<String, String>,
        minimized: Result<bool, String>,
        x: Result<i32, String>,
        y: Result<i32, String>,
        width: Result<u32, String>,
        height: Result<u32, String>,
    }

    impl MockWindow {
        fn visible(id: u32, title: &str, app_name: &str, x: i32, y: i32, w: u32, h: u32) -> Self {
            Self {
                id: Ok(id),
                title: Ok(title.to_string()),
                app_name: Ok(app_name.to_string()),
                minimized: Ok(false),
                x: Ok(x),
                y: Ok(y),
                width: Ok(w),
                height: Ok(h),
            }
        }
    }

    impl RedactableWindow for MockWindow {
        fn win_id(&self) -> Result<u32, String> {
            self.id.clone()
        }
        fn win_title(&self) -> Result<String, String> {
            self.title.clone()
        }
        fn win_app_name(&self) -> Result<String, String> {
            self.app_name.clone()
        }
        fn win_is_minimized(&self) -> Result<bool, String> {
            self.minimized.clone()
        }
        fn win_x(&self) -> Result<i32, String> {
            self.x.clone()
        }
        fn win_y(&self) -> Result<i32, String> {
            self.y.clone()
        }
        fn win_width(&self) -> Result<u32, String> {
            self.width.clone()
        }
        fn win_height(&self) -> Result<u32, String> {
            self.height.clone()
        }
    }

    #[test]
    fn test_build_redactions_masks_all_matching_windows() {
        let windows = vec![
            MockWindow::visible(
                101,
                "1Password - Vault A",
                "1Password.exe",
                10,
                20,
                300,
                200,
            ),
            MockWindow::visible(102, "Notes", "notepad.exe", 400, 20, 300, 200),
            MockWindow::visible(
                103,
                "1PASSWORD - Quick Access",
                "1Password.exe",
                800,
                100,
                250,
                180,
            ),
            MockWindow::visible(104, "Settings", "1password-helper", 1100, 50, 200, 150),
        ];
        let masks = vec![MaskWindow {
            query: "1Password".to_string(),
            effect: MaskEffect::Blackout,
        }];

        let redactions = build_redactions_generic(
            1920,
            1080,
            1.0,
            (0, 0),
            Some((0, 0)),
            CoordMode::Physical,
            &[],
            &masks,
            Some(&windows),
            false,
        )
        .expect("All matching windows should be redacted");

        assert_eq!(redactions.len(), 3);
        assert_eq!(redactions[0], (10, 20, 300, 200, MaskEffect::Blackout));
        assert_eq!(redactions[1], (800, 100, 250, 180, MaskEffect::Blackout));
        assert_eq!(redactions[2], (1100, 50, 200, 150, MaskEffect::Blackout));
    }

    #[test]
    fn test_build_redactions_matches_numeric_and_hex_window_id() {
        let windows = vec![
            MockWindow::visible(0x000B_0CAC, "Vault 1", "app", 50, 60, 200, 100),
            MockWindow::visible(0x000B_0CAD, "Vault 2", "app", 300, 60, 200, 100),
        ];
        let masks = vec![
            MaskWindow {
                query: "0x000B0CAC".to_string(),
                effect: MaskEffect::Blur,
            },
            MaskWindow {
                query: "724141".to_string(), // 0x000B0CAD in decimal
                effect: MaskEffect::Pixelate,
            },
        ];

        let redactions = build_redactions_generic(
            1920,
            1080,
            1.0,
            (0, 0),
            Some((0, 0)),
            CoordMode::Physical,
            &[],
            &masks,
            Some(&windows),
            false,
        )
        .expect("Hex and decimal IDs should match exact windows");

        assert_eq!(redactions.len(), 2);
        assert_eq!(redactions[0], (50, 60, 200, 100, MaskEffect::Blur));
        assert_eq!(redactions[1], (300, 60, 200, 100, MaskEffect::Pixelate));
    }

    #[test]
    fn test_build_redactions_skips_minimized_and_fails_closed_on_property_error() {
        let mut minimized = MockWindow::visible(201, "Secret Chat", "chat", 10, 10, 100, 100);
        minimized.minimized = Ok(true);
        let visible_sibling =
            MockWindow::visible(202, "Secret Chat - DM", "chat", 200, 10, 120, 80);

        let masks = vec![MaskWindow {
            query: "Secret Chat".to_string(),
            effect: MaskEffect::Blackout,
        }];

        // Minimized sibling skipped, visible sibling redacted
        let redactions = build_redactions_generic(
            1920,
            1080,
            1.0,
            (0, 0),
            Some((0, 0)),
            CoordMode::Physical,
            &[],
            &masks,
            Some(&[minimized.clone(), visible_sibling]),
            false,
        )
        .expect("Minimized sibling should be skipped while visible sibling is masked");
        assert_eq!(redactions, vec![(200, 10, 120, 80, MaskEffect::Blackout)]);

        // Only a minimized match -> no MaskWindowNotFound error (window confirmed not visible)
        let redactions_only_min = build_redactions_generic(
            1920,
            1080,
            1.0,
            (0, 0),
            Some((0, 0)),
            CoordMode::Physical,
            &[],
            &masks,
            Some(&[minimized]),
            false,
        )
        .expect("Confirmed minimized matching window should not trigger MaskWindowNotFound");
        assert!(redactions_only_min.is_empty());

        // Property error on a matched window fails closed when allow_missing_window = false
        let mut broken = MockWindow::visible(203, "Secret Chat", "chat", 0, 0, 100, 100);
        broken.width = Err("XCap width query failed".to_string());

        let err = build_redactions_generic(
            1920,
            1080,
            1.0,
            (0, 0),
            Some((0, 0)),
            CoordMode::Physical,
            &[],
            &masks,
            Some(&[broken.clone()]),
            false,
        );
        assert!(matches!(
            err,
            Err(CaptureError::MaskWindowResolutionFailed { .. })
        ));

        // Same error skipped when allow_missing_window = true
        let ok = build_redactions_generic(
            1920,
            1080,
            1.0,
            (0, 0),
            Some((0, 0)),
            CoordMode::Physical,
            &[],
            &masks,
            Some(&[broken]),
            true,
        )
        .expect("Tolerant mode should skip property error");
        assert!(ok.is_empty());
    }
}
