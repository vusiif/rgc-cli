#![forbid(unsafe_code)]

//! Stateful screen session management for AI Vision Agents.
//!
//! Maintains in-memory frame baselines across calls with automatic TTL eviction,
//! eliminating redundant image disk roundtrips and drastically reducing multimodal token consumption.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use image::DynamicImage;
use serde::{Deserialize, Serialize};

use crate::capture;
use crate::cli::CoordMode;
use crate::coords::CoordinateSpaceInfo;
use crate::mcp::base64::base64_encode;
use crate::mcp::tools::{capture_error_to_tool_result, validate_mcp_output_path};
use crate::mcp::types::{ToolCallResult, ToolContent, ToolDefinition};
use crate::mcp::validation::{
    parse_mcp_capture_timeout_ms, parse_mcp_png_compression, parse_mcp_window_selector,
    parse_optional_u32_range, parse_optional_u8_range,
};
use crate::output::{self, OutputDestination};
use crate::pipeline::{execute_image_pipeline, PipelineOptions};
use crate::transform::DiffBBox;

/// Maximum duration an idle session remains valid in memory (15 minutes).
pub const SESSION_TTL: Duration = Duration::from_secs(15 * 60);

/// Maximum concurrent active visual sessions retained in memory.
pub const MAX_CONCURRENT_SESSIONS: usize = 16;

/// Maximum aggregate uncompressed cache size across all active visual sessions (256 MiB).
pub const MAX_SESSION_CACHE_BYTES: usize = 256 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct SessionRecord {
    pub last_image: Arc<DynamicImage>,
    pub frame_index: u64,
    pub last_accessed: Instant,
    pub target_fingerprint: String,
}

#[derive(Debug, Clone)]
struct SessionEntry {
    record: SessionRecord,
    access_seq: u64,
}

#[derive(Clone, Default)]
pub struct SessionManager {
    sessions: Arc<Mutex<HashMap<String, SessionEntry>>>,
    next_seq: Arc<AtomicU64>,
}

static GLOBAL_SESSIONS: OnceLock<SessionManager> = OnceLock::new();

pub fn get_session_manager() -> &'static SessionManager {
    GLOBAL_SESSIONS.get_or_init(SessionManager::new)
}

impl SessionManager {
    pub fn new() -> Self {
        Self {
            sessions: Arc::new(Mutex::new(HashMap::new())),
            next_seq: Arc::new(AtomicU64::new(0)),
        }
    }

