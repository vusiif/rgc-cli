use std::collections::HashSet;
use std::sync::Mutex;

use crate::capture;
use crate::cli::{CoordMode, ImageFormat};
use crate::doctor;
use crate::mcp::base64::base64_encode;
use crate::mcp::types::{JsonRpcError, JsonRpcNotification, ResourceContent, ResourceReadResult};
use crate::output;

/// Maximum concurrent active MCP resource subscriptions allowed.
pub const MAX_SUBSCRIPTIONS: usize = 32;

static SUBSCRIPTIONS: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// Validate whether a resource URI matches a supported `screen://` resource endpoint.
pub fn is_valid_resource_uri(uri: &str) -> bool {
    if matches!(
        uri,
        "screen://current"
            | "screen://primary"
            | "screen://all"
            | "screen://panorama"
            | "screen://diagnostics"
            | "screen://doctor"
    ) {
        return true;
    }

    if let Some(idx_str) = uri.strip_prefix("screen://monitor/") {
        return !idx_str.trim().is_empty() && idx_str.trim().parse::<usize>().is_ok();
    }

    if let Some(win_id_str) = uri.strip_prefix("screen://window/") {
        return !win_id_str.trim().is_empty();
    }

    false
}

/// Retrieve all currently subscribed resource URIs.
pub fn get_subscriptions() -> Vec<String> {
    let mut guard = SUBSCRIPTIONS.lock().unwrap_or_else(|e| e.into_inner());
    let set = guard.get_or_insert_with(HashSet::new);
    set.iter().cloned().collect()
}

/// Validate and subscribe a resource URI for live change notifications, enforcing URI validity
/// and the `MAX_SUBSCRIPTIONS` cap.
pub fn try_subscribe_resource(uri: &str) -> Result<bool, JsonRpcError> {
    if !is_valid_resource_uri(uri) {
        return Err(JsonRpcError {
            code: -32002,
            message: format!("Unknown or invalid resource URI: '{uri}'"),
            data: None,
        });
    }

    let mut guard = SUBSCRIPTIONS.lock().unwrap_or_else(|e| e.into_inner());
    let set = guard.get_or_insert_with(HashSet::new);
    if set.contains(uri) {
        return Ok(false);
    }
    if set.len() >= MAX_SUBSCRIPTIONS {
        return Err(JsonRpcError {
            code: -32000,
            message: format!("Maximum active resource subscriptions ({MAX_SUBSCRIPTIONS}) reached"),
            data: None,
        });
    }
    Ok(set.insert(uri.to_string()))
}

/// Subscribe a resource URI for live change notifications.
/// Returns `false` if the URI is invalid, already subscribed, or the subscription cap is reached.
pub fn subscribe_resource(uri: &str) -> bool {
    try_subscribe_resource(uri).unwrap_or(false)
}

/// Unsubscribe a resource URI from live change notifications.
pub fn unsubscribe_resource(uri: &str) -> bool {
    let mut guard = SUBSCRIPTIONS.lock().unwrap_or_else(|e| e.into_inner());
    let set = guard.get_or_insert_with(HashSet::new);
    set.remove(uri)
}

/// Clear all active resource subscriptions.
pub fn clear_subscriptions() {
    let mut guard = SUBSCRIPTIONS.lock().unwrap_or_else(|e| e.into_inner());
    let set = guard.get_or_insert_with(HashSet::new);
    set.clear();
}

/// Create a JSON-RPC notification for an updated resource.
pub fn create_resource_updated_notification(uri: &str) -> String {
    let notif = JsonRpcNotification {
        jsonrpc: "2.0",
        method: "notifications/resources/updated".to_string(),
        params: Some(serde_json::json!({ "uri": uri })),
    };
    serde_json::to_string(&notif).unwrap_or_default()
}

/// Create a JSON-RPC notification when the list of available resources has changed.
pub fn create_resource_list_changed_notification() -> String {
    let notif = JsonRpcNotification {
        jsonrpc: "2.0",
        method: "notifications/resources/list_changed".to_string(),
        params: None::<serde_json::Value>,
    };
    serde_json::to_string(&notif).unwrap_or_default()
}

