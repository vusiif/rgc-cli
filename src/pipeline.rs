#![forbid(unsafe_code)]

//! Unified image processing and transformation pipeline for CLI and MCP servers.
//!
//! Centralizes all image transform stages into a single deterministic execution order:
//! 1. Cursor resolution and tracking (with optional cursor overlay)
//! 2. Privacy redaction (window/region masking on raw canvas)
//! 3. Downscaling / maxDimension resizing
//! 4. Visual diff comparison and optional diff-bounding-box cropping
//! 5. Diff change highlighting
//! 6. Visual grounding grid overlay
//! 7. Watermark and tag badge overlay
//! 8. Set-of-Mark (SoM) interactive UI element detection & overlay
//! 9. Action verification click markers and drag trajectories
//! 10. CoordinateTransform synthesis with bidirectional mapping across all metadata

use std::sync::Arc;

use image::{DynamicImage, RgbaImage};

use crate::action::{self, ClickMarker, DragMarker};
use crate::api::{ApiError, CursorInfo, ErrorCode, UiElement};
use crate::capture;
use crate::cli::{CoordMode, MaskRegion, MaskWindow};
use crate::coords::{
    platform_screen_coord_space, CoordinateSpaceInfo, CoordinateTransform, ScreenCoordSpace,
};
use crate::output;
use crate::som;
use crate::transform::{self, DiffResult};

/// A physical-pixel privacy redaction rectangle `(x, y, width, height, effect)`.
pub type RedactionRect = (u32, u32, u32, u32, crate::cli::MaskEffect);

/// Configuration options controlling all processing stages of the pipeline.
#[derive(Debug, Clone, Default)]
pub struct PipelineOptions {
    pub cursor: bool,
    pub highlight_cursor: bool,
    pub manual_masks: Vec<MaskRegion>,
    pub mask_windows: Vec<MaskWindow>,
    pub exclude_windows: Vec<String>,
    pub allow_missing_mask: bool,
    /// When `Some`, privacy redactions were already applied to `raw_image` (e.g., during a wait loop).
    /// Stage 2 skips re-redacting pixels (preventing double blur/pixelate) while forwarding these
    /// rectangles (adjusted for any `around_cursor` crop) to Stage 5 UIA filtering alongside
    /// `mask_windows` and `exclude_windows`.
    pub pre_applied_redactions: Option<Vec<RedactionRect>>,
    pub coords_mode: CoordMode,
    pub scale: Option<f64>,
    pub max_dimension: Option<u32>,
    pub diff_ref: Option<DynamicImage>,
    /// Optional shared reference image to avoid deep-cloning cached baselines across frames.
    pub diff_ref_arc: Option<Arc<DynamicImage>>,
    /// Retain the sanitized/scaled Stage 3 image (pre-diff-crop and pre-overlays) in `PipelineResult::pre_diff_image` when post-Stage-3 mutations occur.
    pub retain_pre_diff_image: bool,
    pub diff_threshold: u8,
    pub crop_changed: bool,
    pub highlight_diff: bool,
    pub grid: Option<u32>,
    pub timestamp: bool,
    pub tag: Option<String>,
    pub som: bool,
    pub som_threshold: u8,
    pub som_max_elements: usize,
    pub accessibility: bool,
    pub a11y_nodes_override: Option<Vec<crate::accessibility::AccessibilityNode>>,
    pub template_match: Option<crate::template::TemplateMatchOptions>,
    pub clicks: Vec<ClickMarker>,
    pub drags: Vec<DragMarker>,
    /// Optional crop radius around the mouse cursor in pixels.
    pub around_cursor: Option<u32>,
    /// Optional cursor position override (useful for deterministic tests).
    pub global_cursor_override: Option<(i32, i32)>,
    /// Optional OS screen coordinate space override (defaults to `platform_screen_coord_space()`).
    pub screen_coord_space_override: Option<ScreenCoordSpace>,
    /// Platform window ID / HWND when capturing a specific window (for scoped OS accessibility queries).
    pub target_window_id: Option<u32>,
    /// Backend capture path used to acquire the raw frame.
    pub capture_method: Option<capture::CaptureMethod>,
    /// Non-fatal warnings emitted during capture (e.g. monitor-crop fallback notice).
    pub warnings: Vec<String>,
}

/// Output payload from the unified image processing pipeline.
#[derive(Debug)]
pub struct PipelineResult {
    pub image: DynamicImage,
    /// Present only when `retain_pre_diff_image` was true and post-Stage-3 cropping or overlays modified the image.
    pub pre_diff_image: Option<DynamicImage>,
    pub cursor: Option<CursorInfo>,
    pub diff: Option<DiffResult>,
    pub elements: Option<Vec<UiElement>>,
    pub matches: Option<Vec<crate::api::TemplateMatchResult>>,
    pub clicks: Option<Vec<ClickMarker>>,
    pub drags: Option<Vec<DragMarker>>,
    pub transform: CoordinateTransform,
    pub coordinates: CoordinateSpaceInfo,
    pub capture_method: Option<capture::CaptureMethod>,
    pub warnings: Vec<String>,
}

/// Lightweight configuration for processing individual frames in continuous recordings.
#[derive(Debug, Clone, Default)]
pub struct RecordingFrameOptions {
    pub cursor: bool,
    pub highlight_cursor: bool,
    pub manual_masks: Vec<MaskRegion>,
    pub mask_windows: Vec<MaskWindow>,
    pub exclude_windows: Vec<String>,
    pub allow_missing_mask: bool,
    pub coords_mode: CoordMode,
    pub scale: Option<f64>,
    pub max_dimension: Option<u32>,
    pub grid: Option<u32>,
    pub timestamp: bool,
    pub tag: Option<String>,
    pub som: bool,
    pub som_threshold: u8,
    pub som_max_elements: usize,
}

/// Compute the OS screen bounding rectangle `(x, y, width, height)` covered by the captured
/// canvas in the transform's native OS screen coordinate space (accounting for `crop_offset` and
/// `screen_coord_scale()` without dividing physical Windows/Linux bounds by display DPI).
pub fn compute_a11y_screen_bounds(transform: &CoordinateTransform) -> (i32, i32, u32, u32) {
    let (bounds_x, bounds_y) = transform.canvas_to_screen(0, 0);
    let scale = transform.screen_coord_scale();
    let screen_w = (transform.canvas_size.0 as f64 / scale).round().max(0.0) as u32;
    let screen_h = (transform.canvas_size.1 as f64 / scale).round().max(0.0) as u32;
    (bounds_x, bounds_y, screen_w, screen_h)
}

fn resolve_effective_max_dimension(
    requested: Option<u32>,
    security_cap: Option<u32>,
) -> Option<u32> {
    match (
        requested.filter(|&d| d > 0),
        security_cap.filter(|&d| d > 0),
    ) {
        (Some(req), Some(cap)) => Some(req.min(cap)),
        (Some(req), None) => Some(req),
        (None, Some(cap)) => Some(cap),
        (None, None) => None,
    }
}

/// Apply Stage 3 scaling and max-dimension resizing while guaranteeing that
/// `security_max_dimension` acts as an unbypassable hard upper cap (even when `scale` is set).
fn apply_stage3_resize(
    image: DynamicImage,
    scale: Option<f64>,
    requested_max_dimension: Option<u32>,
    security_max_dimension: Option<u32>,
) -> DynamicImage {
    let effective_max_dim =
        resolve_effective_max_dimension(requested_max_dimension, security_max_dimension);

    let mut current = if let Some(factor) = scale {
        if let Some(cap) = effective_max_dim {
            let max_side = image.width().max(image.height());
            if max_side > 0 {
                let capped_factor = factor.min(cap as f64 / max_side as f64);
                output::apply_image_transforms(image, Some(capped_factor), None)
            } else {
                image
            }
        } else {
            output::apply_image_transforms(image, Some(factor), None)
        }
    } else {
        output::apply_image_transforms(image, None, effective_max_dim)
    };

    if let Some(cap) = effective_max_dim {
        if current.width() > cap || current.height() > cap {
            current = output::apply_image_transforms(current, None, Some(cap));
        }
    }

    current
}