    fn next_access_seq(&self) -> u64 {
        self.next_seq.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn prune_expired(map: &mut HashMap<String, SessionEntry>) {
        let now = Instant::now();
        map.retain(|_, entry| {
            now.saturating_duration_since(entry.record.last_accessed) < SESSION_TTL
        });
    }

    fn total_cache_bytes(map: &HashMap<String, SessionEntry>) -> usize {
        map.values()
            .map(|e| e.record.last_image.as_bytes().len())
            .sum()
    }

    /// Prune expired sessions older than TTL and evict oldest if capacity or memory budget exceeded.
    pub fn cleanup(&self) {
        if let Ok(mut map) = self.sessions.lock() {
            Self::prune_expired(&mut map);
            while map.len() > MAX_CONCURRENT_SESSIONS
                || Self::total_cache_bytes(&map) > MAX_SESSION_CACHE_BYTES
            {
                if let Some(oldest_key) = map
                    .iter()
                    .min_by_key(|(_, e)| e.access_seq)
                    .map(|(k, _)| k.clone())
                {
                    map.remove(&oldest_key);
                } else {
                    break;
                }
            }
        }
    }

    pub fn get(&self, session_id: &str) -> Option<SessionRecord> {
        let mut map = self.sessions.lock().ok()?;
        Self::prune_expired(&mut map);
        if let Some(entry) = map.get_mut(session_id) {
            entry.record.last_accessed = Instant::now();
            entry.access_seq = self.next_access_seq();
            Some(entry.record.clone())
        } else {
            None
        }
    }

    /// Update session baseline with standard `DynamicImage` (backward compatibility).
    pub fn update(&self, session_id: String, image: DynamicImage, frame_index: u64) {
        self.update_with_target(session_id, Arc::new(image), frame_index, String::new());
    }

    /// Update session baseline with `Arc<DynamicImage>` and explicit capture target fingerprint.
    pub fn update_with_target(
        &self,
        session_id: String,
        image: Arc<DynamicImage>,
        frame_index: u64,
        target_fingerprint: String,
    ) {
        self.update_with_target_and_budget(
            session_id,
            image,
            frame_index,
            target_fingerprint,
            MAX_SESSION_CACHE_BYTES,
        );
    }

    fn update_with_target_and_budget(
        &self,
        session_id: String,
        image: Arc<DynamicImage>,
        frame_index: u64,
        target_fingerprint: String,
        max_cache_bytes: usize,
    ) {
        if let Ok(mut map) = self.sessions.lock() {
            Self::prune_expired(&mut map);
            let img_bytes = image.as_bytes().len();
            if img_bytes > max_cache_bytes {
                log::warn!(
                    "Skipping session '{}' baseline cache: image size ({} bytes) exceeds budget ({} bytes)",
                    session_id,
                    img_bytes,
                    max_cache_bytes
                );
                map.remove(&session_id);
                return;
            }

            let is_update = map.contains_key(&session_id);
            let existing_bytes = map
                .get(&session_id)
                .map(|e| e.record.last_image.as_bytes().len())
                .unwrap_or(0);
            let mut projected_total = Self::total_cache_bytes(&map)
                .saturating_sub(existing_bytes)
                .saturating_add(img_bytes);

            // Evict oldest other sessions until capacity and memory budgets are satisfied
            while (!is_update && map.len() >= MAX_CONCURRENT_SESSIONS)
                || projected_total > max_cache_bytes
            {
                if let Some((oldest_key, oldest_bytes)) = map
                    .iter()
                    .filter(|(k, _)| *k != &session_id)
                    .min_by_key(|(_, e)| e.access_seq)
                    .map(|(k, e)| (k.clone(), e.record.last_image.as_bytes().len()))
                {
                    map.remove(&oldest_key);
                    projected_total = projected_total.saturating_sub(oldest_bytes);
                } else {
                    break;
                }
            }

            let seq = self.next_access_seq();
            map.insert(
                session_id,
                SessionEntry {
                    record: SessionRecord {
                        last_image: image,
                        frame_index,
                        last_accessed: Instant::now(),
                        target_fingerprint,
                    },
                    access_seq: seq,
                },
            );
        }
    }

    pub fn reset(&self, session_id: &str) {
        if let Ok(mut map) = self.sessions.lock() {
            map.remove(session_id);
        }
    }
}

/// Structured JSON summary returned by `capture_session`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionResponseJson {
    pub session_id: String,
    pub frame_index: u64,
    pub is_first_frame: bool,
    pub changed: bool,
    pub changed_pixels: u64,
    pub changed_percent: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bbox: Option<DiffBBox>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tiles: Option<Vec<crate::transform::DiffTile>>,
    pub width: u32,
    pub height: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coordinates: Option<CoordinateSpaceInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture_method: Option<capture::CaptureMethod>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warnings: Option<Vec<String>>,
}