pub fn image_to_blob_resource(
    uri: &str,
    image: &image::DynamicImage,
) -> Result<ResourceReadResult, JsonRpcError> {
    let bytes =
        output::encode_image_bytes(image, ImageFormat::Png, None).map_err(|e| JsonRpcError {
            code: -32000,
            message: format!("Failed to encode image to PNG: {e}"),
            data: None,
        })?;
    let blob = base64_encode(&bytes);
    Ok(ResourceReadResult {
        contents: vec![ResourceContent::Blob {
            uri: uri.to_string(),
            mime_type: Some("image/png".to_string()),
            blob,
        }],
    })
}

fn capture_and_sanitize_resource(
    target: capture::CaptureTarget,
    context: &str,
) -> Result<image::DynamicImage, JsonRpcError> {
    let captured =
        capture::capture_unified(target, None, CoordMode::Logical).map_err(|e| JsonRpcError {
            code: -32000,
            message: format!("Failed to capture {context}: {e}"),
            data: None,
        })?;

    let cfg = crate::config::get_active_config();
    let privacy_policy = crate::config::PrivacyPolicy::from_config(&cfg.privacy);

    let pipeline_opts = crate::pipeline::PipelineOptions {
        manual_masks: privacy_policy.mask_regions,
        mask_windows: privacy_policy.mask_windows,
        exclude_windows: privacy_policy.exclude_windows,
        allow_missing_mask: privacy_policy.allow_missing_mask,
        coords_mode: CoordMode::Logical,
        ..Default::default()
    };

    let res = crate::pipeline::execute_image_pipeline(
        captured.image,
        captured.scale_factor,
        captured.crop_offset,
        Some(captured.origin),
        &pipeline_opts,
    )
    .map_err(|e| JsonRpcError {
        code: -32000,
        message: format!(
            "Privacy redaction failed on resource '{context}': {}",
            e.message
        ),
        data: None,
    })?;

    Ok(res.image)
}

pub fn read_resource(uri: &str) -> Result<ResourceReadResult, JsonRpcError> {
    if uri == "screen://current" || uri == "screen://primary" {
        let image = capture_and_sanitize_resource(
            capture::CaptureTarget::Monitor { index: None },
            &format!("current screen for '{uri}'"),
        )?;
        image_to_blob_resource(uri, &image)
    } else if uri == "screen://all" || uri == "screen://panorama" {
        let image = capture_and_sanitize_resource(
            capture::CaptureTarget::AllMonitors,
            &format!("all monitors panorama for '{uri}'"),
        )?;
        image_to_blob_resource(uri, &image)
    } else if let Some(idx_str) = uri.strip_prefix("screen://monitor/") {
        let monitor_idx: usize = idx_str.trim().parse().map_err(|_| JsonRpcError {
            code: -32602,
            message: format!("Invalid monitor index '{idx_str}' in URI '{uri}'"),
            data: None,
        })?;
        let image = capture_and_sanitize_resource(
            capture::CaptureTarget::Monitor {
                index: Some(monitor_idx),
            },
            &format!("monitor #{monitor_idx} for '{uri}'"),
        )?;
        image_to_blob_resource(uri, &image)
    } else if let Some(win_id_str) = uri.strip_prefix("screen://window/") {
        let image = capture_and_sanitize_resource(
            capture::CaptureTarget::Window {
                selector: capture::WindowSelector::from_query(win_id_str),
                options: capture::WindowCaptureOptions {
                    use_window_cache: true,
                    ..Default::default()
                },
            },
            &format!("window for '{uri}'"),
        )?;
        image_to_blob_resource(uri, &image)
    } else if uri == "screen://diagnostics" || uri == "screen://doctor" {
        let report = doctor::run_doctor();
        let text = serde_json::to_string_pretty(&report).map_err(|e| JsonRpcError {
            code: -32000,
            message: format!("Failed to serialize diagnostics report: {e}"),
            data: None,
        })?;
        Ok(ResourceReadResult {
            contents: vec![ResourceContent::Text {
                uri: uri.to_string(),
                mime_type: Some("application/json".to_string()),
                text,
            }],
        })
    } else {
        Err(JsonRpcError {
            code: -32002,
            message: format!("Resource not found: '{uri}'"),
            data: None,
        })
    }
}

