#![forbid(unsafe_code)]

//! MCP tool implementation for localized action verification and feedback.

use std::thread::sleep;
use std::time::Duration;

use crate::action::{self, ClickMarker};
use crate::capture;
use crate::cli::CoordMode;
use crate::mcp::tools::{capture_error_to_tool_result, encode_image_to_tool_content, tool_error};
use crate::mcp::types::{ToolAnnotations, ToolCallResult, ToolContent, ToolDefinition};
use crate::mcp::validation::{
    build_object_schema, insert_output_props, insert_png_compression_prop,
    insert_target_flag_props, insert_window_selector_props, parse_bool_arg,
    parse_mcp_capture_target, parse_mcp_output_path, parse_mcp_png_compression,
    parse_optional_u32_range, parse_optional_u8_range, schema_int_range, schema_prop, SchemaProps,
};
use crate::output::{self, ImageFormat, OutputDestination};

/// Returns the MCP tool definition for `verify_action`.
pub fn get_verify_action_tool_definition() -> ToolDefinition {
    let mut p = SchemaProps::new();
    p.insert(
        "x".into(),
        schema_int_range(
            "Horizontal pixel coordinate (X) of the click/interaction target.",
            Some(0),
            None,
            None,
        ),
    );
    p.insert(
        "y".into(),
        schema_int_range(
            "Vertical pixel coordinate (Y) of the click/interaction target.",
            Some(0),
            None,
            None,
        ),
    );
    p.insert(
        "radius".into(),
        schema_int_range(
            "Pixel radius around (x, y) to evaluate visual change (0 = entire frame).",
            Some(0),
            Some(4096),
            Some(100),
        ),
    );
    p.insert(
        "timeoutMs".into(),
        schema_int_range(
            "Wait duration in milliseconds between the baseline and follow-up frame.",
            Some(0),
            Some(60000),
            Some(500),
        ),
    );
    p.insert(
        "threshold".into(),
        schema_int_range(
            "Per-channel pixel delta threshold (1-255) for localized change detection.",
            Some(1),
            Some(255),
            Some(10),
        ),
    );
    insert_window_selector_props(&mut p);
    insert_target_flag_props(&mut p, true, true, true);
    insert_png_compression_prop(&mut p);
    p.insert(
        "cropToRoi".into(),
        schema_prop(
            "boolean",
            "Crop the annotated follow-up screenshot to the ROI around (x, y) (default: false).",
        ),
    );
    insert_output_props(&mut p, true);

    ToolDefinition {
        name: "verify_action".to_string(),
        title: Some("Verify Localized UI Action Change".to_string()),
        description: "Sample a monitor or window before and after timeoutMs to verify whether a localized visual change occurred within radius pixels of (x, y), returning JSON verification stats (verified, changedPixels, changedPercent, bbox) and a click-ripple annotated screenshot. Use to confirm UI feedback right around an interaction point; use capture_screen with diffWith to compare against an arbitrary saved image, or capture_session for ongoing multi-step diff loops. Does not inject mouse/keyboard input. Side effects: waits timeoutMs, writes to outputPath only when provided (subject to allowed_output_dirs and allowOverwrite=false by default), and may un-minimize a Windows window when restore=true. Applies active privacy redactions to both frames.".to_string(),
        input_schema: build_object_schema(p, &["x", "y"]),
        annotations: Some(ToolAnnotations {
            read_only_hint: false,
            destructive_hint: false,
            idempotent_hint: false,
            open_world_hint: false,
        }),
    }
}

fn capture_single_target(
    target: &capture::CaptureTarget,
) -> Result<image::DynamicImage, ToolCallResult> {
    let err_prefix = match target {
        capture::CaptureTarget::ActiveWindow { .. } => "Active window capture failed",
        capture::CaptureTarget::Window { .. } => "Window capture failed",
        capture::CaptureTarget::AllMonitors => "Panorama capture failed",
        capture::CaptureTarget::Monitor { .. } => "Screen capture failed",
    };

    let captured = capture::capture_unified(target.clone(), None, CoordMode::Logical)
        .map_err(|e| capture_error_to_tool_result(err_prefix, e))?;

    let cfg = crate::config::get_active_config();
    let privacy_policy = crate::config::PrivacyPolicy::from_config(&cfg.privacy);

    let pipeline_opts = crate::pipeline::PipelineOptions {
        manual_masks: privacy_policy.mask_regions,
        mask_windows: privacy_policy.mask_windows,
        exclude_windows: privacy_policy.exclude_windows,
        allow_missing_mask: privacy_policy.allow_missing_mask,
        coords_mode: CoordMode::Logical,
        target_window_id: captured.window_id,
        ..Default::default()
    };

    let res = crate::pipeline::execute_image_pipeline(
        captured.image,
        captured.scale_factor,
        captured.crop_offset,
        Some(captured.origin),
        &pipeline_opts,
    )
    .map_err(|e| {
        tool_error(format!(
            "Privacy redaction failed in action verification: {}",
            e.message
        ))
    })?;

    Ok(res.image)
}

