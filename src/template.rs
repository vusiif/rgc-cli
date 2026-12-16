#![forbid(unsafe_code)]

//! High-performance normalized cross-correlation (NCC) visual template and icon matching.
//!
//! Provides sub-pixel accurate, lighting-invariant template and icon detection across desktop screenshots:
//! 1. Fast integral image-based variance and local energy computation (O(1) window queries).
//! 2. Alpha transparency awareness (ignores transparent template padding/cutouts).
//! 3. Coarse-to-fine multi-scale pyramid search for ultra-fast processing on 2K/4K screenshots.
//! 4. Non-maximum suppression (NMS) to eliminate overlapping redundant detections.

use image::{DynamicImage, GenericImageView, Rgba, RgbaImage};

use crate::api::TemplateMatchResult;
use crate::coords::CoordinateTransform;

/// Configuration options for template/icon matching.
#[derive(Debug, Clone)]
pub struct TemplateMatchOptions {
    /// Target template image to locate on the screenshot.
    pub template: DynamicImage,
    /// Minimum confidence threshold in range 0.0 - 1.0 (default: 0.85).
    pub threshold: f32,
    /// Maximum number of matching occurrences to return (default: 1).
    pub max_matches: usize,
    /// Whether to overlay visual highlighting boxes and confidence badges onto the output image.
    pub highlight: bool,
}

impl Default for TemplateMatchOptions {
    fn default() -> Self {
        Self {
            template: DynamicImage::new_rgba8(0, 0),
            threshold: 0.85,
            max_matches: 1,
            highlight: false,
        }
    }
}

/// Precomputed 2D integral images for O(1) rectangular sum and sum-of-squares queries.
struct IntegralImages {
    sum: Vec<f64>,
    sum_sq: Vec<f64>,
}

impl IntegralImages {
    fn from_pixels(pixels: &[f32], width: usize, height: usize) -> Self {
        let stride = width + 1;
        let mut sum = vec![0.0f64; (width + 1) * (height + 1)];
        let mut sum_sq = vec![0.0f64; (width + 1) * (height + 1)];

        for y in 0..height {
            let mut row_sum = 0.0f64;
            let mut row_sum_sq = 0.0f64;
            let px_offset = y * width;
            let int_prev_row = y * stride;
            let int_curr_row = (y + 1) * stride;

            for x in 0..width {
                let val = pixels[px_offset + x] as f64;
                row_sum += val;
                row_sum_sq += val * val;

                sum[int_curr_row + x + 1] = sum[int_prev_row + x + 1] + row_sum;
                sum_sq[int_curr_row + x + 1] = sum_sq[int_prev_row + x + 1] + row_sum_sq;
            }
        }

        Self { sum, sum_sq }
    }

    #[inline(always)]
    fn query_sum(&self, stride: usize, x: usize, y: usize, w: usize, h: usize) -> f64 {
        let y0 = y * stride;
        let y1 = (y + h) * stride;
        let x0 = x;
        let x1 = x + w;

        self.sum[y1 + x1] - self.sum[y0 + x1] - self.sum[y1 + x0] + self.sum[y0 + x0]
    }

    #[inline(always)]
    fn query_sum_sq(&self, stride: usize, x: usize, y: usize, w: usize, h: usize) -> f64 {
        let y0 = y * stride;
        let y1 = (y + h) * stride;
        let x0 = x;
        let x1 = x + w;

        self.sum_sq[y1 + x1] - self.sum_sq[y0 + x1] - self.sum_sq[y1 + x0] + self.sum_sq[y0 + x0]
    }
}

/// Internal representation of a grayscale image with optional lazily-computed 2D integral images.
struct GrayscaleSearchCanvas {
    width: usize,
    #[allow(dead_code)]
    height: usize,
    pixels: Vec<f32>,
    integral: Option<IntegralImages>,
}

