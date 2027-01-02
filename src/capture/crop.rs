use log::debug;

use crate::capture::types::CaptureError;
use crate::cli::{CoordMode, Region};
use crate::coords::ScreenCoordSpace;

/// Resolve crop region from user coordinates (logical or physical) to physical monitor pixels.
/// Employs overflow-safe arithmetic, scale validation, and bounds checking.
pub fn resolve_crop_region(
    region: &Region,
    coords: CoordMode,
    scale_factor: f32,
    monitor_width: u32,
    monitor_height: u32,
) -> Result<(u32, u32, u32, u32), CaptureError> {
    resolve_crop_region_with_origin(
        region,
        coords,
        scale_factor,
        (0, 0),
        ScreenCoordSpace::Physical,
        monitor_width,
        monitor_height,
    )
}

/// Resolve crop region relative to a canvas with an explicit desktop `canvas_origin`.
///
/// - Non-negative regions (`x >= 0 && y >= 0`) are resolved relative to the canvas top-left `(0, 0)`.
/// - Negative origins (`x < 0 || y < 0`) are accepted when the target canvas itself spans negative
///   virtual-desktop coordinates (e.g. a secondary monitor placed left/above the primary display, or
///   a multi-monitor panorama), translating from virtual-desktop coordinates into canvas-local
///   physical pixels and rejecting anything outside `[0, canvas_width) x [0, canvas_height)`.
pub fn resolve_crop_region_with_origin(
    region: &Region,
    coords: CoordMode,
    scale_factor: f32,
    canvas_origin: (i32, i32),
    origin_space: ScreenCoordSpace,
    canvas_width: u32,
    canvas_height: u32,
) -> Result<(u32, u32, u32, u32), CaptureError> {
    let scale = match coords {
        CoordMode::Physical => 1.0,
        CoordMode::Logical => {
            if !scale_factor.is_finite() || scale_factor <= 0.0 {
                return Err(CaptureError::InvalidScaleFactor(scale_factor));
            }
            scale_factor as f64
        }
    };

    let (phys_x, phys_y, phys_w, phys_h) = if region.x < 0 || region.y < 0 {
        if canvas_origin.0 >= 0 && canvas_origin.1 >= 0 {
            return Err(CaptureError::RegionOutOfBounds {
                x: region.x,
                y: region.y,
                width: region.width,
                height: region.height,
                monitor_w: canvas_width,
                monitor_h: canvas_height,
            });
        }

        let origin_scale = match origin_space {
            ScreenCoordSpace::Physical => 1.0,
            ScreenCoordSpace::Logical => {
                if !scale_factor.is_finite() || scale_factor <= 0.0 {
                    return Err(CaptureError::InvalidScaleFactor(scale_factor));
                }
                scale_factor as f64
            }
        };

        let phys_origin_x = (canvas_origin.0 as f64) * origin_scale;
        let phys_origin_y = (canvas_origin.1 as f64) * origin_scale;
        let phys_x_f = ((region.x as f64) * scale - phys_origin_x).round();
        let phys_y_f = ((region.y as f64) * scale - phys_origin_y).round();
        let phys_w_f = ((region.width as f64) * scale).round();
        let phys_h_f = ((region.height as f64) * scale).round();

        if phys_x_f < 0.0
            || phys_y_f < 0.0
            || phys_w_f <= 0.0
            || phys_h_f <= 0.0
            || phys_x_f > u32::MAX as f64
            || phys_y_f > u32::MAX as f64
            || phys_w_f > u32::MAX as f64
            || phys_h_f > u32::MAX as f64
        {
            return Err(CaptureError::RegionOutOfBounds {
                x: region.x,
                y: region.y,
                width: region.width,
                height: region.height,
                monitor_w: canvas_width,
                monitor_h: canvas_height,
            });
        }

        (
            phys_x_f as u32,
            phys_y_f as u32,
            phys_w_f as u32,
            phys_h_f as u32,
        )
    } else {
        match coords {
            CoordMode::Physical => (
                region.x as u32,
                region.y as u32,
                region.width,
                region.height,
            ),
            CoordMode::Logical => {
                let phys_x_f = (region.x as f64 * scale).round();
                let phys_y_f = (region.y as f64 * scale).round();
                let phys_w_f = (region.width as f64 * scale).round();
                let phys_h_f = (region.height as f64 * scale).round();

                if phys_x_f < 0.0
                    || phys_y_f < 0.0
                    || phys_w_f <= 0.0
                    || phys_h_f <= 0.0
                    || phys_x_f > u32::MAX as f64
                    || phys_y_f > u32::MAX as f64
                    || phys_w_f > u32::MAX as f64
                    || phys_h_f > u32::MAX as f64
                {
                    return Err(CaptureError::RegionOutOfBounds {
                        x: phys_x_f.clamp(i32::MIN as f64, i32::MAX as f64) as i32,
                        y: phys_y_f.clamp(i32::MIN as f64, i32::MAX as f64) as i32,
                        width: phys_w_f.clamp(0.0, u32::MAX as f64) as u32,
                        height: phys_h_f.clamp(0.0, u32::MAX as f64) as u32,
                        monitor_w: canvas_width,
                        monitor_h: canvas_height,
                    });
                }

                (
                    phys_x_f as u32,
                    phys_y_f as u32,
                    phys_w_f as u32,
                    phys_h_f as u32,
                )
            }
        }
    };

    debug!(
        "Resolved crop region: coords={:?}, input={:?}, origin={:?}, scale={} -> physical(x={}, y={}, w={}, h={}) on display({}x{})",
        coords, region, canvas_origin, scale_factor, phys_x, phys_y, phys_w, phys_h, canvas_width, canvas_height
    );

    // Overflow-safe bounds check:
    // 1. Starting coordinate must be within canvas dimensions.
    // 2. Width/Height must not exceed the remaining room from the start coordinate.
    // 3. Width/Height must be greater than zero.
    let is_valid = phys_x < canvas_width
        && phys_y < canvas_height
        && phys_w <= canvas_width - phys_x
        && phys_h <= canvas_height - phys_y
        && phys_w > 0
        && phys_h > 0;

    if !is_valid {
        return Err(CaptureError::RegionOutOfBounds {
            x: if region.x < 0 || region.y < 0 {
                region.x
            } else {
                phys_x.min(i32::MAX as u32) as i32
            },
            y: if region.x < 0 || region.y < 0 {
                region.y
            } else {
                phys_y.min(i32::MAX as u32) as i32
            },
            width: if region.x < 0 || region.y < 0 {
                region.width
            } else {
                phys_w
            },
            height: if region.x < 0 || region.y < 0 {
                region.height
            } else {
                phys_h
            },
            monitor_w: canvas_width,
            monitor_h: canvas_height,
        });
    }

    Ok((phys_x, phys_y, phys_w, phys_h))
}