#[allow(clippy::too_many_arguments)]
fn apply_privacy_redactions(
    rgba: &mut RgbaImage,
    scale_factor: f32,
    crop_offset: (u32, u32),
    monitor_origin: Option<(i32, i32)>,
    coords_mode: CoordMode,
    manual_masks: &[MaskRegion],
    mask_windows: &[MaskWindow],
    exclude_windows: &[String],
    allow_missing_mask: bool,
) -> Result<Vec<RedactionRect>, ApiError> {
    let mut combined_mask_windows = mask_windows.to_vec();
    for query in exclude_windows {
        combined_mask_windows.push(MaskWindow {
            query: query.clone(),
            effect: crate::cli::MaskEffect::Blackout,
        });
    }

    if manual_masks.is_empty() && combined_mask_windows.is_empty() {
        return Ok(Vec::new());
    }

    let windows = if !combined_mask_windows.is_empty() {
        match capture::get_windows() {
            Ok(w) => Some(w),
            Err(e) => {
                if !allow_missing_mask {
                    return Err(ApiError::from(
                        capture::CaptureError::MaskWindowResolutionFailed {
                            query: combined_mask_windows[0].query.clone(),
                            reason: format!("Failed to enumerate desktop windows: {e}"),
                        },
                    ));
                }
                log::warn!(
                    "Failed to enumerate desktop windows for privacy redaction ({e}); skipping window masks because allow_missing_mask is enabled"
                );
                None
            }
        }
    } else {
        None
    };
    let redactions = capture::build_redactions(
        rgba.width(),
        rgba.height(),
        scale_factor,
        crop_offset,
        monitor_origin,
        coords_mode,
        manual_masks,
        &combined_mask_windows,
        windows.as_deref(),
        allow_missing_mask,
    )?;
    for &(x, y, w, h, effect) in &redactions {
        transform::apply_redaction(rgba, x, y, w, h, effect);
    }
    Ok(redactions)
}

/// Sanitize a raw captured frame by applying all configured privacy redactions (manual mask
/// regions, masked windows, and excluded windows) before diffing, wait loops, or template matching,
/// returning both the sanitized image and the applied physical-pixel redaction rectangles.
pub fn sanitize_raw_frame_with_redactions(
    image: DynamicImage,
    scale_factor: f32,
    crop_offset: (u32, u32),
    monitor_origin: Option<(i32, i32)>,
    coords_mode: CoordMode,
    policy: &crate::config::PrivacyPolicy,
) -> Result<(DynamicImage, Vec<RedactionRect>), ApiError> {
    if policy.mask_regions.is_empty()
        && policy.mask_windows.is_empty()
        && policy.exclude_windows.is_empty()
    {
        return Ok((image, Vec::new()));
    }

    let mut rgba = image.into_rgba8();
    let redactions = apply_privacy_redactions(
        &mut rgba,
        scale_factor,
        crop_offset,
        monitor_origin,
        coords_mode,
        &policy.mask_regions,
        &policy.mask_windows,
        &policy.exclude_windows,
        policy.allow_missing_mask,
    )?;
    Ok((DynamicImage::ImageRgba8(rgba), redactions))
}

/// Sanitize a raw captured frame by applying all configured privacy redactions (manual mask
/// regions, masked windows, and excluded windows) before diffing, wait loops, or template matching.
pub fn sanitize_raw_frame(
    image: DynamicImage,
    scale_factor: f32,
    crop_offset: (u32, u32),
    monitor_origin: Option<(i32, i32)>,
    coords_mode: CoordMode,
    policy: &crate::config::PrivacyPolicy,
) -> Result<DynamicImage, ApiError> {
    sanitize_raw_frame_with_redactions(
        image,
        scale_factor,
        crop_offset,
        monitor_origin,
        coords_mode,
        policy,
    )
    .map(|(img, _)| img)
}

fn shift_redactions_for_crop(
    redactions: &[RedactionRect],
    crop_x: u32,
    crop_y: u32,
    canvas_w: u32,
    canvas_h: u32,
) -> Vec<RedactionRect> {
    redactions
        .iter()
        .filter_map(|&(rx, ry, rw, rh, effect)| {
            let x0 = rx.max(crop_x);
            let y0 = ry.max(crop_y);
            let x1 = rx.saturating_add(rw).min(crop_x.saturating_add(canvas_w));
            let y1 = ry.saturating_add(rh).min(crop_y.saturating_add(canvas_h));
            if x1 > x0 && y1 > y0 {
                Some((x0 - crop_x, y0 - crop_y, x1 - x0, y1 - y0, effect))
            } else {
                None
            }
        })
        .collect()
}

