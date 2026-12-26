use log::{debug, warn};
use xcap::Window;

use crate::capture::types::CaptureError;
use crate::capture::window::parse_window_id;
use crate::cli::{CoordMode, MaskEffect, MaskRegion, MaskWindow};
use crate::coords::{platform_screen_coord_space, ScreenCoordSpace};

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
///
/// Returns `Err(reason)` if a required property query failed and no other property matched.
fn window_matches_mask_query<W: RedactableWindow>(
    win: &W,
    parsed_id: Option<u32>,
    query_lower: &str,
) -> Result<bool, String> {
    if let Some(target_id) = parsed_id {
        return match win.win_id() {
            Ok(id) => Ok(id == target_id),
            Err(e) => Err(format!("Failed to query window ID: {e}")),
        };
    }

    if query_lower.is_empty() {
        return Ok(false);
    }

    let mut first_err: Option<String> = None;

    match win.win_title() {
        Ok(title) => {
            if title.to_lowercase().contains(query_lower) {
                return Ok(true);
            }
        }
        Err(e) => {
            first_err = Some(format!("Failed to query window title: {e}"));
        }
    }

    match win.win_app_name() {
        Ok(app_name) => {
            if app_name.to_lowercase().contains(query_lower) {
                return Ok(true);
            }
        }
        Err(e) => {
            if first_err.is_none() {
                first_err = Some(format!("Failed to query window app_name: {e}"));
            }
        }
    }

    if let Some(err) = first_err {
        Err(err)
    } else {
        Ok(false)
    }
}

