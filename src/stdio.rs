#![forbid(unsafe_code)]

//! Persistent `--stdio` JSONL pipe mode for low-latency repeated captures.
//!
//! Eliminates process cold-start overhead and keeps the previous sanitized/scaled
//! frame cached in memory so `diff_with_prev: true` (with optional `crop_changed: true`)
//! computes incremental visual deltas without any disk roundtrips.

use std::collections::HashMap;
use std::io::{BufRead, ErrorKind, Write};
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use image::DynamicImage;
use log::{debug, error, info};
use serde::{Deserialize, Serialize};

use crate::action;
use crate::api::{ApiError, CaptureResultJson, ErrorCode};
use crate::capture::{
    self, CaptureTarget, MonitorInfo, UnifiedCaptured, WindowCaptureOptions, WindowInfo,
    WindowSelector,
};
use crate::cli::{
    CoordMode, ImageFormat, MaskEffect, MaskRegion, MaskWindow, PngCompression, Region,
};
use crate::config::{get_active_config, PrivacyPolicy, RgcConfig};
use crate::doctor::{self, DoctorReport};
use crate::mcp::read_bounded_line;
use crate::mcp::validation::{load_untrusted_image_input, validate_mcp_output_path};
use crate::output::{self, OutputDestination};
use crate::pipeline::{self, PipelineOptions};
use crate::template;

const MAX_STDIO_REQUEST_BYTES: usize = 16 * 1024 * 1024;
const MAX_STDIO_CACHE_SLOTS: usize = 16;
const MAX_STDIO_CACHE_BYTES: usize = 256 * 1024 * 1024;
const MAX_STDIO_TEMPLATE_MATCHES: usize = 100;
const MAX_STDIO_WAIT_TIMEOUT_MS: u64 = 60_000;
const MAX_STDIO_TILE_SIZE: u32 = 1024;

/// Abstraction over desktop capture and query subsystems to enable deterministic unit testing.
pub trait StdioBackend {
    fn capture_target(
        &mut self,
        target: CaptureTarget,
        region: Option<&Region>,
        coords: CoordMode,
    ) -> Result<UnifiedCaptured, ApiError>;

    fn wait_for_window(
        &mut self,
        selector: &WindowSelector,
        region: Option<&Region>,
        options: WindowCaptureOptions,
        timeout: Duration,
        interval: Duration,
    ) -> Result<UnifiedCaptured, ApiError>;

    fn list_monitors(&mut self) -> Result<Vec<MonitorInfo>, ApiError>;
    fn list_windows(&mut self, include_noise: bool) -> Result<Vec<WindowInfo>, ApiError>;
    fn doctor(&mut self) -> DoctorReport;
}

/// Default production backend backed by OS capture APIs.
#[derive(Default)]
pub struct SystemStdioBackend;

impl StdioBackend for SystemStdioBackend {
    fn capture_target(
        &mut self,
        target: CaptureTarget,
        region: Option<&Region>,
        coords: CoordMode,
    ) -> Result<UnifiedCaptured, ApiError> {
        capture::capture_unified(target, region, coords).map_err(Into::into)
    }

    fn wait_for_window(
        &mut self,
        selector: &WindowSelector,
        region: Option<&Region>,
        options: WindowCaptureOptions,
        timeout: Duration,
        interval: Duration,
    ) -> Result<UnifiedCaptured, ApiError> {
        capture::wait_for_window_selector_capture(selector, region, options, timeout, interval)
            .map_err(Into::into)
    }

    fn list_monitors(&mut self) -> Result<Vec<MonitorInfo>, ApiError> {
        capture::get_monitor_infos().map_err(Into::into)
    }

    fn list_windows(&mut self, include_noise: bool) -> Result<Vec<WindowInfo>, ApiError> {
        capture::get_window_infos_with_options(include_noise).map_err(Into::into)
    }

    fn doctor(&mut self) -> DoctorReport {
        doctor::run_doctor()
    }
}

#[derive(Clone)]
struct CachedStdioFrame {
    context_fingerprint: String,
    image: Arc<DynamicImage>,
    last_accessed: Instant,
}

/// Bounded in-memory cache retaining prior Stage 3 frames for zero-disk `diff_with_prev`.
#[derive(Default)]
pub struct StdioFrameCache {
    slots: HashMap<String, CachedStdioFrame>,
}

impl StdioFrameCache {
    pub fn new() -> Self {
        Self::default()
    }

    fn total_bytes(slots: &HashMap<String, CachedStdioFrame>) -> usize {
        slots
            .values()
            .map(|entry| entry.image.as_bytes().len())
            .sum()
    }

    pub fn get(&mut self, key: &str) -> Option<Arc<DynamicImage>> {
        let entry = self.slots.get_mut(key)?;
        entry.last_accessed = Instant::now();
        Some(Arc::clone(&entry.image))
    }

    /// Retrieve the cached previous frame for `key` only when its capture context fingerprint
    /// matches `expected_context`, preventing bogus cross-window/region/scale/mask diffs.
    pub fn get_with_context(
        &mut self,
        key: &str,
        expected_context: &str,
    ) -> Option<Arc<DynamicImage>> {
        let entry = self.slots.get_mut(key)?;
        if entry.context_fingerprint != expected_context {
            return None;
        }
        entry.last_accessed = Instant::now();
        Some(Arc::clone(&entry.image))
    }

    pub fn store(&mut self, key: String, image: Arc<DynamicImage>) {
        self.store_with_context(key, String::new(), image);
    }

    pub fn store_with_context(
        &mut self,
        key: String,
        context_fingerprint: String,
        image: Arc<DynamicImage>,
    ) {
        // Remove any stale baseline for `key` first so an oversized frame cannot leave
        // an outdated previous frame cached under the same session key.
        self.slots.remove(&key);

        let img_bytes = image.as_bytes().len();
        if img_bytes > MAX_STDIO_CACHE_BYTES {
            return;
        }

        while self.slots.len() >= MAX_STDIO_CACHE_SLOTS
            || (Self::total_bytes(&self.slots) + img_bytes > MAX_STDIO_CACHE_BYTES
                && !self.slots.is_empty())
        {
            if let Some(oldest_key) = self
                .slots
                .iter()
                .min_by_key(|(_, entry)| entry.last_accessed)
                .map(|(k, _)| k.clone())
            {
                self.slots.remove(&oldest_key);
            } else {
                break;
            }
        }

        self.slots.insert(
            key,
            CachedStdioFrame {
                context_fingerprint,
                image,
                last_accessed: Instant::now(),
            },
        );
    }

    pub fn reset(&mut self, key: Option<&str>) -> usize {
        match key {
            Some(k) if k != "*" => usize::from(self.slots.remove(k).is_some()),
            _ => {
                let count = self.slots.len();
                self.slots.clear();
                count
            }
        }
    }
}

/// JSONL response envelope emitted for each `--stdio` command.
#[derive(Debug, Serialize)]
pub struct StdioResponse<T> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<serde_json::Value>,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ApiError>,
}

impl<T> StdioResponse<T> {
    fn success(id: Option<serde_json::Value>, data: T) -> Self {
        Self {
            id,
            ok: true,
            data: Some(data),
            error: None,
        }
    }

    fn failure(id: Option<serde_json::Value>, error: ApiError) -> StdioResponse<()> {
        StdioResponse {
            id,
            ok: false,
            data: None,
            error: Some(error),
        }
    }
}