/// Execute the unified capture pipeline on raw captured canvas.
pub fn execute_image_pipeline(
    raw_image: DynamicImage,
    scale_factor: f32,
    crop_offset: (u32, u32),
    monitor_origin: Option<(i32, i32)>,
    options: &PipelineOptions,
) -> Result<PipelineResult, ApiError> {
    let mut canvas_w = raw_image.width();
    let mut canvas_h = raw_image.height();
    let origin = monitor_origin.unwrap_or((0, 0));
    let screen_coord_space = options
        .screen_coord_space_override
        .unwrap_or_else(platform_screen_coord_space);

    // Stage 1: Resolve mouse cursor on unscaled raw canvas
    let global_cursor = options
        .global_cursor_override
        .or_else(capture::get_global_cursor_position);

    let raw_canvas_cursor = capture::resolve_cursor_on_canvas_in_space(
        global_cursor,
        origin,
        scale_factor,
        crop_offset,
        (canvas_w, canvas_h),
        screen_coord_space,
    );

    let mut rgba = raw_image.into_rgba8();
    let mut effective_crop_offset = crop_offset;
    let mut around_cursor_delta = (0u32, 0u32);
    let mut raw_canvas_cursor = raw_canvas_cursor;

    // Draw cursor overlay on raw canvas before scaling (ensures sharp cursor glyph)
    if (options.cursor || options.highlight_cursor) && raw_canvas_cursor.is_some() {
        if let Some(ref c) = raw_canvas_cursor {
            transform::draw_cursor_overlay_in_place(&mut rgba, c.x, c.y, options.highlight_cursor);
        }
    }

    // Stage 1.5: Micro-crop centered around mouse cursor if requested
    if let Some(radius) = options.around_cursor {
        let (cx, cy) = if let Some(ref c) = raw_canvas_cursor {
            if c.visible {
                (c.x, c.y)
            } else {
                return Err(ApiError::new(
                    ErrorCode::BadArgs,
                    format!(
                        "Mouse cursor at ({}, {}) is outside the captured canvas bounds ({}x{})",
                        c.x,
                        c.y,
                        rgba.width(),
                        rgba.height()
                    ),
                )
                .with_stage("around_cursor_cropping")
                .with_suggestion("Ensure mouse cursor is inside the target screen or window."));
            }
        } else {
            return Err(ApiError::new(
                ErrorCode::BadArgs,
                "Cannot crop around cursor: mouse cursor position is unavailable",
            )
            .with_stage("around_cursor_cropping")
            .with_suggestion("Verify display permissions allow querying cursor position."));
        };

        let (ac_x, ac_y, ac_w, ac_h) =
            capture::calculate_around_cursor_crop(cx, cy, radius, rgba.width(), rgba.height())?;

        rgba = image::imageops::crop_imm(&rgba, ac_x, ac_y, ac_w, ac_h).to_image();
        effective_crop_offset.0 += ac_x;
        effective_crop_offset.1 += ac_y;
        around_cursor_delta = (ac_x, ac_y);
        canvas_w = rgba.width();
        canvas_h = rgba.height();

        if let Some(ref mut c) = raw_canvas_cursor {
            c.x -= ac_x as i32;
            c.y -= ac_y as i32;
            c.canvas_x = Some(c.x);
            c.canvas_y = Some(c.y);
        }
    }

    // Stage 2: Privacy redaction masks (blackout, transparent, pixelate, blur, and excluded windows).
    // If wait-loop sanitization already redacted the raw frame, reuse its rectangles (translated for
    // any Stage 1.5 around_cursor crop) instead of re-redacting pixels a second time, while still
    // keeping `options.mask_windows` / `options.exclude_windows` intact for Stage 5 UIA filtering.
    let redactions = if let Some(ref pre_applied) = options.pre_applied_redactions {
        shift_redactions_for_crop(
            pre_applied,
            around_cursor_delta.0,
            around_cursor_delta.1,
            canvas_w,
            canvas_h,
        )
    } else {
        apply_privacy_redactions(
            &mut rgba,
            scale_factor,
            effective_crop_offset,
            monitor_origin,
            options.coords_mode,
            &options.manual_masks,
            &options.mask_windows,
            &options.exclude_windows,
            options.allow_missing_mask,
        )?
    };

    // Stage 3: Image scaling & hard security.max_dimension upper cap
    let security_max_dim = crate::config::get_active_config().security.max_dimension;
    let mut current_img = apply_stage3_resize(
        DynamicImage::ImageRgba8(rgba),
        options.scale,
        options.max_dimension,
        security_max_dim,
    );

    let actual_scale_x = if canvas_w > 0 {
        current_img.width() as f64 / canvas_w as f64
    } else {
        1.0
    };
    let actual_scale_y = if canvas_h > 0 {
        current_img.height() as f64 / canvas_h as f64
    } else {
        1.0
    };

    // Stage 4: Visual diff comparison against reference image
    let mut diff_crop_offset = (0u32, 0u32);
    let effective_diff_ref = options
        .diff_ref_arc
        .as_deref()
        .or(options.diff_ref.as_ref());
    let diff_result = effective_diff_ref.map(|ref_image| {
        output::calculate_image_diff(&current_img, ref_image, options.diff_threshold)
    });

    let will_crop =
        options.crop_changed && diff_result.as_ref().and_then(|d| d.bbox.as_ref()).is_some();
    let will_draw_highlight =
        options.highlight_diff && diff_result.as_ref().and_then(|d| d.bbox.as_ref()).is_some();
    let will_mutate_post_stage3 = will_crop
        || will_draw_highlight
        || options.grid.is_some()
        || options.timestamp
        || options.tag.is_some()
        || options.som
        || options.template_match.as_ref().is_some_and(|t| t.highlight)
        || !options.clicks.is_empty()
        || !options.drags.is_empty();

    let pre_diff_image = if options.retain_pre_diff_image && will_mutate_post_stage3 {
        Some(current_img.clone())
    } else {
        None
    };

    if will_crop {
        if let Some(bbox) = diff_result.as_ref().and_then(|d| d.bbox.as_ref()) {
            let padding = 8u32;
            diff_crop_offset = (
                bbox.x.saturating_sub(padding),
                bbox.y.saturating_sub(padding),
            );
            current_img = output::crop_to_diff_bbox(current_img, bbox, padding);
        }
    }

    let mut rgba = current_img.into_rgba8();

    // Construct final CoordinateTransform before detection & overlays so all analytical stages
    // map coordinates accurately against the clean post-resize / post-diff-crop image.
    let transform = CoordinateTransform::new(
        origin,
        scale_factor,
        effective_crop_offset,
        actual_scale_x,
        diff_crop_offset,
        (canvas_w, canvas_h),
        (rgba.width(), rgba.height()),
    )
    .with_image_scale_y(actual_scale_y)
    .with_screen_coord_space(screen_coord_space);

    // Stage 5 (Analysis): Set-of-Mark (SoM) UI element detection & OS accessibility fusion
    // Executed on the clean buffer BEFORE visual overlays (grid, diff box, watermark) so
    // synthetic overlay lines/text never pollute edge detection or template matching.
    // Supports `--som` alone, `--accessibility` alone, or both fused together.
    let detected_elements = if options.som || options.accessibility {
        let mut elements = if options.som {
            let effective_som_threshold = if options.som_threshold == 0 {
                25
            } else {
                options.som_threshold
            };
            let effective_som_max = if options.som_max_elements == 0 {
                50
            } else {
                options.som_max_elements
            };
            let mut elems = som::detect_ui_elements_from_rgba(
                &rgba,
                effective_som_threshold,
                effective_som_max,
            );

            // Enrich each detected UI element with exact global OS desktop coordinates
            for elem in &mut elems {
                let (screen_cx, screen_cy) =
                    transform.image_to_screen(elem.center_x, elem.center_y);
                let (screen_tl_x, screen_tl_y) = transform.image_to_screen(elem.x, elem.y);
                elem.screen_center_x = Some(screen_cx);
                elem.screen_center_y = Some(screen_cy);
                elem.screen_x = Some(screen_tl_x);
                elem.screen_y = Some(screen_tl_y);
            }
            elems
        } else {
            Vec::new()
        };

        // Spatial fusion with OS accessibility semantics (exclude BOTH exclude_windows & mask_windows)
        if options.accessibility {
            let mut excluded_a11y_queries: Vec<String> = options.exclude_windows.clone();
            for mw in &options.mask_windows {
                excluded_a11y_queries.push(mw.query.clone());
            }

            let a11y_nodes = if let Some(ref override_nodes) = options.a11y_nodes_override {
                override_nodes.clone()
            } else {
                let a11y_screen_bounds = compute_a11y_screen_bounds(&transform);
                log::debug!(
                    "Querying OS accessibility nodes for bounds={:?}, target_window_id={:?}",
                    a11y_screen_bounds,
                    options.target_window_id
                );
                crate::accessibility::query_system_accessibility_nodes_filtered(
                    Some(a11y_screen_bounds),
                    options.target_window_id,
                    &excluded_a11y_queries,
                )
            };

            let a11y_nodes = crate::accessibility::filter_redacted_a11y_nodes(
                a11y_nodes,
                &redactions,
                &transform,
                &excluded_a11y_queries,
            );

            crate::accessibility::fuse_accessibility_and_vision(
                &mut elements,
                &a11y_nodes,
                &transform,
                true,
            );
        }

        Some(elements)
    } else {
        None
    };

    // Stage 6 (Analysis): Visual template/icon matching on clean buffer BEFORE painting overlays
    let template_matches = if let Some(ref tpl_opts) = options.template_match {
        let mut matches = crate::template::find_template_matches(
            &rgba,
            &tpl_opts.template,
            tpl_opts.threshold,
            tpl_opts.max_matches,
        );
        crate::template::enrich_matches_with_coordinates(&mut matches, &transform);
        Some(matches)
    } else {
        None
    };

    // Stage 7 (Overlays): Diff highlight, grounding grid, watermark, SoM badges, template boxes, action markers
    if options.highlight_diff {
        if let Some(ref diff) = diff_result {
            if let Some(ref bbox) = diff.bbox {
                let local_bbox = transform::DiffBBox {
                    x: bbox.x.saturating_sub(diff_crop_offset.0),
                    y: bbox.y.saturating_sub(diff_crop_offset.1),
                    width: bbox.width,
                    height: bbox.height,
                };
                output::highlight_diff_bbox_in_place(&mut rgba, &local_bbox, 2, None);
            }
        }
    }

    apply_grid_and_watermark_in_place(
        &mut rgba,
        options.grid,
        options.timestamp,
        options.tag.as_deref(),
    );

    if options.som {
        if let Some(ref elements) = detected_elements {
            som::draw_som_overlay_in_place(&mut rgba, elements);
        }
    }

    if let (Some(ref tpl_opts), Some(ref matches)) = (&options.template_match, &template_matches) {
        if tpl_opts.highlight {
            crate::template::draw_template_matches_in_place(&mut rgba, matches);
        }
    }

    // Stage 9: Action markers (clicks and drags)
    let clicks = if !options.clicks.is_empty() {
        Some(options.clicks.clone())
    } else {
        None
    };

    let drags = if !options.drags.is_empty() {
        Some(options.drags.clone())
    } else {
        None
    };

    if !options.clicks.is_empty() || !options.drags.is_empty() {
        action::draw_action_overlays_in_place(&mut rgba, &options.clicks, &options.drags);
    }

    // Stage 10: Compute final CursorInfo mapped through CoordinateTransform
    let final_cursor = if let Some((gx, gy)) = global_cursor {
        let (img_x, img_y) = transform.screen_to_image(gx, gy);
        let visible = transform.is_image_coord_visible(img_x, img_y);
        Some(CursorInfo {
            x: img_x,
            y: img_y,
            visible,
            screen_x: Some(gx),
            screen_y: Some(gy),
            canvas_x: raw_canvas_cursor.as_ref().map(|c| c.x),
            canvas_y: raw_canvas_cursor.as_ref().map(|c| c.y),
        })
    } else {
        None
    };

    let coordinates_info = transform.to_info();

    Ok(PipelineResult {
        image: DynamicImage::ImageRgba8(rgba),
        pre_diff_image,
        cursor: final_cursor,
        diff: diff_result,
        elements: detected_elements,
        matches: template_matches,
        clicks,
        drags,
        transform,
        coordinates: coordinates_info,
        capture_method: options.capture_method,
        warnings: options.warnings.clone(),
    })
}