/// Compute the intersection of a window's bounds with the target monitor's physical canvas.
/// Scales window relative position and dimensions by `scale_factor` (`1.0` on physical spaces,
/// display scale on logical spaces) using overflow-safe `i64` arithmetic.
/// Returns (x, y, width, height) relative to the captured image canvas (after optional crop offset).
#[allow(clippy::too_many_arguments)]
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
    let delta_x = (win_x as i64) - (mon_x as i64);
    let delta_y = (win_y as i64) - (mon_y as i64);
    let rel_x = (delta_x as f64 * scale).round() as i64 - (crop_offset_x as i64);
    let rel_y = (delta_y as f64 * scale).round() as i64 - (crop_offset_y as i64);
    let scaled_w = (win_w as f64 * scale).round().max(0.0) as i64;
    let scaled_h = (win_h as f64 * scale).round().max(0.0) as i64;

    let cw = canvas_w as i64;
    let ch = canvas_h as i64;
    let x0 = rel_x.clamp(0, cw) as u32;
    let y0 = rel_y.clamp(0, ch) as u32;
    let x1 = rel_x.saturating_add(scaled_w).clamp(0, cw) as u32;
    let y1 = rel_y.saturating_add(scaled_h).clamp(0, ch) as u32;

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
                if !scale_factor.is_finite() || scale_factor <= 0.0 {
                    return Err(CaptureError::InvalidScaleFactor(scale_factor));
                }
                let scale = scale_factor as f64;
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
                    return Err(CaptureError::MaskWindowResolutionFailed {
                        query: window_masks[0].query.clone(),
                        reason: "Window list is unavailable for privacy redaction".to_string(),
                    });
                } else {
                    warn!("Window list is not available; skipping window privacy masks because allow_missing_mask is enabled");
                    return Ok(redactions);
                }
            }
        };

        let mask_scale = match platform_screen_coord_space() {
            ScreenCoordSpace::Physical => 1.0,
            ScreenCoordSpace::Logical => scale_factor,
        };

        let query_prop = |res: Result<i32, String>,
                          query: &str,
                          prop_label: &str|
         -> Result<Option<i32>, CaptureError> {
            match res {
                Ok(v) => Ok(Some(v)),
                Err(e) if !allow_missing_window => Err(CaptureError::MaskWindowResolutionFailed {
                    query: query.to_string(),
                    reason: format!("Failed to query window {prop_label}: {e}"),
                }),
                Err(e) => {
                    warn!("Failed to query window {prop_label} for '{query}': {e}");
                    Ok(None)
                }
            }
        };

        let query_dim = |res: Result<u32, String>,
                         query: &str,
                         prop_label: &str|
         -> Result<Option<u32>, CaptureError> {
            match res {
                Ok(v) => Ok(Some(v)),
                Err(e) if !allow_missing_window => Err(CaptureError::MaskWindowResolutionFailed {
                    query: query.to_string(),
                    reason: format!("Failed to query window {prop_label}: {e}"),
                }),
                Err(e) => {
                    warn!("Failed to query window {prop_label} for '{query}': {e}");
                    Ok(None)
                }
            }
        };

        for wm in window_masks {
            let query_trimmed = wm.query.trim();
            let parsed_id = parse_window_id(query_trimmed);
            let query_lower = query_trimmed.to_lowercase();
            let mut matched_count = 0usize;

            for target_win in win_list {
                match window_matches_mask_query(target_win, parsed_id, &query_lower) {
                    Ok(false) => continue,
                    Ok(true) => {}
                    Err(reason) => {
                        if !allow_missing_window {
                            return Err(CaptureError::MaskWindowResolutionFailed {
                                query: wm.query.clone(),
                                reason,
                            });
                        } else {
                            warn!(
                                "Skipping inaccessible window while matching mask '{}': {reason}",
                                wm.query
                            );
                            continue;
                        }
                    }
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

                let Some(win_x) = query_prop(target_win.win_x(), &wm.query, "X coordinate")? else {
                    continue;
                };
                let Some(win_y) = query_prop(target_win.win_y(), &wm.query, "Y coordinate")? else {
                    continue;
                };
                let Some(win_w) = query_dim(target_win.win_width(), &wm.query, "width")? else {
                    continue;
                };
                let Some(win_h) = query_dim(target_win.win_height(), &wm.query, "height")? else {
                    continue;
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
    use crate::cli::Region;

    #[test]
    fn test_resolve_mask_region_dpi_150() {
        let mask = [MaskRegion {
            region: Region {
                x: 100,
                y: 200,
                width: 300,
                height: 400,
            },
            effect: MaskEffect::Blackout,
        }];

        // 150% DPI scale on 2560x1440 canvas
        let res = build_redactions(
            2560,
            1440,
            1.5,
            (0, 0),
            Some((0, 0)),
            CoordMode::Logical,
            &mask,
            &[],
            Some(&[]),
            false,
        )
        .unwrap();
        assert_eq!(res, vec![(150, 300, 450, 600, MaskEffect::Blackout)]);

        // Physical mode: 1:1 without scaling
        let res_phys = build_redactions(
            2560,
            1440,
            1.5,
            (0, 0),
            Some((0, 0)),
            CoordMode::Physical,
            &mask,
            &[],
            Some(&[]),
            false,
        )
        .unwrap();
        assert_eq!(res_phys, vec![(100, 200, 300, 400, MaskEffect::Blackout)]);
    }

    #[test]
    fn test_resolve_mask_region_clamping() {
        let out_mask = [MaskRegion {
            region: Region {
                x: -50,
                y: -20,
                width: 100,
                height: 100,
            },
            effect: MaskEffect::Transparent,
        }];
        // Clamped at (0, 0)
        let res = build_redactions(
            500,
            500,
            1.0,
            (0, 0),
            Some((0, 0)),
            CoordMode::Physical,
            &out_mask,
            &[],
            Some(&[]),
            false,
        )
        .unwrap();
        assert_eq!(res, vec![(0, 0, 50, 80, MaskEffect::Transparent)]);

        // Completely outside -> produces empty redaction list
        let far_out = [MaskRegion {
            region: Region {
                x: 600,
                y: 600,
                width: 100,
                height: 100,
            },
            effect: MaskEffect::Transparent,
        }];
        let res_far = build_redactions(
            500,
            500,
            1.0,
            (0, 0),
            Some((0, 0)),
            CoordMode::Physical,
            &far_out,
            &[],
            Some(&[]),
            false,
        )
        .unwrap();
        assert!(res_far.is_empty());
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
