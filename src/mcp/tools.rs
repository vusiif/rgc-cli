use std::str::FromStr;

use crate::capture;
use crate::cli::{CoordMode, ImageFormat, PngCompression, Region};
use crate::doctor;
use crate::mcp::types::{ToolCallResult, ToolContent, ToolDefinition};
use crate::mcp::validation::{
    build_object_schema, insert_cursor_props, insert_output_props, insert_png_compression_prop,
    insert_privacy_props, insert_resize_props, insert_target_flag_props,
    insert_window_selector_props, parse_bool_arg, parse_mcp_capture_target,
    parse_mcp_capture_timeout_ms, parse_mcp_image_format, parse_mcp_monitor, parse_mcp_output_path,
    parse_mcp_png_compression, parse_mcp_privacy_policy, parse_mcp_scale,
    parse_mcp_window_selector, parse_optional_u32_range, parse_optional_u8_range, schema_any,
    schema_enum, schema_prop, SchemaProps,
};
pub use crate::mcp::validation::{load_untrusted_image_input, validate_mcp_output_path};
use crate::output::{self, OutputDestination};

/// Build a standardized MCP error [`ToolCallResult`].
pub fn tool_error(text: impl Into<String>) -> ToolCallResult {
    ToolCallResult {
        content: vec![ToolContent::Text { text: text.into() }],
        is_error: true,
    }
}

/// Encode an image into an MCP [`ToolContent::Image`] block plus its encoded byte size.
pub fn encode_image_to_tool_content(
    image: &image::DynamicImage,
    format: ImageFormat,
    quality: Option<u8>,
    png_compression: PngCompression,
    err_prefix: &str,
) -> Result<(ToolContent, u64), ToolCallResult> {
    let (data, mime_type, size_bytes) =
        output::encode_image_base64_with_options(image, format, quality, png_compression)
            .map_err(|e| tool_error(format!("{err_prefix}: {e}")))?;
    Ok((
        ToolContent::Image {
            data,
            mime_type: mime_type.to_string(),
        },
        size_bytes,
    ))
}

/// Convert a [`capture::CaptureError`] into an MCP [`ToolCallResult`].
///
/// When `ApiError::details` is present (e.g., `AMBIGUOUS_WINDOW_MATCH` candidates,
/// `WINDOW_MINIMIZED` handle/state, or `CAPTURE_TIMEOUT` duration), emits the full serialized
/// `ApiError` JSON so MCP agents can inspect machine-readable details directly.
pub fn capture_error_to_tool_result(prefix: &str, err: capture::CaptureError) -> ToolCallResult {
    let api_err = crate::api::ApiError::from(err);
    let text = if api_err.details.is_some() {
        serde_json::to_string_pretty(&api_err)
            .unwrap_or_else(|_| format!("{prefix}: {}", api_err.message))
    } else {
        format!("{prefix}: {}", api_err.message)
    };
    tool_error(text)
}

pub fn json_tool_result<T: serde::Serialize>(val: &T) -> ToolCallResult {
    match serde_json::to_string_pretty(val) {
        Ok(text) => ToolCallResult {
            content: vec![ToolContent::Text { text }],
            is_error: false,
        },
        Err(e) => tool_error(format!("Serialization failed: {e}")),
    }
}

fn parse_markers<T>(
    val: Option<&serde_json::Value>,
    parser: fn(&str) -> Result<T, String>,
) -> Result<Vec<T>, String> {
    let mut out = Vec::new();
    if let Some(v) = val {
        if let Some(s) = v.as_str() {
            out.push(parser(s)?);
        } else if let Some(arr) = v.as_array() {
            for item in arr {
                if let Some(s) = item.as_str() {
                    out.push(parser(s)?);
                }
            }
        }
    }
    Ok(out)
}