/// Apply shared post-resize visual overlays (grounding grid and timestamp/tag watermark) in-place.
fn apply_grid_and_watermark_in_place(
    rgba: &mut RgbaImage,
    grid: Option<u32>,
    timestamp: bool,
    tag: Option<&str>,
) {
    if let Some(grid_step) = grid {
        output::apply_grid_overlay_in_place(rgba, grid_step);
    }
    if timestamp || tag.is_some() {
        let ts_str =
            timestamp.then(|| chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string());
        output::apply_watermark_and_tag_in_place(
            rgba,
            ts_str.as_deref(),
            tag,
            output::WatermarkPosition::BottomRight,
        );
    }
}

/// Process a single recording frame through cursor, redaction, scaling, grid, watermark, and SoM.
pub fn process_recording_frame(
    raw_rgba: &mut RgbaImage,
    scale_factor: f32,
    crop_offset: (u32, u32),
    monitor_origin: Option<(i32, i32)>,
    options: &RecordingFrameOptions,
) -> Result<DynamicImage, ApiError> {
    let canvas_w = raw_rgba.width();
    let canvas_h = raw_rgba.height();
    let origin = monitor_origin.unwrap_or((0, 0));

    // 1. Cursor overlay
    if options.cursor || options.highlight_cursor {
        let global_cursor = capture::get_global_cursor_position();
        if let Some(cursor_info) = capture::resolve_cursor_on_canvas_in_space(
            global_cursor,
            origin,
            scale_factor,
            crop_offset,
            (canvas_w, canvas_h),
            platform_screen_coord_space(),
        ) {
            transform::draw_cursor_overlay_in_place(
                raw_rgba,
                cursor_info.x,
                cursor_info.y,
                options.highlight_cursor,
            );
        }
    }

    // 2. Privacy redaction masks (blackout, transparent, pixelate, blur, and excluded windows)
    let _redactions = apply_privacy_redactions(
        raw_rgba,
        scale_factor,
        crop_offset,
        monitor_origin,
        options.coords_mode,
        &options.manual_masks,
        &options.mask_windows,
        &options.exclude_windows,
        options.allow_missing_mask,
    )?;

    // 3. Scaling / Max dimension (enforcing active security.max_dimension hard cap)
    let security_max_dim = crate::config::get_active_config().security.max_dimension;
    let effective_max_dim =
        resolve_effective_max_dimension(options.max_dimension, security_max_dim);
    let mut rgba = if options.scale.is_some() || effective_max_dim.is_some() {
        apply_stage3_resize(
            DynamicImage::ImageRgba8(std::mem::take(raw_rgba)),
            options.scale,
            options.max_dimension,
            security_max_dim,
        )
        .into_rgba8()
    } else {
        std::mem::take(raw_rgba)
    };

    // 4-5. Grid overlay and watermark/tag badge
    apply_grid_and_watermark_in_place(
        &mut rgba,
        options.grid,
        options.timestamp,
        options.tag.as_deref(),
    );

    // 6. Set-of-Mark (SoM)
    if options.som {
        let elements = som::detect_ui_elements_from_rgba(
            &rgba,
            options.som_threshold,
            options.som_max_elements,
        );
        som::draw_som_overlay_in_place(&mut rgba, &elements);
    }

    Ok(DynamicImage::ImageRgba8(rgba))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_execute_image_pipeline_basic() {
        let raw = DynamicImage::new_rgba8(200, 200);
        let options = PipelineOptions::default();

        let result = execute_image_pipeline(raw, 1.0, (0, 0), Some((0, 0)), &options)
            .expect("Pipeline execution should succeed");

        assert_eq!(result.image.width(), 200);
        assert_eq!(result.image.height(), 200);
        assert_eq!(result.coordinates.canvas_width, 200);
        assert_eq!(result.coordinates.output_width, 200);
    }

    #[test]
    fn test_execute_image_pipeline_with_scaling_and_cursor() {
        let raw = DynamicImage::new_rgba8(400, 400);
        let options = PipelineOptions {
            scale: Some(0.5),
            global_cursor_override: Some((100, 100)),
            ..Default::default()
        };

        let result = execute_image_pipeline(raw, 1.0, (0, 0), Some((0, 0)), &options)
            .expect("Pipeline execution with scale should succeed");

        assert_eq!(result.image.width(), 200);
        assert_eq!(result.image.height(), 200);

        let cursor = result.cursor.expect("Cursor info should be present");
        assert_eq!(cursor.screen_x, Some(100));
        assert_eq!(cursor.screen_y, Some(100));
        assert_eq!(cursor.canvas_x, Some(100));
        assert_eq!(cursor.canvas_y, Some(100));
        // On 0.5 scaled image, (100, 100) becomes (50, 50)
        assert_eq!(cursor.x, 50);
        assert_eq!(cursor.y, 50);
        assert!(cursor.visible);
    }

    #[test]
    fn test_execute_image_pipeline_som_screen_coords() {
        let mut raw = DynamicImage::new_rgba8(300, 300).into_rgba8();
        // Draw a simulated button on raw canvas
        for y in 40..80 {
            for x in 40..120 {
                raw.put_pixel(x, y, image::Rgba([200, 200, 200, 255]));
            }
        }

        let options = PipelineOptions {
            som: true,
            som_threshold: 10,
            scale: Some(0.5),
            ..Default::default()
        };

        let result = execute_image_pipeline(
            DynamicImage::ImageRgba8(raw),
            1.0,
            (0, 0),
            Some((100, 200)),
            &options,
        )
        .expect("Pipeline with SoM should succeed");

        if let Some(elements) = result.elements {
            if let Some(first) = elements.first() {
                assert!(first.screen_center_x.is_some());
                assert!(first.screen_center_y.is_some());
                assert!(first.screen_x.is_some());
                assert!(first.screen_y.is_some());
            }
        }
    }

    #[test]
    fn test_execute_image_pipeline_diff_crop_and_markers() {
        let raw = DynamicImage::new_rgba8(200, 200);
        let mut ref_rgba = raw.to_rgba8();
        // Modify a 20x20 region at (80, 80)
        for y in 80..100 {
            for x in 80..100 {
                ref_rgba.put_pixel(x, y, image::Rgba([255, 0, 0, 255]));
            }
        }

        let options = PipelineOptions {
            diff_ref: Some(DynamicImage::ImageRgba8(ref_rgba)),
            diff_threshold: 10,
            crop_changed: true,
            highlight_diff: true,
            clicks: vec![ClickMarker {
                x: 10,
                y: 10,
                label: Some("Test".to_string()),
            }],
            ..Default::default()
        };

        let result = execute_image_pipeline(raw, 1.0, (0, 0), Some((0, 0)), &options)
            .expect("Diff pipeline should succeed");

        assert!(result.diff.is_some());
        let diff = result.diff.unwrap();
        assert!(diff.changed);
        // Diff bbox was padded by 8, so (80 - 8, 80 - 8) = (72, 72)
        assert_eq!(result.coordinates.diff_crop_offset, (72, 72));
        assert!(result.clicks.is_some());
    }

    #[test]
    fn test_execute_image_pipeline_accessibility_fusion() {
        let raw = DynamicImage::new_rgba8(400, 300);
        let options = PipelineOptions {
            som: true,
            accessibility: true,
            a11y_nodes_override: Some(vec![crate::accessibility::AccessibilityNode::new(
                50,
                50,
                100,
                40,
                "Button",
                Some("OK".to_string()),
                true,
            )]),
            ..Default::default()
        };

        let result = execute_image_pipeline(raw, 1.0, (0, 0), Some((0, 0)), &options)
            .expect("Accessibility pipeline should succeed");

        assert!(result.elements.is_some());
        let elems = result.elements.unwrap();
        // Since the canvas is blank, vision finds nothing, but a11y injects the interactive Button!
        assert!(!elems.is_empty());
        let injected = elems
            .iter()
            .find(|e| e.role.as_deref() == Some("Button"))
            .unwrap();
        assert_eq!(injected.label.as_deref(), Some("OK"));
        assert_eq!(injected.source.as_deref(), Some("accessibility"));
    }

    #[test]
    fn test_execute_image_pipeline_template_matching() {
        let mut raw_rgba = image::RgbaImage::new(200, 200);
        let mut icon = image::RgbaImage::new(12, 12);
        for (x, y, p) in icon.enumerate_pixels_mut() {
            *p = image::Rgba([100, 150, (x * 20) as u8, 255]);
            raw_rgba.put_pixel(60 + x, 40 + y, *p);
        }

        let options = PipelineOptions {
            template_match: Some(crate::template::TemplateMatchOptions {
                template: DynamicImage::ImageRgba8(icon),
                threshold: 0.90,
                max_matches: 1,
                highlight: true,
            }),
            ..Default::default()
        };

        let result = execute_image_pipeline(
            DynamicImage::ImageRgba8(raw_rgba),
            1.0,
            (0, 0),
            Some((100, 200)),
            &options,
        )
        .expect("Template match pipeline should succeed");

        assert!(result.matches.is_some());
        let matches = result.matches.unwrap();
        assert_eq!(matches.len(), 1);
        let m = &matches[0];
        assert_eq!(m.x, 60);
        assert_eq!(m.y, 40);
        // Screen center: origin (100, 200) + center (60 + 6, 40 + 6) = (166, 246)
        assert_eq!(m.screen_center_x, Some(166));
        assert_eq!(m.screen_center_y, Some(246));
    }

    #[test]
    fn test_execute_image_pipeline_around_cursor() {
        let raw = DynamicImage::new_rgba8(1000, 1000);
        let options = PipelineOptions {
            around_cursor: Some(100),
            // Global cursor in desktop coordinates: origin (1000, 500) + canvas (400, 400) = (1400, 900)
            global_cursor_override: Some((1400, 900)),
            ..Default::default()
        };

        // Origin at (1000, 500)
        let result = execute_image_pipeline(raw, 1.0, (0, 0), Some((1000, 500)), &options)
            .expect("Pipeline with around_cursor should succeed");

        // Radius 100 produces 200x200 cropped output
        assert_eq!(result.image.width(), 200);
        assert_eq!(result.image.height(), 200);

        // Crop offset shifted by (300, 300)
        assert_eq!(result.coordinates.initial_crop_offset, (300, 300));

        // Cursor should now be at center (100, 100) of 200x200 crop
        let cursor = result.cursor.expect("Cursor info should be present");
        assert_eq!(cursor.x, 100);
        assert_eq!(cursor.y, 100);
        assert_eq!(cursor.canvas_x, Some(100));
        assert_eq!(cursor.canvas_y, Some(100));
        assert_eq!(cursor.screen_x, Some(1400));
        assert_eq!(cursor.screen_y, Some(900));

        // Coordinate re-projection check:
        // (100, 100) in output image corresponds to original screen (1400, 900)
        let transform = result.coordinates.to_transform();
        let (screen_x, screen_y) = transform.image_to_screen(100, 100);
        assert_eq!(screen_x, 1400);
        assert_eq!(screen_y, 900);
    }

    #[test]
    fn test_execute_image_pipeline_around_cursor_boundary_clamp() {
        let raw = DynamicImage::new_rgba8(500, 500);
        let options = PipelineOptions {
            around_cursor: Some(200),
            // Cursor near top-left: (50, 50)
            global_cursor_override: Some((50, 50)),
            ..Default::default()
        };

        let result = execute_image_pipeline(raw, 1.0, (0, 0), Some((0, 0)), &options)
            .expect("Boundary clamped around_cursor should succeed");

        // Radius 200 means 400x400 box clamped to [0, 0, 400, 400]
        assert_eq!(result.image.width(), 400);
        assert_eq!(result.image.height(), 400);
        assert_eq!(result.coordinates.initial_crop_offset, (0, 0));

        let cursor = result.cursor.expect("Cursor info should be present");
        assert_eq!(cursor.x, 50);
        assert_eq!(cursor.y, 50);
    }

    #[test]
    fn test_process_recording_frame_pipeline() {
        let mut raw_rgba = DynamicImage::new_rgba8(200, 200).into_rgba8();
        let options = RecordingFrameOptions {
            scale: Some(0.5),
            grid: Some(20),
            ..Default::default()
        };

        let processed = process_recording_frame(&mut raw_rgba, 1.0, (0, 0), None, &options)
            .expect("Frame processing should succeed");

        assert_eq!(processed.width(), 100);
        assert_eq!(processed.height(), 100);
    }

    #[test]
    fn test_execute_image_pipeline_diff_ref_arc_and_retain_pre_diff() {
        let mut prev_rgba = image::RgbaImage::new(100, 100);
        for p in prev_rgba.pixels_mut() {
            *p = image::Rgba([10, 20, 30, 255]);
        }
        let prev_arc = Arc::new(DynamicImage::ImageRgba8(prev_rgba.clone()));

        // Modify a 10x10 patch in current frame and request crop_changed + grid + retain_pre_diff_image
        let mut curr_rgba = prev_rgba;
        for y in 40..50 {
            for x in 40..50 {
                curr_rgba.put_pixel(x, y, image::Rgba([250, 250, 250, 255]));
            }
        }
        let curr_raw = DynamicImage::ImageRgba8(curr_rgba.clone());

        let opts = PipelineOptions {
            diff_ref_arc: Some(Arc::clone(&prev_arc)),
            retain_pre_diff_image: true,
            diff_threshold: 10,
            crop_changed: true,
            grid: Some(25),
            ..Default::default()
        };

        let res = execute_image_pipeline(curr_raw, 1.0, (0, 0), Some((0, 0)), &opts).unwrap();
        let diff = res.diff.expect("Diff should be computed from diff_ref_arc");
        assert!(diff.changed);
        assert_eq!(diff.changed_pixels, 100);
        // Output image was cropped around 10x10 patch + 8px padding on each side = 26x26
        assert_eq!(res.image.width(), 26);
        assert_eq!(res.image.height(), 26);

        // Pre-diff retained image remains full 100x100 and ungridded
        let pre = res
            .pre_diff_image
            .expect("pre_diff_image should be retained when mutated");
        assert_eq!(pre.width(), 100);
        assert_eq!(pre.height(), 100);
        assert_eq!(
            pre.to_rgba8().get_pixel(25, 0),
            &image::Rgba([10, 20, 30, 255])
        );
    }

    #[test]
    fn test_compute_a11y_screen_bounds_physical_vs_logical() {
        // Windows 150% DPI PerMonitorV2: physical origin + physical crop_offset + physical canvas
        let phys_tf = CoordinateTransform::new(
            (177, 2),
            1.5,
            (12, 48),
            0.5,
            (0, 0),
            (2204, 1357),
            (1102, 679),
        )
        .with_screen_coord_space(ScreenCoordSpace::Physical);

        // Must NOT divide canvas (2204x1357) by 1.5; origin shifts by physical crop_offset (12, 48)
        assert_eq!(compute_a11y_screen_bounds(&phys_tf), (189, 50, 2204, 1357));

        // macOS Retina 200% DPI: logical origin + physical crop_offset (16, 64) = (8, 32) logical
        let logical_tf = CoordinateTransform::new(
            (100, 50),
            2.0,
            (16, 64),
            0.5,
            (0, 0),
            (1600, 1000),
            (800, 500),
        )
        .with_screen_coord_space(ScreenCoordSpace::Logical);

        assert_eq!(compute_a11y_screen_bounds(&logical_tf), (108, 82, 800, 500));
    }

    #[test]
    fn test_pipeline_e2e_cursor_physical_150_dpi_repro() {
        // Exact live Windows 10 150% DPI regression case:
        // Window at screenOrigin=(177, 2), physical size 2228x1417, cursor at (2401, 793).
        let raw = DynamicImage::new_rgba8(2228, 1417);
        let options = PipelineOptions {
            global_cursor_override: Some((2401, 793)),
            screen_coord_space_override: Some(ScreenCoordSpace::Physical),
            ..Default::default()
        };

        let res = execute_image_pipeline(raw, 1.5, (0, 0), Some((177, 2)), &options)
            .expect("Pipeline should succeed");

        assert_eq!(
            res.coordinates.screen_coord_space,
            ScreenCoordSpace::Physical
        );
        assert_eq!(res.coordinates.screen_scale_factor, 1.5);

        let cursor = res.cursor.expect("Cursor info should be present");
        assert_eq!(cursor.x, 2224);
        assert_eq!(cursor.y, 791);
        assert_eq!(cursor.canvas_x, Some(2224));
        assert_eq!(cursor.canvas_y, Some(791));
        assert_eq!(cursor.screen_x, Some(2401));
        assert_eq!(cursor.screen_y, Some(793));
        assert!(cursor.visible);
        assert_eq!(res.transform.image_to_screen(2224, 791), (2401, 793));
    }

    #[test]
    fn test_pipeline_e2e_calibration_client_only_scale_diff_crop_physical_and_logical() {
        // Build a 600x400 raw canvas + reference with a 120x80 changed region so diff_crop_offset > 0
        let make_pair = |w: u32, h: u32| {
            let base = RgbaImage::from_pixel(w, h, image::Rgba([20, 20, 20, 255]));
            let mut curr = base.clone();
            // After 0.5x scale (300x200), this 120x80 patch at (240..360, 160..240) becomes (120..180, 80..120)
            for y in 160..240 {
                for x in 240..360 {
                    curr.put_pixel(x, y, image::Rgba([240, 240, 240, 255]));
                }
            }
            let ref_scaled =
                output::apply_image_transforms(DynamicImage::ImageRgba8(base), Some(0.5), None);
            (DynamicImage::ImageRgba8(curr), ref_scaled)
        };

        // 1) Physical @ 1.5x (Windows PerMonitorV2): client-only crop_offset (12, 48) + scale 0.5 + crop_changed
        let (curr_p, ref_p) = make_pair(600, 400);
        let phys_opts = PipelineOptions {
            scale: Some(0.5),
            diff_ref: Some(ref_p),
            diff_threshold: 10,
            crop_changed: true,
            global_cursor_override: Some((489, 250)), // origin (177,2) + crop (12,48) + canvas (300,200)
            screen_coord_space_override: Some(ScreenCoordSpace::Physical),
            target_window_id: Some(0x000B_0CAC),
            ..Default::default()
        };
        let phys_res = execute_image_pipeline(curr_p, 1.5, (12, 48), Some((177, 2)), &phys_opts)
            .expect("Physical E2E pipeline should succeed");

        assert_eq!(
            phys_res.coordinates.screen_coord_space,
            ScreenCoordSpace::Physical
        );
        assert_eq!(phys_res.coordinates.initial_crop_offset, (12, 48));
        assert!(phys_res.coordinates.diff_crop_offset.0 > 0);
        assert!(phys_res.coordinates.diff_crop_offset.1 > 0);

        let phys_cursor = phys_res.cursor.expect("Cursor should be present");
        assert!(phys_cursor.visible);
        assert_eq!(phys_cursor.canvas_x, Some(300));
        assert_eq!(phys_cursor.canvas_y, Some(200));
        let (rt_sx, rt_sy) = phys_res
            .transform
            .image_to_screen(phys_cursor.x as u32, phys_cursor.y as u32);
        assert!(
            (rt_sx - 489).abs() <= 1 && (rt_sy - 250).abs() <= 1,
            "Physical E2E cursor roundtrip drift > 1px: got ({rt_sx}, {rt_sy})"
        );

        // Verify coordinate info roundtrip via serde preserves Physical mode
        let rt_tf = phys_res.coordinates.to_transform();
        assert_eq!(rt_tf, phys_res.transform);

        // 2) Logical @ 2.0x (macOS Retina): client-only crop_offset (16, 64) + max_dimension 300 (scale 0.5) + crop_changed
        let (curr_l, ref_l) = make_pair(600, 400);
        let logical_opts = PipelineOptions {
            max_dimension: Some(300),
            diff_ref: Some(ref_l),
            diff_threshold: 10,
            crop_changed: true,
            // Logical screen point mapping to canvas (300, 200):
            // origin (100, 50) + (300 + 16) / 2.0 = 258, 50 + (200 + 64) / 2.0 = 182
            global_cursor_override: Some((258, 182)),
            screen_coord_space_override: Some(ScreenCoordSpace::Logical),
            ..Default::default()
        };
        let logical_res =
            execute_image_pipeline(curr_l, 2.0, (16, 64), Some((100, 50)), &logical_opts)
                .expect("Logical E2E pipeline should succeed");

        assert_eq!(
            logical_res.coordinates.screen_coord_space,
            ScreenCoordSpace::Logical
        );
        assert!(logical_res.coordinates.diff_crop_offset.0 > 0);
        let logical_cursor = logical_res.cursor.expect("Cursor should be present");
        assert!(logical_cursor.visible);
        assert_eq!(logical_cursor.canvas_x, Some(300));
        assert_eq!(logical_cursor.canvas_y, Some(200));
        let (l_rt_sx, l_rt_sy) = logical_res
            .transform
            .image_to_screen(logical_cursor.x as u32, logical_cursor.y as u32);
        assert!(
            (l_rt_sx - 258).abs() <= 1 && (l_rt_sy - 182).abs() <= 1,
            "Logical E2E cursor roundtrip drift > 1px: got ({l_rt_sx}, {l_rt_sy})"
        );
    }

    #[test]
    fn test_pipeline_som_accessibility_fusion_physical_150_dpi_zero_drift() {
        // Simulate a Windows 10 150% DPI PerMonitorV2 window at origin (177, 2) with client-only
        // trim (12, 48), canvas 600x400, containing a high-contrast button at canvas (100, 80, 120, 40).
        // Physical screen coordinates of that button are:
        // x = 177 + 12 + 100 = 289, y = 2 + 48 + 80 = 130, w = 120, h = 40 -> center = (349, 150).
        let mut rgba = RgbaImage::from_pixel(600, 400, image::Rgba([24, 24, 24, 255]));
        for y in 80..120 {
            for x in 100..220 {
                rgba.put_pixel(x, y, image::Rgba([230, 230, 230, 255]));
            }
        }

        // Physical UIA nodes: one matching the visible button, one missed by vision (injected)
        let uia_nodes = vec![
            crate::accessibility::AccessibilityNode::new(
                289,
                130,
                120,
                40,
                "Button",
                Some("Save".to_string()),
                true,
            ),
            crate::accessibility::AccessibilityNode::new(
                489, // canvas x = 300
                250, // canvas y = 200
                100,
                36,
                "Button",
                Some("Cancel".to_string()),
                true,
            ),
        ];

        let options = PipelineOptions {
            som: true,
            som_threshold: 15,
            som_max_elements: 50,
            accessibility: true,
            a11y_nodes_override: Some(uia_nodes),
            screen_coord_space_override: Some(ScreenCoordSpace::Physical),
            target_window_id: Some(0x000B_0CAC),
            ..Default::default()
        };

        let res = execute_image_pipeline(
            DynamicImage::ImageRgba8(rgba),
            1.5,
            (12, 48),
            Some((177, 2)),
            &options,
        )
        .expect("Physical 1.5x SoM + a11y fusion should succeed");

        let elems = res.elements.expect("SoM elements should be present");

        // 1. Vision-detected "Save" button fused with physical UIA rect (not shifted by 1.5x)
        let save = elems
            .iter()
            .find(|e| e.label.as_deref() == Some("Save"))
            .expect("Save button should be fused");
        assert_eq!(save.role.as_deref(), Some("Button"));
        assert_eq!(save.source.as_deref(), Some("hybrid"));
        // Verify projected screen center matches physical center (349, 150) within vision bbox precision
        assert_eq!(
            res.transform.image_to_screen(save.center_x, save.center_y),
            (save.screen_center_x.unwrap(), save.screen_center_y.unwrap())
        );
        assert!(
            (save.screen_center_x.unwrap() - 349).abs() <= 2
                && (save.screen_center_y.unwrap() - 150).abs() <= 2,
            "Fused Save button screen center drifted: ({:?}, {:?}) vs expected (349, 150)",
            save.screen_center_x,
            save.screen_center_y
        );

        // 2. Accessibility-injected "Cancel" button at physical (489, 250, 100, 36) -> exact 0px drift!
        let cancel = elems
            .iter()
            .find(|e| e.label.as_deref() == Some("Cancel"))
            .expect("Cancel button should be injected from UIA");
        assert_eq!(cancel.source.as_deref(), Some("accessibility"));
        assert_eq!(
            (cancel.x, cancel.y, cancel.width, cancel.height),
            (300, 200, 100, 36)
        );
        assert_eq!(cancel.screen_x, Some(489));
        assert_eq!(cancel.screen_y, Some(250));
        assert_eq!(cancel.screen_center_x, Some(539)); // 489 + 50
        assert_eq!(cancel.screen_center_y, Some(268)); // 250 + 18
    }

    #[test]
    fn test_pipeline_filters_redacted_a11y_nodes_and_prevents_container_hijacking() {
        // 600x400 canvas at origin (100, 50) in physical coordinates with a visible button at (350, 200)
        let mut rgba = RgbaImage::from_pixel(600, 400, image::Rgba([24, 24, 24, 255]));
        for y in 200..240 {
            for x in 350..470 {
                rgba.put_pixel(x, y, image::Rgba([230, 230, 230, 255]));
            }
        }

        // Manual redaction covers canvas (20, 20, 200, 120) -> screen (120, 70, 200, 120)
        let manual_mask = MaskRegion {
            region: crate::cli::Region {
                x: 20,
                y: 20,
                width: 200,
                height: 120,
            },
            effect: crate::cli::MaskEffect::Blackout,
        };

        let a11y_nodes = vec![
            // Inside manual redaction -> MUST be filtered out before fusion/injection
            crate::accessibility::AccessibilityNode::new(
                140,
                90,
                120,
                36,
                "Button",
                Some("Copy Secret Key".to_string()),
                true,
            ),
            // Outside redaction, but matches exclude_windows rule -> MUST be filtered out
            crate::accessibility::AccessibilityNode::new(
                120,
                300,
                100,
                36,
                "Button",
                Some("KeePass Unlock".to_string()),
                true,
            ),
            // Giant container Window covering the whole canvas -> MUST NOT hijack visual button
            crate::accessibility::AccessibilityNode::new(
                100,
                50,
                600,
                400,
                "Window",
                Some("Main App".to_string()),
                true,
            ),
            // Non-redacted interactive button outside masks -> MUST survive and be injected/fused
            crate::accessibility::AccessibilityNode::new(
                450, // canvas x = 350
                250, // canvas y = 200
                120,
                40,
                "Button",
                Some("Public Submit".to_string()),
                true,
            ),
        ];

        let options = PipelineOptions {
            som: true,
            som_threshold: 15,
            som_max_elements: 50,
            accessibility: true,
            manual_masks: vec![manual_mask],
            exclude_windows: vec!["KeePass".to_string()],
            allow_missing_mask: true,
            coords_mode: CoordMode::Physical,
            a11y_nodes_override: Some(a11y_nodes),
            screen_coord_space_override: Some(ScreenCoordSpace::Physical),
            ..Default::default()
        };

        let res = execute_image_pipeline(
            DynamicImage::ImageRgba8(rgba),
            1.0,
            (0, 0),
            Some((100, 50)),
            &options,
        )
        .expect("Pipeline with redaction + a11y filtering should succeed");

        let elems = res.elements.expect("SoM elements should be present");
        assert!(
            !elems
                .iter()
                .any(|e| e.label.as_deref() == Some("Copy Secret Key")),
            "Redacted region a11y node must not leak into SoM elements"
        );
        assert!(
            !elems
                .iter()
                .any(|e| e.label.as_deref() == Some("KeePass Unlock")),
            "Excluded window a11y node must not leak into SoM elements"
        );
        assert!(
            !elems.iter().any(|e| e.label.as_deref() == Some("Main App")),
            "Giant container Window must not hijack visual elements"
        );
        assert!(
            elems
                .iter()
                .any(|e| e.label.as_deref() == Some("Public Submit")),
            "Non-redacted interactive button must remain present"
        );
    }

    #[test]
    fn test_pipeline_security_max_dimension_hard_cap() {
        let mut cfg = crate::config::RgcConfig::default();
        cfg.security.max_dimension = Some(200);

        crate::config::with_scoped_active_config(cfg, || {
            // 1. No request max_dimension -> capped to 200
            let res_default = execute_image_pipeline(
                DynamicImage::new_rgba8(800, 400),
                1.0,
                (0, 0),
                Some((0, 0)),
                &PipelineOptions::default(),
            )
            .unwrap();
            assert_eq!(res_default.image.width(), 200);
            assert_eq!(res_default.image.height(), 100);

            // 2. Request max_dimension larger than security cap -> min(500, 200) = 200
            let res_larger = execute_image_pipeline(
                DynamicImage::new_rgba8(800, 400),
                1.0,
                (0, 0),
                Some((0, 0)),
                &PipelineOptions {
                    max_dimension: Some(500),
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(res_larger.image.width(), 200);
            assert_eq!(res_larger.image.height(), 100);

            // 3. Request max_dimension smaller than security cap -> min(100, 200) = 100
            let res_smaller = execute_image_pipeline(
                DynamicImage::new_rgba8(800, 400),
                1.0,
                (0, 0),
                Some((0, 0)),
                &PipelineOptions {
                    max_dimension: Some(100),
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(res_smaller.image.width(), 100);
            assert_eq!(res_smaller.image.height(), 50);

            // 4. Request scale = Some(0.5) (400x200) MUST NOT bypass security.max_dimension = 200!
            let res_scale = execute_image_pipeline(
                DynamicImage::new_rgba8(800, 400),
                1.0,
                (0, 0),
                Some((0, 0)),
                &PipelineOptions {
                    scale: Some(0.5),
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(res_scale.image.width(), 200);
            assert_eq!(res_scale.image.height(), 100);
            assert!((res_scale.transform.image_scale - 0.25).abs() < 1e-6);

            // 5. Request scale = Some(0.2) (160x80) stays within cap
            let res_small_scale = execute_image_pipeline(
                DynamicImage::new_rgba8(800, 400),
                1.0,
                (0, 0),
                Some((0, 0)),
                &PipelineOptions {
                    scale: Some(0.2),
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(res_small_scale.image.width(), 160);
            assert_eq!(res_small_scale.image.height(), 80);

            // 6. Recording frame also enforces security.max_dimension even when scale is set
            let mut rec_rgba = DynamicImage::new_rgba8(800, 400).into_rgba8();
            let rec_img = process_recording_frame(
                &mut rec_rgba,
                1.0,
                (0, 0),
                None,
                &RecordingFrameOptions {
                    scale: Some(0.75),
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(rec_img.width(), 200);
            assert_eq!(rec_img.height(), 100);
        });
    }

    #[test]
    fn test_sanitize_raw_frame_applies_masks_and_fails_closed() {
        let base_color = image::Rgba([200, 100, 50, 255]);
        let raw = DynamicImage::ImageRgba8(RgbaImage::from_pixel(100, 100, base_color));

        // 1. Empty policy fast-path leaves frame untouched
        let empty_policy = crate::config::PrivacyPolicy::default();
        let untouched = sanitize_raw_frame(
            raw.clone(),
            1.0,
            (0, 0),
            Some((0, 0)),
            CoordMode::Physical,
            &empty_policy,
        )
        .expect("Empty policy should succeed");
        assert_eq!(untouched.to_rgba8().get_pixel(25, 25), &base_color);

        // 2. Manual blackout region redacts inside region and preserves outside pixels
        let policy_with_region = crate::config::PrivacyPolicy {
            mask_regions: vec![MaskRegion {
                region: crate::cli::Region {
                    x: 10,
                    y: 20,
                    width: 30,
                    height: 40,
                },
                effect: crate::cli::MaskEffect::Blackout,
            }],
            ..Default::default()
        };
        let sanitized = sanitize_raw_frame(
            raw.clone(),
            1.0,
            (0, 0),
            Some((0, 0)),
            CoordMode::Physical,
            &policy_with_region,
        )
        .expect("Manual region sanitization should succeed");
        let sanitized_rgba = sanitized.to_rgba8();
        assert_eq!(
            sanitized_rgba.get_pixel(25, 35),
            &image::Rgba([0, 0, 0, 255])
        );
        assert_eq!(sanitized_rgba.get_pixel(5, 5), &base_color);

        // 3. Missing window fails closed when allow_missing_mask = false (monitor_origin = None)
        let strict_win_policy = crate::config::PrivacyPolicy {
            mask_windows: vec![MaskWindow {
                query: "NonExistentSensitiveAppXYZ".to_string(),
                effect: crate::cli::MaskEffect::Blackout,
            }],
            allow_missing_mask: false,
            ..Default::default()
        };
        let err = sanitize_raw_frame(
            raw.clone(),
            1.0,
            (0, 0),
            None,
            CoordMode::Physical,
            &strict_win_policy,
        );
        assert!(err.is_err(), "Missing mask window must fail closed");

        // 4. Same missing window succeeds when allow_missing_mask = true
        let tolerant_policy = crate::config::PrivacyPolicy {
            allow_missing_mask: true,
            ..strict_win_policy
        };
        assert!(sanitize_raw_frame(
            raw,
            1.0,
            (0, 0),
            None,
            CoordMode::Physical,
            &tolerant_policy,
        )
        .is_ok());
    }

    #[test]
    fn test_pre_applied_redactions_preserve_uia_filtering_and_avoid_double_redaction() {
        // Simulate a frame already pre-sanitized by a wait loop, using a distinctive non-black
        // pixel inside the redacted rect (20, 20, 120, 80) to prove Stage 2 does NOT overwrite
        // pixels a second time while Stage 5 still filters both geometric and window-name UIA nodes.
        let sentinel = image::Rgba([11, 22, 33, 255]);
        let mut rgba = RgbaImage::from_pixel(400, 300, image::Rgba([24, 24, 24, 255]));
        for y in 20..100 {
            for x in 20..140 {
                rgba.put_pixel(x, y, sentinel);
            }
        }
        // Visible public button outside the redacted region
        for y in 180..220 {
            for x in 220..340 {
                rgba.put_pixel(x, y, image::Rgba([230, 230, 230, 255]));
            }
        }

        let a11y_nodes = vec![
            // Inside pre-applied redaction rect (canvas 20..140, 20..100 -> screen 120..240, 70..150)
            crate::accessibility::AccessibilityNode::new(
                130,
                80,
                90,
                30,
                "Button",
                Some("Secret Vault Token".to_string()),
                true,
            ),
            // Outside redaction rect, but matches exclude_windows rule
            crate::accessibility::AccessibilityNode::new(
                110,
                250,
                100,
                30,
                "Button",
                Some("1Password Quick Unlock".to_string()),
                true,
            ),
            // Public button -> must survive
            crate::accessibility::AccessibilityNode::new(
                320,
                230,
                120,
                40,
                "Button",
                Some("Continue".to_string()),
                true,
            ),
        ];

        let options = PipelineOptions {
            som: true,
            som_threshold: 15,
            som_max_elements: 50,
            accessibility: true,
            manual_masks: vec![MaskRegion {
                region: crate::cli::Region {
                    x: 20,
                    y: 20,
                    width: 120,
                    height: 80,
                },
                effect: crate::cli::MaskEffect::Blackout,
            }],
            exclude_windows: vec!["1Password".to_string()],
            allow_missing_mask: true,
            pre_applied_redactions: Some(vec![(20, 20, 120, 80, crate::cli::MaskEffect::Blackout)]),
            coords_mode: CoordMode::Physical,
            a11y_nodes_override: Some(a11y_nodes),
            screen_coord_space_override: Some(ScreenCoordSpace::Physical),
            ..Default::default()
        };

        let res = execute_image_pipeline(
            DynamicImage::ImageRgba8(rgba),
            1.0,
            (0, 0),
            Some((100, 50)),
            &options,
        )
        .expect("Pipeline with pre_applied_redactions should succeed");

        // 1. Sentinel pixel inside pre-applied region was NOT overwritten by a second blackout pass.
        assert_eq!(res.image.to_rgba8().get_pixel(50, 50), &sentinel);

        // 2. Both redacted-area and excluded-window UIA nodes were stripped; public button survived.
        let elements = res.elements.expect("SoM elements should be present");
        assert!(
            !elements
                .iter()
                .any(|e| e.label.as_deref() == Some("Secret Vault Token")),
            "UIA node inside pre-applied redaction must be filtered out"
        );
        assert!(
            !elements
                .iter()
                .any(|e| e.label.as_deref() == Some("1Password Quick Unlock")),
            "UIA node matching exclude_windows must be filtered out even when pre-sanitized"
        );
        assert!(
            elements
                .iter()
                .any(|e| e.label.as_deref() == Some("Continue")),
            "Non-redacted UIA node must survive"
        );

        // 3. Verify shift_redactions_for_crop translates and clips rectangles for around_cursor crops.
        let shifted = shift_redactions_for_crop(
            &[(20, 20, 120, 80, crate::cli::MaskEffect::Blackout)],
            50,
            30,
            100,
            100,
        );
        assert_eq!(
            shifted,
            vec![(0, 0, 90, 70, crate::cli::MaskEffect::Blackout)]
        );
    }

    #[test]
    fn test_standalone_accessibility_without_som_returns_filtered_elements_without_overlay() {
        let base_color = image::Rgba([40, 80, 120, 255]);
        let rgba = RgbaImage::from_pixel(300, 200, base_color);

        let a11y_nodes = vec![
            // Inside redacted region -> must be stripped
            crate::accessibility::AccessibilityNode::new(
                10,
                10,
                80,
                30,
                "Edit",
                Some("Password".to_string()),
                true,
            ),
            // Visible interactive button -> must be returned
            crate::accessibility::AccessibilityNode::new(
                140,
                80,
                100,
                36,
                "Button",
                Some("Sign In".to_string()),
                true,
            ),
        ];

        let options = PipelineOptions {
            som: false,
            accessibility: true,
            manual_masks: vec![MaskRegion {
                region: crate::cli::Region {
                    x: 0,
                    y: 0,
                    width: 100,
                    height: 60,
                },
                effect: crate::cli::MaskEffect::Blackout,
            }],
            coords_mode: CoordMode::Physical,
            a11y_nodes_override: Some(a11y_nodes),
            screen_coord_space_override: Some(ScreenCoordSpace::Physical),
            ..Default::default()
        };

        let res = execute_image_pipeline(
            DynamicImage::ImageRgba8(rgba),
            1.0,
            (0, 0),
            Some((0, 0)),
            &options,
        )
        .expect("Standalone accessibility pipeline must succeed");

        let elements = res
            .elements
            .expect("Standalone accessibility must populate elements");
        assert_eq!(elements.len(), 1);
        assert_eq!(elements[0].label.as_deref(), Some("Sign In"));
        assert_eq!(elements[0].source.as_deref(), Some("accessibility"));
        assert_eq!(elements[0].screen_center_x, Some(190));
        assert_eq!(elements[0].screen_center_y, Some(98));

        // Because `som` is false, no SoM badge overlay should be drawn over the button area.
        assert_eq!(res.image.to_rgba8().get_pixel(140, 80), &base_color);
    }

    #[test]
    fn test_pipeline_dual_axis_image_scale_eliminates_bottom_right_drift() {
        // 1920x1080 resized to max_dimension=1000 produces 1000x563 where scale_x != scale_y.
        let rgba = RgbaImage::from_pixel(1920, 1080, image::Rgba([10, 20, 30, 255]));
        let options = PipelineOptions {
            max_dimension: Some(1000),
            screen_coord_space_override: Some(ScreenCoordSpace::Physical),
            ..Default::default()
        };

        let res = execute_image_pipeline(
            DynamicImage::ImageRgba8(rgba),
            1.0,
            (0, 0),
            Some((0, 0)),
            &options,
        )
        .expect("Downscaled pipeline must succeed");

        assert_eq!(res.image.width(), 1000);
        let out_h = res.image.height();
        assert_eq!(out_h, 563);

        // Verify bottom-right edge maps back accurately to (1920, 1080) without 1px vertical drift.
        assert_eq!(res.transform.image_to_screen(1000, out_h), (1920, 1080));
        assert_eq!(
            res.transform.screen_to_image(1920, 1080),
            (1000, out_h as i32)
        );

        // Serialization round-trip preserves distinct imageScaleY.
        let json = serde_json::to_string(&res.coordinates).unwrap();
        assert!(json.contains("imageScaleY"));
        let decoded: crate::coords::CoordinateSpaceInfo = serde_json::from_str(&json).unwrap();
        let rebuilt = decoded.to_transform();
        assert_eq!(rebuilt.image_to_screen(1000, out_h), (1920, 1080));
    }
}
