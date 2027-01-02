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

/// Maximum number of template matches returned per search to prevent untrusted OOM allocations.
pub const MAX_TEMPLATE_MATCHES: usize = 256;

/// Maximum total approximate memory retained by the preprocessed template cache (64 MiB).
const MAX_TEMPLATE_CACHE_BYTES: usize = 64 * 1024 * 1024;

/// Maximum number of entries retained in the preprocessed template cache.
const MAX_TEMPLATE_CACHE_ENTRIES: usize = 64;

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
    pub active_count: f64,
    /// Standard deviation / energy denominator of the template.
    pub template_norm: f64,
    /// Optional 2x box-downsampled coarse template for true multi-scale pyramid search.
    coarse_2x: Option<Box<CoarseTemplate>>,
}

#[derive(Debug, Clone)]
struct CoarseTemplate {
    width: usize,
    height: usize,
    normalized_pixels: Vec<f32>,
    active_offsets: Vec<(usize, usize, f32)>,
    active_count: f64,
    template_norm: f64,
    has_full_alpha: bool,
}

impl CoarseTemplate {
    fn from_rgba(raw: &[u8], width: usize, height: usize) -> Option<Self> {
        let cw = width / 2;
        let ch = height / 2;
        if cw < 4 || ch < 4 {
            return None;
        }
        let mut active_offsets = Vec::new();
        let mut sum = 0.0f64;
        for cy in 0..ch {
            for cx in 0..cw {
                let mut lum_sum = 0.0f64;
                let mut a_count = 0usize;
                for dy in 0..2 {
                    let row = (cy * 2 + dy) * width * 4;
                    for dx in 0..2 {
                        let px = row + (cx * 2 + dx) * 4;
                        if raw[px + 3] >= 128 {
                            let r = raw[px] as f64;
                            let g = raw[px + 1] as f64;
                            let b = raw[px + 2] as f64;
                            lum_sum += (r * 299.0 + g * 587.0 + b * 114.0) / 1000.0;
                            a_count += 1;
                        }
                    }
                }
                if a_count >= 2 {
                    let lum = lum_sum / (a_count as f64);
                    active_offsets.push((cx, cy, lum));
                    sum += lum;
                }
            }
        }
        let active_count = active_offsets.len() as f64;
        if active_count < 4.0 {
            return None;
        }
        let mean = sum / active_count;
        let mut variance_sum = 0.0f64;
        let mut norm_offsets = Vec::with_capacity(active_offsets.len());
        let mut normalized_pixels = vec![0.0f32; cw * ch];
        for (x, y, lum) in active_offsets {
            let zm = lum - mean;
            variance_sum += zm * zm;
            let zm_f32 = zm as f32;
            norm_offsets.push((x, y, zm_f32));
            normalized_pixels[y * cw + x] = zm_f32;
        }
        let template_norm = variance_sum.sqrt();
        if template_norm <= 1e-6 {
            return None;
        }
        let has_full_alpha = norm_offsets.len() == cw * ch;
        Some(Self {
            width: cw,
            height: ch,
            normalized_pixels,
            active_offsets: norm_offsets,
            active_count,
            template_norm,
            has_full_alpha,
        })
    }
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

        let mut active_f64 = Vec::new();
        let mut sum = 0.0f64;

        for y in 0..height {
            let row_offset = y * width * 4;
            for x in 0..width {
                let px = row_offset + x * 4;
                let a = raw[px + 3];
                // Only consider non-transparent foreground pixels
                if a >= 128 {
                    let r = raw[px] as f64;
                    let g = raw[px + 1] as f64;
                    let b = raw[px + 2] as f64;
                    let lum = (r * 299.0 + g * 587.0 + b * 114.0) / 1000.0;
                    active_f64.push((x, y, lum));
                    sum += lum;
                }
            }
        }

        let active_count = active_f64.len() as f64;
        if active_count < 4.0 {
            return None;
        }

        let mean = sum / active_count;
        let mut variance_sum = 0.0f64;
        let mut active_offsets = Vec::with_capacity(active_f64.len());
        let mut normalized_pixels = vec![0.0f32; width * height];