fn build_capture_screen_schema() -> serde_json::Value {
    let mut p = SchemaProps::new();
    insert_window_selector_props(&mut p);
    insert_target_flag_props(&mut p, true, true, true);
    insert_png_compression_prop(&mut p);
    p.insert(
        "aroundCursor".into(),
        schema_prop(
            "integer",
            "Optional radius in pixels to dynamically crop a square bounding box centered around the mouse cursor.",
        ),
    );
    p.insert(
        "region".into(),
        schema_prop(
            "string",
            "Cropping region in 'x,y,w,h' format (e.g. '100,100,800,600').",
        ),
    );
    p.insert(
        "coords".into(),
        schema_enum(
            &["logical", "physical"],
            "Coordinate system for cropping region: 'logical' (default) or 'physical'.",
        ),
    );
    p.insert(
        "format".into(),
        schema_enum(
            &["png", "jpeg", "webp"],
            "Image format ('png', 'jpeg', or 'webp'). Defaults to 'png'.",
        ),
    );
    insert_resize_props(&mut p);
    p.insert(
        "quality".into(),
        schema_prop(
            "integer",
            "Optional JPEG compression quality (1-100, defaults to 85).",
        ),
    );
    insert_output_props(&mut p, true);
    insert_privacy_props(&mut p, true);
    p.insert(
        "grid".into(),
        schema_prop(
            "integer",
            "Optional grid step in pixels (e.g. 100 or 50) to overlay grounding grid lines.",
        ),
    );
    p.insert(
        "diffWith".into(),
        schema_prop(
            "string",
            "Optional previous image file path or Base64 data for visual diff analysis.",
        ),
    );
    p.insert(
        "diffThreshold".into(),
        schema_prop(
            "integer",
            "Optional pixel difference threshold (0-255, default: 16).",
        ),
    );
    p.insert(
        "cropChanged".into(),
        schema_prop(
            "boolean",
            "Optional flag to crop output to the changed bounding box compared to 'diffWith'.",
        ),
    );
    p.insert(
        "highlightDiff".into(),
        schema_prop(
            "boolean",
            "Optional flag to highlight detected difference bounding box on the image.",
        ),
    );
    p.insert(
        "timestamp".into(),
        schema_prop(
            "boolean",
            "Optional flag to burn a timestamp watermark badge onto the output image.",
        ),
    );
    p.insert(
        "tag".into(),
        schema_prop(
            "string",
            "Optional custom text tag to burn onto the output image.",
        ),
    );
    p.insert(
        "waitChange".into(),
        schema_prop(
            "boolean",
            "Optional flag to wait for screen/window visual change before capturing.",
        ),
    );
    p.insert(
        "waitStableMs".into(),
        schema_prop("integer", "Optional duration in milliseconds the screen must remain visually stable before capturing."),
    );
    p.insert(
        "waitTimeoutMs".into(),
        schema_prop(
            "integer",
            "Optional timeout in milliseconds to wait for visual change (default: 5000).",
        ),
    );
    p.insert(
        "waitIntervalMs".into(),
        schema_prop(
            "integer",
            "Optional polling interval in milliseconds between checks (default: 100).",
        ),
    );
    insert_cursor_props(&mut p);
    p.insert(
        "som".into(),
        schema_prop(
            "boolean",
            "Optional flag to detect interactive UI elements and overlay Set-of-Mark badges.",
        ),
    );
    p.insert(
        "somThreshold".into(),
        schema_prop(
            "integer",
            "Optional edge sensitivity threshold (5-100, default: 25) for UI element detection.",
        ),
    );
    p.insert(
        "somMaxElements".into(),
        schema_prop(
            "integer",
            "Optional maximum number of UI elements to detect and mark (default: 50).",
        ),
    );
    p.insert(
        "accessibility".into(),
        schema_prop(
            "boolean",
            "Optional flag to fuse OS accessibility tree semantics with Set-of-Mark elements.",
        ),
    );
    p.insert(
        "findTemplate".into(),
        schema_prop(
            "string",
            "Optional file path or base64 data URI of a template/icon image to locate.",
        ),
    );
    p.insert(
        "templateThreshold".into(),
        schema_prop(
            "number",
            "Optional minimum confidence threshold (0.0-1.0, default: 0.85) for template matching.",
        ),
    );
    p.insert(
        "templateMaxMatches".into(),
        schema_prop(
            "integer",
            "Optional maximum number of matching occurrences to return (default: 1).",
        ),
    );
    p.insert(
        "highlightTemplate".into(),
        schema_prop(
            "boolean",
            "Optional flag to highlight found template matches with bounding boxes.",
        ),
    );
    p.insert(
        "clickAt".into(),
        schema_any("Optional click target coordinate(s) in 'X,Y' or 'X,Y,LABEL' format (string or array of strings)."),
    );
    p.insert(
        "drag".into(),
        schema_any("Optional drag trajectory coordinate(s) in 'X1,Y1,X2,Y2[,LABEL]' format (string or array of strings)."),
    );
    build_object_schema(p, &[])
}

