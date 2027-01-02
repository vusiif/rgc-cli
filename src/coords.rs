#![forbid(unsafe_code)]

//! Unified coordinate transformation and bidirectional mapping across Screen, Canvas, and Image spaces.
//!
//! Provides deterministic coordinate conversions across:
//! - **ScreenSpace**: OS desktop virtual / monitor physical and logical coordinates.
//! - **CanvasSpace**: Unscaled captured raw pixels (accounts for monitor/window origin and region crop).
//! - **ImageSpace**: Final exported image pixels (accounts for downscaling/maxDimension and diff cropping).

use serde::{Deserialize, Serialize};

/// Coordinate unit space reported by OS desktop/screen APIs (window origin, cursor position,
/// monitor bounds, and accessibility bounding rectangles).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScreenCoordSpace {
    /// OS desktop coordinates are already in physical pixels (e.g. Windows PerMonitorV2, Linux/X11).
    Physical,
    /// OS desktop coordinates are in logical points that scale by `screen_scale_factor` into
    /// physical canvas pixels (e.g. macOS Retina).
    Logical,
}

/// Returns the native OS desktop coordinate unit space for the current target platform.
pub const fn platform_screen_coord_space() -> ScreenCoordSpace {
    #[cfg(target_os = "macos")]
    {
        ScreenCoordSpace::Logical
    }
    #[cfg(not(target_os = "macos"))]
    {
        ScreenCoordSpace::Physical
    }
}

/// Detailed metadata describing the coordinate spaces and transformations applied to an image.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoordinateSpaceInfo {
    /// Screen desktop origin (X, Y) in OS pixels (e.g. monitor or window top-left).
    pub screen_origin: (i32, i32),
    /// Display DPI scale factor (e.g. 1.0, 1.25, 1.5, 2.0).
    pub screen_scale_factor: f32,
    /// Coordinate unit space reported by OS desktop APIs (`"physical"` on Windows/Linux, `"logical"` on macOS).
    #[serde(default = "platform_screen_coord_space")]
    pub screen_coord_space: ScreenCoordSpace,
    /// Physical crop offset applied during capture (X, Y) on the screen canvas.
    pub initial_crop_offset: (u32, u32),
    /// Downscale factor applied to image along the X axis (e.g. 0.5 for half resolution).
    pub image_scale: f64,
    /// Vertical downscale factor when aspect-ratio rounding yields a distinct Y scale (`output_h / canvas_h`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_scale_y: Option<f64>,
    /// Additional crop offset applied after diff detection in scaled image coordinates.
    pub diff_crop_offset: (u32, u32),
    /// Dimensions of raw captured canvas (width, height).
    pub canvas_width: u32,
    pub canvas_height: u32,
    /// Dimensions of final output image (width, height).
    pub output_width: u32,
    pub output_height: u32,
}

impl CoordinateSpaceInfo {
    /// Convert serialized coordinate metadata back into an active `CoordinateTransform`.
    pub fn to_transform(&self) -> CoordinateTransform {
        let tf = CoordinateTransform::new(
            self.screen_origin,
            self.screen_scale_factor,
            self.initial_crop_offset,
            self.image_scale,
            self.diff_crop_offset,
            (self.canvas_width, self.canvas_height),
            (self.output_width, self.output_height),
        )
        .with_screen_coord_space(self.screen_coord_space);
        match self.image_scale_y {
            Some(sy) => tf.with_image_scale_y(sy),
            None => tf,
        }
    }
}

/// Bidirectional coordinate transformer tracking coordinate transformations across the pipeline.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CoordinateTransform {
    pub screen_origin: (i32, i32),
    pub screen_scale_factor: f32,
    pub screen_coord_space: ScreenCoordSpace,
    pub crop_offset: (u32, u32),
    pub image_scale: f64,
    pub image_scale_y: f64,
    pub diff_crop_offset: (u32, u32),
    pub canvas_size: (u32, u32),
    pub output_size: (u32, u32),
}