/// Returns the MCP tool definition for `capture_session`.
pub fn get_session_tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: "capture_session".to_string(),
        description: "Stateful incremental screen capture session for AI Agents. Caches prior visual state in memory to detect changes and return cropped deltas, eliminating redundant disk I/O and saving vision tokens.".to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "sessionId": {
                    "type": "string",
                    "description": "Unique session identifier for the agent (e.g. 'agent-01'). Defaults to 'default'."
                },
                "reset": {
                    "type": "boolean",
                    "description": "Reset session history and establish a new baseline from current screen state. Defaults to false."
                },
                "diffOnly": {
                    "type": "boolean",
                    "description": "When true and visual change occurs, return cropped diff image delta instead of full screen to save vision tokens. If unchanged, omits heavy base64 data. Defaults to true."
                },
                "threshold": {
                    "type": "integer",
                    "description": "Per-pixel color delta threshold (0-255, default: 16) for change detection."
                },
                "monitor": {
                    "type": "integer",
                    "description": "0-indexed monitor index. Captures primary display if omitted."
                },
                "window": {
                    "type": "string",
                    "description": "Window title substring, decimal ID, or 0x-prefixed hex HWND to target."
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
                    "description": "Optional process / application name filter (case-insensitive, optional .exe suffix)."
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
                "activeWindow": {
                    "type": "boolean",
                    "description": "Optional flag to target the currently focused/active desktop window."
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
                    "description": "Optional radius in pixels to dynamically crop a square bounding box centered around the mouse cursor."
                },
                "scale": {
                    "type": "number",
                    "description": "Downscale factor between 0.01 and 1.0 (e.g. 0.5)."
                },
                "maxDimension": {
                    "type": "integer",
                    "description": "Maximum width/height in pixels."
                },
                "cursor": {
                    "type": "boolean",
                    "description": "Render mouse cursor overlay on image."
                },
                "highlightCursor": {
                    "type": "boolean",
                    "description": "Render prominent cursor halo ring."
                },
                "som": {
                    "type": "boolean",
                    "description": "Detect interactive UI elements and overlay Set-of-Mark numbered badges."
                },
                "outputPath": {
                    "type": "string",
                    "description": "Optional file path to save output."
                },
                "allowOverwrite": {
                    "type": "boolean",
                    "description": "Allow overwriting existing file at outputPath."
                },
                "format": {
                    "type": "string",
                    "enum": ["png", "webp", "jpeg", "jpg"],
                    "description": "Image format ('png', 'webp', or 'jpeg'). Inferred from outputPath if omitted, defaulting to 'png'."
                },
                "redactions": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional privacy redaction regions: 'x,y,w,h[:effect]'."
                },
                "maskWindows": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional window titles or IDs to redact from frames."
                },
                "excludeWindows": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional list of window titles to blackout completely."
                },
                "allowMissingMask": {
                    "type": "boolean",
                    "description": "Optional flag to permit capture if a configured mask window is not found."
                },
                "tiles": {
                    "type": "boolean",
                    "description": "Optional flag to decompose visual change detection into spatial grid tiles."
                },
                "tileSize": {
                    "type": "integer",
                    "description": "Spatial grid tile size in pixels (16-512, default: 64) when 'tiles' is enabled."
                },
                "waitStableMs": {
                    "type": "integer",
                    "description": "Optional duration in milliseconds the screen must remain visually stable (no changes) before capturing."
                },
                "waitTimeoutMs": {
                    "type": "integer",
                    "description": "Optional timeout in milliseconds for visual stability waiting (default: 5000)."
                }
            },
            "additionalProperties": false
        }),
    }
}

