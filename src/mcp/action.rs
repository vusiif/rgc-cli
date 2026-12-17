#![forbid(unsafe_code)]

//! MCP tool implementation for localized action verification and feedback.

use std::thread::sleep;
use std::time::Duration;

use crate::action::{self, ClickMarker};
use crate::capture;
use crate::cli::CoordMode;
use crate::mcp::base64::base64_encode;
use crate::mcp::tools::capture_error_to_tool_result;
use crate::mcp::types::{ToolCallResult, ToolContent, ToolDefinition};
use crate::mcp::validation::{
    parse_mcp_capture_timeout_ms, parse_mcp_png_compression, parse_mcp_window_selector,
    parse_optional_u32_range, parse_optional_u8_range,
};
use crate::output::{self, ImageFormat, OutputDestination};

/// Returns the MCP tool definition for `verify_action`.
pub fn get_verify_action_tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: "verify_action".to_string(),
        description: "Capture screen state before and after an interaction, verifying whether a localized visual UI change occurred within a radius around (x, y). Returns verification status, changed pixel stats, bounding box, and an annotated screenshot with click ripple feedback.".to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "x": {
                    "type": "integer",
                    "description": "Horizontal target coordinate (X) of the interaction."
                },
                "y": {
                    "type": "integer",
                    "description": "Vertical target coordinate (Y) of the interaction."
                },
                "radius": {
                    "type": "integer",
                    "description": "Search radius in pixels around (x, y) to check for changes (default: 100, 0 for full screen)."
                },
                "timeoutMs": {
                    "type": "integer",
                    "description": "Wait duration in milliseconds before sampling follow-up state (default: 500 ms)."
                },
                "threshold": {
                    "type": "integer",
                    "description": "Pixel difference threshold (1-255, default: 10)."
                },
                "monitor": {
                    "type": "integer",
                    "description": "0-indexed monitor index. If omitted and window is omitted, captures primary display."
                },
                "window": {
                    "type": "string",
                    "description": "Optional window ID, 0x-prefixed hex HWND, or title substring to capture."
                },
                "hwnd": {
                    "description": "Optional explicit window handle / ID (integer or hex/decimal string)."
                },
                "pid": {
                    "type": "integer",
                    "description": "Optional owning process ID filter for window targeting."
                },
                "process": {
                    "type": "string",
                    "description": "Optional process / application name filter for window targeting."
                },
                "exact": {
                    "type": "boolean",
                    "description": "Optional flag requiring exact case-insensitive window title / process matching."
                },
                "requireUnique": {
                    "type": "boolean",
                    "description": "Optional flag failing with structured AMBIGUOUS_WINDOW_MATCH candidate list if multiple windows match."
                },
                "includeNoise": {
                    "type": "boolean",
                    "description": "Optional flag to include OS/shell utility noise windows during non-ID window matching."
                },
                "clientOnly": {
                    "type": "boolean",
                    "description": "Optional flag when capturing a window to trim outer drop shadows and titlebars, returning only the application client/working area."
                },
                "noFallback": {
                    "type": "boolean",
                    "description": "Optional flag to fail fast instead of falling back to monitor-region cropping if direct window capture fails."
                },
                "captureTimeoutMs": {
                    "type": "integer",
                    "description": "Optional per-window capture timeout in milliseconds (100-60000, default: 3000)."
                },
                "pngCompression": {
                    "type": "string",
                    "enum": ["fast", "balanced", "best"],
                    "description": "Optional PNG compression preset ('fast' default, 'balanced', or 'best')."
                },
                "allMonitors": {
                    "type": "boolean",
                    "description": "Optional flag to capture multi-monitor desktop panorama."
                },
                "activeWindow": {
                    "type": "boolean",
                    "description": "Optional flag to automatically capture the currently active window."
                },
                "cropToRoi": {
                    "type": "boolean",
                    "description": "Optional flag to crop the returned annotated image to the ROI bounding box around (x, y) (drastically reduces image payload and token size for AI agents)."
                },
                "outputPath": {
                    "type": "string",
                    "description": "Optional file path to save the annotated verification screenshot."
                },
                "allowOverwrite": {
                    "type": "boolean",
                    "description": "Whether to allow overwriting an existing file at outputPath. Defaults to false."
                },
                "returnBase64": {
                    "type": "boolean",
                    "description": "Whether to return the annotated screenshot as base64 image data in the response. Defaults to true if outputPath is omitted."
                }
            },
            "required": ["x", "y"],
            "additionalProperties": false
        }),
    }
}

