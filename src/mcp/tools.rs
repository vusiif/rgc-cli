use std::str::FromStr;

use crate::capture;
use crate::cli::{CoordMode, ImageFormat, Region};
use crate::doctor;
use crate::mcp::base64::base64_encode;
use crate::mcp::types::{ToolCallResult, ToolContent, ToolDefinition};
pub use crate::mcp::validation::{load_untrusted_image_input, validate_mcp_output_path};
use crate::mcp::validation::{
    parse_mcp_capture_timeout_ms, parse_mcp_png_compression, parse_mcp_privacy_policy,
    parse_mcp_window_selector, parse_optional_u32_range, parse_optional_u8_range,
};
use crate::output::{self, OutputDestination};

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
    ToolCallResult {
        content: vec![ToolContent::Text { text }],
        is_error: true,
    }
}

pub fn json_tool_result<T: serde::Serialize>(val: &T) -> ToolCallResult {
    match serde_json::to_string_pretty(val) {
        Ok(text) => ToolCallResult {
            content: vec![ToolContent::Text { text }],
            is_error: false,
        },
        Err(e) => ToolCallResult {
            content: vec![ToolContent::Text {
                text: format!("Serialization failed: {e}"),
            }],
            is_error: true,
        },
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

pub fn get_tool_definitions() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            name: "list_monitors".to_string(),
            description: "List all active physical displays/monitors with index, dimensions, DPI scale factor, and primary display flag.".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: "list_windows".to_string(),
            description: "List all active application windows with window ID, HWND (Windows), PID, title, application/process name, coordinates, dimensions, focus, and presentation state.".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "includeNoise": {
                        "type": "boolean",
                        "description": "Optional flag to include OS/shell utility noise windows (e.g. IME, Program Manager, tiny <=1x1 windows). Defaults to false."
                    }
                },
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: "capture_screen".to_string(),
            description: "Capture screen image from a monitor, application window, or rectangular region. Can return image base64 data directly or save to a file path.".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "monitor": {
                        "type": "integer",
                        "description": "0-indexed monitor index. If omitted and window is omitted, captures primary display."
                    },
                    "window": {
                        "type": "string",
                        "description": "Optional window ID (e.g. '1234'), 0x-prefixed hex HWND (e.g. '0x000B0CAC'), or window title/app name to capture a specific application window instead of a monitor."
                    },
                    "hwnd": {
                        "description": "Optional explicit window handle / ID (integer or '0x...'/decimal string). Composable with 'window', 'pid', and 'process'."
                    },
                    "pid": {
                        "type": "integer",
                        "description": "Optional process ID (PID) filter for window targeting. Composable with 'window', 'hwnd', and 'process'."
                    },
                    "process": {
                        "type": "string",
                        "description": "Optional process / application name filter (case-insensitive, optional .exe suffix). Composable with 'window', 'hwnd', and 'pid'."
                    },
                    "exact": {
                        "type": "boolean",
                        "description": "Optional flag requiring exact case-insensitive match on window title / process name instead of prefix/substring."
                    },
                    "requireUnique": {
                        "type": "boolean",
                        "description": "Optional flag failing with structured AMBIGUOUS_WINDOW_MATCH candidate list JSON if more than one window matches."
                    },
                    "includeNoise": {
                        "type": "boolean",
                        "description": "Optional flag to include OS/shell utility noise windows during non-ID window matching. Defaults to false."
                    },
                    "activeWindow": {
                        "type": "boolean",
                        "description": "Optional flag to automatically capture the currently active/focused desktop window. Supports 'clientOnly' to trim titlebars and drop shadows."
                    },
                    "clientOnly": {
                        "type": "boolean",
                        "description": "Optional flag when capturing a window or activeWindow to trim outer drop shadows and titlebars, returning only the application client/working area."
                    },
                    "noFallback": {
                        "type": "boolean",
                        "description": "Optional flag when capturing a window or activeWindow to fail fast instead of falling back to monitor-region cropping if direct window capture fails."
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
                    "aroundCursor": {
                        "type": "integer",
                        "description": "Optional radius in pixels to dynamically crop a square bounding box centered around the mouse cursor (e.g. 200 for a 400x400 box)."
                    },
                    "allMonitors": {
                        "type": "boolean",
                        "description": "Optional flag to capture all connected displays stitched into a unified virtual desktop panorama. Conflicts with 'monitor' and 'window'."
                    },
                    "region": {
                        "type": "string",
                        "description": "Cropping region in 'x,y,w,h' format (e.g. '100,100,800,600')."
                    },
                    "coords": {
                        "type": "string",
                        "enum": ["logical", "physical"],
                        "description": "Coordinate system for cropping region: 'logical' (scaled by display DPI) or 'physical' (raw pixels). Defaults to 'logical'."
                    },
                    "format": {
                        "type": "string",
                        "enum": ["png", "jpeg", "webp"],
                        "description": "Image format ('png', 'jpeg', or 'webp'). Defaults to 'png'."
                    },
                    "scale": {
                        "type": "number",
                        "description": "Optional downscale factor between 0.01 and 1.0 (e.g. 0.5 for half resolution to reduce bandwidth/tokens)."
                    },
                    "maxDimension": {
                        "type": "integer",
                        "description": "Optional maximum width or height in pixels (preserves aspect ratio)."
                    },
                    "quality": {
                        "type": "integer",
                        "description": "Optional JPEG compression quality (1-100, defaults to 85)."
                    },
                    "outputPath": {
                        "type": "string",
                        "description": "Optional file path to write image to disk. If omitted, image is returned as base64."
                    },
                    "allowOverwrite": {
                        "type": "boolean",
                        "description": "Whether to allow overwriting an existing file at outputPath. Defaults to false to prevent accidental data loss."
                    },
                    "returnBase64": {
                        "type": "boolean",
                        "description": "Whether to return image base64 data in the response. Defaults to true if outputPath is omitted."
                    },
                    "redactions": {
                        "type": "array",
                        "description": "Optional list of regions to redact for privacy. Each entry can be an object with 'region' (e.g. '100,100,200,200') and optional 'effect' ('transparent', 'blackout', 'pixelate', 'blur'; default: 'transparent'), or a string in 'x,y,w,h[:effect]' format.",
                        "items": {
                            "oneOf": [
                                { "type": "string" },
                                {
                                    "type": "object",
                                    "properties": {
                                        "region": { "type": "string" },
                                        "effect": { "type": "string", "enum": ["transparent", "blackout", "pixelate", "blur"] }
                                    },
                                    "required": ["region"]
                                }
                            ]
                        }
                    },
                    "maskWindows": {
                        "type": "array",
                        "description": "Optional list of window titles or IDs to redact from screen capture. Each entry can be 'ID|TITLE[:effect]' (e.g. '1Password', 'Terminal:blur', '1234:blackout').",
                        "items": {
                            "type": "string"
                        }
                    },
                    "grid": {
                        "type": "integer",
                        "description": "Optional grid step in pixels (e.g. 100 or 50) to overlay visual grounding grid lines and coordinate anchors for AI agent visual localization."
                    },
                    "diffWith": {
                        "type": "string",
                        "description": "Optional previous image file path or Base64 data to compute visual differences and changed bounding box."
                    },
                    "diffThreshold": {
                        "type": "integer",
                        "description": "Optional pixel difference threshold (0-255, default: 16) for diff calculation to ignore minor noise."
                    },
                    "cropChanged": {
                        "type": "boolean",
                        "description": "Optional flag to crop output image to only the bounding box of changed pixels compared to 'diffWith'."
                    },
                    "highlightDiff": {
                        "type": "boolean",
                        "description": "Optional flag to highlight detected difference bounding box on the image."
                    },
                    "timestamp": {
                        "type": "boolean",
                        "description": "Optional flag to burn a timestamp watermark badge onto the output image."
                    },
                    "tag": {
                        "type": "string",
                        "description": "Optional custom text tag to burn onto the output image."
                    },
                    "waitChange": {
                        "type": "boolean",
                        "description": "Optional flag to wait for screen/window visual change before capturing (ideal for UI automation & click validation)."
                    },
                    "waitStableMs": {
                        "type": "integer",
                        "description": "Optional duration in milliseconds the screen must remain visually stable (no changes) before capturing (ideal for settling animations)."
                    },
                    "waitTimeoutMs": {
                        "type": "integer",
                        "description": "Optional timeout in milliseconds to wait for visual change before capturing (default: 5000)."
                    },
                    "waitIntervalMs": {
                        "type": "integer",
                        "description": "Optional polling interval in milliseconds between change detection checks (default: 100)."
                    },
                    "cursor": {
                        "type": "boolean",
                        "description": "Optional flag to capture and render mouse cursor arrow onto the screenshot."
                    },
                    "highlightCursor": {
                        "type": "boolean",
                        "description": "Optional flag to highlight mouse cursor with a vivid amber focus ring."
                    },
                    "som": {
                        "type": "boolean",
                        "description": "Optional flag to detect interactive UI elements and overlay Set-of-Mark (SoM) numbered badges."
                    },
                    "somThreshold": {
                        "type": "integer",
                        "description": "Optional edge sensitivity threshold (5-100, default: 25) for UI element detection."
                    },
                    "somMaxElements": {
                        "type": "integer",
                        "description": "Optional maximum number of UI elements to detect and mark (default: 50)."
                    },
                    "accessibility": {
                        "type": "boolean",
                        "description": "Optional flag to fuse OS accessibility tree semantics (role, label, state) with detected Set-of-Mark elements."
                    },
                    "excludeWindows": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional list of window titles or patterns to exclude and blackout completely from capture."
                    },
                    "findTemplate": {
                        "type": "string",
                        "description": "Optional file path or base64 data URI of a template/icon image to locate on the screenshot."
                    },
                    "templateThreshold": {
                        "type": "number",
                        "description": "Optional minimum confidence threshold (0.0-1.0, default: 0.85) for template matching."
                    },
                    "templateMaxMatches": {
                        "type": "integer",
                        "description": "Optional maximum number of matching occurrences to return (default: 1)."
                    },
                    "highlightTemplate": {
                        "type": "boolean",
                        "description": "Optional flag to highlight found template matches with bounding boxes and confidence score badges."
                    },
                    "clickAt": {
                        "description": "Optional click target coordinate(s) in 'X,Y' or 'X,Y,LABEL' format (string or array of strings) to overlay visual ripple and target indicators."
                    },
                    "drag": {
                        "description": "Optional drag trajectory coordinate(s) in 'X1,Y1,X2,Y2' or 'X1,Y1,X2,Y2,LABEL' format (string or array of strings) to overlay directional dashed trajectory arrows."
                    },
                    "allowMissingMask": {
                        "type": "boolean",
                        "description": "Optional flag to permit capture if a configured or requested mask window is missing or not visible."
                    }
                },
                "additionalProperties": false
            }),
        },
        crate::mcp::record::get_record_tool_definition(),
        crate::mcp::action::get_verify_action_tool_definition(),
        ToolDefinition {
            name: "doctor".to_string(),
            description: "Run hardware, display, and environment diagnostics to check screen capture availability.".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: "find_template".to_string(),
            description: "Locate a visual template or icon on the active screen or window and return its exact desktop coordinates and confidence score.".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "template": {
                        "type": "string",
                        "description": "Required file path or base64 data URI of the target template/icon image to locate."
                    },
                    "threshold": {
                        "type": "number",
                        "description": "Optional minimum confidence score in range 0.0-1.0 (default: 0.85)."
                    },
                    "maxMatches": {
                        "type": "integer",
                        "description": "Optional maximum number of matching occurrences to return (default: 1)."
                    },
                    "monitor": {
                        "type": "integer",
                        "description": "Optional 0-indexed monitor index to search within."
                    },
                    "window": {
                        "type": "string",
                        "description": "Optional window title, decimal ID, or 0x-prefixed hex HWND to search within."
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
                    "noFallback": {
                        "type": "boolean",
                        "description": "Optional flag to fail fast instead of falling back to monitor-region cropping when direct window capture fails."
                    },
                    "captureTimeoutMs": {
                        "type": "integer",
                        "description": "Optional per-window capture timeout in milliseconds (100-60000, default: 3000)."
                    },
                    "region": {
                        "type": "string",
                        "description": "Optional region of interest (ROI) in 'X,Y,WIDTH,HEIGHT' format to accelerate matching and constrain search scope."
                    },
                    "waitTimeoutMs": {
                        "type": "integer",
                        "description": "Optional timeout in milliseconds to wait for template to appear before returning (default: 0 / immediate)."
                    }
                },
                "required": ["template"],
                "additionalProperties": false
            }),
        },
        crate::mcp::session::get_session_tool_definition(),
    ]
}

