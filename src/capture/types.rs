use image::DynamicImage;
use thiserror::Error;

use crate::api::{ApiError, ErrorCode};

#[derive(Error, Debug)]
pub enum CaptureError {
    #[error("No monitors found on system")]
    NoMonitorsFound,

    #[error("Monitor index {0} is out of bounds (found {1} monitors)")]
    MonitorNotFound(usize, usize),

    #[error("Failed to list monitors: {0}")]
    ListMonitorsFailed(#[source] xcap::XCapError),

    #[error("Failed to query monitor properties: {0}")]
    MonitorPropertyFailed(#[source] xcap::XCapError),

    #[error("Failed to capture monitor: {0}")]
    CaptureFailed(#[source] xcap::XCapError),

    #[error("Failed to list windows: {0}")]
    ListWindowsFailed(#[source] xcap::XCapError),

    #[error("No window found matching '{0}'")]
    WindowNotFound(String),

    #[error("Multiple windows ({}) matched '{query}'; refine selection or omit --require-unique", candidates.len())]
    AmbiguousWindowMatch {
        query: String,
        candidates: Vec<WindowInfo>,
    },

    #[error("Mask window target '{0}' was not found on desktop")]
    MaskWindowNotFound(String),

    #[error("Failed to resolve privacy mask for window '{query}': {reason}")]
    MaskWindowResolutionFailed { query: String, reason: String },

    #[error("Cannot capture window #{0} ('{1}') because it is minimized")]
    WindowMinimized(u32, String),

    #[error("Failed to restore minimized window #{id} ('{title}'): {reason}")]
    WindowRestoreFailed {
        id: u32,
        title: String,
        reason: String,
    },

    #[error("Window capture timed out after {timeout_ms} ms")]
    CaptureTimeout { timeout_ms: u64 },

    #[error("Failed to capture window: {0}")]
    WindowCaptureFailed(#[source] xcap::XCapError),

    #[error("Failed to capture window directly (fallback disabled by --no-fallback): {0}")]
    WindowCaptureFailedNoFallback(#[source] xcap::XCapError),

    #[error("Invalid scale factor {0}: scale factor must be a finite, positive number")]
    InvalidScaleFactor(f32),

    #[error(
        "Specified crop region (x={x}, y={y}, w={width}, h={height}) is out of monitor bounds ({monitor_w}x{monitor_h})"
    )]
    RegionOutOfBounds {
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        monitor_w: u32,
        monitor_h: u32,
    },

    #[error("Canvas dimensions ({width}x{height}) exceed maximum allowed allocation limit")]
    CanvasTooLarge { width: u32, height: u32 },

    #[error("No active focused window found on desktop")]
    ActiveWindowNotFound,
}

impl From<CaptureError> for ApiError {
    fn from(err: CaptureError) -> Self {
        match err {
            CaptureError::NoMonitorsFound => {
                ApiError::new(ErrorCode::NoMonitor, "No monitors found on system.")
                    .with_stage("monitor_selection")
                    .with_suggestion("Ensure at least one active display is connected and powered on.")
            }
            CaptureError::MonitorNotFound(req, avail) => ApiError::new(
                ErrorCode::MonitorNotFound,
                format!("Monitor index {req} is out of bounds (found {avail} monitors)."),
            )
            .with_stage("monitor_selection")
            .with_suggestion("Run 'rgc-cli --list-monitors' to see all valid monitor indices."),
            CaptureError::ListMonitorsFailed(e) => ApiError::new(
                ErrorCode::CaptureFailed,
                format!("Failed to list monitors: {e}"),
            )
            .with_stage("monitor_enumeration")
            .with_suggestion("Verify display server permissions or graphics drivers."),
            CaptureError::MonitorPropertyFailed(e) => ApiError::new(
                ErrorCode::CaptureFailed,
                format!("Failed to query monitor properties: {e}"),
            )
            .with_stage("monitor_properties")
            .with_suggestion("Verify display driver stability."),
            CaptureError::CaptureFailed(e) => ApiError::new(
                ErrorCode::CaptureFailed,
                format!("Failed to capture monitor: {e}"),
            )
            .with_stage("screen_capture")
            .with_suggestion("Check display capture permissions in OS privacy settings."),
            CaptureError::ListWindowsFailed(e) => ApiError::new(
                ErrorCode::CaptureFailed,
                format!("Failed to list windows: {e}"),
            )
            .with_stage("window_enumeration")
            .with_suggestion("Ensure application window server permissions are granted."),
            CaptureError::WindowNotFound(pattern) => {
                #[cfg(target_os = "windows")]
                let suggestion =
                    "Run 'rgc-cli --list-windows' to inspect all active window titles, IDs, and class names.";
                #[cfg(not(target_os = "windows"))]
                let suggestion = if pattern.contains("className=") {
                    "Run 'rgc-cli --list-windows' to inspect active windows. Note: --class-name filtering is currently supported on Windows only."
                } else {
                    "Run 'rgc-cli --list-windows' to inspect all active window titles and IDs."
                };
                ApiError::new(
                    ErrorCode::WindowNotFound,
                    format!("No window found matching '{pattern}'."),
                )
                .with_stage("window_selection")
                .with_suggestion(suggestion)
            }
            CaptureError::AmbiguousWindowMatch { query, candidates } => {
                let count = candidates.len();
                ApiError::new(
                    ErrorCode::AmbiguousWindowMatch,
                    format!(
                        "Multiple windows ({count}) matched '{query}'; disambiguation required."
                    ),
                )
                .with_stage("window_selection")
                .with_details(serde_json::json!({ "candidates": candidates }))
                .with_suggestion(
                    "Refine selection with -w <ID|0xHWND>, --hwnd, --pid, --process, --class-name, or --exact.",
                )
            }
            CaptureError::MaskWindowNotFound(pattern) => ApiError::new(
                ErrorCode::BadArgs,
                format!(
                    "Mask window target '{pattern}' was not found on desktop. Aborting export to prevent sensitive information leakage."
                ),
            )
            .with_stage("mask_window_lookup")
            .with_suggestion(
                "Verify active windows with --list-windows, or pass --allow-missing-mask to ignore nonexistent mask windows.",
            ),
            CaptureError::MaskWindowResolutionFailed { query, reason } => ApiError::new(
                ErrorCode::BadArgs,
                format!(
                    "Failed to resolve privacy mask for window '{query}': {reason}. Aborting export to prevent sensitive information leakage."
                ),
            )
            .with_stage("mask_window_lookup")
            .with_suggestion(
                "Check window state or pass --allow-missing-mask to permit capturing if privacy mask cannot be resolved.",
            ),
            CaptureError::WindowMinimized(id, title) => {
                let mut details = serde_json::json!({
                    "id": id,
                    "title": title,
                    "state": WindowState::Minimized,
                });
                if let Some(hwnd) = format_hwnd(id) {
                    details["hwnd"] = serde_json::Value::String(hwnd);
                }
                ApiError::new(
                    ErrorCode::WindowMinimized,
                    format!("Cannot capture window #{id} ('{title}') because it is minimized."),
                )
                .with_stage("window_capture")
                .with_details(details)
                .with_suggestion(
                    "Restore or un-minimize the window manually, or pass --restore (Windows) to automatically restore minimized windows before capture.",
                )
            }
            CaptureError::WindowRestoreFailed { id, title, reason } => {
                let mut details = serde_json::json!({
                    "id": id,
                    "title": title,
                    "state": WindowState::Minimized,
                    "restoreAttempted": true,
                    "restoreError": reason,
                });
                if let Some(hwnd) = format_hwnd(id) {
                    details["hwnd"] = serde_json::Value::String(hwnd);
                }
                ApiError::new(
                    ErrorCode::WindowMinimized,
                    format!(
                        "Cannot capture minimized window #{id} ('{title}'): automatic restore failed ({reason})."
                    ),
                )
                .with_stage("window_capture")
                .with_details(details)
                .with_suggestion(
                    "Restore the target window manually before capture or check whether the window permits programmatic restore.",
                )
            }
            CaptureError::CaptureTimeout { timeout_ms } => ApiError::new(
                ErrorCode::CaptureTimeout,
                format!("Window capture timed out after {timeout_ms} ms."),
            )
            .with_stage("window_capture")
            .with_details(serde_json::json!({ "timeoutMs": timeout_ms }))
            .with_suggestion(
                "Increase --capture-timeout-ms or retry without --no-fallback if the target window is static or occluded.",
            ),
            CaptureError::WindowCaptureFailed(e) => ApiError::new(
                ErrorCode::CaptureFailed,
                format!("Failed to capture window: {e}"),
            )
            .with_stage("window_capture")
            .with_suggestion("Check OS screen/window capture privacy permissions."),
            CaptureError::WindowCaptureFailedNoFallback(e) => ApiError::new(
                ErrorCode::CaptureFailed,
                format!("Failed to capture window directly (fallback disabled by --no-fallback): {e}"),
            )
            .with_stage("window_capture")
            .with_suggestion(
                "Ensure the target window is visible and capturable directly, or retry without --no-fallback.",
            ),
            CaptureError::InvalidScaleFactor(factor) => ApiError::new(
                ErrorCode::CaptureFailed,
                format!("Invalid scale factor {factor}: must be a finite, positive number."),
            )
            .with_stage("dpi_scaling")
            .with_suggestion("Check OS display scaling settings."),
            CaptureError::RegionOutOfBounds {
                x,
                y,
                width,
                height,
                monitor_w,
                monitor_h,
            } => ApiError::new(
                ErrorCode::RegionOutOfBounds,
                format!(
                    "Specified crop region (x={x}, y={y}, w={width}, h={height}) is out of monitor bounds ({monitor_w}x{monitor_h})."
                ),
            )
            .with_stage("region_validation")
            .with_suggestion("Adjust region coordinates to fit within the selected monitor boundaries."),
            CaptureError::CanvasTooLarge { width, height } => ApiError::new(
                ErrorCode::RegionOutOfBounds,
                format!("Canvas dimensions ({width}x{height}) exceed maximum allowed allocation limit."),
            )
            .with_stage("canvas_allocation")
            .with_suggestion("Reduce capture region or number of monitors."),
            CaptureError::ActiveWindowNotFound => ApiError::new(
                ErrorCode::WindowNotFound,
                "No active focused window found on desktop.",
            )
            .with_stage("active_window_selection")
            .with_suggestion("Ensure an application window is in the foreground and has focus."),
        }
    }
}

/// Information about a connected display/monitor.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MonitorInfo {
    pub index: usize,
    pub name: String,
    pub is_primary: bool,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f32,
}

/// Normalized visual presentation state of an application window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WindowState {
    #[default]
    Normal,
    Minimized,
    Maximized,
}

impl WindowState {
    pub const fn display_label(&self) -> &'static str {
        match self {
            WindowState::Normal => "Normal",
            WindowState::Minimized => "Minimized",
            WindowState::Maximized => "Maximized",
        }
    }
}

impl std::fmt::Display for WindowState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.display_label())
    }
}