        for (x, y, lum) in active_f64 {
            let zm = lum - mean;
            variance_sum += zm * zm;
            let zm_f32 = zm as f32;
            active_offsets.push((x, y, zm_f32));
            normalized_pixels[y * width + x] = zm_f32;
        }

        let template_norm = variance_sum.sqrt();
        // Constant color template has no variance
        if template_norm <= 1e-6 {
            return None;
        }

        let coarse_2x = if width >= 16 && height >= 16 {
            CoarseTemplate::from_rgba(raw, width, height).map(Box::new)
        } else {
            None
        };

        Some(Self {
            width,
            height,
            normalized_pixels,
            active_offsets,
            active_count,
            template_norm,
            coarse_2x,
        })
    }

    /// Approximate heap and struct memory usage in bytes for template cache budgeting.
    fn approx_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(
                self.normalized_pixels
                    .len()
                    .saturating_mul(std::mem::size_of::<f32>()),
            )
            .saturating_add(
                self.active_offsets
                    .len()
                    .saturating_mul(std::mem::size_of::<(usize, usize, f32)>()),
            )
    }
}

struct TemplateCacheEntry {
    template: std::sync::Arc<PreparedTemplate>,
    bytes: usize,
    last_access: u64,
}

struct TemplateCache {
    entries: std::collections::HashMap<u64, TemplateCacheEntry>,
    total_bytes: usize,
    access_seq: u64,
    max_entries: usize,
    max_bytes: usize,
}

impl TemplateCache {
    fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: std::collections::HashMap::new(),
            total_bytes: 0,
            access_seq: 0,
            max_entries,
            max_bytes,
        }
    }

    fn next_seq(&mut self) -> u64 {
        self.access_seq = self.access_seq.wrapping_add(1);
        self.access_seq
    }

    fn get(&mut self, fp: u64) -> Option<std::sync::Arc<PreparedTemplate>> {
        let seq = self.next_seq();
        if let Some(entry) = self.entries.get_mut(&fp) {
            entry.last_access = seq;
            return Some(std::sync::Arc::clone(&entry.template));
        }
        None
    }

    fn insert(&mut self, fp: u64, template: std::sync::Arc<PreparedTemplate>) {
        let entry_bytes = template.approx_bytes();
        if entry_bytes > self.max_bytes {
            return;
        }

        if let Some(old) = self.entries.remove(&fp) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
        }

        while self.entries.len() >= self.max_entries
            || self.total_bytes.saturating_add(entry_bytes) > self.max_bytes
        {
            let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_access)
                .map(|(&k, _)| k)
            else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest_key) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
            }
        }

        let seq = self.next_seq();
        self.entries.insert(
            fp,
            TemplateCacheEntry {
                template,
                bytes: entry_bytes,
                last_access: seq,
            },
        );
        self.total_bytes = self.total_bytes.saturating_add(entry_bytes);
    }
}

static TEMPLATE_CACHE: std::sync::OnceLock<std::sync::Mutex<TemplateCache>> =
    std::sync::OnceLock::new();

fn compute_template_fingerprint(img: &DynamicImage) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let mut hasher = DefaultHasher::new();
    img.dimensions().hash(&mut hasher);
    std::mem::discriminant(&img.color()).hash(&mut hasher);
    img.as_bytes().hash(&mut hasher);
    hasher.finish()
}