/// Execute the `capture_session` MCP tool.
pub fn execute_capture_session_tool(arguments: &serde_json::Value) -> ToolCallResult {
    let session_id = {
        let raw = arguments
            .get("sessionId")
            .and_then(|v| v.as_str())
            .unwrap_or("default")
            .trim();
        if raw.is_empty() {
            "default".to_string()
        } else {
            raw.chars().take(128).collect()
        }
    };

    let reset_flag = arguments
        .get("reset")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let diff_only = arguments
        .get("diffOnly")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    let threshold = match parse_optional_u8_range(arguments, "threshold", 0, 255) {
        Ok(t) => t.unwrap_or(16),
        Err(e) => {
            return ToolCallResult {
                content: vec![ToolContent::Text { text: e }],
                is_error: true,
            };
        }
    };

    let tiles_flag = arguments
        .get("tiles")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let tile_size = match parse_optional_u32_range(arguments, "tileSize", 16, 512) {
        Ok(sz) => sz.unwrap_or(64),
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

    let scale = match arguments.get("scale") {
        None => None,
        Some(v) if v.is_null() => None,
        Some(v) => match v.as_f64() {
            Some(s) if s.is_finite() && (0.01..=1.0).contains(&s) => Some(s),
            _ => {
                return ToolCallResult {
                    content: vec![ToolContent::Text {
                        text: format!(
                            "Invalid scale '{v}': expected a number between 0.01 and 1.0"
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

    let explicit_format = match arguments.get("format") {
        None => None,
        Some(v) if v.is_null() => None,
        Some(v) => match v.as_str() {
            Some("webp") => Some(crate::cli::ImageFormat::Webp),
            Some("jpeg") | Some("jpg") => Some(crate::cli::ImageFormat::Jpeg),
            Some("png") => Some(crate::cli::ImageFormat::Png),
            _ => {
                return ToolCallResult {
                    content: vec![ToolContent::Text {
                        text: format!("Invalid format '{v}': expected 'png', 'webp', or 'jpeg'"),
                    }],
                    is_error: true,
                };
            }
        },
    };

    let privacy_policy = match crate::mcp::validation::parse_mcp_privacy_policy(arguments) {
        Ok(p) => p,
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

    let output_path = match arguments.get("outputPath").and_then(|v| v.as_str()) {
        Some(s) => {
            match validate_mcp_output_path(s, &["png", "webp", "jpeg", "jpg"], allow_overwrite) {
                Ok(p) => Some(p),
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
        None => None,
    };

    // Step 1: Capture current screen target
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
    let around_cursor =
        match crate::mcp::validation::parse_optional_u32_range(arguments, "aroundCursor", 10, 4096)
        {
            Ok(r) => r,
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

    let target = if active_window {
        capture::CaptureTarget::ActiveWindow { options: win_opts }
    } else if let Some(selector) = window_selector {
        capture::CaptureTarget::Window {
            selector,
            options: win_opts,
        }
    } else {
        capture::CaptureTarget::Monitor { index: monitor }
    };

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
        None => explicit_format.unwrap_or(crate::cli::ImageFormat::Png),
    };

    enum SessionWaitErr {
        Capture(capture::CaptureError),
        Pipeline(crate::api::ApiError),
    }

    let has_privacy_rules = !privacy_policy.mask_regions.is_empty()
        || !privacy_policy.mask_windows.is_empty()
        || !privacy_policy.exclude_windows.is_empty();
    let sanitize_in_wait = wait_stable_ms.is_some() && has_privacy_rules;

    let mut capture_once = || -> Result<capture::UnifiedCaptured, SessionWaitErr> {
        let mut cap = capture::capture_unified(target.clone(), None, CoordMode::Logical)
            .map_err(SessionWaitErr::Capture)?;
        if sanitize_in_wait {
            cap.image = crate::pipeline::sanitize_raw_frame(
                cap.image,
                cap.scale_factor,
                cap.crop_offset,
                Some(cap.origin),
                CoordMode::Logical,
                &privacy_policy,
            )
            .map_err(SessionWaitErr::Pipeline)?;
        }
        Ok(cap)
    };

    let render_session_err = |err: SessionWaitErr| match err {
        SessionWaitErr::Capture(e) => capture_error_to_tool_result("Session capture failed", e),
        SessionWaitErr::Pipeline(e) => {
            let stage = e.stage.as_deref().unwrap_or("pipeline");
            ToolCallResult {
                content: vec![ToolContent::Text {
                    text: format!("Pipeline execution error ({stage}): {}", e.message),
                }],
                is_error: true,
            }
        }
    };

    let c = if let Some(stable_ms) = wait_stable_ms {
        match capture::wait_for_visual_stability(
            &mut capture_once,
            threshold,
            std::time::Duration::from_millis(stable_ms),
            std::time::Duration::from_millis(wait_timeout_ms),
            std::time::Duration::from_millis(100),
        ) {
            Ok((c, _)) => c,
            Err(err) => return render_session_err(err),
        }
    } else {
        match capture_once() {
            Ok(c) => c,
            Err(err) => return render_session_err(err),
        }
    };

    let raw_image = c.image;
    let scale_factor = c.scale_factor;
    let crop_offset = c.crop_offset;
    let monitor_origin = Some(c.origin);
    let capture_method = c.capture_method;
    let capture_warnings = c.warnings;

    // Step 2: Execute base image pipeline (scale, cursor, privacy masks)
    let pipeline_opts = PipelineOptions {
        cursor: cursor_flag,
        highlight_cursor: highlight_cursor_flag,
        around_cursor,
        scale,
        max_dimension,
        som: som_flag,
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
        target_window_id: c.window_id,
        ..Default::default()
    };

    let pipeline_res = match execute_image_pipeline(
        raw_image,
        scale_factor,
        crop_offset,
        monitor_origin,
        &pipeline_opts,
    ) {
        Ok(r) => r,
        Err(e) => {
            return ToolCallResult {
                content: vec![ToolContent::Text {
                    text: format!("Pipeline execution error: {}", e.message),
                }],
                is_error: true,
            };
        }
    };

    let current_img = pipeline_res.image;
    let manager = get_session_manager();

    if reset_flag {
        manager.reset(&session_id);
    }

    let target_fingerprint = format!("{:?}:scale={:?}:max_dim={:?}", target, scale, max_dimension);

    let prior_session = manager.get(&session_id).and_then(|rec| {
        if !rec.target_fingerprint.is_empty() && rec.target_fingerprint != target_fingerprint {
            log::debug!(
                "Session '{}' target context changed from '{}' to '{}'. Resetting baseline.",
                session_id,
                rec.target_fingerprint,
                target_fingerprint
            );
            None
        } else {
            Some(rec)
        }
    });

    let (
        is_first_frame,
        frame_index,
        changed,
        changed_pixels,
        changed_percent,
        bbox,
        detected_tiles,
        output_img,
        diff_crop_offset,
        is_diff_cropped,
        pending_baseline_image,
    ) = match prior_session {
        None => (
            true,
            1u64,
            false,
            0u64,
            0.0f64,
            None,
            None,
            current_img.clone(),
            (0u32, 0u32),
            false,
            Arc::new(current_img),
        ),
        Some(record) => {
            let diff = output::calculate_image_diff(&current_img, &record.last_image, threshold);
            let next_frame_idx = record.frame_index + 1;

            if diff.changed && (diff.changed_pixels >= 50 || diff.changed_percent >= 0.05) {
                let tiles = if tiles_flag {
                    let tile_res = output::calculate_tile_diff(
                        &current_img,
                        &record.last_image,
                        threshold,
                        tile_size,
                    );
                    Some(tile_res.tiles)
                } else {
                    None
                };

                let (out_img, crop_off, is_cropped) = if diff_only {
                    if let Some(ref b) = diff.bbox {
                        let padding = 8u32;
                        let px = b.x.saturating_sub(padding);
                        let py = b.y.saturating_sub(padding);
                        (
                            output::crop_to_diff_bbox(current_img.clone(), b, padding),
                            (px, py),
                            true,
                        )
                    } else {
                        (current_img.clone(), (0, 0), false)
                    }
                } else {
                    (current_img.clone(), (0, 0), false)
                };

                (
                    false,
                    next_frame_idx,
                    true,
                    diff.changed_pixels,
                    diff.changed_percent,
                    diff.bbox,
                    tiles,
                    out_img,
                    crop_off,
                    is_cropped,
                    Arc::new(current_img),
                )
            } else {
                // No visual change: update access time, return unchanged notice without heavy image
                (
                    false,
                    next_frame_idx,
                    false,
                    diff.changed_pixels,
                    diff.changed_percent,
                    None,
                    None,
                    current_img,
                    (0u32, 0u32),
                    false,
                    Arc::clone(&record.last_image),
                )
            }
        }
    };

    let final_transform = if is_diff_cropped {
        crate::coords::CoordinateTransform::new(
            pipeline_res.transform.screen_origin,
            pipeline_res.transform.screen_scale_factor,
            pipeline_res.transform.crop_offset,
            pipeline_res.transform.image_scale,
            (
                pipeline_res.transform.diff_crop_offset.0 + diff_crop_offset.0,
                pipeline_res.transform.diff_crop_offset.1 + diff_crop_offset.1,
            ),
            pipeline_res.transform.canvas_size,
            (output_img.width(), output_img.height()),
        )
        .with_screen_coord_space(pipeline_res.transform.screen_coord_space)
    } else {
        pipeline_res.transform
    };

    let mut content = Vec::new();

    let response_json = SessionResponseJson {
        session_id: session_id.clone(),
        frame_index,
        is_first_frame,
        changed,
        changed_pixels,
        changed_percent,
        bbox,
        tiles: detected_tiles,
        width: output_img.width(),
        height: output_img.height(),
        coordinates: Some(final_transform.to_info()),
        capture_method: Some(capture_method),
        warnings: if capture_warnings.is_empty() {
            None
        } else {
            Some(capture_warnings)
        },
    };

    if let Ok(json_text) = serde_json::to_string_pretty(&response_json) {
        content.push(ToolContent::Text {
            text: format!("Session State:\n{json_text}"),
        });
    }

    let remapped_elements: Option<Vec<crate::api::UiElement>> =
        pipeline_res.elements.map(|elems| {
            if is_diff_cropped {
                remap_elements_for_diff_crop(
                    elems,
                    diff_crop_offset,
                    (output_img.width(), output_img.height()),
                    &final_transform,
                )
            } else {
                elems
            }
        });

    if let Some(ref elems) = remapped_elements {
        if let Ok(elems_json) = serde_json::to_string_pretty(elems) {
            content.push(ToolContent::Text {
                text: format!("Detected UI Elements:\n{elems_json}"),
            });
        }
    }

    // Save to disk if requested
    if let Some(ref path) = output_path {
        let destination = OutputDestination::File(path.clone());
        if let Err(e) = output::save_image_with_policy(
            &output_img,
            &destination,
            format,
            None,
            png_compression,
            allow_overwrite,
        ) {
            return ToolCallResult {
                content: vec![ToolContent::Text {
                    text: format!("Failed to save session image: {e}"),
                }],
                is_error: true,
            };
        }
    }

    // Attach base64 image: on first frame, or on visual changes, or when diffOnly is false
    if is_first_frame || changed || !diff_only {
        match output::encode_image_bytes_with_options(&output_img, format, None, png_compression) {
            Ok(bytes) => {
                let b64 = base64_encode(&bytes);
                let mime_type = match format {
                    crate::cli::ImageFormat::Webp => "image/webp",
                    crate::cli::ImageFormat::Jpeg => "image/jpeg",
                    _ => "image/png",
                };
                content.push(ToolContent::Image {
                    data: b64,
                    mime_type: mime_type.to_string(),
                });
            }
            Err(e) => {
                return ToolCallResult {
                    content: vec![ToolContent::Text {
                        text: format!("Failed to encode session image: {e}"),
                    }],
                    is_error: true,
                };
            }
        }
    }

    // COMMIT TRANSACTION: Both disk save and image encode succeeded, commit baseline update to session manager
    manager.update_with_target(
        session_id.clone(),
        pending_baseline_image,
        frame_index,
        target_fingerprint,
    );

    ToolCallResult {
        content,
        is_error: false,
    }
}

/// Remap detected SoM UI elements into a diff-cropped sub-image, recomputing both image-space
/// and screen-space coordinates via `final_transform` for partially cropped elements.
fn remap_elements_for_diff_crop(
    elems: Vec<crate::api::UiElement>,
    diff_crop_offset: (u32, u32),
    output_size: (u32, u32),
    final_transform: &crate::coords::CoordinateTransform,
) -> Vec<crate::api::UiElement> {
    let crop_x = diff_crop_offset.0;
    let crop_y = diff_crop_offset.1;
    let crop_w = output_size.0;
    let crop_h = output_size.1;

    elems
        .into_iter()
        .filter_map(|mut el| {
            let ex2 = el.x.saturating_add(el.width);
            let ey2 = el.y.saturating_add(el.height);
            let cx2 = crop_x.saturating_add(crop_w);
            let cy2 = crop_y.saturating_add(crop_h);

            // Exclude elements completely outside the cropped bounding box
            if ex2 <= crop_x || el.x >= cx2 || ey2 <= crop_y || el.y >= cy2 {
                return None;
            }

            let new_x1 = el.x.max(crop_x);
            let new_y1 = el.y.max(crop_y);
            let new_x2 = ex2.min(cx2);
            let new_y2 = ey2.min(cy2);

            el.x = new_x1.saturating_sub(crop_x);
            el.y = new_y1.saturating_sub(crop_y);
            el.width = new_x2.saturating_sub(new_x1);
            el.height = new_y2.saturating_sub(new_y1);
            el.center_x = el.x + el.width / 2;
            el.center_y = el.y + el.height / 2;

            let (sx, sy) = final_transform.image_to_screen(el.x, el.y);
            let (scx, scy) = final_transform.image_to_screen(el.center_x, el.center_y);
            el.screen_x = Some(sx);
            el.screen_y = Some(sy);
            el.screen_center_x = Some(scx);
            el.screen_center_y = Some(scy);
            Some(el)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_session_manager_lifecycle() {
        let manager = SessionManager::new();
        let img1 = DynamicImage::new_rgba8(100, 100);

        assert!(manager.get("test-01").is_none());

        manager.update("test-01".to_string(), img1.clone(), 1);
        let rec = manager.get("test-01").expect("Session should exist");
        assert_eq!(rec.frame_index, 1);

        manager.update("test-01".to_string(), img1, 2);
        let rec2 = manager.get("test-01").expect("Session should exist");
        assert_eq!(rec2.frame_index, 2);

        manager.reset("test-01");
        assert!(manager.get("test-01").is_none());
    }

    #[test]
    fn test_session_manager_lru_capacity_and_retention() {
        let manager = SessionManager::new();
        let dummy_img = DynamicImage::new_rgba8(10, 10);

        // Fill up to maximum concurrent capacity (16 sessions) — deterministic via monotonic access_seq
        for i in 0..MAX_CONCURRENT_SESSIONS {
            let id = format!("session-{i:02}");
            manager.update(id, dummy_img.clone(), i as u64);
        }

        // Verify all 16 sessions are retained and get() does NOT evict any session
        for i in 0..MAX_CONCURRENT_SESSIONS {
            let id = format!("session-{i:02}");
            let rec = manager
                .get(&id)
                .unwrap_or_else(|| panic!("Session {id} should exist"));
            assert_eq!(rec.frame_index, i as u64);
        }

        // Access session-00 again so it is the most recently accessed
        assert!(manager.get("session-00").is_some());

        // Update session-01 in place; should NOT evict any session
        manager.update("session-01".to_string(), dummy_img.clone(), 999);
        assert_eq!(manager.get("session-01").unwrap().frame_index, 999);
        assert_eq!(
            manager.sessions.lock().unwrap().len(),
            MAX_CONCURRENT_SESSIONS
        );

        // Now insert session-16 (17th unique session)
        // Since session-02 was accessed earliest among the remaining sessions, it should be the LRU victim
        manager.update("session-16".to_string(), dummy_img.clone(), 16);

        // Check map size remains capped at 16
        assert_eq!(
            manager.sessions.lock().unwrap().len(),
            MAX_CONCURRENT_SESSIONS
        );
        // session-00, session-01, and session-16 must be present
        assert!(manager.get("session-00").is_some());
        assert!(manager.get("session-01").is_some());
        assert!(manager.get("session-16").is_some());
        // session-02 was the LRU victim
        assert!(manager.get("session-02").is_none());
    }

    #[test]
    fn test_session_manager_budget_subtracts_existing_and_skips_oversized() {
        let manager = SessionManager::new();
        // Each 10x10 RGBA8 image is 400 bytes
        let img_400 = Arc::new(DynamicImage::new_rgba8(10, 10));
        // Budget = 900 bytes (fits two 400-byte sessions = 800 bytes)
        manager.update_with_target_and_budget(
            "s1".to_string(),
            img_400.clone(),
            1,
            String::new(),
            900,
        );
        manager.update_with_target_and_budget(
            "s2".to_string(),
            img_400.clone(),
            1,
            String::new(),
            900,
        );
        assert!(manager.get("s1").is_some());
        assert!(manager.get("s2").is_some());

        // Updating s1 in place with another 400-byte image must subtract s1's old 400 bytes
        // (800 - 400 + 400 = 800 <= 900) and MUST NOT evict s2!
        manager.update_with_target_and_budget(
            "s1".to_string(),
            img_400.clone(),
            2,
            String::new(),
            900,
        );
        assert_eq!(manager.get("s1").unwrap().frame_index, 2);
        assert!(manager.get("s2").is_some());

        // Oversized image (20x20 RGBA8 = 1600 bytes > 900 budget) must be skipped WITHOUT evicting s1/s2
        let img_oversized = Arc::new(DynamicImage::new_rgba8(20, 20));
        manager.update_with_target_and_budget(
            "s3".to_string(),
            img_oversized,
            1,
            String::new(),
            900,
        );
        assert!(manager.get("s3").is_none());
        assert!(manager.get("s1").is_some());
        assert!(manager.get("s2").is_some());
    }

    #[test]
    fn test_remap_elements_for_partially_cropped_som_updates_screen_coords() {
        use crate::coords::CoordinateTransform;

        // Monitor origin (100, 50), scale 1.0, diff crop offset (80, 40), output size (100, 100)
        let final_transform = CoordinateTransform::new(
            (100, 50),
            1.0,
            (0, 0),
            1.0,
            (80, 40),
            (500, 500),
            (100, 100),
        );

        // Element spans [60..120, 20..80] in pre-crop image; diff crop starts at (80, 40)
        // So visible clipped slice is [80..120, 40..80] -> local [0..40, 0..40], center (20, 20)
        // In screen coords: top-left (100+80, 50+40) = (180, 90), center (100+100, 50+60) = (200, 110)
        let elem = crate::api::UiElement {
            id: 1,
            x: 60,
            y: 20,
            width: 60,
            height: 60,
            center_x: 90,
            center_y: 50,
            screen_x: Some(160),
            screen_y: Some(70),
            screen_center_x: Some(190),
            screen_center_y: Some(100),
            role: None,
            label: None,
            enabled: None,
            source: None,
        };

        let remapped =
            remap_elements_for_diff_crop(vec![elem], (80, 40), (100, 100), &final_transform);
        assert_eq!(remapped.len(), 1);
        let el = &remapped[0];
        assert_eq!((el.x, el.y, el.width, el.height), (0, 0, 40, 40));
        assert_eq!((el.center_x, el.center_y), (20, 20));
        assert_eq!(el.screen_x, Some(180));
        assert_eq!(el.screen_y, Some(90));
        assert_eq!(el.screen_center_x, Some(200));
        assert_eq!(el.screen_center_y, Some(110));
    }

    #[test]
    fn test_capture_session_rejects_excessive_wait_timeout_and_invalid_threshold() {
        let res_to = execute_capture_session_tool(&serde_json::json!({
            "waitTimeoutMs": 120_000
        }));
        assert!(res_to.is_error);

        let res_thr = execute_capture_session_tool(&serde_json::json!({
            "threshold": 300
        }));
        assert!(res_thr.is_error);

        let res_tile = execute_capture_session_tool(&serde_json::json!({
            "tileSize": 9999
        }));
        assert!(res_tile.is_error);
    }

    #[test]
    fn test_session_tool_definition() {
        let def = get_session_tool_definition();
        assert_eq!(def.name, "capture_session");
        assert!(def.description.contains("Stateful"));

        let props = def
            .input_schema
            .get("properties")
            .expect("Properties exist");
        assert!(props.get("format").is_some());
        assert!(props.get("redactions").is_some());
        assert!(props.get("maskWindows").is_some());
        assert!(props.get("excludeWindows").is_some());
        assert!(props.get("allowMissingMask").is_some());
        assert!(props.get("tiles").is_some());
        assert!(props.get("tileSize").is_some());
    }

    #[test]
    fn test_session_diff_crop_coordinate_transform_mapping() {
        use crate::coords::CoordinateTransform;

        // Base uncropped pipeline transform: canvas 1920x1080 at screen (0, 0)
        let base_transform =
            CoordinateTransform::new((0, 0), 1.0, (0, 0), 1.0, (0, 0), (1920, 1080), (1920, 1080));

        // Diff detected changes with bbox: x=500, y=300, w=100, h=50
        // Padding is 8: px = 492, py = 292, pw = 116, ph = 66
        let diff_crop_offset = (492u32, 292u32);
        let output_size = (116u32, 66u32);

        let final_transform = CoordinateTransform::new(
            base_transform.screen_origin,
            base_transform.screen_scale_factor,
            base_transform.crop_offset,
            base_transform.image_scale,
            diff_crop_offset,
            base_transform.canvas_size,
            output_size,
        )
        .with_screen_coord_space(base_transform.screen_coord_space);

        let info = final_transform.to_info();
        assert_eq!(info.screen_coord_space, base_transform.screen_coord_space);
        assert_eq!(info.diff_crop_offset, (492, 292));
        assert_eq!(info.output_width, 116);
        assert_eq!(info.output_height, 66);

        // Top-left of the cropped diff image (0, 0) must map directly to desktop (492, 292)
        assert_eq!(final_transform.image_to_screen(0, 0), (492, 292));
        // Screen point (500, 300) must map to (8, 8) in the cropped image
        assert_eq!(final_transform.screen_to_image(500, 300), (8, 8));
        assert_eq!(final_transform.image_to_screen(8, 8), (500, 300));
    }

    #[test]
    fn test_session_target_fingerprint_reset() {
        let manager = SessionManager::new();
        let img = Arc::new(DynamicImage::new_rgba8(50, 50));

        manager.update_with_target(
            "session-t1".to_string(),
            img.clone(),
            1,
            "Target::Window('Calc'):scale=None:max_dim=None".to_string(),
        );

        let rec = manager.get("session-t1").expect("Session exists");
        assert_eq!(rec.frame_index, 1);
        assert_eq!(
            rec.target_fingerprint,
            "Target::Window('Calc'):scale=None:max_dim=None"
        );
    }
}