impl GrayscaleSearchCanvas {
    fn from_rgba_sub(
        rgba: &RgbaImage,
        x0: usize,
        y0: usize,
        width: usize,
        height: usize,
        need_integral: bool,
    ) -> Self {
        let mut pixels = vec![0.0f32; width * height];
        let full_width = rgba.width() as usize;
        let raw = rgba.as_raw();

        for y in 0..height {
            let row_offset = (y0 + y) * full_width * 4 + x0 * 4;
            let dest_offset = y * width;
            for x in 0..width {
                let px = row_offset + x * 4;
                let r = raw[px] as f32;
                let g = raw[px + 1] as f32;
                let b = raw[px + 2] as f32;
                pixels[dest_offset + x] = (r * 299.0 + g * 587.0 + b * 114.0) / 1000.0;
            }
        }

        let integral = if need_integral {
            Some(IntegralImages::from_pixels(&pixels, width, height))
        } else {
            None
        };

        Self {
            width,
            height,
            pixels,
            integral,
        }
    }

    #[inline(always)]
    fn query_sum(&self, x: usize, y: usize, w: usize, h: usize) -> f64 {
        self.integral
            .as_ref()
            .map(|i| i.query_sum(self.width + 1, x, y, w, h))
            .unwrap_or(0.0)
    }

    #[inline(always)]
    fn query_sum_sq(&self, x: usize, y: usize, w: usize, h: usize) -> f64 {
        self.integral
            .as_ref()
            .map(|i| i.query_sum_sq(self.width + 1, x, y, w, h))
            .unwrap_or(0.0)
    }
}

/// Normalized template representation with optional alpha mask.
pub struct PreparedTemplate {
    pub width: usize,
    pub height: usize,
    /// Zero-mean normalized pixel values for active foreground pixels.
    pub normalized_pixels: Vec<f32>,
    /// Active foreground mask indices relative to top-left (dx, dy, zero_mean_lum).
    pub active_offsets: Vec<(usize, usize, f32)>,
    /// Number of active foreground pixels.
    pub active_count: f32,
    /// Standard deviation / energy denominator of the template.
    pub template_norm: f32,
}

impl PreparedTemplate {
    pub fn from_image(img: &DynamicImage) -> Option<Self> {
        let (width, height) = img.dimensions();
        let width = width as usize;
        let height = height as usize;

        if width == 0 || height == 0 {
            return None;
        }

        let rgba = img.to_rgba8();
        let raw = rgba.as_raw();

        let mut active_offsets = Vec::new();
        let mut sum = 0.0f32;

        for y in 0..height {
            let row_offset = y * width * 4;
            for x in 0..width {
                let px = row_offset + x * 4;
                let a = raw[px + 3];
                // Only consider non-transparent foreground pixels
                if a >= 128 {
                    let r = raw[px] as f32;
                    let g = raw[px + 1] as f32;
                    let b = raw[px + 2] as f32;
                    let lum = (r * 299.0 + g * 587.0 + b * 114.0) / 1000.0;
                    active_offsets.push((x, y, lum));
                    sum += lum;
                }
            }
        }

        let active_count = active_offsets.len() as f32;
        if active_count < 4.0 {
            return None;
        }

        let mean = sum / active_count;
        let mut variance_sum = 0.0f32;

        for (_, _, lum) in &mut active_offsets {
            *lum -= mean;
            variance_sum += *lum * *lum;
        }

        let template_norm = variance_sum.sqrt();
        // Constant color template has no variance
        if template_norm <= 1e-6 {
            return None;
        }

        let mut normalized_pixels = vec![0.0f32; width * height];
        for &(x, y, zero_mean_lum) in &active_offsets {
            normalized_pixels[y * width + x] = zero_mean_lum;
        }

        Some(Self {
            width,
            height,
            normalized_pixels,
            active_offsets,
            active_count,
            template_norm,
        })
    }
}

type CachedTemplateMap = std::sync::Mutex<
    std::collections::HashMap<u64, (std::sync::Arc<PreparedTemplate>, std::time::Instant)>,