pub fn execute_tool_call(name: &str, arguments: &serde_json::Value) -> ToolCallResult {
    match name {
        "list_monitors" => match capture::get_monitor_infos() {
            Ok(monitors) => json_tool_result(&monitors),
            Err(e) => ToolCallResult {
                content: vec![ToolContent::Text {
                    text: format!("Failed to list monitors: {e}"),
                }],
                is_error: true,
            },
        },
        "list_windows" => {
            let include_noise = arguments
                .get("includeNoise")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            match capture::get_window_infos_with_options(include_noise) {
                Ok(windows) => json_tool_result(&windows),
                Err(e) => ToolCallResult {
                    content: vec![ToolContent::Text {
                        text: format!("Failed to list windows: {e}"),
                    }],
                    is_error: true,
                },
            }
        }
        "doctor" => {
            let report = doctor::run_doctor();
            json_tool_result(&report)
        }
        "capture_screen" => execute_capture_tool(arguments),
        "record_screen" => execute_record_tool(arguments),
        "verify_action" => execute_verify_action_tool(arguments),
        "capture_session" => execute_capture_session_tool(arguments),
        "find_template" => execute_find_template_tool(arguments),
        _ => ToolCallResult {
            content: vec![ToolContent::Text {
                text: format!("Unknown tool name: '{name}'"),
            }],
            is_error: true,
        },
    }
}