/// Format a platform window ID as a canonical 0x-prefixed hex HWND string on Windows.
pub fn format_hwnd(id: u32) -> Option<String> {
    #[cfg(target_os = "windows")]
    {
        Some(format!("0x{:08X}", id))
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = id;
        None
    }
}

/// Normalize `(is_maximized, state)` while guarding against the Linux xcap 0.9.10 bug where
/// `is_maximized()` can report `is_minimized`. Minimized always takes precedence over maximized.
pub const fn normalize_window_state(
    is_minimized: bool,
    raw_is_maximized: bool,
) -> (bool, WindowState) {
    let is_maximized = if is_minimized {
        false
    } else {
        raw_is_maximized
    };
    let state = if is_minimized {
        WindowState::Minimized
    } else if is_maximized {
        WindowState::Maximized
    } else {
        WindowState::Normal
    };
    (is_maximized, state)
}

/// Information about an active application window.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowInfo {
    pub id: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hwnd: Option<String>,
    #[serde(default)]
    pub pid: u32,
    pub title: String,
    pub app_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class_name: Option<String>,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub is_minimized: bool,
    #[serde(default)]
    pub is_maximized: bool,
    #[serde(default)]
    pub is_focused: bool,
    #[serde(default)]
    pub state: WindowState,
}