fn build_find_template_schema() -> serde_json::Value {
    let mut p = SchemaProps::new();
    p.insert(
        "template".into(),
        schema_prop(
            "string",
            "Required file path or base64 data URI of the target template/icon image to locate.",
        ),
    );
    p.insert(
        "threshold".into(),
        schema_prop(
            "number",
            "Optional minimum confidence score in range 0.0-1.0 (default: 0.85).",
        ),
    );
    p.insert(
        "maxMatches".into(),
        schema_prop(
            "integer",
            "Optional maximum number of matching occurrences to return (default: 1).",
        ),
    );
    insert_window_selector_props(&mut p);
    p.insert(
        "region".into(),
        schema_prop(
            "string",
            "Optional region of interest (ROI) in 'X,Y,WIDTH,HEIGHT' format.",
        ),
    );
    p.insert(
        "waitTimeoutMs".into(),
        schema_prop(
            "integer",
            "Optional timeout in milliseconds to wait for template to appear (default: 0).",
        ),
    );
    build_object_schema(p, &["template"])
}

pub fn get_tool_definitions() -> Vec<ToolDefinition> {
    let mut list_windows_props = SchemaProps::new();
    list_windows_props.insert(
        "includeNoise".into(),
        schema_prop(
            "boolean",
            "Optional flag to include OS/shell utility noise windows (e.g. IME, Program Manager, tiny <=1x1 windows). Defaults to false.",
        ),
    );

    vec![
        ToolDefinition {
            name: "list_monitors".to_string(),
            description: "List all active physical displays/monitors with index, dimensions, DPI scale factor, and primary display flag.".to_string(),
            input_schema: build_object_schema(SchemaProps::new(), &[]),
        },
        ToolDefinition {
            name: "list_windows".to_string(),
            description: "List all active application windows with window ID, HWND (Windows), PID, title, application/process name, coordinates, dimensions, focus, and presentation state.".to_string(),
            input_schema: build_object_schema(list_windows_props, &[]),
        },
        ToolDefinition {
            name: "capture_screen".to_string(),
            description: "Capture screen image from a monitor, application window, or rectangular region. Can return image base64 data directly or save to a file path.".to_string(),
            input_schema: build_capture_screen_schema(),
        },
        crate::mcp::record::get_record_tool_definition(),
        crate::mcp::action::get_verify_action_tool_definition(),
        ToolDefinition {
            name: "doctor".to_string(),
            description: "Run hardware, display, and environment diagnostics to check screen capture availability.".to_string(),
            input_schema: build_object_schema(SchemaProps::new(), &[]),
        },
        ToolDefinition {
            name: "find_template".to_string(),
            description: "Locate a visual template or icon on the active screen or window and return its exact desktop coordinates and confidence score.".to_string(),
            input_schema: build_find_template_schema(),
        },
        crate::mcp::session::get_session_tool_definition(),
    ]
}

pub fn execute_tool_call(name: &str, arguments: &serde_json::Value) -> ToolCallResult {
    match name {
        "list_monitors" => match capture::get_monitor_infos() {
            Ok(monitors) => json_tool_result(&monitors),
            Err(e) => tool_error(format!("Failed to list monitors: {e}")),
        },
        "list_windows" => {
            let include_noise = parse_bool_arg(arguments, "includeNoise", false);
            match capture::get_window_infos_with_options(include_noise) {
                Ok(windows) => json_tool_result(&windows),
                Err(e) => tool_error(format!("Failed to list windows: {e}")),
            }
        }
        "doctor" => json_tool_result(&doctor::run_doctor()),
        "capture_screen" => execute_capture_tool(arguments),
        "record_screen" => execute_record_tool(arguments),
        "verify_action" => execute_verify_action_tool(arguments),
        "capture_session" => execute_capture_session_tool(arguments),
        "find_template" => execute_find_template_tool(arguments),
        _ => tool_error(format!("Unknown tool name: '{name}'")),
    }
}