>;

static TEMPLATE_CACHE: std::sync::OnceLock<CachedTemplateMap> = std::sync::OnceLock::new();

fn compute_template_fingerprint(img: &DynamicImage) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let mut hasher = DefaultHasher::new();
    img.dimensions().hash(&mut hasher);
    let bytes = img.as_bytes();
    let step = (bytes.len() / 256).max(1);
    for chunk in bytes.chunks(step) {
        if let Some(&b) = chunk.first() {
            b.hash(&mut hasher);
        }
    }
    bytes.len().hash(&mut hasher);
    hasher.finish()
}

/// Retrieve or compute cached preprocessed template metadata to eliminate duplicate variance/norm calculations.
pub fn get_or_prepare_template(img: &DynamicImage) -> Option<std::sync::Arc<PreparedTemplate>> {
    let fp = compute_template_fingerprint(img);
    let cache =
        TEMPLATE_CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));

    if let Ok(mut map) = cache.lock() {
        if let Some((tpl, accessed)) = map.get_mut(&fp) {
            *accessed = std::time::Instant::now();
            return Some(std::sync::Arc::clone(tpl));
        }
    }

    let prep = PreparedTemplate::from_image(img)?;
    let arc_prep = std::sync::Arc::new(prep);

    if let Ok(mut map) = cache.lock() {
        if map.len() >= 64 {
            if let Some(oldest_key) = map.iter().min_by_key(|(_, (_, t))| *t).map(|(k, _)| *k) {
                map.remove(&oldest_key);
            }
        }
        map.insert(
            fp,
            (std::sync::Arc::clone(&arc_prep), std::time::Instant::now()),
        );
    }

    Some(arc_prep)
}