impl CoordinateTransform {
    /// Create a new CoordinateTransform instance with parameter normalization.
    ///
    /// Defaults `screen_coord_space` to [`platform_screen_coord_space()`] while preserving
    /// `screen_scale_factor` metadata.
    pub fn new(
        screen_origin: (i32, i32),
        screen_scale_factor: f32,
        crop_offset: (u32, u32),
        image_scale: f64,
        diff_crop_offset: (u32, u32),
        canvas_size: (u32, u32),
        output_size: (u32, u32),
    ) -> Self {
        let normalized_scale = if image_scale.is_finite() && image_scale > 0.0 {
            image_scale
        } else {
            1.0
        };
        Self {
            screen_origin,
            screen_scale_factor: if screen_scale_factor.is_finite() && screen_scale_factor > 0.0 {
                screen_scale_factor
            } else {
                1.0
            },
            screen_coord_space: platform_screen_coord_space(),
            crop_offset,
            image_scale: normalized_scale,
            image_scale_y: normalized_scale,
            diff_crop_offset,
            canvas_size,
            output_size,
        }
    }

    /// Override the vertical image scale factor when aspect-ratio rounding makes
    /// `scaled_height / canvas_height` differ slightly from `scaled_width / canvas_width`.
    pub fn with_image_scale_y(mut self, image_scale_y: f64) -> Self {
        if image_scale_y.is_finite() && image_scale_y > 0.0 {
            self.image_scale_y = image_scale_y;
        }
        self
    }

    /// Override the OS screen coordinate space (`Physical` vs `Logical`) on this transform.
    pub fn with_screen_coord_space(mut self, space: ScreenCoordSpace) -> Self {
        self.screen_coord_space = space;
        self
    }

    /// Effective scale factor from OS screen desktop units to physical canvas pixels.
    ///
    /// Returns `1.0` when OS APIs already report physical screen pixels (`ScreenCoordSpace::Physical`),
    /// and `self.screen_scale_factor as f64` when OS APIs report logical points (`ScreenCoordSpace::Logical`).
    pub fn screen_coord_scale(&self) -> f64 {
        match self.screen_coord_space {
            ScreenCoordSpace::Physical => 1.0,
            ScreenCoordSpace::Logical => {
                if self.screen_scale_factor.is_finite() && self.screen_scale_factor > 0.0 {
                    self.screen_scale_factor as f64
                } else {
                    1.0
                }
            }
        }
    }

    /// Construct an identity coordinate transform for a canvas/output of given dimensions.
    pub fn identity(size: (u32, u32)) -> Self {
        Self::new((0, 0), 1.0, (0, 0), 1.0, (0, 0), size, size)
    }

    /// Map from OS screen desktop coordinates to unscaled canvas pixels.
    pub fn screen_to_canvas(&self, screen_x: i32, screen_y: i32) -> (i32, i32) {
        let rel_x = (screen_x as i64) - (self.screen_origin.0 as i64);
        let rel_y = (screen_y as i64) - (self.screen_origin.1 as i64);
        let scale = self.screen_coord_scale();
        let cx = ((rel_x as f64 * scale).round() as i64 - (self.crop_offset.0 as i64))
            .clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        let cy = ((rel_y as f64 * scale).round() as i64 - (self.crop_offset.1 as i64))
            .clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        (cx, cy)
    }

    /// Map from unscaled canvas pixels back to OS screen desktop coordinates.
    pub fn canvas_to_screen(&self, canvas_x: i32, canvas_y: i32) -> (i32, i32) {
        let phys_x = (canvas_x as i64) + (self.crop_offset.0 as i64);
        let phys_y = (canvas_y as i64) + (self.crop_offset.1 as i64);
        let scale = self.screen_coord_scale();
        let rel_x = (phys_x as f64 / scale).round() as i64;
        let rel_y = (phys_y as f64 / scale).round() as i64;
        let sx = (self.screen_origin.0 as i64)
            .saturating_add(rel_x)
            .clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        let sy = (self.screen_origin.1 as i64)
            .saturating_add(rel_y)
            .clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        (sx, sy)
    }