pub fn execute_capture_tool(arguments: &serde_json::Value) -> ToolCallResult {
    let monitor = if let Some(m_val) = arguments.get("monitor") {
        if let Some(idx) = m_val.as_u64() {
            Some(idx as usize)
        } else if let Some(s) = m_val.as_str() {
            match s.trim().parse::<usize>() {
                Ok(idx) => Some(idx),
                Err(_) => {
                    return ToolCallResult {
                        content: vec![ToolContent::Text {
                            text: format!(
                                "Invalid monitor index '{s}': expected a non-negative integer"
                            ),
                        }],
                        is_error: true,
                    };
                }
            }
        } else if !m_val.is_null() {
            return ToolCallResult {
                content: vec![ToolContent::Text {
                    text: format!("Invalid monitor argument '{m_val}': expected integer index"),
                }],
                is_error: true,
            };
        } else {
            None
        }
    } else {
        None
    };

    let region = if let Some(reg_val) = arguments.get("region") {
        if let Some(reg_str) = reg_val.as_str() {
            match Region::from_str(reg_str) {
                Ok(r) => Some(r),
                Err(e) => {
                    return ToolCallResult {
                        content: vec![ToolContent::Text {
                            text: format!("Invalid region '{reg_str}': {e}"),
                        }],
                        is_error: true,
                    };
                }
            }
        } else if !reg_val.is_null() {
            return ToolCallResult {
                content: vec![ToolContent::Text {
                    text: format!(
                        "Invalid region parameter '{reg_val}': expected a string in 'x,y,w,h' format (e.g. '100,100,800,600')"
                    ),
                }],
                is_error: true,
            };
        } else {
            None
        }
    } else {
        None
    };

    let coords = match arguments.get("coords").and_then(|v| v.as_str()) {
        Some("physical") => CoordMode::Physical,
        _ => CoordMode::Logical,
    };

    let explicit_format = match arguments.get("format") {
        None => None,
        Some(v) if v.is_null() => None,
        Some(v) => match v.as_str() {
            Some("png") => Some(ImageFormat::Png),
            Some("jpeg") | Some("jpg") => Some(ImageFormat::Jpeg),
            Some("webp") => Some(ImageFormat::Webp),
            _ => {
                return ToolCallResult {
                    content: vec![ToolContent::Text {
                        text: format!("Invalid format '{v}': expected 'png', 'jpeg', or 'webp'"),
                    }],
                    is_error: true,
                };
            }
        },
    };

    let scale = match arguments.get("scale") {
        None => None,
        Some(v) if v.is_null() => None,
        Some(v) => match v.as_f64() {
            Some(s) if s.is_finite() && (0.01..=1.0).contains(&s) => Some(s),
            _ => {
                return ToolCallResult {
                    content: vec![ToolContent::Text {
                        text: format!(
                            "Invalid scale '{v}': expected a positive number between 0.01 and 1.0"
                        ),
                    }],
                    is_error: true,
                };
            }
        },
    };

    let max_dimension = match parse_optional_u32_range(arguments, "maxDimension", 1, 16384) {
        Ok(d) => d,
        Err(e) => {
            return ToolCallResult {
                content: vec![ToolContent::Text { text: e }],
                is_error: true,
            };
        }
    };

    let quality = match parse_optional_u8_range(arguments, "quality", 1, 100) {
        Ok(q) => q,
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

    let capture_timeout_ms = match parse_mcp_capture_timeout_ms(arguments) {
        Ok(ms) => ms,
        Err(e) => {
            return ToolCallResult {
                content: vec![ToolContent::Text { text: e }],
                is_error: true,
            };
        }
    };

    let allow_overwrite = arguments
        .get("allowOverwrite")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let output_path = match arguments.get("outputPath") {
        None => None,
        Some(v) if v.is_null() => None,
        Some(v) => match v.as_str() {
            Some(s) => {
                match validate_mcp_output_path(s, &["png", "jpg", "jpeg", "webp"], allow_overwrite)
                {
                    Ok(pb) => Some(pb),
                    Err(e) => {
                        return ToolCallResult {
                            content: vec![ToolContent::Text {
                                text: format!("Invalid outputPath: {e}"),
                            }],
                            is_error: true,
                        };
                    }
                }
            }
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

    let format = match &output_path {
        Some(path) => match output::validate_and_infer_format(
            &OutputDestination::File(path.clone()),
            explicit_format,
        ) {
            Ok(fmt) => fmt,
            Err(e) => {
                return ToolCallResult {
                    content: vec![ToolContent::Text {
                        text: format!("Invalid format/outputPath combination: {e}"),
                    }],
                    is_error: true,
                };
            }
        },
        None => explicit_format.unwrap_or(ImageFormat::Png),
    };

    let return_base64 = arguments
        .get("returnBase64")
        .and_then(|v| v.as_bool())
        .unwrap_or(output_path.is_none());

    if output_path.is_none() && !return_base64 {
        return ToolCallResult {
            content: vec![ToolContent::Text {
                text: "Invalid capture request: either 'outputPath' must be provided or 'returnBase64' must be true.".to_string(),
            }],
            is_error: true,
        };
    }

    let grid = match parse_optional_u32_range(arguments, "grid", 1, 4096) {
        Ok(g) => g,
        Err(e) => {
            return ToolCallResult {
                content: vec![ToolContent::Text { text: e }],
                is_error: true,
            };
        }
    };
    let diff_threshold = match parse_optional_u8_range(arguments, "diffThreshold", 0, 255) {
        Ok(t) => t.unwrap_or(16),
        Err(e) => {
            return ToolCallResult {
                content: vec![ToolContent::Text { text: e }],
                is_error: true,
            };
        }
    };
    let crop_changed = arguments
        .get("cropChanged")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let highlight_diff = arguments
        .get("highlightDiff")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let timestamp = arguments
        .get("timestamp")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let tag = arguments.get("tag").and_then(|v| v.as_str());
    let wait_change = arguments
        .get("waitChange")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let wait_stable_ms = match parse_optional_u32_range(arguments, "waitStableMs", 0, 60_000) {
        Ok(ms) => ms.filter(|&v| v > 0).map(u64::from),
        Err(e) => {
            return ToolCallResult {
                content: vec![ToolContent::Text { text: e }],
                is_error: true,
            };
        }
    };
    let wait_timeout_ms = match parse_optional_u32_range(arguments, "waitTimeoutMs", 0, 60_000) {
        Ok(ms) => ms.map(u64::from).unwrap_or(5000),
        Err(e) => {
            return ToolCallResult {
                content: vec![ToolContent::Text { text: e }],
                is_error: true,
            };
        }
    };
    let wait_interval_ms = match parse_optional_u32_range(arguments, "waitIntervalMs", 10, 5000) {
        Ok(ms) => ms.map(u64::from).unwrap_or(100),
        Err(e) => {
            return ToolCallResult {
                content: vec![ToolContent::Text { text: e }],
                is_error: true,
            };
        }
    };
    let cursor_flag = arguments
        .get("cursor")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let highlight_cursor_flag = arguments
        .get("highlightCursor")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let som_flag = arguments
        .get("som")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let som_threshold = match parse_optional_u8_range(arguments, "somThreshold", 5, 100) {
        Ok(t) => t.unwrap_or(25),
        Err(e) => {
            return ToolCallResult {
                content: vec![ToolContent::Text { text: e }],
                is_error: true,
            };
        }
    };
    let som_max_elements = match parse_optional_u32_range(arguments, "somMaxElements", 1, 500) {
        Ok(m) => m.unwrap_or(50) as usize,
        Err(e) => {
            return ToolCallResult {
                content: vec![ToolContent::Text { text: e }],
                is_error: true,
            };
        }
    };
    let accessibility_flag = arguments
        .get("accessibility")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let diff_with_str = arguments.get("diffWith").and_then(|v| v.as_str());

    // Validate and preload reference diff image early to fail fast before capture
    let preloaded_diff_ref = if let Some(diff_str) = diff_with_str {
        match load_untrusted_image_input(diff_str, "diffWith") {
            Ok(img) => Some(img),
            Err(e) => {
                return ToolCallResult {
                    content: vec![ToolContent::Text {
                        text: format!("Failed to open diff reference image '{diff_str}': {e}"),
                    }],
                    is_error: true,
                };
            }
        }
    } else {
        None
    };

    let find_template_str = arguments.get("findTemplate").and_then(|v| v.as_str());
    let template_threshold = arguments
        .get("templateThreshold")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.85) as f32;
    let template_max_matches =
        match parse_optional_u32_range(arguments, "templateMaxMatches", 1, 100) {
            Ok(m) => m.unwrap_or(1) as usize,
            Err(e) => {
                return ToolCallResult {
                    content: vec![ToolContent::Text { text: e }],
                    is_error: true,
                };
            }
        };
    let highlight_template = arguments
        .get("highlightTemplate")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let preloaded_template_match = if let Some(tpl_str) = find_template_str {
        let tpl_image = match load_untrusted_image_input(tpl_str, "findTemplate") {
            Ok(img) => img,
            Err(e) => {
                return ToolCallResult {
                    content: vec![ToolContent::Text {
                        text: format!("Failed to open template image '{tpl_str}': {e}"),
                    }],
                    is_error: true,
                };
            }
        };

        Some(crate::template::TemplateMatchOptions {
            template: tpl_image,
            threshold: template_threshold,
            max_matches: template_max_matches,
            highlight: highlight_template,
        })
    } else {
        None
    };

    let privacy_policy = match parse_mcp_privacy_policy(arguments) {
        Ok(p) => p,
        Err(e) => {
            return ToolCallResult {
                content: vec![ToolContent::Text { text: e }],
                is_error: true,
            };
        }
    };

    let around_cursor = match parse_optional_u32_range(arguments, "aroundCursor", 10, 4096) {
        Ok(r) => r,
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
    let active_window = arguments
        .get("activeWindow")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let client_only = arguments
        .get("clientOnly")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let no_fallback = arguments
        .get("noFallback")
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

    let win_opts = capture::WindowCaptureOptions {
        client_only,
        coords,
        no_fallback,
        capture_timeout_ms,
        use_window_cache: true,
    };

    let target = if active_window {
        capture::CaptureTarget::ActiveWindow { options: win_opts }
    } else if all_monitors {
        capture::CaptureTarget::AllMonitors
    } else if let Some(selector) = window_selector {
        capture::CaptureTarget::Window {
            selector,
            options: win_opts,
        }
    } else {
        capture::CaptureTarget::Monitor { index: monitor }
    };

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
            ToolCallResult {
                content: vec![ToolContent::Text {
                    text: format!("Image pipeline failed ({stage}): {}", e.message),
                }],
                is_error: true,
            }
        }
    };

    let captured = if let Some(stable_ms) = wait_stable_ms {
        match capture::wait_for_visual_stability(
            &mut capture_once,
            diff_threshold,
            std::time::Duration::from_millis(stable_ms),
            std::time::Duration::from_millis(wait_timeout_ms),
            std::time::Duration::from_millis(wait_interval_ms),
        ) {
            Ok((c, _)) => c,
            Err(err) => return render_wait_err(err),
        }
    } else if wait_change {
        match capture::wait_for_visual_change(
            &mut capture_once,
            diff_threshold,
            std::time::Duration::from_millis(wait_timeout_ms),
            std::time::Duration::from_millis(wait_interval_ms),
        ) {
            Ok((c, _)) => c,
            Err(err) => return render_wait_err(err),
        }
    } else {
        match capture_once() {
            Ok(c) => c,
            Err(err) => return render_wait_err(err),
        }
    };

    let image = captured.image;
    let scale_factor = captured.scale_factor;
    let crop_offset = captured.crop_offset;
    let monitor_origin = Some(captured.origin);
    let capture_method = captured.capture_method;
    let capture_warnings = captured.warnings;

    // Action overlays: click ripples and drag trajectories
    let parsed_clicks =
        match parse_markers(arguments.get("clickAt"), crate::action::parse_click_marker) {
            Ok(c) => c,
            Err(e) => {
                return ToolCallResult {
                    content: vec![ToolContent::Text { text: e }],
                    is_error: true,
                }
            }
        };
    let parsed_drags = match parse_markers(arguments.get("drag"), crate::action::parse_drag_marker)
    {
        Ok(d) => d,
        Err(e) => {
            return ToolCallResult {
                content: vec![ToolContent::Text { text: e }],
                is_error: true,
            }
        }
    };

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

    let pipeline_result = match crate::pipeline::execute_image_pipeline(
        image,
        scale_factor,
        crop_offset,
        monitor_origin,
        &pipeline_options,
    ) {
        Ok(r) => r,
        Err(e) => {
            let stage = e.stage.as_deref().unwrap_or("pipeline");
            return ToolCallResult {
                content: vec![ToolContent::Text {
                    text: format!("Image pipeline failed ({stage}): {}", e.message),
                }],
                is_error: true,
            };
        }
    };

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
        let saved_path = match output::save_image_with_policy(
            &image,
            &destination,
            format,
            quality,
            png_compression,
            allow_overwrite,
        ) {
            Ok(p) => p,
            Err(e) => {
                return ToolCallResult {
                    content: vec![ToolContent::Text {
                        text: format!("Failed to save image to '{}': {e}", path.display()),
                    }],
                    is_error: true,
                };
            }
        };
        content.push(ToolContent::Text {
            text: format!(
                "Image successfully saved to: {} [captureMethod={}]",
                saved_path.display(),
                resolved_method
            ),
        });
    }

    if return_base64 {
        let bytes =
            match output::encode_image_bytes_with_options(&image, format, quality, png_compression)
            {
                Ok(b) => b,
                Err(e) => {
                    return ToolCallResult {
                        content: vec![ToolContent::Text {
                            text: format!("Failed to encode image as {format:?}: {e}"),
                        }],
                        is_error: true,
                    };
                }
            };

        let b64 = base64_encode(&bytes);
        let mime_type = match format {
            ImageFormat::Png => "image/png",
            ImageFormat::Jpeg => "image/jpeg",
            ImageFormat::Webp => "image/webp",
            ImageFormat::Gif => "image/gif",
        };

        content.push(ToolContent::Image {
            data: b64,
            mime_type: mime_type.to_string(),
        });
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
                bytes.len(),
                resolved_method
            ),
        });
    }

    ToolCallResult {
        content,
        is_error: false,
    }
}