pub fn execute_capture_tool(arguments: &serde_json::Value) -> ToolCallResult {
    execute_capture_tool_inner(arguments).unwrap_or_else(|err| err)
}

fn execute_capture_tool_inner(
    arguments: &serde_json::Value,
) -> Result<ToolCallResult, ToolCallResult> {
    let region = match arguments.get("region") {
        None => None,
        Some(v) if v.is_null() => None,
        Some(v) => match v.as_str() {
            Some(reg_str) => Some(
                Region::from_str(reg_str)
                    .map_err(|e| tool_error(format!("Invalid region '{reg_str}': {e}")))?,
            ),
            None => {
                return Err(tool_error(format!(
                    "Invalid region parameter '{v}': expected a string in 'x,y,w,h' format (e.g. '100,100,800,600')"
                )));
            }
        },
    };

    let coords = match arguments.get("coords").and_then(|v| v.as_str()) {
        Some("physical") => CoordMode::Physical,
        _ => CoordMode::Logical,
    };

    let explicit_format = parse_mcp_image_format(arguments).map_err(tool_error)?;
    let scale = parse_mcp_scale(arguments).map_err(tool_error)?;
    let max_dimension =
        parse_optional_u32_range(arguments, "maxDimension", 1, 16384).map_err(tool_error)?;
    let quality = parse_optional_u8_range(arguments, "quality", 1, 100).map_err(tool_error)?;
    let png_compression = parse_mcp_png_compression(arguments).map_err(tool_error)?;
    let allow_overwrite = parse_bool_arg(arguments, "allowOverwrite", false);
    let output_path =
        parse_mcp_output_path(arguments, &["png", "jpg", "jpeg", "webp"], allow_overwrite)
            .map_err(tool_error)?;

    let format = match &output_path {
        Some(path) => output::validate_and_infer_format(
            &OutputDestination::File(path.clone()),
            explicit_format,
        )
        .map_err(|e| tool_error(format!("Invalid format/outputPath combination: {e}")))?,
        None => explicit_format.unwrap_or(ImageFormat::Png),
    };

    let return_base64 = parse_bool_arg(arguments, "returnBase64", output_path.is_none());
    if output_path.is_none() && !return_base64 {
        return Err(tool_error(
            "Invalid capture request: either 'outputPath' must be provided or 'returnBase64' must be true.",
        ));
    }

    let grid = parse_optional_u32_range(arguments, "grid", 1, 4096).map_err(tool_error)?;
    let diff_threshold = parse_optional_u8_range(arguments, "diffThreshold", 0, 255)
        .map_err(tool_error)?
        .unwrap_or(16);
    let crop_changed = parse_bool_arg(arguments, "cropChanged", false);
    let highlight_diff = parse_bool_arg(arguments, "highlightDiff", false);
    let timestamp = parse_bool_arg(arguments, "timestamp", false);
    let tag = arguments.get("tag").and_then(|v| v.as_str());
    let wait_change = parse_bool_arg(arguments, "waitChange", false);
    let wait_stable_ms = parse_optional_u32_range(arguments, "waitStableMs", 0, 60_000)
        .map_err(tool_error)?
        .filter(|&v| v > 0)
        .map(u64::from);
    let wait_timeout_ms = parse_optional_u32_range(arguments, "waitTimeoutMs", 0, 60_000)
        .map_err(tool_error)?
        .map(u64::from)
        .unwrap_or(5000);
    let wait_interval_ms = parse_optional_u32_range(arguments, "waitIntervalMs", 10, 5000)
        .map_err(tool_error)?
        .map(u64::from)
        .unwrap_or(100);
    let cursor_flag = parse_bool_arg(arguments, "cursor", false);
    let highlight_cursor_flag = parse_bool_arg(arguments, "highlightCursor", false);
    let som_flag = parse_bool_arg(arguments, "som", false);
    let som_threshold = parse_optional_u8_range(arguments, "somThreshold", 5, 100)
        .map_err(tool_error)?
        .unwrap_or(25);
    let som_max_elements = parse_optional_u32_range(arguments, "somMaxElements", 1, 500)
        .map_err(tool_error)?
        .unwrap_or(50) as usize;
    let accessibility_flag = parse_bool_arg(arguments, "accessibility", false);

    // Validate and preload reference diff image early to fail fast before capture
    let preloaded_diff_ref = match arguments.get("diffWith").and_then(|v| v.as_str()) {
        Some(diff_str) => Some(
            load_untrusted_image_input(diff_str, "diffWith").map_err(|e| {
                tool_error(format!(
                    "Failed to open diff reference image '{diff_str}': {e}"
                ))
            })?,
        ),
        None => None,
    };

    let template_threshold = arguments
        .get("templateThreshold")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.85) as f32;
    let template_max_matches = parse_optional_u32_range(arguments, "templateMaxMatches", 1, 100)
        .map_err(tool_error)?
        .unwrap_or(1) as usize;
    let highlight_template = parse_bool_arg(arguments, "highlightTemplate", false);

    let preloaded_template_match = match arguments.get("findTemplate").and_then(|v| v.as_str()) {
        Some(tpl_str) => {
            let tpl_image = load_untrusted_image_input(tpl_str, "findTemplate").map_err(|e| {
                tool_error(format!("Failed to open template image '{tpl_str}': {e}"))
            })?;
            Some(crate::template::TemplateMatchOptions {
                template: tpl_image,
                threshold: template_threshold,
                max_matches: template_max_matches,
                highlight: highlight_template,
            })
        }
        None => None,
    };

    let privacy_policy = parse_mcp_privacy_policy(arguments).map_err(tool_error)?;
    let around_cursor =
        parse_optional_u32_range(arguments, "aroundCursor", 10, 4096).map_err(tool_error)?;
    let target =
        parse_mcp_capture_target(arguments, coords, true, true, true, false).map_err(tool_error)?;

    let err_prefix = match target {
        capture::CaptureTarget::ActiveWindow { .. } => "Active window capture failed",
        capture::CaptureTarget::AllMonitors => "Panorama capture failed",
        capture::CaptureTarget::Window { .. } => "Window capture failed",
        capture::CaptureTarget::Monitor { .. } => "Capture failed",
    };

    enum WaitCaptureErr {
        Capture(capture::CaptureError),
        Pipeline(crate::api::ApiError),
    }

    let has_privacy_rules = !privacy_policy.mask_regions.is_empty()
        || !privacy_policy.mask_windows.is_empty()
        || !privacy_policy.exclude_windows.is_empty();
    let use_wait_loop = wait_stable_ms.is_some() || wait_change;
    let sanitize_in_wait = use_wait_loop && has_privacy_rules;

    let mut capture_once = || -> Result<capture::UnifiedCaptured, WaitCaptureErr> {
        let mut c = capture::capture_unified(target.clone(), region.as_ref(), coords)
            .map_err(WaitCaptureErr::Capture)?;
        if sanitize_in_wait {
            c.image = crate::pipeline::sanitize_raw_frame(
                c.image,
                c.scale_factor,
                c.crop_offset,
                Some(c.origin),
                coords,
                &privacy_policy,
            )
            .map_err(WaitCaptureErr::Pipeline)?;
        }
        Ok(c)
    };

    let render_wait_err = |err: WaitCaptureErr| match err {
        WaitCaptureErr::Capture(e) => capture_error_to_tool_result(err_prefix, e),
        WaitCaptureErr::Pipeline(e) => {
            let stage = e.stage.as_deref().unwrap_or("pipeline");
            tool_error(format!("Image pipeline failed ({stage}): {}", e.message))
        }
    };

    let captured = if let Some(stable_ms) = wait_stable_ms {
        capture::wait_for_visual_stability(
            &mut capture_once,
            diff_threshold,
            std::time::Duration::from_millis(stable_ms),
            std::time::Duration::from_millis(wait_timeout_ms),
            std::time::Duration::from_millis(wait_interval_ms),
        )
        .map(|(c, _)| c)
        .map_err(render_wait_err)?
    } else if wait_change {
        capture::wait_for_visual_change(
            &mut capture_once,
            diff_threshold,
            std::time::Duration::from_millis(wait_timeout_ms),
            std::time::Duration::from_millis(wait_interval_ms),
        )
        .map(|(c, _)| c)
        .map_err(render_wait_err)?
    } else {
        capture_once().map_err(render_wait_err)?
    };

    let image = captured.image;
    let scale_factor = captured.scale_factor;
    let crop_offset = captured.crop_offset;
    let monitor_origin = Some(captured.origin);
    let capture_method = captured.capture_method;
    let capture_warnings = captured.warnings;

    // Action overlays: click ripples and drag trajectories
    let parsed_clicks = parse_markers(arguments.get("clickAt"), crate::action::parse_click_marker)
        .map_err(tool_error)?;
    let parsed_drags = parse_markers(arguments.get("drag"), crate::action::parse_drag_marker)
        .map_err(tool_error)?;

    let pipeline_options = crate::pipeline::PipelineOptions {
        cursor: cursor_flag,
        highlight_cursor: highlight_cursor_flag,
        manual_masks: if sanitize_in_wait {
            Vec::new()
        } else {
            privacy_policy.mask_regions
        },
        mask_windows: if sanitize_in_wait {
            Vec::new()
        } else {
            privacy_policy.mask_windows
        },
        exclude_windows: if sanitize_in_wait {
            Vec::new()
        } else {
            privacy_policy.exclude_windows
        },
        allow_missing_mask: privacy_policy.allow_missing_mask,
        coords_mode: coords,
        scale,
        max_dimension,
        diff_ref: preloaded_diff_ref,
        diff_ref_arc: None,
        retain_pre_diff_image: false,
        diff_threshold,
        crop_changed,
        highlight_diff,
        grid,
        timestamp,
        tag: tag.map(str::to_string),
        som: som_flag,
        som_threshold,
        som_max_elements,
        accessibility: accessibility_flag,
        a11y_nodes_override: None,
        template_match: preloaded_template_match,
        clicks: parsed_clicks,
        drags: parsed_drags,
        global_cursor_override: None,
        screen_coord_space_override: None,
        target_window_id: captured.window_id,
        around_cursor,
        capture_method: Some(capture_method),
        warnings: capture_warnings,
    };

    let pipeline_result = crate::pipeline::execute_image_pipeline(
        image,
        scale_factor,
        crop_offset,
        monitor_origin,
        &pipeline_options,
    )
    .map_err(|e| {
        let stage = e.stage.as_deref().unwrap_or("pipeline");
        tool_error(format!("Image pipeline failed ({stage}): {}", e.message))
    })?;

    let image = pipeline_result.image;
    let cursor_info = pipeline_result.cursor;
    let detected_elements = pipeline_result.elements;
    let resolved_method = pipeline_result.capture_method.unwrap_or(capture_method);
    let resolved_warnings = pipeline_result.warnings;
    let diff_summary = pipeline_result
        .diff
        .and_then(|d| serde_json::to_string_pretty(&d).ok());

    let mut content = Vec::new();

    if !resolved_warnings.is_empty() {
        let warnings_json = serde_json::json!({
            "captureMethod": resolved_method,
            "warnings": resolved_warnings,
        });
        if let Ok(text) = serde_json::to_string_pretty(&warnings_json) {
            content.push(ToolContent::Text {
                text: format!("Capture Warnings:\n{text}"),
            });
        }
    }

    if let Some(ref diff_json) = diff_summary {
        content.push(ToolContent::Text {
            text: format!("Diff Analysis:\n{diff_json}"),
        });
    }

    if let Some(ref elems) = detected_elements {
        if let Ok(elems_json) = serde_json::to_string_pretty(elems) {
            content.push(ToolContent::Text {
                text: format!("Detected UI Elements (Set-of-Mark):\n{elems_json}"),
            });
        }
    }

    if let Some(ref matches) = pipeline_result.matches {
        if let Ok(matches_json) = serde_json::to_string_pretty(matches) {
            content.push(ToolContent::Text {
                text: format!("Template Matches:\n{matches_json}"),
            });
        }
    }

    if let Some(ref path) = output_path {
        let destination = OutputDestination::File(path.clone());
        let saved_path = output::save_image_with_policy(
            &image,
            &destination,
            format,
            quality,
            png_compression,
            allow_overwrite,
        )
        .map_err(|e| tool_error(format!("Failed to save image to '{}': {e}", path.display())))?;
        content.push(ToolContent::Text {
            text: format!(
                "Image successfully saved to: {} [captureMethod={}]",
                saved_path.display(),
                resolved_method
            ),
        });
    }

    if return_base64 {
        let (img_content, size_bytes) = encode_image_to_tool_content(
            &image,
            format,
            quality,
            png_compression,
            &format!("Failed to encode image as {format:?}"),
        )?;
        content.push(img_content);

        let cursor_desc = if let Some(c) = cursor_info {
            format!(" [Cursor: x={}, y={}, visible={}]", c.x, c.y, c.visible)
        } else {
            String::new()
        };
        let som_desc = if let Some(ref elems) = detected_elements {
            format!(" [SoM: {} UI elements detected]", elems.len())
        } else {
            String::new()
        };

        content.push(ToolContent::Text {
            text: format!(
                "Captured {}x{} image ({:?}, {} bytes) [captureMethod={}]{cursor_desc}{som_desc}",
                image.width(),
                image.height(),
                format,
                size_bytes,
                resolved_method
            ),
        });
    }

    Ok(ToolCallResult {
        content,
        is_error: false,
    })
}