#[derive(Debug, Deserialize)]
struct StdioEnvelope {
    #[serde(default)]
    id: Option<serde_json::Value>,
    #[serde(alias = "cmd")]
    op: String,
    #[serde(flatten)]
    payload: serde_json::Value,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RegionInput {
    Str(String),
    Arr([i32; 4]),
    Obj {
        x: i32,
        y: i32,
        #[serde(alias = "width")]
        w: u32,
        #[serde(alias = "height")]
        h: u32,
    },
}

impl RegionInput {
    fn into_region(self) -> Result<Region, ApiError> {
        match self {
            RegionInput::Str(s) => Region::from_str(&s).map_err(|e| {
                ApiError::new(ErrorCode::BadArgs, format!("Invalid region '{s}': {e}"))
                    .with_stage("stdio_args")
            }),
            RegionInput::Arr([x, y, w, h]) => {
                if w <= 0 || h <= 0 {
                    return Err(ApiError::new(
                        ErrorCode::BadArgs,
                        "Width and height of region must be greater than 0",
                    )
                    .with_stage("stdio_args"));
                }
                Ok(Region {
                    x,
                    y,
                    width: w as u32,
                    height: h as u32,
                })
            }
            RegionInput::Obj { x, y, w, h } => {
                if w == 0 || h == 0 {
                    return Err(ApiError::new(
                        ErrorCode::BadArgs,
                        "Width and height of region must be greater than 0",
                    )
                    .with_stage("stdio_args"));
                }
                Ok(Region {
                    x,
                    y,
                    width: w,
                    height: h,
                })
            }
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum GridInput {
    Bool(bool),
    Step(u32),
}

impl GridInput {
    fn resolve(self) -> Result<Option<u32>, ApiError> {
        match self {
            GridInput::Bool(true) => Ok(Some(100)),
            GridInput::Bool(false) => Ok(None),
            GridInput::Step(step) => {
                if step < 10 {
                    return Err(ApiError::new(
                        ErrorCode::BadArgs,
                        format!("Invalid grid step '{step}': must be at least 10 pixels"),
                    )
                    .with_stage("stdio_args"));
                }
                Ok(Some(step))
            }
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum StringOrVec {
    One(String),
    Many(Vec<String>),
}

impl StringOrVec {
    fn into_vec(self) -> Vec<String> {
        match self {
            StringOrVec::One(s) => vec![s],
            StringOrVec::Many(v) => v,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum MaskRegionInput {
    Str(String),
    Obj {
        region: String,
        #[serde(default)]
        effect: Option<String>,
    },
}

impl MaskRegionInput {
    fn into_mask_region(self) -> Result<MaskRegion, ApiError> {
        match self {
            MaskRegionInput::Str(s) => MaskRegion::from_str(&s).map_err(|e| {
                ApiError::new(ErrorCode::BadArgs, format!("Invalid mask '{s}': {e}"))
                    .with_stage("stdio_args")
            }),
            MaskRegionInput::Obj { region, effect } => {
                let reg = Region::from_str(&region).map_err(|e| {
                    ApiError::new(
                        ErrorCode::BadArgs,
                        format!("Invalid mask region '{region}': {e}"),
                    )
                    .with_stage("stdio_args")
                })?;
                let eff = match effect {
                    Some(eff_str) => MaskEffect::from_str(&eff_str).map_err(|e| {
                        ApiError::new(
                            ErrorCode::BadArgs,
                            format!("Invalid mask effect '{eff_str}': {e}"),
                        )
                        .with_stage("stdio_args")
                    })?,
                    None => MaskEffect::Transparent,
                };
                Ok(MaskRegion {
                    region: reg,
                    effect: eff,
                })
            }
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum MaskWindowInput {
    Str(String),
    Obj {
        window: String,
        #[serde(default)]
        effect: Option<String>,
    },
}

impl MaskWindowInput {
    fn into_mask_window(self) -> Result<MaskWindow, ApiError> {
        match self {
            MaskWindowInput::Str(s) => MaskWindow::from_str(&s).map_err(|e| {
                ApiError::new(
                    ErrorCode::BadArgs,
                    format!("Invalid mask_window '{s}': {e}"),
                )
                .with_stage("stdio_args")
            }),
            MaskWindowInput::Obj { window, effect } => {
                let query = window.trim().to_string();
                if query.is_empty() {
                    return Err(ApiError::new(
                        ErrorCode::BadArgs,
                        "Mask window target query cannot be empty",
                    )
                    .with_stage("stdio_args"));
                }
                let eff = match effect {
                    Some(eff_str) => MaskEffect::from_str(&eff_str).map_err(|e| {
                        ApiError::new(
                            ErrorCode::BadArgs,
                            format!("Invalid mask_window effect '{eff_str}': {e}"),
                        )
                        .with_stage("stdio_args")
                    })?,
                    None => MaskEffect::Transparent,
                };
                Ok(MaskWindow { query, effect: eff })
            }
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum HwndInput {
    Unsigned(u64),
    Signed(i64),
    Str(String),
}

impl HwndInput {
    fn into_u64(self) -> Result<u64, ApiError> {
        match self {
            HwndInput::Unsigned(v) => Ok(v),
            HwndInput::Signed(v) => Ok(v as u64),
            HwndInput::Str(s) => capture::parse_hwnd_arg(&s).map_err(bad_args),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct StdioCaptureParams {
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    monitor: Option<usize>,
    #[serde(default)]
    window: Option<String>,
    #[serde(default)]
    hwnd: Option<HwndInput>,
    #[serde(default)]
    pid: Option<u32>,
    #[serde(default)]
    process: Option<String>,
    #[serde(default, alias = "className")]
    class_name: Option<String>,
    #[serde(default)]
    exact: bool,
    #[serde(default, alias = "requireUnique")]
    require_unique: bool,
    #[serde(default, alias = "includeNoise")]
    include_noise: bool,
    #[serde(default, alias = "waitWindow")]
    wait_window: Option<String>,
    #[serde(default, alias = "activeWindow")]
    active_window: bool,
    #[serde(default, alias = "allMonitors")]
    all_monitors: bool,
    #[serde(default, alias = "clientOnly")]
    client_only: bool,
    #[serde(default, alias = "noFallback")]
    no_fallback: bool,
    #[serde(default)]
    restore: bool,
    #[serde(default, alias = "captureTimeoutMs")]
    capture_timeout_ms: Option<u64>,
    #[serde(default)]
    region: Option<RegionInput>,
    #[serde(default, alias = "aroundCursor")]
    around_cursor: Option<u32>,
    #[serde(default)]
    coords: Option<String>,
    #[serde(default)]
    format: Option<String>,
    #[serde(default)]
    quality: Option<u8>,
    #[serde(default, alias = "pngCompression")]
    png_compression: Option<String>,
    #[serde(default)]
    scale: Option<f64>,
    #[serde(default, alias = "maxDimension")]
    max_dimension: Option<u32>,
    #[serde(
        default,
        alias = "includeImage",
        alias = "return_base64",
        alias = "returnBase64",
        alias = "base64"
    )]
    include_image: Option<bool>,
    #[serde(default, alias = "outputPath")]
    output_path: Option<String>,
    #[serde(default, alias = "allowOverwrite")]
    allow_overwrite: bool,
    #[serde(default)]
    clipboard: bool,
    #[serde(
        default,
        alias = "diffWithPrev",
        alias = "diff_with_last",
        alias = "diffWithLast"
    )]
    diff_with_prev: bool,
    #[serde(default, alias = "diffWith")]
    diff_with: Option<String>,
    #[serde(default, alias = "diffThreshold")]
    diff_threshold: Option<u8>,
    #[serde(default, alias = "cropChanged")]
    crop_changed: bool,
    #[serde(default, alias = "highlightDiff")]
    highlight_diff: bool,
    #[serde(default, alias = "tileDiff")]
    tile_diff: bool,
    #[serde(default, alias = "tileSize")]
    tile_size: Option<u32>,
    #[serde(default)]
    grid: Option<GridInput>,
    #[serde(default)]
    timestamp: bool,
    #[serde(default)]
    tag: Option<String>,
    #[serde(default)]
    cursor: bool,
    #[serde(default, alias = "highlightCursor")]
    highlight_cursor: bool,
    #[serde(default, alias = "waitChange")]
    wait_change: bool,
    #[serde(
        default,
        alias = "waitStable",
        alias = "wait_stable_ms",
        alias = "waitStableMs"
    )]
    wait_stable: Option<u64>,
    #[serde(default, alias = "waitTemplate")]
    wait_template: Option<String>,
    #[serde(
        default,
        alias = "waitTimeout",
        alias = "wait_timeout_ms",
        alias = "waitTimeoutMs"
    )]
    wait_timeout: Option<u64>,
    #[serde(
        default,
        alias = "waitInterval",
        alias = "wait_interval_ms",
        alias = "waitIntervalMs"
    )]
    wait_interval: Option<u64>,
    #[serde(default)]
    som: bool,
    #[serde(default, alias = "somThreshold")]
    som_threshold: Option<u8>,
    #[serde(default, alias = "somMaxElements")]
    som_max_elements: Option<usize>,
    #[serde(default, alias = "a11y")]
    accessibility: bool,
    #[serde(default, alias = "findTemplate")]
    find_template: Option<String>,
    #[serde(default, alias = "templateThreshold")]
    template_threshold: Option<f32>,
    #[serde(default, alias = "templateMaxMatches")]
    template_max_matches: Option<usize>,
    #[serde(default, alias = "highlightTemplate")]
    highlight_template: bool,
    #[serde(default, alias = "mask", alias = "redactions")]
    masks: Vec<MaskRegionInput>,
    #[serde(
        default,
        alias = "maskWindows",
        alias = "mask_window",
        alias = "maskWindow"
    )]
    mask_windows: Vec<MaskWindowInput>,
    #[serde(
        default,
        alias = "excludeWindows",
        alias = "exclude_window",
        alias = "excludeWindow"
    )]
    exclude_windows: Vec<String>,
    #[serde(default, alias = "allowMissingMask")]
    allow_missing_mask: Option<bool>,
    #[serde(default, alias = "clickAt", alias = "clicks")]
    click_at: Option<StringOrVec>,
    #[serde(default, alias = "drags")]
    drag: Option<StringOrVec>,
    #[serde(default, alias = "sessionId")]
    session_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct StdioResetParams {
    #[serde(default, alias = "sessionId")]
    session_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct StdioListWindowsParams {
    #[serde(default, alias = "includeNoise")]
    include_noise: bool,
}

fn parse_coords(raw: Option<&str>) -> Result<CoordMode, ApiError> {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None | Some("logical") => Ok(CoordMode::Logical),
        Some("physical") => Ok(CoordMode::Physical),
        Some(other) => Err(ApiError::new(
            ErrorCode::BadArgs,
            format!("Invalid coords mode '{other}': expected 'logical' or 'physical'"),
        )
        .with_stage("stdio_args")),
    }
}

fn parse_image_format(raw: Option<&str>) -> Result<Option<ImageFormat>, ApiError> {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None => Ok(None),
        Some("png") => Ok(Some(ImageFormat::Png)),
        Some("jpg") | Some("jpeg") => Ok(Some(ImageFormat::Jpeg)),
        Some("webp") => Ok(Some(ImageFormat::Webp)),
        Some("gif") => Ok(Some(ImageFormat::Gif)),
        Some(other) => Err(ApiError::new(
            ErrorCode::BadArgs,
            format!("Invalid format '{other}': expected 'png', 'jpeg', 'webp', or 'gif'"),
        )
        .with_stage("stdio_args")),
    }
}

fn bad_args(msg: impl Into<String>) -> ApiError {
    ApiError::new(ErrorCode::BadArgs, msg).with_stage("stdio_args")
}

fn resolve_target(
    params: &StdioCaptureParams,
    hwnd: Option<u64>,
    capture_timeout_ms: u64,
    coords: CoordMode,
    region_present: bool,
) -> Result<CaptureTarget, ApiError> {
    let normalized_target = params
        .target
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase());

    let query = params
        .window
        .as_deref()
        .or(params.wait_window.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let process = params
        .process
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let class_name = params
        .class_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let has_window_selector = query.is_some()
        || hwnd.is_some()
        || params.pid.is_some()
        || process.is_some()
        || class_name.is_some();

    if (params.exact || params.require_unique) && !has_window_selector {
        return Err(bad_args(
            "'exact' and 'require_unique' require at least one window selector ('window', 'hwnd', 'pid', 'process', 'class_name', or 'wait_window')",
        ));
    }

    let win_opts = WindowCaptureOptions {
        client_only: params.client_only,
        coords,
        no_fallback: params.no_fallback,
        capture_timeout_ms,
        use_window_cache: true,
        restore: params.restore,
    };

    let build_selector = || WindowSelector {
        query: query.clone(),
        hwnd,
        pid: params.pid,
        process: process.clone(),
        class_name: class_name.clone(),
        exact: params.exact,
        require_unique: params.require_unique,
        include_noise: params.include_noise,
    };

    match normalized_target.as_deref() {
        Some("all") | Some("all_monitors") => {
            if has_window_selector || params.monitor.is_some() || params.active_window {
                return Err(bad_args(
                    "Target 'all' cannot be combined with window selectors, 'monitor', or 'active_window'",
                ));
            }
            if params.client_only {
                return Err(bad_args(
                    "'client_only' requires targeting a window or active_window",
                ));
            }
            Ok(CaptureTarget::AllMonitors)
        }
        Some("active_window") | Some("active") => {
            if has_window_selector || params.monitor.is_some() || params.all_monitors {
                return Err(bad_args(
                    "Target 'active_window' cannot be combined with window selectors, 'monitor', or 'all_monitors'",
                ));
            }
            Ok(CaptureTarget::ActiveWindow { options: win_opts })
        }
        Some("window") => {
            if params.monitor.is_some() || params.all_monitors || params.active_window {
                return Err(bad_args(
                    "Target 'window' cannot be combined with 'monitor', 'all_monitors', or 'active_window'",
                ));
            }
            if !has_window_selector {
                return Err(bad_args(
                    "Target 'window' requires at least one of 'window', 'hwnd', 'pid', 'process', or 'class_name'",
                ));
            }
            Ok(CaptureTarget::Window {
                selector: build_selector(),
                options: win_opts,
            })
        }
        Some("region") => {
            if !region_present {
                return Err(bad_args("Target 'region' requires a 'region' parameter"));
            }
            if has_window_selector || params.all_monitors || params.active_window {
                return Err(bad_args(
                    "Target 'region' cannot be combined with window selectors, 'all_monitors', or 'active_window'",
                ));
            }
            if params.client_only {
                return Err(bad_args(
                    "'client_only' requires targeting a window or active_window",
                ));
            }
            Ok(CaptureTarget::Monitor {
                index: params.monitor,
            })
        }
        Some("primary") | Some("monitor") | None => {
            let mode_count = usize::from(params.active_window)
                + usize::from(params.all_monitors)
                + usize::from(has_window_selector)
                + usize::from(params.monitor.is_some());
            if mode_count > 1 {
                return Err(bad_args(
                    "Specify at most one target among 'monitor', window selectors ('window'/'hwnd'/'pid'/'process'), 'active_window', and 'all_monitors'",
                ));
            }

            if params.active_window {
                Ok(CaptureTarget::ActiveWindow { options: win_opts })
            } else if params.all_monitors {
                if params.client_only {
                    return Err(bad_args(
                        "'client_only' requires targeting a window or active_window",
                    ));
                }
                Ok(CaptureTarget::AllMonitors)
            } else if has_window_selector {
                Ok(CaptureTarget::Window {
                    selector: build_selector(),
                    options: win_opts,
                })
            } else {
                if params.client_only {
                    return Err(bad_args(
                        "'client_only' requires targeting a window or active_window",
                    ));
                }
                Ok(CaptureTarget::Monitor {
                    index: params.monitor,
                })
            }
        }
        Some(other) => Err(bad_args(format!(
            "Unknown capture target '{other}': expected 'primary', 'monitor', 'all', 'active_window', 'window', or 'region'"
        ))),
    }
}

fn sanitize_captured_for_wait(
    mut captured: UnifiedCaptured,
    coords: CoordMode,
    privacy_policy: &PrivacyPolicy,
) -> Result<UnifiedCaptured, ApiError> {
    if privacy_policy.mask_regions.is_empty()
        && privacy_policy.mask_windows.is_empty()
        && privacy_policy.exclude_windows.is_empty()
    {
        return Ok(captured);
    }
    let (sanitized_image, redactions) = pipeline::sanitize_raw_frame_with_redactions(
        captured.image,
        captured.scale_factor,
        captured.crop_offset,
        Some(captured.origin),
        coords,
        privacy_policy,
    )?;
    captured.image = sanitized_image;
    captured.pre_applied_redactions = Some(redactions);
    Ok(captured)
}

fn execute_stdio_capture<B: StdioBackend>(
    params: StdioCaptureParams,
    cache: &mut StdioFrameCache,
    backend: &mut B,
) -> Result<CaptureResultJson, ApiError> {
    let cfg = get_active_config();
    execute_stdio_capture_with_config(params, cache, backend, &cfg)
}

fn execute_stdio_capture_with_config<B: StdioBackend>(
    mut params: StdioCaptureParams,
    cache: &mut StdioFrameCache,
    backend: &mut B,
    cfg: &RgcConfig,
) -> Result<CaptureResultJson, ApiError> {
    if params.scale.is_some() && params.max_dimension.is_some() {
        return Err(bad_args("Cannot combine 'scale' and 'max_dimension'"));
    }
    if let Some(s) = params.scale {
        if !s.is_finite() || s <= 0.0 || s > 1.0 {
            return Err(bad_args(format!(
                "Invalid scale '{s}': expected a positive number <= 1.0"
            )));
        }
    }
    if let Some(dim) = params.max_dimension {
        if dim == 0 {
            return Err(bad_args("Invalid max_dimension '0': must be >= 1"));
        }
    }
    if let Some(q) = params.quality {
        if !(1..=100).contains(&q) {
            return Err(bad_args(format!(
                "Invalid quality '{q}': must be between 1 and 100"
            )));
        }
    }
    if let Some(radius) = params.around_cursor {
        if !(10..=4096).contains(&radius) {
            return Err(bad_args(format!(
                "Invalid around_cursor radius '{radius}': must be between 10 and 4096"
            )));
        }
    }
    if params.region.is_some() && params.around_cursor.is_some() {
        return Err(bad_args("Cannot combine 'region' and 'around_cursor'"));
    }
    if params.wait_change && params.wait_stable.is_some() {
        return Err(bad_args("Cannot combine 'wait_change' and 'wait_stable'"));
    }
    if params.diff_with_prev && params.diff_with.is_some() {
        return Err(bad_args("Cannot combine 'diff_with_prev' and 'diff_with'"));
    }
    if (params.crop_changed || params.highlight_diff || params.tile_diff)
        && !params.diff_with_prev
        && params.diff_with.is_none()
    {
        return Err(bad_args(
            "'crop_changed', 'highlight_diff', and 'tile_diff' require 'diff_with_prev: true' or 'diff_with'",
        ));
    }
    if params.highlight_template && params.find_template.is_none() {
        return Err(bad_args("'highlight_template' requires 'find_template'"));
    }
    if let Some(max_matches) = params.template_max_matches {
        if !(1..=MAX_STDIO_TEMPLATE_MATCHES).contains(&max_matches) {
            return Err(bad_args(format!(
                "Invalid template_max_matches '{max_matches}': must be between 1 and {MAX_STDIO_TEMPLATE_MATCHES}"
            )));
        }
    }
    if let Some(wait_ms) = params.wait_timeout {
        if wait_ms > MAX_STDIO_WAIT_TIMEOUT_MS {
            return Err(bad_args(format!(
                "Invalid wait_timeout_ms '{wait_ms}': must be at most {MAX_STDIO_WAIT_TIMEOUT_MS}"
            )));
        }
    }
    if let Some(ts) = params.tile_size {
        if !(1..=MAX_STDIO_TILE_SIZE).contains(&ts) {
            return Err(bad_args(format!(
                "Invalid tile_size '{ts}': must be between 1 and {MAX_STDIO_TILE_SIZE}"
            )));
        }
    }

    let capture_timeout_ms = match params.capture_timeout_ms {
        Some(ms) => {
            if !(capture::MIN_CAPTURE_TIMEOUT_MS..=capture::MAX_CAPTURE_TIMEOUT_MS).contains(&ms) {
                return Err(bad_args(format!(
                    "Invalid capture_timeout_ms '{ms}': must be between {} and {}",
                    capture::MIN_CAPTURE_TIMEOUT_MS,
                    capture::MAX_CAPTURE_TIMEOUT_MS
                )));
            }
            ms
        }
        None => capture::DEFAULT_CAPTURE_TIMEOUT_MS,
    };
    let png_compression = match params.png_compression.as_deref() {
        Some(raw) => PngCompression::from_str(raw).map_err(bad_args)?,
        None => PngCompression::Fast,
    };
    let parsed_hwnd = params.hwnd.take().map(HwndInput::into_u64).transpose()?;
    let region = params
        .region
        .take()
        .map(RegionInput::into_region)
        .transpose()?;
    let coords = parse_coords(params.coords.as_deref().or(cfg.defaults.coords.as_deref()))?;
    let explicit_format =
        parse_image_format(params.format.as_deref().or(cfg.defaults.format.as_deref()))?;
    let effective_quality = params.quality.or(cfg.defaults.quality);
    let grid = params
        .grid
        .take()
        .map(GridInput::resolve)
        .transpose()?
        .flatten();
    let target = resolve_target(
        &params,
        parsed_hwnd,
        capture_timeout_ms,
        coords,
        region.is_some(),
    )?;

    let validated_output_path = match params.output_path.as_deref() {
        Some(raw_path) => {
            let pb = validate_mcp_output_path(
                raw_path,
                &["png", "jpg", "jpeg", "webp", "gif"],
                params.allow_overwrite,
            )
            .map_err(bad_args)?;
            Some(pb)
        }
        None => None,
    };

    let format = match &validated_output_path {
        Some(pb) => output::validate_and_infer_format(
            &OutputDestination::File(pb.clone()),
            explicit_format,
        )?,
        None => explicit_format.unwrap_or(ImageFormat::Png),
    };

    let include_image = params
        .include_image
        .unwrap_or(validated_output_path.is_none());

    let mut req_masks = Vec::with_capacity(params.masks.len());
    for m in params.masks {
        req_masks.push(m.into_mask_region()?);
    }
    let mut req_mask_windows = Vec::with_capacity(params.mask_windows.len());
    for mw in params.mask_windows {
        req_mask_windows.push(mw.into_mask_window()?);
    }

    let privacy_policy = PrivacyPolicy::from_config_and_request(
        &cfg.privacy,
        &req_mask_windows,
        &params.exclude_windows,
        &req_masks,
        params.allow_missing_mask,
    );

    let effective_scale = if params.max_dimension.is_some() {
        None
    } else {
        params.scale.or(cfg
            .defaults
            .scale
            .filter(|s| s.is_finite() && *s > 0.0 && *s <= 1.0))
    };
    let effective_max_dimension = match (
        params.max_dimension.filter(|&d| d > 0),
        cfg.security.max_dimension.filter(|&d| d > 0),
    ) {
        (Some(req), Some(limit)) => Some(req.min(limit)),
        (Some(req), None) => Some(req),
        (None, Some(limit)) => Some(limit),
        (None, None) => None,
    };
    let effective_cursor = params.cursor || cfg.defaults.cursor.unwrap_or(false);
    let effective_som = params.som || cfg.defaults.som.unwrap_or(false);
    let effective_a11y = params.accessibility || cfg.defaults.accessibility.unwrap_or(false);

    let mut clicks = Vec::new();
    if let Some(click_strs) = params.click_at {
        for s in click_strs.into_vec() {
            clicks.push(action::parse_click_marker(&s).map_err(bad_args)?);
        }
    }
    let mut drags = Vec::new();
    if let Some(drag_strs) = params.drag {
        for s in drag_strs.into_vec() {
            drags.push(action::parse_drag_marker(&s).map_err(bad_args)?);
        }
    }

    let explicit_diff_ref = match params.diff_with.as_deref() {
        Some(diff_str) => Some(Arc::new(
            load_untrusted_image_input(diff_str, "diff_with").map_err(bad_args)?,
        )),
        None => None,
    };

    if let Some(t) = params.template_threshold {
        if !t.is_finite() || !(0.0..=1.0).contains(&t) {
            return Err(bad_args(format!(
                "'template_threshold' must be a finite number in 0.0..=1.0 (got {t})"
            )));
        }
    }

    let template_match = match params.find_template.as_deref() {
        Some(tpl_str) => {
            let tpl_img = load_untrusted_image_input(tpl_str, "find_template").map_err(bad_args)?;
            Some(template::TemplateMatchOptions {
                template: tpl_img,
                threshold: params.template_threshold.unwrap_or(0.85),
                max_matches: params.template_max_matches.unwrap_or(1),
                highlight: params.highlight_template,
            })
        }
        None => None,
    };

    let diff_threshold = params.diff_threshold.unwrap_or(16);
    let tile_size = params.tile_size.unwrap_or(32);
    let wait_timeout_ms = params.wait_timeout.unwrap_or(5000);
    let wait_timeout = Duration::from_millis(wait_timeout_ms);
    let wait_interval_ms = params
        .wait_interval
        .unwrap_or(100)
        .clamp(10, MAX_STDIO_WAIT_TIMEOUT_MS)
        .min(wait_timeout_ms.max(10));
    let wait_interval = Duration::from_millis(wait_interval_ms);
    let target_desc = format!("{target:?}");

    let (raw_captured, wait_satisfied) = if params.wait_window.is_some() {
        let selector = match &target {
            CaptureTarget::Window { selector, .. } => selector.clone(),
            _ => WindowSelector::from_query(params.wait_window.as_deref().unwrap_or_default()),
        };
        let captured = backend.wait_for_window(
            &selector,
            region.as_ref(),
            WindowCaptureOptions {
                client_only: params.client_only,
                coords,
                no_fallback: params.no_fallback,
                capture_timeout_ms,
                use_window_cache: true,
                restore: params.restore,
            },
            wait_timeout,
            wait_interval,
        )?;
        (captured, Some(true))
    } else if let Some(ref tpl_str) = params.wait_template {
        let tpl_img = load_untrusted_image_input(tpl_str, "wait_template").map_err(bad_args)?;
        // backend.capture_target already crops the frame to `region`; pass `None` for template ROI
        // so non-zero region origins are not double-cropped out of bounds.
        let (mut captured, matches) = template::wait_for_template_matches(
            || {
                let raw = backend.capture_target(target.clone(), region.as_ref(), coords)?;
                sanitize_captured_for_wait(raw, coords, &privacy_policy)
            },
            &tpl_img,
            params.template_threshold.unwrap_or(0.85),
            params.template_max_matches.unwrap_or(1),
            None,
            wait_timeout,
            wait_interval,
        )?;
        let matched = !matches.is_empty();
        if !matched {
            debug!("No wait_template match before timeout; proceeding with latest frame");
            captured.warnings.push(format!(
                "wait_template timed out after {} ms before finding a match; returning latest frame",
                wait_timeout.as_millis()
            ));
        }
        (captured, Some(matched))
    } else if let Some(stable_ms) = params.wait_stable {
        let (mut captured, stabilized) = capture::wait_for_visual_stability(
            || {
                let raw = backend.capture_target(target.clone(), region.as_ref(), coords)?;
                sanitize_captured_for_wait(raw, coords, &privacy_policy)
            },
            diff_threshold,
            Duration::from_millis(stable_ms),
            wait_timeout,
            wait_interval,
        )?;
        if !stabilized {
            debug!("Screen did not stabilize before timeout; proceeding with latest frame");
            captured.warnings.push(format!(
                "wait_stable timed out after {} ms before screen stabilized; returning latest frame",
                wait_timeout.as_millis()
            ));
        }
        (captured, Some(stabilized))
    } else if params.wait_change {
        let (mut captured, detected_change) = capture::wait_for_visual_change(
            || {
                let raw = backend.capture_target(target.clone(), region.as_ref(), coords)?;
                sanitize_captured_for_wait(raw, coords, &privacy_policy)
            },
            diff_threshold,
            wait_timeout,
            wait_interval,
        )?;
        if !detected_change {
            debug!("No visual change detected before timeout; proceeding with latest frame");
            captured.warnings.push(format!(
                "wait_change timed out after {} ms before visual change was detected; returning latest frame",
                wait_timeout.as_millis()
            ));
        }
        (captured, Some(detected_change))
    } else {
        (
            backend.capture_target(target, region.as_ref(), coords)?,
            None,
        )
    };

    let session_key = params
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(128).collect::<String>())
        .unwrap_or_else(|| "default".to_string());

    let context_fingerprint = format!(
        "target={target_desc}|win_id={:?}|region={region:?}|around_cursor={:?}|coords={coords:?}|scale={:?}|max_dim={:?}|cursor={effective_cursor}|hl_cursor={}|masks={:?}|mask_win={:?}|excl_win={:?}|allow_missing={}",
        raw_captured.window_id,
        params.around_cursor,
        effective_scale,
        effective_max_dimension,
        params.highlight_cursor,
        privacy_policy.mask_regions,
        privacy_policy.mask_windows,
        privacy_policy.exclude_windows,
        privacy_policy.allow_missing_mask,
    );

    let cached_prev_ref = if params.diff_with_prev {
        cache.get_with_context(&session_key, &context_fingerprint)
    } else {
        None
    };

    let effective_diff_arc = cached_prev_ref.or_else(|| explicit_diff_ref.clone());
    let tile_ref_holder = if params.tile_diff {
        effective_diff_arc.clone()
    } else {
        None
    };

    let pipeline_options = PipelineOptions {
        cursor: effective_cursor,
        highlight_cursor: params.highlight_cursor,
        manual_masks: privacy_policy.mask_regions,
        mask_windows: privacy_policy.mask_windows,
        exclude_windows: privacy_policy.exclude_windows,
        allow_missing_mask: privacy_policy.allow_missing_mask,
        pre_applied_redactions: raw_captured.pre_applied_redactions,
        coords_mode: coords,
        scale: effective_scale,
        max_dimension: effective_max_dimension,
        diff_ref: None,
        diff_ref_arc: effective_diff_arc,
        retain_pre_diff_image: true,
        diff_threshold,
        crop_changed: params.crop_changed,
        highlight_diff: params.highlight_diff,
        grid,
        timestamp: params.timestamp,
        tag: params.tag,
        som: effective_som,
        som_threshold: params.som_threshold.unwrap_or(25),
        som_max_elements: params.som_max_elements.unwrap_or(50),
        accessibility: effective_a11y,
        a11y_nodes_override: None,
        template_match,
        clicks,
        drags,
        around_cursor: params.around_cursor,
        global_cursor_override: None,
        screen_coord_space_override: None,
        target_window_id: raw_captured.window_id,
        capture_method: Some(raw_captured.capture_method),
        warnings: raw_captured.warnings,
    };

    let pipeline_result = pipeline::execute_image_pipeline(
        raw_captured.image,
        raw_captured.scale_factor,
        raw_captured.crop_offset,
        Some(raw_captured.origin),
        &pipeline_options,
    )?;

    let final_image_arc = Arc::new(pipeline_result.image);
    let next_prev_arc = pipeline_result
        .pre_diff_image
        .map(Arc::new)
        .unwrap_or_else(|| Arc::clone(&final_image_arc));

    let tile_diff_result = tile_ref_holder.as_deref().map(|ref_image| {
        crate::transform::calculate_tile_diff(&next_prev_arc, ref_image, diff_threshold, tile_size)
    });

    if params.clipboard {
        output::copy_to_clipboard(&final_image_arc)?;
    }

    let mut saved_path_str = None;
    let mut size_bytes = None;
    if let Some(ref path) = validated_output_path {
        let saved_path = output::save_image_with_policy(
            &final_image_arc,
            &OutputDestination::File(path.clone()),
            format,
            effective_quality,
            png_compression,
            params.allow_overwrite,
        )?;
        if let Ok(meta) = std::fs::metadata(&saved_path) {
            size_bytes = Some(meta.len());
        }
        saved_path_str = Some(saved_path.display().to_string());
    }

    let (image_base64, mime_type) = if include_image {
        let (b64, mime, encoded_len) = output::encode_image_base64_with_options(
            &final_image_arc,
            format,
            effective_quality,
            png_compression,
        )?;
        if size_bytes.is_none() {
            size_bytes = Some(encoded_len);
        }
        (Some(b64), Some(mime.to_string()))
    } else {
        (None, None)
    };

    // Commit previous-frame cache only after output encoding/saving succeeded.
    cache.store_with_context(session_key, context_fingerprint, next_prev_arc);

    let clicks_out = pipeline_result.clicks.filter(|c| !c.is_empty());
    let drags_out = pipeline_result.drags.filter(|d| !d.is_empty());
    let warnings_out = if pipeline_result.warnings.is_empty() {
        None
    } else {
        Some(pipeline_result.warnings)
    };

    Ok(CaptureResultJson {
        status: "success".to_string(),
        path: saved_path_str,
        width: final_image_arc.width(),
        height: final_image_arc.height(),
        format,
        clipboard: params.clipboard,
        size_bytes,
        diff: pipeline_result.diff,
        cursor: pipeline_result.cursor,
        elements: pipeline_result.elements,
        action_verification: None,
        clicks: clicks_out,
        drags: drags_out,
        coordinates: Some(pipeline_result.coordinates),
        matches: pipeline_result.matches,
        tiles: tile_diff_result.map(|t| t.tiles),
        image_base64,
        mime_type,
        capture_method: pipeline_result.capture_method,
        warnings: warnings_out,
        wait_satisfied,
    })
}

/// Process a single incoming JSONL line against the given cache and backend.
/// Returns `(serialized_response_line, should_quit)`.
pub fn handle_stdio_line<B: StdioBackend>(
    line: &str,
    cache: &mut StdioFrameCache,
    backend: &mut B,
) -> (String, bool) {
    let req: StdioEnvelope = match serde_json::from_str(line) {
        Ok(r) => r,
        Err(e) => {
            let err = ApiError::new(ErrorCode::BadArgs, format!("Invalid JSONL command: {e}"))
                .with_stage("stdio_parse");
            let resp = StdioResponse::<()>::failure(None, err);
            return (
                serde_json::to_string(&resp)
                    .unwrap_or_else(|_| r#"{"ok":false,"error":{"errorCode":"ENCODE_FAILED","message":"Serialization failed","exitCode":8}}"#.to_string()),
                false,
            );
        }
    };

    let id = req.id;
    let op_norm = req.op.trim().to_ascii_lowercase();

    let (json_res, should_quit) = match op_norm.as_str() {
        "ping" => (
            serde_json::to_string(&StdioResponse::success(
                id,
                serde_json::json!({ "pong": true }),
            )),
            false,
        ),
        "quit" | "exit" => (
            serde_json::to_string(&StdioResponse::success(
                id,
                serde_json::json!({ "bye": true }),
            )),
            true,
        ),
        "reset" => match serde_json::from_value::<StdioResetParams>(req.payload) {
            Ok(reset_params) => {
                let cleared = cache.reset(reset_params.session_id.as_deref());
                (
                    serde_json::to_string(&StdioResponse::success(
                        id,
                        serde_json::json!({ "reset": true, "cleared": cleared }),
                    )),
                    false,
                )
            }
            Err(e) => (
                serde_json::to_string(&StdioResponse::<()>::failure(
                    id,
                    bad_args(format!("Invalid reset parameters: {e}")),
                )),
                false,
            ),
        },
        "list_monitors" | "listmonitors" => match backend.list_monitors() {
            Ok(monitors) => (serde_json::to_string(&StdioResponse::success(id, monitors)), false),
            Err(e) => (
                serde_json::to_string(&StdioResponse::<()>::failure(id, e)),
                false,
            ),
        },
        "list_windows" | "listwindows" => {
            match serde_json::from_value::<StdioListWindowsParams>(req.payload) {
                Ok(lw_params) => match backend.list_windows(lw_params.include_noise) {
                    Ok(windows) => (serde_json::to_string(&StdioResponse::success(id, windows)), false),
                    Err(e) => (
                        serde_json::to_string(&StdioResponse::<()>::failure(id, e)),
                        false,
                    ),
                },
                Err(e) => (
                    serde_json::to_string(&StdioResponse::<()>::failure(
                        id,
                        bad_args(format!("Invalid list_windows parameters: {e}")),
                    )),
                    false,
                ),
            }
        }
        "doctor" => {
            let report = backend.doctor();
            (
                serde_json::to_string(&StdioResponse::success(id, report)),
                false,
            )
        }
        "capture" => {
            let result = match serde_json::from_value::<StdioCaptureParams>(req.payload) {
                Ok(params) => execute_stdio_capture(params, cache, backend),
                Err(e) => Err(bad_args(format!("Invalid capture parameters: {e}"))),
            };
            match result {
                Ok(data) => (
                    serde_json::to_string(&StdioResponse::success(id, data)),
                    false,
                ),
                Err(err) => (
                    serde_json::to_string(&StdioResponse::<()>::failure(id, err)),
                    false,
                ),
            }
        }
        other => (
            serde_json::to_string(&StdioResponse::<()>::failure(
                id,
                bad_args(format!(
                    "Unknown stdio op '{other}': expected 'capture', 'ping', 'list_monitors', 'list_windows', 'doctor', 'reset', or 'quit'"
                )),
            )),
            false,
        ),
    };

    let line_out = json_res.unwrap_or_else(|e| {
        serde_json::to_string(&StdioResponse::<()>::failure(
            None,
            ApiError::new(
                ErrorCode::EncodeFailed,
                format!("JSONL serialization failed: {e}"),
            ),
        ))
        .unwrap_or_else(|_| {
            r#"{"ok":false,"error":{"errorCode":"ENCODE_FAILED","message":"Serialization failed","exitCode":8}}"#
                .to_string()
        })
    });

    (line_out, should_quit)
}

fn write_jsonl_line(writer: &mut impl Write, line: &str) -> std::io::Result<bool> {
    if let Err(e) = writeln!(writer, "{line}") {
        if e.kind() == ErrorKind::BrokenPipe {
            return Ok(false);
        }
        return Err(e);
    }
    if let Err(e) = writer.flush() {
        if e.kind() == ErrorKind::BrokenPipe {
            return Ok(false);
        }
        return Err(e);
    }
    Ok(true)
}

/// Run the JSONL stdio loop with an explicit backend (testable without display hardware).
pub fn run_stdio_loop_with_backend<B: StdioBackend>(
    mut reader: impl BufRead,
    mut writer: impl Write,
    backend: &mut B,
) -> std::io::Result<()> {
    info!("Starting persistent --stdio JSONL loop");
    let mut cache = StdioFrameCache::new();
    let mut line_buf = String::with_capacity(4096);

    loop {
        match read_bounded_line(&mut reader, &mut line_buf, MAX_STDIO_REQUEST_BYTES) {
            Ok(0) => break,
            Ok(_) => {
                let trimmed = line_buf.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let (resp_line, should_quit) = handle_stdio_line(trimmed, &mut cache, backend);
                if line_buf.capacity() > 64 * 1024 {
                    line_buf = String::with_capacity(4096);
                }
                if !write_jsonl_line(&mut writer, &resp_line)? {
                    break;
                }
                if should_quit {
                    break;
                }
            }
            Err(e) => {
                if e.kind() == ErrorKind::UnexpectedEof || e.kind() == ErrorKind::BrokenPipe {
                    break;
                }
                if e.kind() == ErrorKind::InvalidData {
                    // Line exceeded MAX_STDIO_REQUEST_BYTES or contained invalid UTF-8;
                    // `read_bounded_line` already drained through `\n`, so report the error
                    // and keep the persistent session + LRU frame cache alive.
                    error!("Malformed/oversized line on --stdio stdin: {e}");
                    let err_resp = StdioResponse::<()>::failure(
                        None,
                        ApiError::new(ErrorCode::BadArgs, format!("Input stream error: {e}"))
                            .with_stage("stdio_read"),
                    );
                    if let Ok(line) = serde_json::to_string(&err_resp) {
                        if !write_jsonl_line(&mut writer, &line)? {
                            break;
                        }
                    }
                    continue;
                }
                error!("Error reading line from --stdio stdin: {e}");
                let err_resp = StdioResponse::<()>::failure(
                    None,
                    ApiError::new(ErrorCode::BadArgs, format!("Input stream error: {e}"))
                        .with_stage("stdio_read"),
                );
                if let Ok(line) = serde_json::to_string(&err_resp) {
                    let _ = write_jsonl_line(&mut writer, &line);
                }
                break;
            }
        }
    }

    info!("Exiting persistent --stdio JSONL loop");
    Ok(())
}

/// Run the JSONL stdio loop over process standard input and output.
pub fn run_stdio_server() -> std::io::Result<()> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut backend = SystemStdioBackend;
    run_stdio_loop_with_backend(stdin.lock(), stdout.lock(), &mut backend)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::base64::base64_decode;
    use image::RgbaImage;

    struct MockBackend {
        frames: Vec<DynamicImage>,
        call_count: usize,
        last_coords: Option<CoordMode>,
    }

    impl MockBackend {
        fn new(frames: Vec<DynamicImage>) -> Self {
            Self {
                frames,
                call_count: 0,
                last_coords: None,
            }
        }
    }

    impl StdioBackend for MockBackend {
        fn capture_target(
            &mut self,
            _target: CaptureTarget,
            region: Option<&Region>,
            coords: CoordMode,
        ) -> Result<UnifiedCaptured, ApiError> {
            self.last_coords = Some(coords);
            let idx = self.call_count.min(self.frames.len().saturating_sub(1));
            self.call_count += 1;
            let mut img = self.frames[idx].clone();
            let mut crop_offset = (0, 0);
            if let Some(r) = region {
                img = img.crop_imm(r.x.max(0) as u32, r.y.max(0) as u32, r.width, r.height);
                crop_offset = (r.x.max(0) as u32, r.y.max(0) as u32);
            }
            Ok(UnifiedCaptured {
                image: img,
                scale_factor: 1.0,
                crop_offset,
                origin: (100, 200),
                capture_method: capture::CaptureMethod::DirectMonitor,
                warnings: Vec::new(),
                window_id: None,
                pre_applied_redactions: None,
            })
        }

        fn wait_for_window(
            &mut self,
            _selector: &WindowSelector,
            region: Option<&Region>,
            _options: WindowCaptureOptions,
            _timeout: Duration,
            _interval: Duration,
        ) -> Result<UnifiedCaptured, ApiError> {
            self.capture_target(
                CaptureTarget::Monitor { index: None },
                region,
                CoordMode::Logical,
            )
        }

        fn list_monitors(&mut self) -> Result<Vec<MonitorInfo>, ApiError> {
            Ok(vec![MonitorInfo {
                index: 0,
                name: "MockDisplay".to_string(),
                is_primary: true,
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                scale_factor: 1.0,
            }])
        }

        fn list_windows(&mut self, _include_noise: bool) -> Result<Vec<WindowInfo>, ApiError> {
            Ok(vec![WindowInfo {
                id: 42,
                hwnd: capture::format_hwnd(42),
                pid: 1234,
                title: "MockWindow".to_string(),
                app_name: "MockApp".to_string(),
                class_name: Some("MockWindowClass".to_string()),
                x: 10,
                y: 20,
                width: 800,
                height: 600,
                is_minimized: false,
                is_maximized: false,
                is_focused: true,
                state: capture::WindowState::Normal,
            }])
        }

        fn doctor(&mut self) -> DoctorReport {
            DoctorReport {
                os: "test".to_string(),
                arch: "x86_64".to_string(),
                backend: "Mock".to_string(),
                monitors_detected: 1,
                primary_monitor: Some("MockDisplay".to_string()),
                windows_detected: 1,
                clipboard_available: false,
                supported_formats: vec!["PNG".to_string()],
                status: "Operational".to_string(),
            }
        }
    }

    fn solid_rgba(w: u32, h: u32, color: [u8; 4]) -> DynamicImage {
        let mut rgba = RgbaImage::new(w, h);
        for p in rgba.pixels_mut() {
            *p = image::Rgba(color);
        }
        DynamicImage::ImageRgba8(rgba)
    }

    #[test]
    fn test_stdio_ping_query_and_quit_loop() {
        let input = concat!(
            "{\"id\":1,\"op\":\"ping\"}\n",
            "{\"id\":\"m\",\"cmd\":\"list_monitors\"}\n",
            "{\"id\":3,\"op\":\"list_windows\"}\n",
            "{\"id\":4,\"op\":\"doctor\"}\n",
            "{\"id\":5,\"op\":\"quit\"}\n",
            "{\"id\":6,\"op\":\"ping\"}\n"
        );
        let mut output = Vec::new();
        let mut backend = MockBackend::new(vec![solid_rgba(10, 10, [0, 0, 0, 255])]);

        run_stdio_loop_with_backend(input.as_bytes(), &mut output, &mut backend).unwrap();

        let text = String::from_utf8(output).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        // Loop must stop after `quit`, so id=6 is never processed
        assert_eq!(lines.len(), 5);

        let v0: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(v0["id"], 1);
        assert_eq!(v0["ok"], true);
        assert_eq!(v0["data"]["pong"], true);

        let v1: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(v1["id"], "m");
        assert_eq!(v1["data"][0]["name"], "MockDisplay");

        let v2: serde_json::Value = serde_json::from_str(lines[2]).unwrap();
        assert_eq!(v2["data"][0]["title"], "MockWindow");

        let v3: serde_json::Value = serde_json::from_str(lines[3]).unwrap();
        assert_eq!(v3["data"]["backend"], "Mock");

        let v4: serde_json::Value = serde_json::from_str(lines[4]).unwrap();
        assert_eq!(v4["data"]["bye"], true);
    }

    #[test]
    fn test_stdio_diff_with_prev_incremental_crop_and_clean_cache() {
        // Frame 1: solid dark gray 120x120
        let frame1 = solid_rgba(120, 120, [20, 20, 20, 255]);

        // Frame 2: same 120x120 with a 20x20 bright patch at (50, 50)
        let mut f2_rgba = frame1.to_rgba8();
        for y in 50..70 {
            for x in 50..70 {
                f2_rgba.put_pixel(x, y, image::Rgba([255, 255, 255, 255]));
            }
        }
        let frame2 = DynamicImage::ImageRgba8(f2_rgba);

        // Frame 3: identical to Frame 2 (proves Frame 2 cached the full 120x120 uncropped frame,
        // NOT the cropped 36x36 delta and NOT the grid overlay!)
        let frame3 = frame2.clone();

        let input = concat!(
            "{\"id\":1,\"op\":\"capture\",\"format\":\"webp\",\"grid\":true}\n",
            "{\"id\":2,\"op\":\"capture\",\"diff_with_prev\":true,\"crop_changed\":true,\"grid\":50}\n",
            "{\"id\":3,\"op\":\"capture\",\"diff_with_prev\":true,\"crop_changed\":true}\n",
            "{\"id\":4,\"op\":\"reset\"}\n",
            "{\"id\":5,\"op\":\"capture\",\"diff_with_prev\":true,\"include_image\":false}\n"
        );

        let mut output = Vec::new();
        let mut backend = MockBackend::new(vec![frame1, frame2, frame3.clone(), frame3]);
        run_stdio_loop_with_backend(input.as_bytes(), &mut output, &mut backend).unwrap();

        let text = String::from_utf8(output).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 5);

        // Response 1: full 120x120 WebP inline base64, no diff yet
        let r1: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(r1["ok"], true);
        assert_eq!(r1["data"]["width"], 120);
        assert_eq!(r1["data"]["height"], 120);
        assert_eq!(r1["data"]["mimeType"], "image/webp");
        assert!(r1["data"]["diff"].is_null());
        assert!(r1["data"]["path"].is_null());
        let b64_1 = r1["data"]["imageBase64"].as_str().unwrap();
        let decoded_1 = base64_decode(b64_1).unwrap();
        assert_eq!(&decoded_1[0..4], b"RIFF");

        // Response 2: cropped to 20x20 changed patch + 8px padding = 36x36 PNG
        let r2: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(r2["ok"], true);
        assert_eq!(r2["data"]["diff"]["changed"], true);
        assert_eq!(r2["data"]["diff"]["changedPixels"], 400);
        assert_eq!(r2["data"]["width"], 36);
        assert_eq!(r2["data"]["height"], 36);
        assert_eq!(r2["data"]["mimeType"], "image/png");
        assert_eq!(
            r2["data"]["coordinates"]["diffCropOffset"],
            serde_json::json!([42, 42])
        );
        let decoded_2 = base64_decode(r2["data"]["imageBase64"].as_str().unwrap()).unwrap();
        let img_2 = image::load_from_memory(&decoded_2).unwrap();
        assert_eq!((img_2.width(), img_2.height()), (36, 36));

        // Response 3: Frame 3 == Frame 2, so diff.changed MUST be false (unpolluted by grid or crop!)
        let r3: serde_json::Value = serde_json::from_str(lines[2]).unwrap();
        assert_eq!(r3["ok"], true);
        assert_eq!(r3["data"]["diff"]["changed"], false);
        assert_eq!(r3["data"]["diff"]["changedPixels"], 0);
        assert_eq!(r3["data"]["width"], 120);
        assert_eq!(r3["data"]["height"], 120);

        // Response 4: reset clears cached frame
        let r4: serde_json::Value = serde_json::from_str(lines[3]).unwrap();
        assert_eq!(r4["data"]["reset"], true);
        assert_eq!(r4["data"]["cleared"], 1);

        // Response 5: after reset, diff_with_prev has no baseline, and include_image=false omits imageBase64
        let r5: serde_json::Value = serde_json::from_str(lines[4]).unwrap();
        assert_eq!(r5["ok"], true);
        assert!(r5["data"]["diff"].is_null());
        assert!(r5["data"]["imageBase64"].is_null());
        assert!(r5["data"]["mimeType"].is_null());
    }

    #[test]
    fn test_stdio_recovers_from_malformed_and_invalid_commands() {
        let input = concat!(
            "{bad json\n",
            "{\"id\":2,\"op\":\"unknown_op\"}\n",
            "{\"id\":3,\"op\":\"capture\",\"crop_changed\":true}\n",
            "{\"id\":4,\"op\":\"capture\",\"target\":\"region\",\"region\":{\"x\":10,\"y\":10,\"w\":30,\"h\":20},\"coords\":\"physical\"}\n"
        );
        let mut output = Vec::new();
        let mut backend = MockBackend::new(vec![solid_rgba(100, 100, [1, 2, 3, 255])]);

        run_stdio_loop_with_backend(input.as_bytes(), &mut output, &mut backend).unwrap();

        let text = String::from_utf8(output).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 4);

        let e1: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(e1["ok"], false);
        assert_eq!(e1["error"]["errorCode"], "BAD_ARGS");

        let e2: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(e2["id"], 2);
        assert_eq!(e2["ok"], false);

        let e3: serde_json::Value = serde_json::from_str(lines[2]).unwrap();
        assert_eq!(e3["id"], 3);
        assert_eq!(e3["ok"], false);
        assert!(e3["error"]["message"]
            .as_str()
            .unwrap()
            .contains("diff_with_prev"));

        let ok4: serde_json::Value = serde_json::from_str(lines[3]).unwrap();
        assert_eq!(ok4["id"], 4);
        assert_eq!(ok4["ok"], true);
        assert_eq!(ok4["data"]["width"], 30);
        assert_eq!(ok4["data"]["height"], 20);
        assert_eq!(backend.last_coords, Some(CoordMode::Physical));
    }

    #[test]
    fn test_stdio_cache_eviction_tile_diff_and_failure_preserves_prev() {
        // 1. Cache LRU eviction beyond MAX_STDIO_CACHE_SLOTS
        let mut cache = StdioFrameCache::new();
        for i in 0..(MAX_STDIO_CACHE_SLOTS + 4) {
            cache.store(
                format!("s-{i}"),
                Arc::new(solid_rgba(8, 8, [i as u8, 0, 0, 255])),
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(cache.get("s-0").is_none());
        assert!(cache
            .get(&format!("s-{}", MAX_STDIO_CACHE_SLOTS + 3))
            .is_some());

        // 2. Failure mid-session does not overwrite prev frame, and tile_diff works with crop_changed
        let f1 = solid_rgba(128, 128, [0, 0, 0, 255]);
        let mut f2_rgba = f1.to_rgba8();
        for y in 64..96 {
            for x in 64..96 {
                f2_rgba.put_pixel(x, y, image::Rgba([255, 255, 255, 255]));
            }
        }
        let f2 = DynamicImage::ImageRgba8(f2_rgba);

        let mut backend = MockBackend::new(vec![f1, f2]);
        let mut test_cache = StdioFrameCache::new();

        // First frame seeds cache
        let (r1_str, _) = handle_stdio_line(
            r#"{"id":1,"op":"capture","include_image":false}"#,
            &mut test_cache,
            &mut backend,
        );
        let r1: serde_json::Value = serde_json::from_str(&r1_str).unwrap();
        assert_eq!(r1["ok"], true);

        // Failing capture (invalid quality=0) must leave cached Frame 1 intact
        let (r_err_str, _) = handle_stdio_line(
            r#"{"id":2,"op":"capture","quality":0}"#,
            &mut test_cache,
            &mut backend,
        );
        let r_err: serde_json::Value = serde_json::from_str(&r_err_str).unwrap();
        assert_eq!(r_err["ok"], false);

        // Subsequent diff_with_prev + tile_diff + crop_changed still sees Frame 1 baseline
        let (r3_str, _) = handle_stdio_line(
            r#"{"id":3,"op":"capture","diff_with_prev":true,"crop_changed":true,"tile_diff":true,"tile_size":32}"#,
            &mut test_cache,
            &mut backend,
        );
        let r3: serde_json::Value = serde_json::from_str(&r3_str).unwrap();
        assert_eq!(r3["ok"], true);
        assert_eq!(r3["data"]["diff"]["changed"], true);
        let tiles = r3["data"]["tiles"].as_array().unwrap();
        assert_eq!(tiles.len(), 1);
        assert_eq!(tiles[0]["x"], 64);
        assert_eq!(tiles[0]["y"], 64);
        assert_eq!(tiles[0]["changedPixels"], 1024);
    }

    #[test]
    fn test_stdio_deterministic_selectors_timeout_and_png_compression() {
        let mut backend = MockBackend::new(vec![solid_rgba(32, 32, [10, 20, 30, 255])]);
        let mut cache = StdioFrameCache::new();

        // Valid composed window selector with hex HWND + pid + process + exact + requireUnique + timeout + pngCompression
        let (ok_str, _) = handle_stdio_line(
            r#"{"id":10,"op":"capture","hwnd":"0x000B0CAC","pid":1234,"process":"Code","exact":true,"requireUnique":true,"captureTimeoutMs":1500,"pngCompression":"balanced"}"#,
            &mut cache,
            &mut backend,
        );
        let ok_v: serde_json::Value = serde_json::from_str(&ok_str).unwrap();
        assert_eq!(ok_v["ok"], true, "unexpected error: {ok_v}");
        assert_eq!(ok_v["data"]["width"], 32);

        // Orphaned requireUnique without any window selector must fail with BAD_ARGS
        let (err1_str, _) = handle_stdio_line(
            r#"{"id":11,"op":"capture","requireUnique":true}"#,
            &mut cache,
            &mut backend,
        );
        let err1: serde_json::Value = serde_json::from_str(&err1_str).unwrap();
        assert_eq!(err1["ok"], false);
        assert_eq!(err1["error"]["errorCode"], "BAD_ARGS");

        // Invalid captureTimeoutMs and invalid pngCompression rejected
        let (err2_str, _) = handle_stdio_line(
            r#"{"id":12,"op":"capture","captureTimeoutMs":50}"#,
            &mut cache,
            &mut backend,
        );
        let err2: serde_json::Value = serde_json::from_str(&err2_str).unwrap();
        assert_eq!(err2["ok"], false);

        let (err3_str, _) = handle_stdio_line(
            r#"{"id":13,"op":"capture","pngCompression":"ultra"}"#,
            &mut cache,
            &mut backend,
        );
        let err3: serde_json::Value = serde_json::from_str(&err3_str).unwrap();
        assert_eq!(err3["ok"], false);
    }

    #[test]
    fn test_stdio_template_max_matches_and_wait_timeout_caps() {
        let mut backend = MockBackend::new(vec![solid_rgba(32, 32, [10, 20, 30, 255])]);
        let mut cache = StdioFrameCache::new();

        // template_max_matches == 0 rejected with BAD_ARGS
        let (e0, _) = handle_stdio_line(
            r#"{"id":20,"op":"capture","template_max_matches":0}"#,
            &mut cache,
            &mut backend,
        );
        let v0: serde_json::Value = serde_json::from_str(&e0).unwrap();
        assert_eq!(v0["ok"], false);
        assert_eq!(v0["error"]["errorCode"], "BAD_ARGS");

        // template_max_matches > 100 rejected with BAD_ARGS
        let (e1, _) = handle_stdio_line(
            r#"{"id":21,"op":"capture","templateMaxMatches":101}"#,
            &mut cache,
            &mut backend,
        );
        let v1: serde_json::Value = serde_json::from_str(&e1).unwrap();
        assert_eq!(v1["ok"], false);
        assert_eq!(v1["error"]["errorCode"], "BAD_ARGS");

        // template_max_matches == 100 accepted
        let (ok1, _) = handle_stdio_line(
            r#"{"id":22,"op":"capture","template_max_matches":100,"include_image":false}"#,
            &mut cache,
            &mut backend,
        );
        let vok1: serde_json::Value = serde_json::from_str(&ok1).unwrap();
        assert_eq!(vok1["ok"], true, "unexpected error: {vok1}");

        // wait_timeout_ms > 60_000 rejected with BAD_ARGS
        let (e2, _) = handle_stdio_line(
            r#"{"id":23,"op":"capture","wait_timeout_ms":60001}"#,
            &mut cache,
            &mut backend,
        );
        let v2: serde_json::Value = serde_json::from_str(&e2).unwrap();
        assert_eq!(v2["ok"], false);
        assert_eq!(v2["error"]["errorCode"], "BAD_ARGS");

        // wait_timeout_ms == 60_000 accepted
        let (ok2, _) = handle_stdio_line(
            r#"{"id":24,"op":"capture","waitTimeoutMs":60000,"include_image":false}"#,
            &mut cache,
            &mut backend,
        );
        let vok2: serde_json::Value = serde_json::from_str(&ok2).unwrap();
        assert_eq!(vok2["ok"], true, "unexpected error: {vok2}");

        // tile_size == 0 or > 1024 rejected with BAD_ARGS
        let (e3, _) = handle_stdio_line(
            r#"{"id":25,"op":"capture","tile_size":0}"#,
            &mut cache,
            &mut backend,
        );
        let v3: serde_json::Value = serde_json::from_str(&e3).unwrap();
        assert_eq!(v3["ok"], false);
        assert_eq!(v3["error"]["errorCode"], "BAD_ARGS");
    }

    #[test]
    fn test_stdio_security_max_dimension_hard_cap() {
        let mut cfg = RgcConfig::default();
        cfg.security.max_dimension = Some(64);

        let mut backend = MockBackend::new(vec![solid_rgba(128, 128, [10, 20, 30, 255])]);
        let mut cache = StdioFrameCache::new();

        // Request exceeding security.max_dimension (200 > 64) must be clamped to 64
        let params_over: StdioCaptureParams =
            serde_json::from_str(r#"{"max_dimension":200,"include_image":false}"#).unwrap();
        let res_over =
            execute_stdio_capture_with_config(params_over, &mut cache, &mut backend, &cfg).unwrap();
        assert_eq!((res_over.width, res_over.height), (64, 64));

        // Request stricter than security.max_dimension (32 < 64) keeps 32
        let params_under: StdioCaptureParams =
            serde_json::from_str(r#"{"max_dimension":32,"include_image":false}"#).unwrap();
        let res_under =
            execute_stdio_capture_with_config(params_under, &mut cache, &mut backend, &cfg)
                .unwrap();
        assert_eq!((res_under.width, res_under.height), (32, 32));

        // Request omitting max_dimension inherits security.max_dimension (64)
        let params_none: StdioCaptureParams =
            serde_json::from_str(r#"{"include_image":false}"#).unwrap();
        let res_none =
            execute_stdio_capture_with_config(params_none, &mut cache, &mut backend, &cfg).unwrap();
        assert_eq!((res_none.width, res_none.height), (64, 64));
    }

    #[test]
    fn test_stdio_wait_change_sanitizes_masked_regions() {
        // Frame 1: solid black 64x64
        let f1 = solid_rgba(64, 64, [0, 0, 0, 255]);
        // Frame 2: changes ONLY inside masked region (0,0,32,32)
        let mut f2_rgba = f1.to_rgba8();
        for y in 0..32 {
            for x in 0..32 {
                f2_rgba.put_pixel(x, y, image::Rgba([255, 255, 255, 255]));
            }
        }
        let f2 = DynamicImage::ImageRgba8(f2_rgba);

        // Frame 3: changes OUTSIDE masked region (32..64, 32..64)
        let mut f3_rgba = f2.to_rgba8();
        for y in 32..64 {
            for x in 32..64 {
                f3_rgba.put_pixel(x, y, image::Rgba([0, 255, 0, 255]));
            }
        }
        let f3 = DynamicImage::ImageRgba8(f3_rgba);

        let mut backend = MockBackend::new(vec![f1, f2, f3]);
        let mut cache = StdioFrameCache::new();
        let cfg = RgcConfig::default();

        let params: StdioCaptureParams = serde_json::from_str(
            r#"{"wait_change":true,"wait_timeout_ms":500,"wait_interval_ms":10,"masks":["0,0,32,32:blackout"],"include_image":false}"#,
        )
        .unwrap();
        let res =
            execute_stdio_capture_with_config(params, &mut cache, &mut backend, &cfg).unwrap();
        assert_eq!((res.width, res.height), (64, 64));
        // Frame 2 change was completely masked, so wait_change had to advance to Frame 3!
        assert_eq!(backend.call_count, 3);
    }

    #[test]
    fn test_stdio_class_name_selector_and_list_windows_serialization() {
        let params: StdioCaptureParams =
            serde_json::from_str(r#"{"className":"Chrome_WidgetWin_1","exact":true}"#).unwrap();
        let target = resolve_target(&params, None, 3000, CoordMode::Logical, false).unwrap();
        match target {
            CaptureTarget::Window { selector, .. } => {
                assert_eq!(selector.class_name.as_deref(), Some("Chrome_WidgetWin_1"));
                assert!(selector.exact);
            }
            other => panic!("expected CaptureTarget::Window, got {other:?}"),
        }

        let params_snake: StdioCaptureParams =
            serde_json::from_str(r#"{"target":"window","class_name":"Notepad","restore":true}"#)
                .unwrap();
        let target_snake =
            resolve_target(&params_snake, None, 3000, CoordMode::Logical, false).unwrap();
        match target_snake {
            CaptureTarget::Window { selector, options } => {
                assert_eq!(selector.class_name.as_deref(), Some("Notepad"));
                assert!(options.restore);
            }
            other => panic!("expected CaptureTarget::Window, got {other:?}"),
        }

        let mut backend = MockBackend::new(vec![]);
        let windows = backend.list_windows(false).unwrap();
        let serialized = serde_json::to_value(&windows).unwrap();
        assert_eq!(serialized[0]["className"], "MockWindowClass");
    }

    #[test]
    fn test_diff_with_prev_invalidates_baseline_when_capture_context_changes() {
        let base_a = DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            64,
            64,
            image::Rgba([20, 20, 20, 255]),
        ));
        let mut changed_a = base_a.clone();
        if let Some(rgba) = changed_a.as_mut_rgba8() {
            for y in 0..16 {
                for x in 0..16 {
                    rgba.put_pixel(x, y, image::Rgba([240, 240, 240, 255]));
                }
            }
        }
        let frame_b = DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            64,
            64,
            image::Rgba([80, 120, 200, 255]),
        ));
        let frame_b2 = DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            64,
            64,
            image::Rgba([80, 120, 200, 255]),
        ));

        let mut backend = MockBackend::new(vec![base_a, changed_a, frame_b, frame_b2]);
        let mut cache = StdioFrameCache::new();
        let cfg = RgcConfig::default();

        // 1. Capture baseline in session "s-ctx" on monitor 0.
        let p1: StdioCaptureParams = serde_json::from_str(
            r#"{"session_id":"s-ctx","monitor":0,"diff_with_prev":true,"include_image":false}"#,
        )
        .unwrap();
        let r1 = execute_stdio_capture_with_config(p1, &mut cache, &mut backend, &cfg).unwrap();
        assert!(r1.diff.is_none());

        // 2. Same session + same context -> computes diff against frame 1.
        let p2: StdioCaptureParams = serde_json::from_str(
            r#"{"session_id":"s-ctx","monitor":0,"diff_with_prev":true,"include_image":false}"#,
        )
        .unwrap();
        let r2 = execute_stdio_capture_with_config(p2, &mut cache, &mut backend, &cfg).unwrap();
        assert!(r2.diff.is_some());

        // 3. Same session_id, but switched region/context -> must NOT diff against stale baseline.
        let p3: StdioCaptureParams = serde_json::from_str(
            r#"{"session_id":"s-ctx","monitor":0,"region":"0,0,32,32","diff_with_prev":true,"include_image":false}"#,
        )
        .unwrap();
        let r3 = execute_stdio_capture_with_config(p3, &mut cache, &mut backend, &cfg).unwrap();
        assert!(
            r3.diff.is_none(),
            "Switching capture region within the same session_id must invalidate prior baseline"
        );

        // 4. Subsequent capture in the new context -> computes diff against frame 3.
        let p4: StdioCaptureParams = serde_json::from_str(
            r#"{"session_id":"s-ctx","monitor":0,"region":"0,0,32,32","diff_with_prev":true,"include_image":false}"#,
        )
        .unwrap();
        let r4 = execute_stdio_capture_with_config(p4, &mut cache, &mut backend, &cfg).unwrap();
        assert!(r4.diff.is_some());
    }

    #[test]
    fn test_stdio_loop_survives_invalid_utf8_line_preserving_cache() {
        let frame1 = DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            32,
            32,
            image::Rgba([10, 20, 30, 255]),
        ));
        let frame2 = DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            32,
            32,
            image::Rgba([10, 20, 30, 255]),
        ));
        let mut backend = MockBackend::new(vec![frame1, frame2]);