    /// Map from unscaled canvas pixels to final output image pixels.
    pub fn canvas_to_image(&self, canvas_x: i32, canvas_y: i32) -> (i32, i32) {
        let scaled_x = (canvas_x as f64 * self.image_scale).round() as i64;
        let scaled_y = (canvas_y as f64 * self.image_scale_y).round() as i64;
        let ix = (scaled_x - (self.diff_crop_offset.0 as i64))
            .clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        let iy = (scaled_y - (self.diff_crop_offset.1 as i64))
            .clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        (ix, iy)
    }

    /// Map from final output image pixels back to unscaled canvas pixels.
    pub fn image_to_canvas(&self, img_x: u32, img_y: u32) -> (u32, u32) {
        let scaled_x = (img_x as u64).saturating_add(self.diff_crop_offset.0 as u64) as f64;
        let scaled_y = (img_y as u64).saturating_add(self.diff_crop_offset.1 as u64) as f64;
        let cx = (scaled_x / self.image_scale)
            .round()
            .clamp(0.0, u32::MAX as f64) as u32;
        let cy = (scaled_y / self.image_scale_y)
            .round()
            .clamp(0.0, u32::MAX as f64) as u32;
        (cx.min(self.canvas_size.0), cy.min(self.canvas_size.1))
    }

    /// Direct mapping from screen coordinates to final output image pixels.
    pub fn screen_to_image(&self, screen_x: i32, screen_y: i32) -> (i32, i32) {
        let (cx, cy) = self.screen_to_canvas(screen_x, screen_y);
        self.canvas_to_image(cx, cy)
    }

    /// Direct mapping from final output image pixels to OS screen desktop coordinates.
    pub fn image_to_screen(&self, img_x: u32, img_y: u32) -> (i32, i32) {
        let (cx, cy) = self.image_to_canvas(img_x, img_y);
        self.canvas_to_screen(cx as i32, cy as i32)
    }

    /// Check if an output image coordinate is within the visible image bounds.
    pub fn is_image_coord_visible(&self, x: i32, y: i32) -> bool {
        x >= 0 && x < self.output_size.0 as i32 && y >= 0 && y < self.output_size.1 as i32
    }

