use serde::{Deserialize, Serialize};

use crate::action::{ActionVerificationResult, ClickMarker, DragMarker};
use crate::capture::CaptureMethod;
use crate::cli::ImageFormat;
use crate::coords::CoordinateSpaceInfo;
use crate::transform::DiffResult;

/// Standardized error codes for machine-readable JSON responses and process exit codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    BadArgs,
    NoMonitor,
    MonitorNotFound,
    WindowNotFound,
    AmbiguousWindowMatch,
    CaptureTimeout,
    WindowMinimized,
    RegionOutOfBounds,
    PermissionDenied,
    CaptureFailed,
    ClipboardFailed,
    EncodeFailed,
    SaveFailed,
    FormatMismatch,
    IoError,
    Unknown,
}

impl ErrorCode {
    pub fn exit_code(&self) -> i32 {
        match self {
            ErrorCode::BadArgs => 1,
            ErrorCode::NoMonitor => 2,
            ErrorCode::MonitorNotFound => 3,
            ErrorCode::WindowNotFound => 12,
            ErrorCode::AmbiguousWindowMatch => 13,
            ErrorCode::CaptureTimeout => 14,
            ErrorCode::WindowMinimized => 15,
            ErrorCode::RegionOutOfBounds => 4,
            ErrorCode::PermissionDenied => 5,
            ErrorCode::CaptureFailed => 6,
            ErrorCode::ClipboardFailed => 7,
            ErrorCode::EncodeFailed => 8,
            ErrorCode::SaveFailed => 9,
            ErrorCode::FormatMismatch => 10,
            ErrorCode::IoError => 11,
            ErrorCode::Unknown => 127,
        }
    }
}

/// Detailed machine-readable error payload complying with the public schema.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiError {
    pub error_code: ErrorCode,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
    pub exit_code: i32,
}

impl ApiError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        let exit_code = code.exit_code();
        Self {
            error_code: code,
            message: message.into(),
            stage: None,
            suggestion: None,
            details: None,
            exit_code,
        }
    }

    pub fn with_stage(mut self, stage: impl Into<String>) -> Self {
        self.stage = Some(stage.into());
        self
    }

    pub fn with_suggestion(mut self, suggestion: impl Into<String>) -> Self {
        self.suggestion = Some(suggestion.into());
        self
    }

    pub fn with_details(mut self, details: serde_json::Value) -> Self {
        self.details = Some(details);
        self
    }
}

/// Generic JSON envelope wrapper for stdout and MCP machine consumption.
#[derive(Debug, Serialize, Deserialize)]
pub struct ApiResponse<T> {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ApiError>,
}

impl<T> ApiResponse<T> {
    pub fn success(data: T) -> Self {
        Self {
            ok: true,
            data: Some(data),
            error: None,
        }
    }

    pub fn failure(error: ApiError) -> Self {
        Self {
            ok: false,
            data: None,
            error: Some(error),
        }
    }
}

/// Structured information about the mouse cursor location across output image, screen, and canvas spaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorInfo {
    /// X coordinate on the final output image.
    pub x: i32,
    /// Y coordinate on the final output image.
    pub y: i32,
    /// Whether the cursor is visible inside the output image boundary.
    pub visible: bool,
    /// Global OS desktop X coordinate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen_x: Option<i32>,
    /// Global OS desktop Y coordinate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen_y: Option<i32>,
    /// Unscaled canvas X coordinate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub canvas_x: Option<i32>,
    /// Unscaled canvas Y coordinate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub canvas_y: Option<i32>,
}

/// Detected interactive UI element with bounding box and center click anchor across image and screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiElement {
    pub id: u32,
    /// Output image X coordinate (top-left).
    pub x: u32,
    /// Output image Y coordinate (top-left).
    pub y: u32,
    /// Output image element width.
    pub width: u32,
    /// Output image element height.
    pub height: u32,
    /// Output image center X coordinate.
    pub center_x: u32,
    /// Output image center Y coordinate.
    pub center_y: u32,
    /// Global OS desktop screen center X coordinate for direct automation clicks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen_center_x: Option<i32>,
    /// Global OS desktop screen center Y coordinate for direct automation clicks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen_center_y: Option<i32>,
    /// Global OS desktop screen top-left X coordinate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen_x: Option<i32>,
    /// Global OS desktop screen top-left Y coordinate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen_y: Option<i32>,
    /// Accessible role of the control (e.g., "button", "edit", "combobox", "window", "checkbox").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Human-readable label or text of the control (e.g., "Save", "Submit", "Search").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Whether the element is enabled for interaction according to accessibility tree.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Origin source: "vision" (SoM vision detection), "accessibility" (UIA/AX tree node), or "hybrid" (fused).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