enum VerifyCaptureErr {
    Capture(&'static str, capture::CaptureError),
    Message(String),
}

impl VerifyCaptureErr {
    fn into_tool_result(self) -> ToolCallResult {
        match self {
            VerifyCaptureErr::Capture(prefix, err) => capture_error_to_tool_result(prefix, err),
            VerifyCaptureErr::Message(msg) => ToolCallResult {
                content: vec![ToolContent::Text { text: msg }],
                is_error: true,
            },
        }
    }
}

fn capture_single_target(
    monitor: Option<usize>,
    window_selector: Option<&capture::WindowSelector>,
    win_opts: capture::WindowCaptureOptions,
    all_monitors: bool,
    active_window: bool,
) -> Result<image::DynamicImage, VerifyCaptureErr> {
    let target = if active_window {
        capture::CaptureTarget::ActiveWindow { options: win_opts }
    } else if all_monitors {
        capture::CaptureTarget::AllMonitors
    } else if let Some(selector) = window_selector {
        capture::CaptureTarget::Window {
            selector: selector.clone(),
            options: win_opts,
        }
    } else {
        capture::CaptureTarget::Monitor { index: monitor }
    };

    let err_prefix = match target {
        capture::CaptureTarget::ActiveWindow { .. } => "Active window capture failed",
        capture::CaptureTarget::Window { .. } => "Window capture failed",
        capture::CaptureTarget::AllMonitors => "Panorama capture failed",
        capture::CaptureTarget::Monitor { .. } => "Screen capture failed",
    };

    let captured = capture::capture_unified(target, None, CoordMode::Logical)
        .map_err(|e| VerifyCaptureErr::Capture(err_prefix, e))?;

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
        VerifyCaptureErr::Message(format!(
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
    let target_x = match parse_required_u32_coord(arguments, "x") {
        Ok(x) => x,
        Err(e) => {
            return ToolCallResult {
                content: vec![ToolContent::Text { text: e }],
                is_error: true,
            };
        }
    };

    let target_y = match parse_required_u32_coord(arguments, "y") {
        Ok(y) => y,
        Err(e) => {
            return ToolCallResult {
                content: vec![ToolContent::Text { text: e }],
                is_error: true,
            };
        }
    };

    let radius = match parse_optional_u32_range(arguments, "radius", 0, 16384) {
        Ok(r) => r.unwrap_or(100),
        Err(e) => {
            return ToolCallResult {
                content: vec![ToolContent::Text { text: e }],
                is_error: true,
            };
        }
    };

    let timeout_ms = match parse_optional_u32_range(arguments, "timeoutMs", 10, 10_000) {
        Ok(ms) => u64::from(ms.unwrap_or(500)),
        Err(e) => {
            return ToolCallResult {
                content: vec![ToolContent::Text { text: e }],
                is_error: true,
            };
        }
    };

    let threshold = match parse_optional_u8_range(arguments, "threshold", 1, 255) {
        Ok(t) => t.unwrap_or(10),
        Err(e) => {
            return ToolCallResult {
                content: vec![ToolContent::Text { text: e }],
                is_error: true,
            };
        }
    };

    let monitor = match parse_optional_u32_range(arguments, "monitor", 0, u32::MAX) {
        Ok(m) => m.map(|v| v as usize),
        Err(e) => {
            return ToolCallResult {
                content: vec![ToolContent::Text { text: e }],
                is_error: true,
            };
        }
    };
    let all_monitors = arguments
        .get("allMonitors")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let window_selector = match parse_mcp_window_selector(arguments) {
        Ok(sel) => sel,
        Err(e) => {
            return ToolCallResult {
                content: vec![ToolContent::Text { text: e }],
                is_error: true,
            };
        }
    };
    let client_only = arguments
        .get("clientOnly")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let no_fallback = arguments
        .get("noFallback")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let capture_timeout_ms = match parse_mcp_capture_timeout_ms(arguments) {
        Ok(ms) => ms,
        Err(e) => {
            return ToolCallResult {
                content: vec![ToolContent::Text { text: e }],
                is_error: true,
            };
        }
    };
    let png_compression = match parse_mcp_png_compression(arguments) {
        Ok(p) => p,
        Err(e) => {
            return ToolCallResult {
                content: vec![ToolContent::Text { text: e }],
                is_error: true,
            };
        }
    };
    let win_opts = capture::WindowCaptureOptions {
        client_only,
        coords: CoordMode::Logical,
        no_fallback,
        capture_timeout_ms,
        use_window_cache: true,
    };
    let crop_to_roi = arguments
        .get("cropToRoi")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let allow_overwrite = arguments
        .get("allowOverwrite")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let output_path = match arguments.get("outputPath") {
        None => None,
        Some(v) if v.is_null() => None,
        Some(v) => match v.as_str() {
            Some(s) => match crate::mcp::tools::validate_mcp_output_path(
                s,
                &["png", "jpg", "jpeg", "webp"],
                allow_overwrite,
            ) {
                Ok(pb) => Some(pb),
                Err(e) => {
                    return ToolCallResult {
                        content: vec![ToolContent::Text {
                            text: format!("Invalid outputPath: {e}"),
                        }],
                        is_error: true,
                    };
                }
            },
            None => {
                return ToolCallResult {
                    content: vec![ToolContent::Text {
                        text: format!("Invalid outputPath '{v}': expected a string file path"),
                    }],
                    is_error: true,
                };
            }
        },
    };
    let output_format = match output_path.as_deref() {
        Some(p) => match infer_verify_action_output_format(p) {
            Ok(fmt) => fmt,
            Err(e) => {
                return ToolCallResult {
                    content: vec![ToolContent::Text {
                        text: format!("Invalid outputPath format: {e}"),
                    }],
                    is_error: true,
                };
            }
        },
        None => ImageFormat::Png,
    };
    let return_base64 = arguments
        .get("returnBase64")
        .and_then(|v| v.as_bool())
        .unwrap_or(output_path.is_none());
    let active_window = arguments
        .get("activeWindow")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    // 1. Capture baseline frame
    let before_img = match capture_single_target(
        monitor,
        window_selector.as_ref(),
        win_opts,
        all_monitors,
        active_window,
    ) {
        Ok(img) => img,
        Err(e) => return e.into_tool_result(),
    };

    // 2. Wait for UI interaction effect to take place
    sleep(Duration::from_millis(timeout_ms));

    // 3. Capture follow-up frame
    let after_img = match capture_single_target(
        monitor,
        window_selector.as_ref(),
        win_opts,
        all_monitors,
        active_window,
    ) {
        Ok(img) => img,
        Err(e) => return e.into_tool_result(),
    };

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
        if let Err(e) = output::save_image_with_policy(
            &annotated_img,
            &dest,
            output_format,
            None,
            png_compression,
            allow_overwrite,
        ) {
            return ToolCallResult {
                content: vec![ToolContent::Text {
                    text: format!(
                        "Failed to save annotated screenshot to '{}': {e}",
                        out_p.display()
                    ),
                }],
                is_error: true,
            };
        }
    }

    let mut content = Vec::new();

    // 7. Embed Base64 image if requested
    if return_base64 {
        let bytes = match output::encode_image_bytes_with_options(
            &annotated_img,
            ImageFormat::Png,
            None,
            png_compression,
        ) {
            Ok(b) => b,
            Err(e) => {
                return ToolCallResult {
                    content: vec![ToolContent::Text {
                        text: format!("Failed to encode image to PNG: {e}"),
                    }],
                    is_error: true,
                };
            }
        };

        let b64 = base64_encode(&bytes);
        content.push(ToolContent::Image {
            data: b64,
            mime_type: "image/png".to_string(),
        });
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

    ToolCallResult {
        content,
        is_error: false,
    }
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