/// Compute a lightweight state fingerprint for a resource URI to determine whether its content has changed.
pub fn compute_resource_fingerprint(uri: &str) -> Option<u64> {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    if uri == "screen://diagnostics" || uri == "screen://doctor" {
        let report = doctor::run_doctor();
        if let Ok(json) = serde_json::to_string(&report) {
            let mut hasher = DefaultHasher::new();
            json.hash(&mut hasher);
            return Some(hasher.finish());
        }
        return None;
    }

    if uri == "screen://current" || uri == "screen://primary" {
        if let Ok(img) =
            capture_and_sanitize_resource(capture::CaptureTarget::Monitor { index: None }, uri)
        {
            return Some(hash_image_sample(&img));
        }
    } else if uri == "screen://all" || uri == "screen://panorama" {
        if let Ok(img) = capture_and_sanitize_resource(capture::CaptureTarget::AllMonitors, uri) {
            return Some(hash_image_sample(&img));
        }
    } else if let Some(idx_str) = uri.strip_prefix("screen://monitor/") {
        if let Ok(idx) = idx_str.trim().parse::<usize>() {
            if let Ok(img) = capture_and_sanitize_resource(
                capture::CaptureTarget::Monitor { index: Some(idx) },
                uri,
            ) {
                return Some(hash_image_sample(&img));
            }
        }
    } else if let Some(win_id_str) = uri.strip_prefix("screen://window/") {
        if let Ok(img) = capture_and_sanitize_resource(
            capture::CaptureTarget::Window {
                selector: capture::WindowSelector::from_query(win_id_str),
                options: capture::WindowCaptureOptions {
                    use_window_cache: true,
                    ..Default::default()
                },
            },
            uri,
        ) {
            return Some(hash_image_sample(&img));
        }
    }

    None
}

/// Compute a robust grid-based sample hash across the image buffer (dimensions + 16x16 spatial tiles).
///
/// Divides the image canvas into a 16x16 grid of spatial blocks (256 tiles) to ensure comprehensive
/// coverage across every quadrant, preventing local UI changes from escaping detection.
fn hash_image_sample(img: &image::DynamicImage) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let mut hasher = DefaultHasher::new();
    let (w, h) = (img.width(), img.height());
    w.hash(&mut hasher);
    h.hash(&mut hasher);

    let raw = img.as_bytes();
    if w == 0 || h == 0 || raw.is_empty() {
        return hasher.finish();
    }

    let channels = (raw.len() / (w as usize * h as usize)).max(1);
    let stride = (w as usize) * channels;

    let grid_x = 16.min(w as usize).max(1);
    let grid_y = 16.min(h as usize).max(1);
    let step_x = (w as usize) / grid_x;
    let step_y = (h as usize) / grid_y;

    for gy in 0..grid_y {
        let y = gy * step_y + step_y / 2;
        let row_start = y * stride;
        for gx in 0..grid_x {
            let x = gx * step_x + step_x / 2;
            let px = row_start + x * channels;
            if px + channels <= raw.len() {
                raw[px..px + channels].hash(&mut hasher);
            }
        }
    }

    raw.len().hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
pub(crate) static SUBSCRIPTION_TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_valid_resource_uri_and_subscription_cap() {
        let _guard = SUBSCRIPTION_TEST_LOCK.lock().unwrap();
        clear_subscriptions();

        // Unknown / malformed URIs must be rejected
        for bad in [
            "",
            "http://example.com",
            "screen://unknown",
            "screen://monitor/",
            "screen://monitor/abc",
            "screen://window/",
            "screen://window/   ",
        ] {
            assert!(
                !is_valid_resource_uri(bad),
                "Expected '{bad}' to be invalid"
            );
            assert!(try_subscribe_resource(bad).is_err());
            assert!(!subscribe_resource(bad));
        }

        // Valid URIs up to MAX_SUBSCRIPTIONS succeed
        for i in 0..MAX_SUBSCRIPTIONS {
            let uri = format!("screen://monitor/{i}");
            assert!(
                try_subscribe_resource(&uri).unwrap(),
                "Expected subscription #{i} to succeed"
            );
        }
        assert_eq!(get_subscriptions().len(), MAX_SUBSCRIPTIONS);

        // Duplicate existing subscription is idempotent (Ok(false))
        assert!(!try_subscribe_resource("screen://monitor/0").unwrap());

        // Exceeding MAX_SUBSCRIPTIONS must be rejected
        let overflow_err = try_subscribe_resource("screen://current").unwrap_err();
        assert!(overflow_err
            .message
            .contains("Maximum active resource subscriptions"));
        assert!(!subscribe_resource("screen://current"));

        clear_subscriptions();
    }
}