/// Parse a required non-negative `u32` coordinate parameter without lossy `as` truncation.
fn parse_required_u32_coord(arguments: &serde_json::Value, key: &str) -> Result<u32, String> {
    let Some(val) = arguments.get(key) else {
        return Err(format!("Missing or invalid '{key}' coordinate parameter"));
    };
    let Some(raw) = val.as_u64() else {
        return Err(format!(
            "Missing or invalid '{key}' coordinate parameter: expected non-negative integer (got {val})"
        ));
    };
    u32::try_from(raw).map_err(|_| {
        format!("Missing or invalid '{key}' coordinate parameter: value {raw} exceeds u32 range")
    })
}

/// Infer the output image format for `verify_action` from `outputPath`.
fn infer_verify_action_output_format(
    path: &std::path::Path,
) -> Result<ImageFormat, output::OutputError> {
    let dest = OutputDestination::File(path.to_path_buf());
    output::validate_and_infer_format(&dest, None)
}

/// Execute the `verify_action` MCP tool.
pub fn execute_verify_action_tool(arguments: &serde_json::Value) -> ToolCallResult {
    execute_verify_action_tool_inner(arguments).unwrap_or_else(|err| err)
}

fn execute_verify_action_tool_inner(
    arguments: &serde_json::Value,
) -> Result<ToolCallResult, ToolCallResult> {
    let target_x = parse_required_u32_coord(arguments, "x").map_err(tool_error)?;
    let target_y = parse_required_u32_coord(arguments, "y").map_err(tool_error)?;
    let radius = parse_optional_u32_range(arguments, "radius", 0, 16384)
        .map_err(tool_error)?
        .unwrap_or(100);
    let timeout_ms = parse_optional_u32_range(arguments, "timeoutMs", 10, 10_000)
        .map_err(tool_error)?
        .map(u64::from)
        .unwrap_or(500);
    let threshold = parse_optional_u8_range(arguments, "threshold", 1, 255)
        .map_err(tool_error)?
        .unwrap_or(10);
    let target = parse_mcp_capture_target(arguments, CoordMode::Logical, true, true, true, false)
        .map_err(tool_error)?;
    let png_compression = parse_mcp_png_compression(arguments).map_err(tool_error)?;
    let crop_to_roi = parse_bool_arg(arguments, "cropToRoi", false);
    let allow_overwrite = parse_bool_arg(arguments, "allowOverwrite", false);
    let output_path =
        parse_mcp_output_path(arguments, &["png", "jpg", "jpeg", "webp"], allow_overwrite)
            .map_err(tool_error)?;
    let output_format = match output_path.as_deref() {
        Some(p) => infer_verify_action_output_format(p)
            .map_err(|e| tool_error(format!("Invalid outputPath format: {e}")))?,
        None => ImageFormat::Png,
    };
    let return_base64 = parse_bool_arg(arguments, "returnBase64", output_path.is_none());

    // 1. Capture baseline frame
    let before_img = capture_single_target(&target)?;

    // 2. Wait for UI interaction effect to take place
    sleep(Duration::from_millis(timeout_ms));

    // 3. Capture follow-up frame
    let after_img = capture_single_target(&target)?;

    // 4. Verify action changes around target coordinate
    let verification = action::verify_action_change(
        &before_img,
        &after_img,
        target_x,
        target_y,
        radius,
        threshold,
    );

    // 5. Draw visual click marker at target on the follow-up image (optionally cropped to ROI)
    let (final_base_img, click_x, click_y) = if crop_to_roi && radius > 0 {
        let w = after_img.width();
        let h = after_img.height();
        let padding = 16u32;
        let extent = radius.saturating_add(padding);
        let crop_x = target_x.saturating_sub(extent).min(w);
        let crop_y = target_y.saturating_sub(extent).min(h);
        let diameter = extent.saturating_mul(2);
        let crop_w = diameter.min(w.saturating_sub(crop_x));
        let crop_h = diameter.min(h.saturating_sub(crop_y));

        if crop_w > 0 && crop_h > 0 {
            let cropped = after_img.crop_imm(crop_x, crop_y, crop_w, crop_h);
            (
                cropped,
                target_x.saturating_sub(crop_x),
                target_y.saturating_sub(crop_y),
            )
        } else {
            (after_img, target_x, target_y)
        }
    } else {
        (after_img, target_x, target_y)
    };

    let click_marker = ClickMarker {
        x: click_x,
        y: click_y,
        label: Some(
            if verification.verified {
                "ACTION OK"
            } else {
                "NO CHANGE"
            }
            .to_string(),
        ),
    };

    let annotated_img = action::draw_action_overlays(final_base_img, &[click_marker], &[]);

    // 6. Handle output file saving if requested
    if let Some(ref out_p) = output_path {
        let dest = OutputDestination::File(out_p.clone());
        output::save_image_with_policy(
            &annotated_img,
            &dest,
            output_format,
            None,
            png_compression,
            allow_overwrite,
        )
        .map_err(|e| {
            tool_error(format!(
                "Failed to save annotated screenshot to '{}': {e}",
                out_p.display()
            ))
        })?;
    }

    let mut content = Vec::new();

    // 7. Embed Base64 image if requested (verify_action returns PNG for inline base64)
    if return_base64 {
        let (img_content, _) = encode_image_to_tool_content(
            &annotated_img,
            ImageFormat::Png,
            None,
            png_compression,
            "Failed to encode image to PNG",
        )?;
        content.push(img_content);
    }

    // 8. Add structured verification summary
    let summary_json = match serde_json::to_string_pretty(&verification) {
        Ok(j) => j,
        Err(_) => format!("{:?}", verification),
    };

    let status_str = if verification.verified {
        "SUCCESS: Visual change detected"
    } else {
        "FAILURE: No visual change detected"
    };

    let human_text = format!(
        "Action Verification Result: {status_str} at ({target_x}, {target_y}) within radius {radius}px\n\
         - Changed pixels: {} ({:.2}% of ROI)\n\
         - Bounding box: {:?}\n\n\
         JSON Result:\n{summary_json}",
        verification.changed_pixels, verification.change_percent, verification.bbox
    );

    content.push(ToolContent::Text { text: human_text });

    Ok(ToolCallResult {
        content,
        is_error: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn test_verify_action_schema_includes_allow_overwrite() {
        let def = get_verify_action_tool_definition();
        let props = def
            .input_schema
            .get("properties")
            .expect("properties should exist");
        let allow_overwrite = props
            .get("allowOverwrite")
            .expect("allowOverwrite must be in verify_action schema");
        assert_eq!(allow_overwrite["type"], "boolean");
    }

    #[test]
    fn test_verify_action_rejects_invalid_and_overflowing_params() {
        // Overflowing x (> u32::MAX) must NOT truncate
        let res_x = execute_verify_action_tool(&serde_json::json!({
            "x": (u32::MAX as u64) + 10,
            "y": 50
        }));
        assert!(res_x.is_error);

        // Negative y must be rejected
        let res_y = execute_verify_action_tool(&serde_json::json!({
            "x": 50,
            "y": -10
        }));
        assert!(res_y.is_error);

        // Overflowing radius (> u32::MAX or > 16384) must be rejected
        let res_rad = execute_verify_action_tool(&serde_json::json!({
            "x": 50,
            "y": 50,
            "radius": (1u64 << 32) + 50
        }));
        assert!(res_rad.is_error);

        // Out-of-range threshold (257 must NOT wrap to 1)
        let res_thr = execute_verify_action_tool(&serde_json::json!({
            "x": 50,
            "y": 50,
            "threshold": 257
        }));
        assert!(res_thr.is_error);

        // Out-of-range timeoutMs
        let res_to = execute_verify_action_tool(&serde_json::json!({
            "x": 50,
            "y": 50,
            "timeoutMs": 999_999
        }));
        assert!(res_to.is_error);

        // Overflowing monitor index
        let res_mon = execute_verify_action_tool(&serde_json::json!({
            "x": 50,
            "y": 50,
            "monitor": -1
        }));
        assert!(res_mon.is_error);
    }

    #[test]
    fn test_verify_action_format_inference_from_extension() {
        assert_eq!(
            infer_verify_action_output_format(Path::new("verify.png")).unwrap(),
            ImageFormat::Png
        );
        assert_eq!(
            infer_verify_action_output_format(Path::new("verify.jpg")).unwrap(),
            ImageFormat::Jpeg
        );
        assert_eq!(
            infer_verify_action_output_format(Path::new("verify.jpeg")).unwrap(),
            ImageFormat::Jpeg
        );
        assert_eq!(
            infer_verify_action_output_format(Path::new("verify.webp")).unwrap(),
            ImageFormat::Webp
        );
    }
}