/// Calculate crop rectangle centered around a target point (e.g. cursor position) with boundary clamping.
///
/// Given center coordinate `(center_x, center_y)` and `radius`, calculates a bounding box of
/// `(2 * radius) x (2 * radius)` centered at `(center_x, center_y)` clamped to `(canvas_w, canvas_h)`.
pub fn calculate_around_cursor_crop(
    center_x: i32,
    center_y: i32,
    radius: u32,
    canvas_width: u32,
    canvas_height: u32,
) -> Result<(u32, u32, u32, u32), CaptureError> {
    if canvas_width == 0 || canvas_height == 0 || radius == 0 {
        return Err(CaptureError::RegionOutOfBounds {
            x: center_x,
            y: center_y,
            width: radius.saturating_mul(2),
            height: radius.saturating_mul(2),
            monitor_w: canvas_width,
            monitor_h: canvas_height,
        });
    }

    let r = radius as i64;
    let cw = canvas_width as i64;
    let ch = canvas_height as i64;
    let target_w = (r.saturating_mul(2)).min(cw);
    let target_h = (r.saturating_mul(2)).min(ch);

    let max_x0 = (cw - target_w).max(0);
    let max_y0 = (ch - target_h).max(0);
    let x0 = ((center_x as i64) - r).clamp(0, max_x0) as u32;
    let y0 = ((center_y as i64) - r).clamp(0, max_y0) as u32;

    Ok((x0, y0, target_w as u32, target_h as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resolve_crop_region_dpi_matrix() {
        let region = Region {
            x: 100,
            y: 100,
            width: 200,
            height: 200,
        };

        // 1.0x Scale (standard 1080p display)
        let (x1, y1, w1, h1) =
            resolve_crop_region(&region, CoordMode::Logical, 1.0, 1920, 1080).unwrap();
        assert_eq!((x1, y1, w1, h1), (100, 100, 200, 200));

        // 1.25x Scale (125% DPI)
        let (x125, y125, w125, h125) =
            resolve_crop_region(&region, CoordMode::Logical, 1.25, 1920, 1080).unwrap();
        assert_eq!((x125, y125, w125, h125), (125, 125, 250, 250));

        // 1.5x Scale (150% DPI, e.g. 1440p)
        let (x15, y15, w15, h15) =
            resolve_crop_region(&region, CoordMode::Logical, 1.5, 2560, 1440).unwrap();
        assert_eq!((x15, y15, w15, h15), (150, 150, 300, 300));

        // 2.0x Scale (200% Retina / 4K UHD)
        let (x2, y2, w2, h2) =
            resolve_crop_region(&region, CoordMode::Logical, 2.0, 3840, 2160).unwrap();
        assert_eq!((x2, y2, w2, h2), (200, 200, 400, 400));
    }

    #[test]
    fn test_resolve_crop_region_physical_mode() {
        let region = Region {
            x: 50,
            y: 60,
            width: 800,
            height: 600,
        };

        // In physical mode, scale_factor is ignored and coordinates map 1:1 to pixels
        let (x, y, w, h) =
            resolve_crop_region(&region, CoordMode::Physical, 2.5, 1920, 1080).unwrap();
        assert_eq!((x, y, w, h), (50, 60, 800, 600));

        // Edge boundary in physical mode
        let edge = Region {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let (ex, ey, ew, eh) =
            resolve_crop_region(&edge, CoordMode::Physical, 1.0, 1920, 1080).unwrap();
        assert_eq!((ex, ey, ew, eh), (0, 0, 1920, 1080));

        // 1 pixel out of bounds in physical mode
        let out_edge = Region {
            x: 0,
            y: 0,
            width: 1921,
            height: 1080,
        };
        assert!(resolve_crop_region(&out_edge, CoordMode::Physical, 1.0, 1920, 1080).is_err());
    }

    #[test]
    fn test_resolve_crop_region_logical_edge_and_error_cases() {
        let region = Region {
            x: 100,
            y: 100,
            width: 200,
            height: 200,
        };

        // Scale 1.5x on 1920x1080 display
        let (x, y, w, h) =
            resolve_crop_region(&region, CoordMode::Logical, 1.5, 1920, 1080).unwrap();
        assert_eq!((x, y, w, h), (150, 150, 300, 300));

        // Edge-aligned boundary: exactly fits monitor (100 + 1820 = 1920, 100 + 980 = 1080)
        let edge_region = Region {
            x: 100,
            y: 100,
            width: 1820,
            height: 980,
        };
        let (ex, ey, ew, eh) =
            resolve_crop_region(&edge_region, CoordMode::Logical, 1.0, 1920, 1080).unwrap();
        assert_eq!((ex, ey, ew, eh), (100, 100, 1820, 980));

        // 1 pixel out of bounds
        let out_by_one = Region {
            x: 100,
            y: 100,
            width: 1821,
            height: 980,
        };
        assert!(resolve_crop_region(&out_by_one, CoordMode::Logical, 1.0, 1920, 1080).is_err());

        // Arithmetic overflow safety with u32::MAX width
        let overflow_region = Region {
            x: 10,
            y: 10,
            width: u32::MAX,
            height: 100,
        };
        assert!(
            resolve_crop_region(&overflow_region, CoordMode::Logical, 1.0, 1920, 1080).is_err()
        );

        // Negative coordinates preserve accurate x/y in error
        let neg_region = Region {
            x: -25,
            y: -10,
            width: 100,
            height: 100,
        };
        match resolve_crop_region(&neg_region, CoordMode::Logical, 1.0, 1920, 1080).unwrap_err() {
            CaptureError::RegionOutOfBounds { x, y, .. } => {
                assert_eq!(x, -25);
                assert_eq!(y, -10);
            }
            other => panic!("Expected RegionOutOfBounds, got: {other:?}"),
        }

        // Invalid scale factors (zero, negative, NaN, infinite)
        for bad_scale in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            assert!(
                resolve_crop_region(&region, CoordMode::Logical, bad_scale, 1920, 1080).is_err()
            );
        }
    }

    #[test]
    fn test_calculate_around_cursor_crop() {
        // Centered cursor
        let (x, y, w, h) = calculate_around_cursor_crop(500, 400, 100, 1920, 1080).unwrap();
        assert_eq!((x, y, w, h), (400, 300, 200, 200));

        // Top-left boundary clamp: cursor at (30, 40), radius 100
        let (x_tl, y_tl, w_tl, h_tl) =
            calculate_around_cursor_crop(30, 40, 100, 1920, 1080).unwrap();
        assert_eq!((x_tl, y_tl, w_tl, h_tl), (0, 0, 200, 200));

        // Bottom-right boundary clamp: cursor at (1910, 1070), radius 100
        let (x_br, y_br, w_br, h_br) =
            calculate_around_cursor_crop(1910, 1070, 100, 1920, 1080).unwrap();
        assert_eq!((x_br, y_br, w_br, h_br), (1720, 880, 200, 200));

        // Canvas smaller than 2*radius: canvas 150x120, radius 100 -> target box clamped to 150x120
        let (x_s, y_s, w_s, h_s) = calculate_around_cursor_crop(70, 60, 100, 150, 120).unwrap();
        assert_eq!((x_s, y_s, w_s, h_s), (0, 0, 150, 120));
    }

    #[test]
    fn test_resolve_crop_region_with_negative_origin_canvas() {
        // Secondary display / panorama starting at (-1920, 0) in physical desktop coordinates.
        let neg_phys = Region {
            x: -500,
            y: 100,
            width: 400,
            height: 300,
        };
        let resolved = resolve_crop_region_with_origin(
            &neg_phys,
            CoordMode::Physical,
            1.0,
            (-1920, 0),
            ScreenCoordSpace::Physical,
            3840,
            1080,
        )
        .unwrap();
        assert_eq!(resolved, (1420, 100, 400, 300));

        // Logical coordinates on a 1.5x monitor whose physical origin is (-1920, -1080).
        let neg_logical = Region {
            x: -1000,
            y: -600,
            width: 200,
            height: 100,
        };
        let resolved_logical = resolve_crop_region_with_origin(
            &neg_logical,
            CoordMode::Logical,
            1.5,
            (-1920, -1080),
            ScreenCoordSpace::Physical,
            1920,
            1080,
        )
        .unwrap();
        // (-1000 * 1.5) - (-1920) = 420, (-600 * 1.5) - (-1080) = 180
        assert_eq!(resolved_logical, (420, 180, 300, 150));

        // Out-of-bounds negative region (left of canvas origin) must still be rejected.
        let too_left = Region {
            x: -2000,
            y: 0,
            width: 100,
            height: 100,
        };
        assert!(resolve_crop_region_with_origin(
            &too_left,
            CoordMode::Physical,
            1.0,
            (-1920, 0),
            ScreenCoordSpace::Physical,
            1920,
            1080,
        )
        .is_err());

        // Non-negative canvas origin (0, 0) must still reject negative regions.
        assert!(resolve_crop_region_with_origin(
            &neg_phys,
            CoordMode::Physical,
            1.0,
            (0, 0),
            ScreenCoordSpace::Physical,
            1920,
            1080,
        )
        .is_err());
    }
}