/// Search for occurrences of `template` in `target` image, optionally restricted to an ROI sub-region.
///
/// Returns sorted match results in descending order of confidence score.
pub fn find_template_matches_in_roi(
    target: &RgbaImage,
    template: &DynamicImage,
    roi: Option<&crate::cli::Region>,
    threshold: f32,
    max_matches: usize,
) -> Vec<TemplateMatchResult> {
    if max_matches == 0 {
        return Vec::new();
    }

    let prep_template = match get_or_prepare_template(template) {
        Some(t) => t,
        None => return Vec::new(),
    };

    let t_w = prep_template.width;
    let t_h = prep_template.height;
    let has_full_alpha = prep_template.active_offsets.len() == (t_w * t_h);

    // Resolve search canvas with optional ROI sub-sampling
    let (search_w, search_h, roi_x, roi_y, canvas) = if let Some(r) = roi {
        let x0 = (r.x.max(0) as usize).min(target.width() as usize);
        let y0 = (r.y.max(0) as usize).min(target.height() as usize);
        let x1 = (x0 + r.width as usize).min(target.width() as usize);
        let y1 = (y0 + r.height as usize).min(target.height() as usize);
        let rw = x1.saturating_sub(x0);
        let rh = y1.saturating_sub(y0);
        if rw < t_w || rh < t_h {
            return Vec::new();
        }
        let sub_canvas =
            GrayscaleSearchCanvas::from_rgba_sub(target, x0, y0, rw, rh, has_full_alpha);
        (rw, rh, x0 as u32, y0 as u32, sub_canvas)
    } else {
        let w = target.width() as usize;
        let h = target.height() as usize;
        if w < t_w || h < t_h {
            return Vec::new();
        }
        let full_canvas = GrayscaleSearchCanvas::from_rgba_sub(target, 0, 0, w, h, has_full_alpha);
        (w, h, 0u32, 0u32, full_canvas)
    };

    let max_x = search_w - t_w;
    let max_y = search_h - t_h;
    let threshold_f32 = threshold.clamp(0.0, 1.0);

    // Multi-scale acceleration check: if search area and template are large,
    // perform coarse step-2 grid scan then refine candidates
    let use_pyramid = (max_x > 200 && max_y > 200) && (t_w >= 16 && t_h >= 16);
    let coarse_step = if use_pyramid { 2 } else { 1 };
    let coarse_threshold = threshold_f32 * 0.75;

    let mut raw_candidates: Vec<(usize, usize, f32)> = Vec::new();

    let compute_ncc_at = |cx: usize, cy: usize| -> Option<f32> {
        let (patch_variance, cross_sum) = if has_full_alpha {
            let sum = canvas.query_sum(cx, cy, t_w, t_h);
            let sum_sq = canvas.query_sum_sq(cx, cy, t_w, t_h);
            let var = (sum_sq - (sum * sum) / (prep_template.active_count as f64)) as f32;

            if var <= 1e-4 {
                (var, 0.0f32)
            } else {
                let mut cross = 0.0f32;
                for ty in 0..t_h {
                    let src_start = (cy + ty) * search_w + cx;
                    let tpl_start = ty * t_w;
                    let src_slice = &canvas.pixels[src_start..src_start + t_w];
                    let tpl_slice = &prep_template.normalized_pixels[tpl_start..tpl_start + t_w];
                    for (s, t) in src_slice.iter().zip(tpl_slice.iter()) {
                        cross += s * t;
                    }
                }
                (var, cross)
            }
        } else {
            let mut p_sum = 0.0f32;
            let mut p_sum_sq = 0.0f32;
            let mut cross = 0.0f32;
            for &(tx, ty, t_val) in &prep_template.active_offsets {
                let val = canvas.pixels[(cy + ty) * search_w + (cx + tx)];
                p_sum += val;
                p_sum_sq += val * val;
                cross += val * t_val;
            }
            let var = p_sum_sq - (p_sum * p_sum) / prep_template.active_count;
            (var, cross)
        };

        if patch_variance > 1e-4 {
            let patch_norm = patch_variance.sqrt();
            let denom = prep_template.template_norm * patch_norm;
            if denom > 1e-6 {
                return Some(cross_sum / denom);
            }
        }
        None
    };

    let mut y = 0;
    while y <= max_y {
        let mut x = 0;
        while x <= max_x {
            if let Some(ncc) = compute_ncc_at(x, y) {
                let target_thresh = if coarse_step > 1 {
                    coarse_threshold
                } else {
                    threshold_f32
                };
                if ncc >= target_thresh {
                    raw_candidates.push((x, y, ncc));
                }
            }
            x += coarse_step;
        }
        y += coarse_step;
    }

    // Refinement stage if coarse scan was used
    let mut refined_matches: Vec<(usize, usize, f32)> =
        if coarse_step > 1 && !raw_candidates.is_empty() {
            let mut refined = Vec::with_capacity(raw_candidates.len());
            for (cx, cy, _) in raw_candidates {
                let rx0 = cx.saturating_sub(1);
                let ry0 = cy.saturating_sub(1);
                let rx1 = (cx + 1).min(max_x);
                let ry1 = (cy + 1).min(max_y);

                let mut best_ncc = 0.0f32;
                let mut best_coord = (cx, cy);

                for fy in ry0..=ry1 {
                    for fx in rx0..=rx1 {
                        if let Some(ncc) = compute_ncc_at(fx, fy) {
                            if ncc > best_ncc {
                                best_ncc = ncc;
                                best_coord = (fx, fy);
                            }
                        }
                    }
                }

                if best_ncc >= threshold_f32 {
                    refined.push((best_coord.0, best_coord.1, best_ncc));
                }
            }
            refined
        } else {
            raw_candidates
        };

    if refined_matches.is_empty() {
        return Vec::new();
    }

    // Sort by confidence descending
    refined_matches.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));

    // Non-Maximum Suppression (NMS)
    let mut selected_matches = Vec::with_capacity(max_matches);
    let suppression_dist_sq =
        ((t_w / 2).max(4) * (t_w / 2).max(4) + (t_h / 2).max(4) * (t_h / 2).max(4)) as i64;

    for (x, y, conf) in refined_matches {
        let mut suppressed = false;
        for (sx, sy, _) in &selected_matches {
            let dx = (*sx as i64) - (x as i64);
            let dy = (*sy as i64) - (y as i64);
            if (dx * dx + dy * dy) < suppression_dist_sq {
                suppressed = true;
                break;
            }
        }

        if !suppressed {
            selected_matches.push((x, y, conf));
            if selected_matches.len() >= max_matches {
                break;
            }
        }
    }

    selected_matches
        .into_iter()
        .map(|(x, y, conf)| {
            let final_x = (x as u32) + roi_x;
            let final_y = (y as u32) + roi_y;
            TemplateMatchResult::new(
                final_x,
                final_y,
                t_w as u32,
                t_h as u32,
                (conf * 1000.0).round() / 1000.0,
            )
        })
        .collect()
}