impl UiElement {
    pub fn new(id: u32, x: u32, y: u32, width: u32, height: u32) -> Self {
        let center_x = x + width / 2;
        let center_y = y + height / 2;
        Self {
            id,
            x,
            y,
            width,
            height,
            center_x,
            center_y,
            screen_center_x: None,
            screen_center_y: None,
            screen_x: None,
            screen_y: None,
            role: None,
            label: None,
            enabled: None,
            source: Some("vision".to_string()),
        }
    }
}

/// Result of visual template/icon matching across image and screen coordinate spaces.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TemplateMatchResult {
    /// 0-based image X coordinate (top-left).
    pub x: u32,
    /// 0-based image Y coordinate (top-left).
    pub y: u32,
    /// Match rectangle width in image pixels.
    pub width: u32,
    /// Match rectangle height in image pixels.
    pub height: u32,
    /// Center X coordinate on the image.
    pub center_x: u32,
    /// Center Y coordinate on the image.
    pub center_y: u32,
    /// Normalized cross-correlation confidence score (0.0 - 1.0).
    pub confidence: f32,
    /// Global OS desktop screen center X coordinate for direct automation clicks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen_center_x: Option<i32>,
    /// Global OS desktop screen center Y coordinate for direct automation clicks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen_center_y: Option<i32>,
    /// Global OS desktop screen top-left X coordinate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen_x: Option<i32>,
    /// Global OS desktop screen top-left Y coordinate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen_y: Option<i32>,
}

impl TemplateMatchResult {
    pub fn new(x: u32, y: u32, width: u32, height: u32, confidence: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
            center_x: x + width / 2,
            center_y: y + height / 2,
            confidence,
            screen_center_x: None,
            screen_center_y: None,
            screen_x: None,
            screen_y: None,
        }
    }
}

/// Structured JSON representation of the capture operation result.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureResultJson {
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub width: u32,
    pub height: u32,
    pub format: ImageFormat,
    pub clipboard: bool,
    #[serde(skip_serializing_if = "Option::is_none", alias = "size_bytes")]
    pub size_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff: Option<DiffResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<CursorInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elements: Option<Vec<UiElement>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_verification: Option<ActionVerificationResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clicks: Option<Vec<ClickMarker>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drags: Option<Vec<DragMarker>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coordinates: Option<CoordinateSpaceInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matches: Option<Vec<TemplateMatchResult>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tiles: Option<Vec<crate::transform::DiffTile>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_base64: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture_method: Option<CaptureMethod>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warnings: Option<Vec<String>>,
    /// Whether a requested wait condition (`wait_change`, `wait_stable`, `wait_template`,
    /// `wait_window`) was satisfied before timing out. Omitted when no wait was requested.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait_satisfied: Option<bool>,
}

/// Structured JSON representation of the continuous recording result.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordResultJson {
    pub status: String,
    pub path: String,
    pub frame_count: u32,
    pub duration_secs: f32,
    pub fps: u32,
    pub width: u32,
    pub height: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_capture_result_json_base64_serialization() {
        let base = CaptureResultJson {
            status: "success".to_string(),
            path: None,
            width: 100,
            height: 50,
            format: ImageFormat::Png,
            clipboard: false,
            size_bytes: Some(12),
            diff: None,
            cursor: None,
            elements: None,
            action_verification: None,
            clicks: None,
            drags: None,
            coordinates: None,
            matches: None,
            tiles: None,
            image_base64: None,
            mime_type: None,
            capture_method: None,
            warnings: None,
            wait_satisfied: None,
        };
        let without_b64 = serde_json::to_string(&base).unwrap();
        assert!(!without_b64.contains("imageBase64"));
        assert!(!without_b64.contains("mimeType"));
        assert!(!without_b64.contains("captureMethod"));
        assert!(!without_b64.contains("warnings"));
        assert!(!without_b64.contains("waitSatisfied"));

        let with_b64 = CaptureResultJson {
            image_base64: Some("AQID".to_string()),
            mime_type: Some("image/png".to_string()),
            capture_method: Some(CaptureMethod::DirectWindow),
            warnings: None,
            ..base
        };
        let serialized = serde_json::to_string(&with_b64).unwrap();
        assert!(serialized.contains(r#""imageBase64":"AQID""#));
        assert!(serialized.contains(r#""mimeType":"image/png""#));
        assert!(serialized.contains(r#""captureMethod":"direct_window""#));
        assert!(!serialized.contains("warnings"));

        let with_fallback = CaptureResultJson {
            capture_method: Some(CaptureMethod::MonitorCropFallback),
            warnings: Some(vec![
                "Direct window capture failed; fell back to monitor crop".to_string(),
            ]),
            wait_satisfied: Some(false),
            ..with_b64
        };
        let fallback_json = serde_json::to_string(&with_fallback).unwrap();
        assert!(fallback_json.contains(r#""captureMethod":"monitor_crop_fallback""#));
        assert!(fallback_json
            .contains(r#""warnings":["Direct window capture failed; fell back to monitor crop"]"#));
        assert!(fallback_json.contains(r#""waitSatisfied":false"#));
    }
}