pub fn execute_find_template_tool(arguments: &serde_json::Value) -> ToolCallResult {
    execute_find_template_tool_inner(arguments).unwrap_or_else(|err| err)
}

fn execute_find_template_tool_inner(
    arguments: &serde_json::Value,
) -> Result<ToolCallResult, ToolCallResult> {
    let tpl_str = arguments
        .get("template")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| tool_error("Missing or empty required parameter 'template'"))?;

    let threshold = arguments
        .get("threshold")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.85) as f32;
    let max_matches = parse_optional_u32_range(arguments, "maxMatches", 1, 100)
        .map_err(tool_error)?
        .unwrap_or(1) as usize;
    let monitor = parse_mcp_monitor(arguments).map_err(tool_error)?;
    let window_selector = parse_mcp_window_selector(arguments).map_err(tool_error)?;
    let no_fallback = parse_bool_arg(arguments, "noFallback", false);
    let restore = parse_bool_arg(arguments, "restore", false);
    let capture_timeout_ms = parse_mcp_capture_timeout_ms(arguments).map_err(tool_error)?;
    let wait_timeout_ms = parse_optional_u32_range(arguments, "waitTimeoutMs", 0, 60_000)
        .map_err(tool_error)?
        .map(u64::from)
        .unwrap_or(0);

    let roi = match arguments.get("region").or_else(|| arguments.get("roi")) {
        None => None,
        Some(v) if v.is_null() => None,
        Some(v) => match v.as_str() {
            Some(s) => Some(
                s.parse::<Region>()
                    .map_err(|e| tool_error(format!("Invalid region '{s}': {e}")))?,
            ),
            None => {
                return Err(tool_error(format!(
                    "Invalid region parameter '{v}': expected a string in 'x,y,w,h' format"
                )));
            }
        },
    };

    let tpl_img = load_untrusted_image_input(tpl_str, "template").map_err(tool_error)?;

    enum FindTemplateErr {
        Capture(&'static str, capture::CaptureError),
        Message(String),
    }

    let capture_and_search = || -> Result<Vec<crate::api::TemplateMatchResult>, FindTemplateErr> {
        let captured = if let Some(ref selector) = window_selector {
            let win_opts = capture::WindowCaptureOptions {
                client_only: false,
                coords: CoordMode::Physical,
                no_fallback,
                capture_timeout_ms,
                use_window_cache: true,
                restore,
            };
            capture::capture_window_by_selector(selector, None, win_opts)
                .map(|c| {
                    (
                        c.image,
                        c.scale_factor,
                        c.crop_offset,
                        c.window_origin,
                        (c.window_id != 0).then_some(c.window_id),
                    )
                })
                .map_err(|e| FindTemplateErr::Capture("Failed to capture window", e))?
        } else {
            capture::capture_screen_with_details(monitor, None, CoordMode::Physical)
                .map(|c| {
                    (
                        c.image,
                        c.scale_factor,
                        c.crop_offset,
                        c.monitor_origin,
                        None,
                    )
                })
                .map_err(|e| FindTemplateErr::Capture("Failed to capture screen", e))?
        };

        let (image, scale_factor, crop_offset, origin, target_window_id) = captured;
        let cfg = crate::config::get_active_config();
        let privacy_policy = crate::config::PrivacyPolicy::from_config(&cfg.privacy);
        let has_privacy_rules = !privacy_policy.mask_regions.is_empty()
            || !privacy_policy.mask_windows.is_empty()
            || !privacy_policy.exclude_windows.is_empty();

        let (rgba, transform) = if has_privacy_rules {
            let pipeline_opts = crate::pipeline::PipelineOptions {
                manual_masks: privacy_policy.mask_regions,
                mask_windows: privacy_policy.mask_windows,
                exclude_windows: privacy_policy.exclude_windows,
                allow_missing_mask: privacy_policy.allow_missing_mask,
                coords_mode: CoordMode::Physical,
                target_window_id,
                ..Default::default()
            };
            let sanitized_res = crate::pipeline::execute_image_pipeline(
                image,
                scale_factor,
                crop_offset,
                Some(origin),
                &pipeline_opts,
            )
            .map_err(|e| {
                let stage = e.stage.as_deref().unwrap_or("pipeline");
                FindTemplateErr::Message(format!(
                    "Image pipeline failed ({stage}) during template search: {}",
                    e.message
                ))
            })?;
            (sanitized_res.image.into_rgba8(), sanitized_res.transform)
        } else {
            let dims = (image.width(), image.height());
            let transform = crate::coords::CoordinateTransform::new(
                origin,
                scale_factor,
                crop_offset,
                1.0,
                (0, 0),
                dims,
                dims,
            );
            (image.into_rgba8(), transform)
        };

        let mut matches = crate::template::find_template_matches_in_roi(
            &rgba,
            &tpl_img,
            roi.as_ref(),
            threshold,
            max_matches,
        );
        crate::template::enrich_matches_with_coordinates(&mut matches, &transform);
        Ok(matches)
    };

    let render_err = |err: FindTemplateErr| match err {
        FindTemplateErr::Capture(prefix, e) => capture_error_to_tool_result(prefix, e),
        FindTemplateErr::Message(msg) => tool_error(msg),
    };

    let matches = if wait_timeout_ms > 0 {
        let start_time = std::time::Instant::now();
        let timeout = std::time::Duration::from_millis(wait_timeout_ms);
        let poll_interval = std::time::Duration::from_millis(50);
        loop {
            match capture_and_search() {
                Ok(m) if !m.is_empty() || start_time.elapsed() >= timeout => break m,
                Ok(_) => {}
                // Only retry transient WindowNotFound / CaptureTimeout errors; propagate fatal
                // configuration/selector/privacy errors immediately.
                Err(FindTemplateErr::Capture(
                    prefix,
                    e @ (capture::CaptureError::WindowNotFound(_)
                    | capture::CaptureError::CaptureTimeout { .. }),
                )) if start_time.elapsed() < timeout => {
                    let _ = (prefix, e);
                }
                Err(e) => return Err(render_err(e)),
            }
            let remaining = timeout.saturating_sub(start_time.elapsed());
            if remaining.is_zero() {
                break Vec::new();
            }
            std::thread::sleep(poll_interval.min(remaining));
        }
    } else {
        capture_and_search().map_err(render_err)?
    };

    let json_str = serde_json::to_string_pretty(&matches)
        .map_err(|e| tool_error(format!("Failed to serialize match results: {e}")))?;
    Ok(ToolCallResult {
        content: vec![ToolContent::Text {
            text: format!("Template Matches:\n{json_str}"),
        }],
        is_error: false,
    })
}

pub use crate::mcp::action::execute_verify_action_tool;
pub use crate::mcp::record::execute_record_tool;
pub use crate::mcp::session::execute_capture_session_tool;