/// Explicit backend path used to acquire the raw frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureMethod {
    /// Captured directly from the target window surface (e.g. WGC/CGWindow/X11).
    DirectWindow,
    /// Direct window capture failed and fell back to cropping the containing monitor.
    MonitorCropFallback,
    /// Captured directly from a single monitor.
    DirectMonitor,
    /// Captured and stitched across multiple monitors.
    AllMonitorsPanorama,
}

impl CaptureMethod {
    pub const fn as_str(&self) -> &'static str {
        match self {
            CaptureMethod::DirectWindow => "direct_window",
            CaptureMethod::MonitorCropFallback => "monitor_crop_fallback",
            CaptureMethod::DirectMonitor => "direct_monitor",
            CaptureMethod::AllMonitorsPanorama => "all_monitors_panorama",
        }
    }
}

impl std::fmt::Display for CaptureMethod {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Screen capture output along with display metrics and crop offsets for downstream processing.
#[derive(Debug)]
pub struct CapturedScreen {
    pub image: DynamicImage,
    pub scale_factor: f32,
    pub crop_offset: (u32, u32),
    pub monitor_origin: (i32, i32),
    pub capture_method: CaptureMethod,
    pub warnings: Vec<String>,
}

/// Window capture output along with display metrics and crop offsets for downstream processing.
#[derive(Debug)]
pub struct CapturedWindow {
    pub window_id: u32,
    pub image: DynamicImage,
    pub scale_factor: f32,
    pub crop_offset: (u32, u32),
    pub window_origin: (i32, i32),
    pub capture_method: CaptureMethod,
    pub warnings: Vec<String>,
}