pub fn execute_find_template_tool(arguments: &serde_json::Value) -> ToolCallResult {
    let tpl_str = match arguments.get("template").and_then(|v| v.as_str()) {
        Some(s) if !s.trim().is_empty() => s.trim(),
        _ => {
            return ToolCallResult {
                content: vec![ToolContent::Text {
                    text: "Missing or empty required parameter 'template'".to_string(),
                }],
                is_error: true,
            };
        }
    };

    let threshold = arguments
        .get("threshold")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.85) as f32;
    let max_matches = match parse_optional_u32_range(arguments, "maxMatches", 1, 100) {
        Ok(m) => m.unwrap_or(1) as usize,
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
    let window_selector = match parse_mcp_window_selector(arguments) {
        Ok(sel) => sel,
        Err(e) => {
            return ToolCallResult {
                content: vec![ToolContent::Text { text: e }],
                is_error: true,
            };
        }
    };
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
    let wait_timeout_ms = match parse_optional_u32_range(arguments, "waitTimeoutMs", 0, 60_000) {
        Ok(ms) => ms.map(u64::from).unwrap_or(0),
        Err(e) => {
            return ToolCallResult {
                content: vec![ToolContent::Text { text: e }],
                is_error: true,
            };
        }
    };

    let roi = match arguments.get("region").or_else(|| arguments.get("roi")) {
        None => None,
        Some(v) if v.is_null() => None,
        Some(v) => match v.as_str() {
            Some(s) => match s.parse::<Region>() {
                Ok(r) => Some(r),
                Err(e) => {
                    return ToolCallResult {
                        content: vec![ToolContent::Text {
                            text: format!("Invalid region '{s}': {e}"),
                        }],
                        is_error: true,
                    };
                }
            },
            None => {
                return ToolCallResult {
                    content: vec![ToolContent::Text {
                        text: format!(
                            "Invalid region parameter '{v}': expected a string in 'x,y,w,h' format"
                        ),
                    }],
                    is_error: true,
                };
            }
        },
    };

    // Load template image (base64 or file path) safely
    let tpl_img = match load_untrusted_image_input(tpl_str, "template") {
        Ok(img) => img,
        Err(e) => {
            return ToolCallResult {
                content: vec![ToolContent::Text { text: e }],
                is_error: true,
            };
        }
    };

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
            };
            match capture::capture_window_by_selector(selector, None, win_opts) {
                Ok(c) => (
                    c.image,
                    c.scale_factor,
                    c.crop_offset,
                    c.window_origin,
                    (c.window_id != 0).then_some(c.window_id),
                ),
                Err(e) => return Err(FindTemplateErr::Capture("Failed to capture window", e)),
            }
        } else {
            match capture::capture_screen_with_details(monitor, None, CoordMode::Physical) {
                Ok(c) => (
                    c.image,
                    c.scale_factor,
                    c.crop_offset,
                    c.monitor_origin,
                    None,
                ),
                Err(e) => return Err(FindTemplateErr::Capture("Failed to capture screen", e)),
            }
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
        FindTemplateErr::Message(msg) => ToolCallResult {
            content: vec![ToolContent::Text { text: msg }],
            is_error: true,
        },
    };

    let matches = if wait_timeout_ms > 0 {
        let start_time = std::time::Instant::now();
        let timeout = std::time::Duration::from_millis(wait_timeout_ms);
        let poll_interval = std::time::Duration::from_millis(50);
        loop {
            match capture_and_search() {
                Ok(m) => {
                    if !m.is_empty() || start_time.elapsed() >= timeout {
                        break m;
                    }
                }
                Err(e) => {
                    if start_time.elapsed() >= timeout {
                        return render_err(e);
                    }
                }
            }
            std::thread::sleep(poll_interval);
        }
    } else {
        match capture_and_search() {
            Ok(m) => m,
            Err(e) => return render_err(e),
        }
    };

    match serde_json::to_string_pretty(&matches) {
        Ok(json_str) => ToolCallResult {
            content: vec![ToolContent::Text {
                text: format!("Template Matches:\n{json_str}"),
            }],
            is_error: false,
        },
        Err(e) => ToolCallResult {
            content: vec![ToolContent::Text {
                text: format!("Failed to serialize match results: {e}"),
            }],
            is_error: true,
        },
    }
}

pub use crate::mcp::action::execute_verify_action_tool;
pub use crate::mcp::record::execute_record_tool;
pub use crate::mcp::session::execute_capture_session_tool;