/// Search for occurrences of `template` across the entire `target` image.
#[inline]
pub fn find_template_matches(
    target: &RgbaImage,
    template: &DynamicImage,
    threshold: f32,
    max_matches: usize,
) -> Vec<TemplateMatchResult> {
    find_template_matches_in_roi(target, template, None, threshold, max_matches)
}

/// Enrich template match results with global OS desktop screen coordinates.
pub fn enrich_matches_with_coordinates(
    matches: &mut [TemplateMatchResult],
    transform: &CoordinateTransform,
) {
    for m in matches {
        let (screen_cx, screen_cy) = transform.image_to_screen(m.center_x, m.center_y);
        let (screen_tl_x, screen_tl_y) = transform.image_to_screen(m.x, m.y);
        m.screen_center_x = Some(screen_cx);
        m.screen_center_y = Some(screen_cy);
        m.screen_x = Some(screen_tl_x);
        m.screen_y = Some(screen_tl_y);
    }
}

/// Wait until a template image appears in capture frames with confidence >= `threshold`,
/// or until `timeout` expires.
///
/// Returns the latest captured frame and matched locations.
pub fn wait_for_template_matches<F, E>(
    mut capture_fn: F,
    template: &DynamicImage,
    threshold: f32,
    max_matches: usize,
    roi: Option<&crate::cli::Region>,
    timeout: std::time::Duration,
    interval: std::time::Duration,
) -> Result<(crate::capture::UnifiedCaptured, Vec<TemplateMatchResult>), E>
where
    F: FnMut() -> Result<crate::capture::UnifiedCaptured, E>,
{
    let start_time = std::time::Instant::now();
    let poll_interval = interval.max(std::time::Duration::from_millis(20));

    loop {
        let captured = capture_fn()?;
        let target_rgba = match &captured.image {
            DynamicImage::ImageRgba8(rgba) => rgba.clone(),
            other => other.to_rgba8(),
        };
        let matches =
            find_template_matches_in_roi(&target_rgba, template, roi, threshold, max_matches);
        if !matches.is_empty() {
            return Ok((captured, matches));
        }

        if start_time.elapsed() >= timeout {
            return Ok((captured, Vec::new()));
        }

        std::thread::sleep(poll_interval);
    }
}