    /// Generate serializable metadata snapshot.
    pub fn to_info(&self) -> CoordinateSpaceInfo {
        let image_scale_y =
            ((self.image_scale_y - self.image_scale).abs() > 1e-12).then_some(self.image_scale_y);
        CoordinateSpaceInfo {
            screen_origin: self.screen_origin,
            screen_scale_factor: self.screen_scale_factor,
            screen_coord_space: self.screen_coord_space,
            initial_crop_offset: self.crop_offset,
            image_scale: self.image_scale,
            image_scale_y,
            diff_crop_offset: self.diff_crop_offset,
            canvas_width: self.canvas_size.0,
            canvas_height: self.canvas_size.1,
            output_width: self.output_size.0,
            output_height: self.output_size.1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_identity_coordinate_transform() {
        let transform =
            CoordinateTransform::new((0, 0), 1.0, (0, 0), 1.0, (0, 0), (1920, 1080), (1920, 1080));

        assert_eq!(transform.screen_to_image(500, 300), (500, 300));
        assert_eq!(transform.image_to_screen(500, 300), (500, 300));
        assert!(transform.is_image_coord_visible(500, 300));
        assert!(!transform.is_image_coord_visible(2000, 300));
    }

    #[test]
    fn test_scale_and_crop_transform() {
        // Monitor at (100, 200), DPI scale 1.0, region crop at (50, 50),
        // image scale 0.5, diff crop offset (10, 10)
        let transform = CoordinateTransform::new(
            (100, 200),
            1.0,
            (50, 50),
            0.5,
            (10, 10),
            (1000, 800),
            (490, 390),
        );

        // Screen coordinate (250, 350):
        // Canvas relative to monitor (100, 200) -> (150, 150)
        // Minus crop (50, 50) -> canvas (100, 100)
        assert_eq!(transform.screen_to_canvas(250, 350), (100, 100));

        // Canvas (100, 100) * 0.5 = (50, 50)
        // Minus diff crop (10, 10) -> image (40, 40)
        assert_eq!(transform.canvas_to_image(100, 100), (40, 40));
        assert_eq!(transform.screen_to_image(250, 350), (40, 40));

        // Roundtrip from image (40, 40) back to screen
        assert_eq!(transform.image_to_screen(40, 40), (250, 350));
    }

    #[test]
    fn test_dpi_scale_coordinate_transform() {
        // High-DPI logical display (macOS Retina) with scale factor 2.0
        let logical_transform =
            CoordinateTransform::new((0, 0), 2.0, (0, 0), 1.0, (0, 0), (3840, 2160), (3840, 2160))
                .with_screen_coord_space(ScreenCoordSpace::Logical);

        // Screen point (100, 100) logical pts scaled by 2.0 -> (200, 200) on physical canvas
        assert_eq!(logical_transform.screen_coord_scale(), 2.0);
        assert_eq!(logical_transform.screen_to_canvas(100, 100), (200, 200));
        assert_eq!(logical_transform.screen_to_image(100, 100), (200, 200));
        assert_eq!(logical_transform.image_to_screen(200, 200), (100, 100));

        // High-DPI physical display (Windows PerMonitorV2) with scale factor 1.5
        let physical_transform =
            CoordinateTransform::new((0, 0), 1.5, (0, 0), 1.0, (0, 0), (2560, 1440), (2560, 1440))
                .with_screen_coord_space(ScreenCoordSpace::Physical);

        // Screen point (100, 100) is already in physical pixels -> maps 1:1 without 1.5x double scaling
        assert_eq!(physical_transform.screen_coord_scale(), 1.0);
        assert_eq!(physical_transform.screen_scale_factor, 1.5);
        assert_eq!(physical_transform.screen_to_canvas(100, 100), (100, 100));
        assert_eq!(physical_transform.screen_to_image(100, 100), (100, 100));
        assert_eq!(physical_transform.image_to_screen(100, 100), (100, 100));
    }

    #[test]
    fn test_coordinate_transform_mixed_dpi_and_offset() {
        // Secondary logical monitor placed to the right at (1920, 0), DPI scale 1.25,
        // region crop offset (100, 50), image scale 0.8, no diff crop
        let transform = CoordinateTransform::new(
            (1920, 0),
            1.25,
            (100, 50),
            0.8,
            (0, 0),
            (1920, 1080),
            (1536, 864),
        )
        .with_screen_coord_space(ScreenCoordSpace::Logical);

        // Screen coordinate (2000, 100):
        // Relative to screen origin -> (80, 100)
        // Scaled by DPI 1.25 -> (100, 125)
        // Minus crop offset (100, 50) -> canvas (0, 75)
        assert_eq!(transform.screen_to_canvas(2000, 100), (0, 75));

        // Canvas (0, 75) * 0.8 = (0, 60)
        assert_eq!(transform.canvas_to_image(0, 75), (0, 60));
        assert_eq!(transform.screen_to_image(2000, 100), (0, 60));

        // Roundtrip from image (0, 60) back to screen
        assert_eq!(transform.image_to_screen(0, 60), (2000, 100));
    }

    #[test]
    fn test_client_only_coordinate_transform_roundtrip() {
        // Window on screen at (100, 100), scale factor 1.0
        // Client area trim has offset (10, 32)
        let transform = CoordinateTransform::new(
            (100, 100),
            1.0,
            (10, 32),
            1.0,
            (0, 0),
            (800, 600),
            (780, 558),
        );

        // Top-left of client area image (0, 0) maps to screen (110, 132)
        assert_eq!(transform.image_to_screen(0, 0), (110, 132));
        assert_eq!(transform.screen_to_image(110, 132), (0, 0));

        // Screen coordinate (200, 200) maps to image (90, 68)
        assert_eq!(transform.screen_to_image(200, 200), (90, 68));
        assert_eq!(transform.image_to_screen(90, 68), (200, 200));

        // Negative screen coordinates under Logical 1.5x (macOS-style secondary monitor to the left)
        let neg_logical = CoordinateTransform::new(
            (-1920, 100),
            1.5,
            (12, 48), // client area offset in physical pixels (8pt, 32pt logical)
            1.0,
            (0, 0),
            (1920, 1080),
            (1896, 1020),
        )
        .with_screen_coord_space(ScreenCoordSpace::Logical);

        // Client area (0, 0) back to screen:
        // phys_x = 12 / 1.5 = 8 -> -1920 + 8 = -1912
        // phys_y = 48 / 1.5 = 32 -> 100 + 32 = 132
        assert_eq!(neg_logical.image_to_screen(0, 0), (-1912, 132));
        assert_eq!(neg_logical.screen_to_image(-1912, 132), (0, 0));

        // Negative screen coordinates under Physical 1.5x (Windows PerMonitorV2 secondary monitor to the left)
        let neg_physical = CoordinateTransform::new(
            (-1920, 100),
            1.5,
            (12, 48), // client area offset in physical pixels
            1.0,
            (0, 0),
            (1920, 1080),
            (1896, 1020),
        )
        .with_screen_coord_space(ScreenCoordSpace::Physical);

        // Client area (0, 0) back to physical screen: (-1920 + 12, 100 + 48) = (-1908, 148)
        assert_eq!(neg_physical.image_to_screen(0, 0), (-1908, 148));
        assert_eq!(neg_physical.screen_to_image(-1908, 148), (0, 0));
    }

    #[test]
    fn test_coordinate_space_info_serde_roundtrip_and_backward_compat() {
        let phys = CoordinateTransform::new(
            (177, 2),
            1.5,
            (12, 48),
            0.5,
            (20, 30),
            (2228, 1417),
            (500, 400),
        )
        .with_screen_coord_space(ScreenCoordSpace::Physical);

        let info = phys.to_info();
        let json = serde_json::to_string(&info).expect("CoordinateSpaceInfo should serialize");
        assert!(
            json.contains("\"screenCoordSpace\":\"physical\""),
            "Expected screenCoordSpace: physical in JSON, got {json}"
        );

        let parsed: CoordinateSpaceInfo =
            serde_json::from_str(&json).expect("CoordinateSpaceInfo should deserialize");
        assert_eq!(parsed.screen_coord_space, ScreenCoordSpace::Physical);
        assert_eq!(parsed.to_transform(), phys);

        // Logical roundtrip
        let logical = phys.with_screen_coord_space(ScreenCoordSpace::Logical);
        let logical_json = serde_json::to_string(&logical.to_info()).unwrap();
        assert!(logical_json.contains("\"screenCoordSpace\":\"logical\""));
        let parsed_logical: CoordinateSpaceInfo = serde_json::from_str(&logical_json).unwrap();
        assert_eq!(parsed_logical.to_transform(), logical);

        // Backward-compatible deserialization when legacy JSON omits `screenCoordSpace`
        let legacy_json = r#"{
            "screenOrigin": [100, 200],
            "screenScaleFactor": 1.5,
            "initialCropOffset": [0, 0],
            "imageScale": 1.0,
            "diffCropOffset": [0, 0],
            "canvasWidth": 1920,
            "canvasHeight": 1080,
            "outputWidth": 1920,
            "outputHeight": 1080
        }"#;
        let legacy: CoordinateSpaceInfo = serde_json::from_str(legacy_json)
            .expect("Legacy JSON without screenCoordSpace should parse");
        assert_eq!(legacy.screen_coord_space, platform_screen_coord_space());
    }

    #[test]
    fn test_e2e_calibration_physical_150_and_logical_200_combined_transforms() {
        // 1. Physical @ 1.5x (Windows PerMonitorV2): single window + client-only + scale 0.5 + diff crop
        let phys_scaled = CoordinateTransform::new(
            (177, 2),
            1.5,
            (12, 48), // --client-only physical trim offset
            0.5,      // --scale 0.5
            (40, 25), // --crop-changed diff offset in scaled image space
            (2204, 1357),
            (400, 300),
        )
        .with_screen_coord_space(ScreenCoordSpace::Physical);

        // Sweep points across the output image and verify screen -> image -> screen roundtrip <= 1px
        for img_y in (0..300).step_by(37) {
            for img_x in (0..400).step_by(43) {
                let (sx, sy) = phys_scaled.image_to_screen(img_x, img_y);
                let (rt_ix, rt_iy) = phys_scaled.screen_to_image(sx, sy);
                assert_eq!((rt_ix, rt_iy), (img_x as i32, img_y as i32));

                // Also test off-by-1 physical screen points to verify quantization error <= 1px
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let test_sx = sx + dx;
                    let test_sy = sy + dy;
                    let (ix, iy) = phys_scaled.screen_to_image(test_sx, test_sy);
                    if phys_scaled.is_image_coord_visible(ix, iy) {
                        let (rt_sx, rt_sy) = phys_scaled.image_to_screen(ix as u32, iy as u32);
                        assert!(
                            (rt_sx - test_sx).abs() <= 1 && (rt_sy - test_sy).abs() <= 1,
                            "Physical 1.5x @ 0.5x roundtrip drift > 1px: ({test_sx},{test_sy}) -> ({ix},{iy}) -> ({rt_sx},{rt_sy})"
                        );
                    }
                }
            }
        }

        // Exact 0px roundtrip when image_scale == 1.0 under Physical @ 1.5x
        let phys_unscaled = CoordinateTransform::new(
            (177, 2),
            1.5,
            (12, 48),
            1.0,
            (40, 25),
            (2204, 1357),
            (400, 300),
        )
        .with_screen_coord_space(ScreenCoordSpace::Physical);

        for (sx, sy) in [(229, 75), (400, 210), (628, 374)] {
            let (ix, iy) = phys_unscaled.screen_to_image(sx, sy);
            assert!(phys_unscaled.is_image_coord_visible(ix, iy));
            assert_eq!(
                phys_unscaled.image_to_screen(ix as u32, iy as u32),
                (sx, sy)
            );
        }

        // 2. Logical @ 2.0x (macOS Retina): single window + client-only + max-dimension (scale ~0.6) + diff crop
        let max_dim_scale = 1200.0 / 2000.0; // 0.6
        let logical_scaled = CoordinateTransform::new(
            (120, 60),
            2.0,
            (16, 64), // client-only trim in physical pixels (8pt, 32pt logical)
            max_dim_scale,
            (30, 18), // diff crop offset in scaled image space
            (2000, 1200),
            (500, 320),
        )
        .with_screen_coord_space(ScreenCoordSpace::Logical);

        for img_y in (0..320).step_by(40) {
            for img_x in (0..500).step_by(50) {
                let (sx, sy) = logical_scaled.image_to_screen(img_x, img_y);
                let (ix, iy) = logical_scaled.screen_to_image(sx, sy);
                assert!(
                    (ix - img_x as i32).abs() <= 1 && (iy - img_y as i32).abs() <= 1,
                    "Logical 2.0x @ 0.6x image roundtrip drift > 1px"
                );
                if logical_scaled.is_image_coord_visible(ix, iy) {
                    let (rt_sx, rt_sy) = logical_scaled.image_to_screen(ix as u32, iy as u32);
                    assert!(
                        (rt_sx - sx).abs() <= 1 && (rt_sy - sy).abs() <= 1,
                        "Logical 2.0x @ 0.6x screen roundtrip drift > 1px: ({sx},{sy}) -> ({ix},{iy}) -> ({rt_sx},{rt_sy})"
                    );
                }
            }
        }

        // Exact 0px roundtrip when image_scale == 1.0 under Logical @ 2.0x
        let logical_unscaled = CoordinateTransform::new(
            (120, 60),
            2.0,
            (16, 64),
            1.0,
            (30, 18),
            (2000, 1200),
            (500, 320),
        )
        .with_screen_coord_space(ScreenCoordSpace::Logical);

        for (sx, sy) in [(143, 101), (250, 180), (390, 260)] {
            let (ix, iy) = logical_unscaled.screen_to_image(sx, sy);
            assert!(logical_unscaled.is_image_coord_visible(ix, iy));
            assert_eq!(
                logical_unscaled.image_to_screen(ix as u32, iy as u32),
                (sx, sy)
            );
        }
    }
}