        let mut input_bytes = Vec::new();
        input_bytes.extend_from_slice(
            br#"{"id":1,"op":"capture","session_id":"keep","include_image":false}"#,
        );
        input_bytes.push(b'\n');
        // Invalid UTF-8 line — must emit error without tearing down the loop or clearing cache.
        input_bytes.extend_from_slice(&[0xff, 0xfe, b'b', b'a', b'd', b'\n']);
        input_bytes.extend_from_slice(
            br#"{"id":2,"op":"capture","session_id":"keep","diff_with_prev":true,"include_image":false}"#,
        );
        input_bytes.push(b'\n');
        input_bytes.extend_from_slice(br#"{"id":3,"op":"quit"}"#);
        input_bytes.push(b'\n');

        let mut output = Vec::new();
        run_stdio_loop_with_backend(std::io::Cursor::new(input_bytes), &mut output, &mut backend)
            .unwrap();

        let text = String::from_utf8(output).unwrap();
        let lines: Vec<serde_json::Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 4, "Expected 4 JSONL responses, got: {text}");
        assert_eq!(lines[0]["ok"], true);
        assert_eq!(lines[1]["ok"], false);
        assert_eq!(lines[1]["error"]["stage"], "stdio_read");
        assert_eq!(lines[2]["ok"], true);
        assert!(
            lines[2]["data"]["diff"].is_object(),
            "LRU cache must survive an invalid input line"
        );
        assert_eq!(lines[3]["ok"], true);
    }

    #[test]
    fn test_stdio_wait_timeout_reports_wait_satisfied_false_and_warning() {
        let identical = DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            32,
            32,
            image::Rgba([20, 20, 20, 255]),
        ));
        let mut backend = MockBackend::new(vec![identical.clone(), identical.clone(), identical]);
        let mut cache = StdioFrameCache::new();
        let cfg = RgcConfig::default();

        // wait_change with unchanging frames times out -> waitSatisfied == Some(false) + warning
        let p_change: StdioCaptureParams = serde_json::from_str(
            r#"{"wait_change":true,"wait_timeout":30,"wait_interval":10,"include_image":false}"#,
        )
        .unwrap();
        let res_change =
            execute_stdio_capture_with_config(p_change, &mut cache, &mut backend, &cfg).unwrap();
        assert_eq!(res_change.wait_satisfied, Some(false));
        assert!(
            res_change
                .warnings
                .as_deref()
                .unwrap_or_default()
                .iter()
                .any(|w| w.contains("wait_change timed out")),
            "Expected timeout warning, got: {:?}",
            res_change.warnings
        );

        // wait_stable on constantly changing frames times out -> waitSatisfied == Some(false)
        let mut alternating = Vec::new();
        for i in 0..10 {
            let v = if i % 2 == 0 { 0 } else { 255 };
            alternating.push(DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
                32,
                32,
                image::Rgba([v, v, v, 255]),
            )));
        }
        let mut alt_backend = MockBackend::new(alternating);
        let p_stable: StdioCaptureParams = serde_json::from_str(
            r#"{"wait_stable":80,"wait_timeout":40,"wait_interval":10,"include_image":false}"#,
        )
        .unwrap();
        let res_stable =
            execute_stdio_capture_with_config(p_stable, &mut cache, &mut alt_backend, &cfg)
                .unwrap();
        assert_eq!(res_stable.wait_satisfied, Some(false));
        assert!(res_stable
            .warnings
            .as_deref()
            .unwrap_or_default()
            .iter()
            .any(|w| w.contains("wait_stable timed out")));

        // wait_change when frame actually changes -> waitSatisfied == Some(true), no timeout warning
        let dark = DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            32,
            32,
            image::Rgba([0, 0, 0, 255]),
        ));
        let bright = DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            32,
            32,
            image::Rgba([255, 255, 255, 255]),
        ));
        let mut change_backend = MockBackend::new(vec![dark, bright]);
        let p_ok: StdioCaptureParams = serde_json::from_str(
            r#"{"wait_change":true,"wait_timeout":200,"wait_interval":10,"include_image":false}"#,
        )
        .unwrap();
        let res_ok =
            execute_stdio_capture_with_config(p_ok, &mut cache, &mut change_backend, &cfg).unwrap();
        assert_eq!(res_ok.wait_satisfied, Some(true));
        assert!(res_ok.warnings.is_none());

        // 64-bit sign-extended negative i64 and hex HWND inputs parse cleanly
        let p_neg: StdioCaptureParams =
            serde_json::from_str(r#"{"hwnd":-2147418080,"include_image":false}"#).unwrap();
        assert_eq!(
            p_neg.hwnd.unwrap().into_u64().unwrap(),
            0xFFFF_FFFF_8001_0020
        );
        let p_hex64: StdioCaptureParams =
            serde_json::from_str(r#"{"hwnd":"0x00000001000B0CAC","include_image":false}"#).unwrap();
        assert_eq!(
            p_hex64.hwnd.unwrap().into_u64().unwrap(),
            0x0000_0001_000B_0CAC
        );
    }
}