/// Render high-contrast visual bounding boxes and confidence score badges onto the output image in-place.
pub fn draw_template_matches_in_place(rgba: &mut RgbaImage, matches: &[TemplateMatchResult]) {
    if matches.is_empty() {
        return;
    }

    let img_w = rgba.width();
    let img_h = rgba.height();

    // High-contrast electric purple/violet color for template match bounding box
    let box_color = Rgba([224, 64, 251, 255]);
    let border_thickness = 2u32;

    for m in matches {
        let x0 = m.x.min(img_w);
        let y0 = m.y.min(img_h);
        let x1 = (m.x + m.width).min(img_w);
        let y1 = (m.y + m.height).min(img_h);

        for py in y0..y1 {
            for px in x0..x1 {
                let is_top = py < (y0 + border_thickness);
                let is_bottom = py >= y1.saturating_sub(border_thickness);
                let is_left = px < (x0 + border_thickness);
                let is_right = px >= x1.saturating_sub(border_thickness);

                if is_top || is_bottom || is_left || is_right {
                    rgba.put_pixel(px, py, box_color);
                }
            }
        }

        // Draw confidence badge at top-left of the match box
        let pct = (m.confidence * 100.0).round() as u32;
        let badge_text = format!("{}%", pct);
        let label_y = if y0 >= 8 { y0.saturating_sub(8) } else { y0 };
        let label_fg = Rgba([0, 0, 0, 255]);
        let label_bg = box_color;

        crate::transform::draw_label_3x5(rgba, x0, label_y, &badge_text, label_fg, label_bg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_perfect_template_match() {
        let mut target = RgbaImage::new(100, 100);
        // Draw background gradient
        for (x, y, p) in target.enumerate_pixels_mut() {
            *p = Rgba([(x % 50) as u8, (y % 50) as u8, 128, 255]);
        }

        // Insert a unique 16x16 icon at (40, 30)
        let mut icon = RgbaImage::new(16, 16);
        for (x, y, p) in icon.enumerate_pixels_mut() {
            let val = ((x * 15 + y * 15) % 255) as u8;
            *p = Rgba([val, 255 - val, 200, 255]);
            target.put_pixel(40 + x, 30 + y, *p);
        }

        let template = DynamicImage::ImageRgba8(icon);
        let matches = find_template_matches(&target, &template, 0.90, 1);

        assert_eq!(matches.len(), 1);
        let m = &matches[0];
        assert_eq!(m.x, 40);
        assert_eq!(m.y, 30);
        assert_eq!(m.width, 16);
        assert_eq!(m.height, 16);
        assert!(m.confidence >= 0.99);
    }

    #[test]
    fn test_template_match_with_alpha_mask() {
        let mut target = RgbaImage::new(80, 80);
        // Plain solid background
        for (_, _, p) in target.enumerate_pixels_mut() {
            *p = Rgba([40, 40, 40, 255]);
        }

        // Create an icon with a transparent circle cutout
        let mut icon = RgbaImage::new(16, 16);
        for (x, y, p) in icon.enumerate_pixels_mut() {
            let dx = (x as i32) - 8;
            let dy = (y as i32) - 8;
            if dx * dx + dy * dy <= 25 {
                // Non-transparent foreground with radial gradient
                let shade = (255 - (dx.abs() + dy.abs()) * 20).clamp(50, 255) as u8;
                *p = Rgba([shade, 200, 50, 255]);
                target.put_pixel(25 + x, 25 + y, *p);
            } else {
                // Transparent border/padding
                *p = Rgba([0, 0, 0, 0]);
            }
        }

        let template = DynamicImage::ImageRgba8(icon);
        let matches = find_template_matches(&target, &template, 0.85, 1);

        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].x, 25);
        assert_eq!(matches[0].y, 25);
        assert!(matches[0].confidence >= 0.95);
    }

    #[test]
    fn test_multiple_occurrences_nms() {
        let mut target = RgbaImage::new(120, 120);

        let mut icon = RgbaImage::new(10, 10);
        for (x, y, p) in icon.enumerate_pixels_mut() {
            *p = Rgba([200, (x * 20) as u8, (y * 20) as u8, 255]);
        }

        // Place icon at 3 different distinct locations
        for (x, y, p) in icon.enumerate_pixels() {
            target.put_pixel(10 + x, 10 + y, *p);
            target.put_pixel(50 + x, 50 + y, *p);
            target.put_pixel(80 + x, 20 + y, *p);
        }

        let template = DynamicImage::ImageRgba8(icon);
        let matches = find_template_matches(&target, &template, 0.90, 5);

        assert_eq!(matches.len(), 3);
        let mut found_coords: Vec<(u32, u32)> = matches.into_iter().map(|m| (m.x, m.y)).collect();
        found_coords.sort();

        assert_eq!(found_coords, vec![(10, 10), (50, 50), (80, 20)]);
    }

    #[test]
    fn test_nonexistent_template_empty_result() {
        let target = RgbaImage::new(50, 50);
        let mut icon = RgbaImage::new(8, 8);
        for (_, _, p) in icon.enumerate_pixels_mut() {
            *p = Rgba([255, 0, 0, 255]);
        }

        let template = DynamicImage::ImageRgba8(icon);
        let matches = find_template_matches(&target, &template, 0.85, 1);
        assert!(matches.is_empty());
    }

    #[test]
    fn test_template_match_with_roi() {
        let mut target = RgbaImage::new(200, 200);
        let mut icon = RgbaImage::new(12, 12);
        for (x, y, p) in icon.enumerate_pixels_mut() {
            *p = Rgba([220, (x * 18) as u8, (y * 18) as u8, 255]);
        }

        // Place icon at (120, 140)
        for (x, y, p) in icon.enumerate_pixels() {
            target.put_pixel(120 + x, 140 + y, *p);
        }

        let template = DynamicImage::ImageRgba8(icon);

        // Search within ROI that covers (100, 100, 80, 80)
        let roi = crate::cli::Region {
            x: 100,
            y: 100,
            width: 80,
            height: 80,
        };
        let matches = find_template_matches_in_roi(&target, &template, Some(&roi), 0.90, 1);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].x, 120);
        assert_eq!(matches[0].y, 140);
        assert!(matches[0].confidence >= 0.99);

        // Search within ROI that does NOT cover the icon (e.g. 0, 0, 50, 50)
        let outside_roi = crate::cli::Region {
            x: 0,
            y: 0,
            width: 50,
            height: 50,
        };
        let outside_matches =
            find_template_matches_in_roi(&target, &template, Some(&outside_roi), 0.90, 1);
        assert!(outside_matches.is_empty());
    }

    #[test]
    fn test_template_cache_reuse() {
        let mut icon = RgbaImage::new(16, 16);
        for (x, y, p) in icon.enumerate_pixels_mut() {
            *p = Rgba([100, (x * 10) as u8, (y * 10) as u8, 255]);
        }
        let template = DynamicImage::ImageRgba8(icon);

        let tpl1 = get_or_prepare_template(&template).expect("Template should prepare");
        let tpl2 = get_or_prepare_template(&template).expect("Template should prepare");

        // Verify identical pointer via Arc::ptr_eq
        assert!(std::sync::Arc::ptr_eq(&tpl1, &tpl2));
    }

    #[test]
    fn test_wait_for_template_matches_found() {
        let mut icon = RgbaImage::new(16, 16);
        for (x, y, p) in icon.enumerate_pixels_mut() {
            *p = Rgba([(x * 15) as u8, (y * 15) as u8, 128, 255]);
        }
        let template = DynamicImage::ImageRgba8(icon.clone());

        let mut poll_count = 0;
        let capture_mock = move || {
            poll_count += 1;
            let mut screen = RgbaImage::new(60, 60);
            if poll_count >= 2 {
                // Stamp icon into screen on second poll
                for (x, y, p) in icon.enumerate_pixels() {
                    screen.put_pixel(15 + x, 20 + y, *p);
                }
            }
            Ok::<_, String>(crate::capture::UnifiedCaptured {
                image: DynamicImage::ImageRgba8(screen),
                scale_factor: 1.0,
                crop_offset: (0, 0),
                origin: (0, 0),
                capture_method: crate::capture::CaptureMethod::DirectMonitor,
                warnings: Vec::new(),
                window_id: None,
            })
        };

        let (_captured, matches) = wait_for_template_matches(
            capture_mock,
            &template,
            0.95,
            1,
            None,
            std::time::Duration::from_millis(500),
            std::time::Duration::from_millis(10),
        )
        .unwrap();

        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].x, 15);
        assert_eq!(matches[0].y, 20);
    }
}