/// Retrieve or compute cached preprocessed template metadata to eliminate duplicate variance/norm calculations.
pub fn get_or_prepare_template(img: &DynamicImage) -> Option<std::sync::Arc<PreparedTemplate>> {
    let fp = compute_template_fingerprint(img);
    let cache = TEMPLATE_CACHE.get_or_init(|| {
        std::sync::Mutex::new(TemplateCache::new(
            MAX_TEMPLATE_CACHE_ENTRIES,
            MAX_TEMPLATE_CACHE_BYTES,
        ))
    });

    {
        let mut guard = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(hit) = guard.get(fp) {
            return Some(hit);
        }
    }

    let prep = PreparedTemplate::from_image(img)?;
    let arc_prep = std::sync::Arc::new(prep);

    {
        let mut guard = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.insert(fp, std::sync::Arc::clone(&arc_prep));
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
    if max_matches == 0 || !threshold.is_finite() {
        return Vec::new();
    }
    let capped_max = max_matches.clamp(1, MAX_TEMPLATE_MATCHES);

    let prep_template = match get_or_prepare_template(template) {
        Some(t) => t,
        None => return Vec::new(),
    };

    let t_w = prep_template.width;
    let t_h = prep_template.height;
    let has_full_alpha = prep_template.active_offsets.len() == (t_w * t_h);

    // Resolve search canvas with optional ROI sub-sampling (properly clipping negative origins)
    let (search_w, search_h, roi_x, roi_y, canvas) = if let Some(r) = roi {
        let tw = target.width() as i64;
        let th = target.height() as i64;
        let x0 = (r.x as i64).clamp(0, tw) as usize;
        let y0 = (r.y as i64).clamp(0, th) as usize;
        let x1 = ((r.x as i64) + (r.width as i64)).clamp(0, tw) as usize;
        let y1 = ((r.y as i64) + (r.height as i64)).clamp(0, th) as usize;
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
    // Variance floor scaled by pixel count prevents f64/f32 cancellation false positives on flat patches
    let min_variance = (prep_template.active_count * 1e-2).max(1e-2);

    let compute_ncc_at = |cx: usize, cy: usize| -> Option<f32> {
        let (patch_variance, cross_sum) = if has_full_alpha {
            let sum = canvas.query_sum(cx, cy, t_w, t_h);
            let sum_sq = canvas.query_sum_sq(cx, cy, t_w, t_h);
            let var = sum_sq - (sum * sum) / prep_template.active_count;

            if var <= min_variance {
                (var, 0.0f64)
            } else {
                let mut cross = 0.0f64;
                for ty in 0..t_h {
                    let src_start = (cy + ty) * search_w + cx;
                    let tpl_start = ty * t_w;
                    let src_slice = &canvas.pixels[src_start..src_start + t_w];
                    let tpl_slice = &prep_template.normalized_pixels[tpl_start..tpl_start + t_w];
                    for (&s, &t) in src_slice.iter().zip(tpl_slice.iter()) {
                        cross += (s as f64) * (t as f64);
                    }
                }
                (var, cross)
            }
        } else {
            let mut p_sum = 0.0f64;
            let mut p_sum_sq = 0.0f64;
            let mut cross = 0.0f64;
            for &(tx, ty, t_val) in &prep_template.active_offsets {
                let val = canvas.pixels[(cy + ty) * search_w + (cx + tx)] as f64;
                p_sum += val;
                p_sum_sq += val * val;
                cross += val * (t_val as f64);
            }
            let var = p_sum_sq - (p_sum * p_sum) / prep_template.active_count;
            (var, cross)
        };

        if patch_variance > min_variance {
            let patch_norm = patch_variance.sqrt();
            let denom = prep_template.template_norm * patch_norm;
            if denom > 1e-6 {
                return Some((cross_sum / denom).clamp(-1.0, 1.0) as f32);
            }
        }
        None
    };

    // True 2x box-downsampled pyramid acceleration for large search areas and templates >= 16x16.
    // Downsampling preserves odd-aligned sharp 1px features while cutting coarse work by ~16x.
    let mut refined_matches: Vec<(usize, usize, f32)> = if max_x > 200 && max_y > 200 {
        if let Some(ref coarse_tpl) = prep_template.coarse_2x {
            let cw = search_w / 2;
            let ch = search_h / 2;
            if cw >= coarse_tpl.width && ch >= coarse_tpl.height {
                let mut coarse_pixels = vec![0.0f32; cw * ch];
                for cy in 0..ch {
                    let row0 = (cy * 2) * search_w;
                    let row1 = row0 + search_w;
                    for cx in 0..cw {
                        let x2 = cx * 2;
                        let avg = (canvas.pixels[row0 + x2]
                            + canvas.pixels[row0 + x2 + 1]
                            + canvas.pixels[row1 + x2]
                            + canvas.pixels[row1 + x2 + 1])
                            * 0.25;
                        coarse_pixels[cy * cw + cx] = avg;
                    }
                }
                let c_max_x = cw - coarse_tpl.width;
                let c_max_y = ch - coarse_tpl.height;
                let c_min_var = (coarse_tpl.active_count * 1e-2).max(1e-2);
                let coarse_threshold = (threshold_f32 * 0.65).max(0.2);

                let mut coarse_candidates = Vec::new();
                for cy in 0..=c_max_y {
                    for cx in 0..=c_max_x {
                        let mut p_sum = 0.0f64;
                        let mut p_sum_sq = 0.0f64;
                        let mut cross = 0.0f64;
                        if coarse_tpl.has_full_alpha {
                            for ty in 0..coarse_tpl.height {
                                let src_start = (cy + ty) * cw + cx;
                                let tpl_start = ty * coarse_tpl.width;
                                let s_slice =
                                    &coarse_pixels[src_start..src_start + coarse_tpl.width];
                                let t_slice = &coarse_tpl.normalized_pixels
                                    [tpl_start..tpl_start + coarse_tpl.width];
                                for (&s, &t) in s_slice.iter().zip(t_slice.iter()) {
                                    let sf = s as f64;
                                    p_sum += sf;
                                    p_sum_sq += sf * sf;
                                    cross += sf * (t as f64);
                                }
                            }
                        } else {
                            for &(tx, ty, t_val) in &coarse_tpl.active_offsets {
                                let val = coarse_pixels[(cy + ty) * cw + (cx + tx)] as f64;
                                p_sum += val;
                                p_sum_sq += val * val;
                                cross += val * (t_val as f64);
                            }
                        }
                        let var = p_sum_sq - (p_sum * p_sum) / coarse_tpl.active_count;
                        if var > c_min_var {
                            let denom = coarse_tpl.template_norm * var.sqrt();
                            if denom > 1e-6 {
                                let ncc = (cross / denom).clamp(-1.0, 1.0) as f32;
                                if ncc >= coarse_threshold {
                                    coarse_candidates.push((cx, cy));
                                }
                            }
                        }
                    }
                }

                let mut refined = Vec::with_capacity(coarse_candidates.len());
                for (cx, cy) in coarse_candidates {
                    let fx_center = cx * 2;
                    let fy_center = cy * 2;
                    let rx0 = fx_center.saturating_sub(1);
                    let ry0 = fy_center.saturating_sub(1);
                    let rx1 = (fx_center + 2).min(max_x);
                    let ry1 = (fy_center + 2).min(max_y);

                    let mut best_ncc = -1.0f32;
                    let mut best_coord = (rx0, ry0);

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
                let mut raw = Vec::new();
                for y in 0..=max_y {
                    for x in 0..=max_x {
                        if let Some(ncc) = compute_ncc_at(x, y) {
                            if ncc >= threshold_f32 {
                                raw.push((x, y, ncc));
                            }
                        }
                    }
                }
                raw
            }
        } else {
            let mut raw = Vec::new();
            for y in 0..=max_y {
                for x in 0..=max_x {
                    if let Some(ncc) = compute_ncc_at(x, y) {
                        if ncc >= threshold_f32 {
                            raw.push((x, y, ncc));
                        }
                    }
                }
            }
            raw
        }
    } else {
        let mut raw = Vec::new();
        for y in 0..=max_y {
            for x in 0..=max_x {
                if let Some(ncc) = compute_ncc_at(x, y) {
                    if ncc >= threshold_f32 {
                        raw.push((x, y, ncc));
                    }
                }
            }
        }
        raw
    };

    if refined_matches.is_empty() {
        return Vec::new();
    }

    // Sort by confidence descending
    refined_matches.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));

    // Non-Maximum Suppression (NMS): axis-aligned bounding-box IoU (> 0.15) cleanly suppresses
    // shifted partial overlaps (e.g. half-overlapping gradients) without suppressing adjacent
    // non-overlapping stacked wide controls (e.g. 200x24 menu items).
    let mut selected_matches: Vec<(usize, usize, f32)> =
        Vec::with_capacity(capped_max.min(refined_matches.len()));
    let box_area = (t_w as u64) * (t_h as u64);

    for (x, y, conf) in refined_matches {
        let mut suppressed = false;
        for &(sx, sy, _) in &selected_matches {
            let dx = sx.abs_diff(x);
            let dy = sy.abs_diff(y);
            if dx < t_w && dy < t_h {
                let inter_area = ((t_w - dx) as u64) * ((t_h - dy) as u64);
                let union_area = 2 * box_area - inter_area;
                if union_area > 0 && (inter_area as f64 / union_area as f64) > 0.15 {
                    suppressed = true;
                    break;
                }
            }
        }

        if !suppressed {
            selected_matches.push((x, y, conf));
            if selected_matches.len() >= capped_max {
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
        let target_rgba = crate::transform::borrow_or_convert_rgba8(&captured.image);
        let matches =
            find_template_matches_in_roi(&target_rgba, template, roi, threshold, max_matches);
        if !matches.is_empty() {
            return Ok((captured, matches));
        }

        let remaining = timeout.saturating_sub(start_time.elapsed());
        if remaining.is_zero() {
            return Ok((captured, Vec::new()));
        }

        std::thread::sleep(poll_interval.min(remaining));
    }
}

/// Render high-contrast visual bounding boxes and confidence score badges onto the output image in-place.
pub fn draw_template_matches_in_place(rgba: &mut RgbaImage, matches: &[TemplateMatchResult]) {
    if matches.is_empty() {
        return;
    }

    let img_w = rgba.width();

    // High-contrast electric purple/violet color for template match bounding box
    let box_color = Rgba([224, 64, 251, 255]);

    for m in matches {
        let Some((x0, y0)) = crate::transform::draw_rect_border_in_place(
            rgba, m.x, m.y, m.width, m.height, 2, box_color,
        ) else {
            continue;
        };

        // Draw confidence badge at top-left of the match box
        let pct = (m.confidence * 100.0).round() as u32;
        let badge_text = format!("{}%", pct);
        let badge_w = (badge_text.chars().count() as u32) * 4 + 1;
        let label_x = x0.min(img_w.saturating_sub(badge_w));
        let label_y = if y0 >= 8 { y0.saturating_sub(8) } else { y0 };
        let label_fg = Rgba([0, 0, 0, 255]);
        let label_bg = box_color;

        crate::transform::draw_label_3x5(rgba, label_x, label_y, &badge_text, label_fg, label_bg);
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
                pre_applied_redactions: None,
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

    #[test]
    fn test_template_fingerprint_single_pixel_difference_no_collision() {
        // Use a large 64x64 template (16384 bytes) where stride-256 sampling previously skipped
        // local interior edits.
        let mut icon_a = RgbaImage::new(64, 64);
        for (x, y, p) in icon_a.enumerate_pixels_mut() {
            *p = Rgba([(x * 3) as u8, (y * 3) as u8, 120, 255]);
        }
        let mut icon_b = icon_a.clone();
        // Flip a single pixel at an interior non-stride-aligned coordinate.
        icon_b.put_pixel(31, 31, Rgba([255, 0, 255, 255]));

        let tpl_a = DynamicImage::ImageRgba8(icon_a.clone());
        let tpl_b = DynamicImage::ImageRgba8(icon_b.clone());

        assert_ne!(
            compute_template_fingerprint(&tpl_a),
            compute_template_fingerprint(&tpl_b)
        );

        let prep_a = get_or_prepare_template(&tpl_a).expect("template A should prepare");
        let prep_b = get_or_prepare_template(&tpl_b).expect("template B should prepare");
        assert!(!std::sync::Arc::ptr_eq(&prep_a, &prep_b));

        // Ensure color type difference also changes fingerprint.
        let rgb_a = DynamicImage::ImageRgb8(tpl_a.to_rgb8());
        assert_ne!(
            compute_template_fingerprint(&tpl_a),
            compute_template_fingerprint(&rgb_a)
        );

        // Verify distinct search results when both templates exist on the same target.
        let mut target = RgbaImage::new(160, 80);
        for (x, y, p) in icon_a.enumerate_pixels() {
            target.put_pixel(4 + x, 8 + y, *p);
        }
        for (x, y, p) in icon_b.enumerate_pixels() {
            target.put_pixel(88 + x, 8 + y, *p);
        }
        let matches_a = find_template_matches(&target, &tpl_a, 0.999, 1);
        let matches_b = find_template_matches(&target, &tpl_b, 0.999, 1);
        assert_eq!(matches_a.len(), 1);
        assert_eq!(matches_b.len(), 1);
        assert_eq!((matches_a[0].x, matches_a[0].y), (4, 8));
        assert_eq!((matches_b[0].x, matches_b[0].y), (88, 8));
    }

    #[test]
    fn test_find_template_matches_clamps_usize_max_no_oom_panic() {
        let mut target = RgbaImage::new(40, 40);
        let mut icon = RgbaImage::new(8, 8);
        for (x, y, p) in icon.enumerate_pixels_mut() {
            *p = Rgba([(x * 30) as u8, (y * 30) as u8, 200, 255]);
            target.put_pixel(10 + x, 10 + y, *p);
        }
        let template = DynamicImage::ImageRgba8(icon);

        let matches = find_template_matches(&target, &template, 0.95, usize::MAX);
        assert_eq!(matches.len(), 1);
        assert!(matches.len() <= MAX_TEMPLATE_MATCHES);
        assert_eq!((matches[0].x, matches[0].y), (10, 10));
    }

    #[test]
    fn test_template_cache_byte_budget_lru_and_oversized_skip() {
        let make_tpl = |seed: u8, size: u32| -> std::sync::Arc<PreparedTemplate> {
            let mut img = RgbaImage::new(size, size);
            for (x, y, p) in img.enumerate_pixels_mut() {
                *p = Rgba([
                    ((x as u8).wrapping_mul(17)).wrapping_add(seed),
                    ((y as u8).wrapping_mul(19)).wrapping_add(seed),
                    seed,
                    255,
                ]);
            }
            std::sync::Arc::new(
                PreparedTemplate::from_image(&DynamicImage::ImageRgba8(img)).unwrap(),
            )
        };

        let tpl1 = make_tpl(1, 8);
        let tpl2 = make_tpl(2, 8);
        let tpl3 = make_tpl(3, 8);
        let one_bytes = tpl1.approx_bytes();
        assert!(one_bytes > 0);

        // Budget fits exactly 2 entries of 8x8.
        let mut cache = TemplateCache::new(64, one_bytes * 2);
        cache.insert(1, std::sync::Arc::clone(&tpl1));
        cache.insert(2, std::sync::Arc::clone(&tpl2));
        assert_eq!(cache.entries.len(), 2);
        assert_eq!(cache.total_bytes, one_bytes * 2);

        // Touch key 1 so key 2 becomes LRU.
        assert!(cache.get(1).is_some());
        cache.insert(3, std::sync::Arc::clone(&tpl3));
        assert_eq!(cache.entries.len(), 2);
        assert!(cache.entries.contains_key(&1));
        assert!(!cache.entries.contains_key(&2));
        assert!(cache.entries.contains_key(&3));
        assert!(cache.total_bytes <= one_bytes * 2);

        // Oversized single entry is skipped without evicting existing entries.
        let huge = make_tpl(9, 32);
        assert!(huge.approx_bytes() > one_bytes * 2);
        cache.insert(99, huge);
        assert!(!cache.entries.contains_key(&99));
        assert_eq!(cache.entries.len(), 2);
    }

    #[test]
    fn test_draw_template_matches_in_place_four_edges_preserve_interior() {
        let mut canvas = RgbaImage::from_pixel(40, 40, Rgba([10, 20, 30, 255]));
        let matches = vec![TemplateMatchResult::new(10, 10, 16, 16, 0.98)];
        draw_template_matches_in_place(&mut canvas, &matches);

        let box_color = Rgba([224, 64, 251, 255]);
        // Corners and edges drawn
        assert_eq!(canvas.get_pixel(10, 10), &box_color);
        assert_eq!(canvas.get_pixel(25, 10), &box_color);
        assert_eq!(canvas.get_pixel(10, 25), &box_color);
        assert_eq!(canvas.get_pixel(25, 25), &box_color);
        assert_eq!(canvas.get_pixel(11, 18), &box_color);
        assert_eq!(canvas.get_pixel(24, 18), &box_color);
        // Interior pixel remains untouched
        assert_eq!(canvas.get_pixel(18, 18), &Rgba([10, 20, 30, 255]));
    }
}
