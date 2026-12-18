use crate::capture;
use crate::cli::CoordMode;
use crate::mcp::base64::base64_encode;
use crate::mcp::tools::capture_error_to_tool_result;
use crate::mcp::types::{ToolCallResult, ToolContent, ToolDefinition};
use crate::mcp::validation::{
    parse_mcp_capture_timeout_ms, parse_mcp_window_selector, parse_optional_u32_range,
};
use crate::output;

/// Maximum permitted recorded animation payload size (100 MiB).
const MAX_RECORDING_BYTES: usize = 100 * 1024 * 1024;

/// Returns the MCP tool definition for `record_screen`.
pub fn get_record_tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: "record_screen".to_string(),
        description: "Continuously record screen frames over a specified duration and encode them into an animated GIF or sequence of images.".to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "durationSecs": {
                    "type": "number",
                    "description": "Duration in seconds to record (0.1 to 30.0 seconds)."
                },
                "fps": {
                    "type": "integer",
                    "description": "Sampling framerate (1 to 30 FPS, default: 5)."
                },
                "monitor": {
                    "type": "integer",
                    "description": "0-indexed monitor index. If omitted and window is omitted, records primary display."
                },
                "window": {
                    "type": "string",
                    "description": "Optional window ID, 0x-prefixed hex HWND, or title substring to record."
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
                "allMonitors": {
                    "type": "boolean",
                    "description": "Optional flag to record multi-monitor panorama."
                },
                "format": {
                    "type": "string",
                    "enum": ["gif", "webp"],
                    "description": "Animation container format ('gif' or 'webp'). Defaults to 'gif', or inferred from outputPath."
                },
                "cursor": {
                    "type": "boolean",
                    "description": "Optional flag to capture and render mouse cursor."
                },
                "highlightCursor": {
                    "type": "boolean",
                    "description": "Optional flag to highlight mouse cursor with amber focus ring."
                },
                "outputPath": {
                    "type": "string",
                    "description": "Optional output path for animated GIF or WebP file."
                },
                "allowOverwrite": {
                    "type": "boolean",
                    "description": "Optional flag to permit overwriting an existing output file at outputPath."
                },
                "returnBase64": {
                    "type": "boolean",
                    "description": "Whether to return the animated GIF or WebP base64 data in the response. Defaults to true if outputPath is omitted."
                },
                "scale": {
                    "type": "number",
                    "description": "Optional downscale factor between 0.01 and 1.0."
                },
                "maxDimension": {
                    "type": "integer",
                    "description": "Optional maximum dimension in pixels."
                },
                "redactions": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional privacy redaction regions: 'x,y,w,h[:effect]' (effect: transparent, blackout, pixelate, blur)."
                },
                "maskWindows": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional window titles or IDs to redact from recorded frames."
                },
                "excludeWindows": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional list of window titles or patterns to exclude and blackout completely from recorded frames."
                },
                "allowMissingMask": {
                    "type": "boolean",
                    "description": "Optional flag to permit recording if a configured mask window is not found."
                }
            },
            "required": ["durationSecs"],
            "additionalProperties": false
        }),
    }
}

enum RecordWriter {
    Memory {
        cursor: std::io::Cursor<Vec<u8>>,
        max_bytes: usize,
    },
    File {
        writer: std::io::BufWriter<std::fs::File>,
        temp_path: std::path::PathBuf,
        dest_path: std::path::PathBuf,
    },
}

impl std::io::Write for RecordWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            RecordWriter::Memory { cursor, max_bytes } => {
                let prospective_end = cursor.position().saturating_add(buf.len() as u64);
                if prospective_end > (*max_bytes as u64) {
                    return Err(std::io::Error::other(format!(
                        "Recorded animation size exceeds maximum allowed payload limit ({} bytes). Reduce duration or FPS.",
                        *max_bytes
                    )));
                }
                cursor.write(buf)
            }
            RecordWriter::File { writer, .. } => writer.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            RecordWriter::Memory { cursor, .. } => cursor.flush(),
            RecordWriter::File { writer, .. } => writer.flush(),
        }
    }
}

impl std::io::Seek for RecordWriter {
    fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
        match self {
            RecordWriter::Memory { cursor, .. } => cursor.seek(pos),
            RecordWriter::File { writer, .. } => writer.seek(pos),
        }
    }
}

fn create_unique_record_temp_file(
    parent: &std::path::Path,
) -> std::io::Result<(std::path::PathBuf, std::fs::File)> {
    static TEMP_SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let temp_name = format!(".tmp_rec_{pid}_{seq}_{nanos}.tmp");
        let temp_path = parent.join(temp_name);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
        {
            Ok(file) => return Ok((temp_path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "Failed to allocate a unique temporary recording file after 64 attempts",
    ))
}

fn commit_temp_file_with_policy(
    temp_path: &std::path::Path,
    dest_path: &std::path::Path,
    allow_overwrite: bool,
) -> std::io::Result<()> {
    if !allow_overwrite {
        match std::fs::hard_link(temp_path, dest_path) {
            Ok(()) => {
                let _ = std::fs::remove_file(temp_path);
                return Ok(());
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(e);
            }
            Err(_) => {
                let mut dest_file = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(dest_path)?;
                let mut src_file = std::fs::File::open(temp_path)?;
                std::io::copy(&mut src_file, &mut dest_file)?;
                use std::io::Write;
                dest_file.flush()?;
                drop(dest_file);
                drop(src_file);
                let _ = std::fs::remove_file(temp_path);
                return Ok(());
            }
        }
    }

    std::fs::rename(temp_path, dest_path).or_else(|_| {
        std::fs::copy(temp_path, dest_path).map(|_| {
            let _ = std::fs::remove_file(temp_path);
        })
    })
}

fn cleanup_temp_file(path: Option<&std::path::Path>) {
    if let Some(p) = path {
        let _ = std::fs::remove_file(p);
    }
}

/// Execute the `record_screen` MCP tool, sampling consecutive frames and encoding them as an animated GIF.
pub fn execute_record_tool(arguments: &serde_json::Value) -> ToolCallResult {
    let duration_secs = match arguments.get("durationSecs").and_then(|v| v.as_f64()) {
        Some(d) if d.is_finite() && (0.1..=30.0).contains(&d) => d as f32,
        _ => {
            return ToolCallResult {
                content: vec![ToolContent::Text {
                    text: "Missing or invalid 'durationSecs' parameter: must be a finite number between 0.1 and 30.0 seconds."
                        .to_string(),
                }],
                is_error: true,
            };
        }
    };

    let fps = match parse_optional_u32_range(arguments, "fps", 1, 30) {
        Ok(v) => v.unwrap_or(5),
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

    // Fail fast if conflicting capture targets are specified simultaneously
    let target_count = usize::from(all_monitors)
        + usize::from(monitor.is_some())
        + usize::from(window_selector.is_some());
    if target_count > 1 {
        return ToolCallResult {
            content: vec![ToolContent::Text {
                text: "Conflicting recording targets: specify at most one of 'allMonitors', 'monitor', or a window selector ('window'/'hwnd'/'pid'/'process').".to_string(),
            }],
            is_error: true,
        };
    }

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
    let cursor_flag = arguments
        .get("cursor")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let highlight_cursor_flag = arguments
        .get("highlightCursor")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let scale = match arguments.get("scale") {
        None => None,
        Some(v) if v.is_null() => None,
        Some(v) => match v.as_f64() {
            Some(s) if s.is_finite() && (0.01..=1.0).contains(&s) => Some(s),
            _ => {
                return ToolCallResult {
                    content: vec![ToolContent::Text {
                        text: format!(
                            "Invalid scale '{v}': must be a finite number between 0.01 and 1.0"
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
    let allow_overwrite = arguments
        .get("allowOverwrite")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let client_only = arguments
        .get("clientOnly")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let output_path = match arguments.get("outputPath").and_then(|v| v.as_str()) {
        Some(s) => {
            match crate::mcp::tools::validate_mcp_output_path(s, &["gif", "webp"], allow_overwrite)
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
        None => None,
    };

    // Pre-flight fail-fast check: ensure output directory can be created before capturing
    if let Some(ref p) = output_path {
        let parent = p.parent().unwrap_or_else(|| std::path::Path::new("."));
        if !parent.as_os_str().is_empty() && !parent.exists() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                return ToolCallResult {
                    content: vec![ToolContent::Text {
                        text: format!(
                            "Failed to create output directory '{}': {e}",
                            parent.display()
                        ),
                    }],
                    is_error: true,
                };
            }
        }
    }

    let is_webp = if let Some(ref p) = output_path {
        p.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("webp"))
            .unwrap_or(false)
    } else {
        arguments
            .get("format")
            .and_then(|v| v.as_str())
            .map(|s| s.eq_ignore_ascii_case("webp"))
            .unwrap_or(false)
    };
    let return_base64 = arguments
        .get("returnBase64")
        .and_then(|v| v.as_bool())
        .unwrap_or(output_path.is_none());

    let privacy_policy = match crate::mcp::validation::parse_mcp_privacy_policy(arguments) {
        Ok(p) => p,
        Err(e) => {
            return ToolCallResult {
                content: vec![ToolContent::Text { text: e }],
                is_error: true,
            };
        }
    };

    let interval = std::time::Duration::from_secs_f32(1.0 / fps as f32);
    let target_duration = std::time::Duration::from_secs_f32(duration_secs);
    let start_time = std::time::Instant::now();

    let (mut record_writer, temp_file_path) = if let Some(ref p) = output_path {
        if !return_base64 {
            let parent = p.parent().unwrap_or_else(|| std::path::Path::new("."));
            match create_unique_record_temp_file(parent) {
                Ok((temp_path, file)) => (
                    RecordWriter::File {
                        writer: std::io::BufWriter::with_capacity(128 * 1024, file),
                        temp_path: temp_path.clone(),
                        dest_path: p.clone(),
                    },
                    Some(temp_path),
                ),
                Err(e) => {
                    return ToolCallResult {
                        content: vec![ToolContent::Text {
                            text: format!("Failed to create temporary recording file: {e}"),
                        }],
                        is_error: true,
                    };
                }
            }
        } else {
            (
                RecordWriter::Memory {
                    cursor: std::io::Cursor::new(Vec::new()),
                    max_bytes: MAX_RECORDING_BYTES,
                },
                None,
            )
        }
    } else {
        (
            RecordWriter::Memory {
                cursor: std::io::Cursor::new(Vec::new()),
                max_bytes: MAX_RECORDING_BYTES,
            },
            None,
        )
    };

    let frame_options = crate::pipeline::RecordingFrameOptions {
        cursor: cursor_flag,
        highlight_cursor: highlight_cursor_flag,
        manual_masks: privacy_policy.mask_regions,
        mask_windows: privacy_policy.mask_windows,
        exclude_windows: privacy_policy.exclude_windows,
        allow_missing_mask: privacy_policy.allow_missing_mask,
        coords_mode: CoordMode::Logical,
        scale,
        max_dimension,
        grid: None,
        timestamp: false,
        tag: None,
        som: false,
        som_threshold: 25,
        som_max_elements: 50,
    };

    let win_opts = capture::WindowCaptureOptions {
        client_only,
        coords: CoordMode::Logical,
        no_fallback,
        capture_timeout_ms,
        use_window_cache: true,
    };

    let target = if all_monitors {
        capture::CaptureTarget::AllMonitors
    } else if let Some(selector) = window_selector {
        capture::CaptureTarget::Window {
            selector,
            options: win_opts,
        }
    } else {
        capture::CaptureTarget::Monitor { index: monitor }
    };

    // Scope the streaming encoder borrow inside a closure so `stream` is ALWAYS dropped before
    // `record_writer` is dropped and `cleanup_temp_file` runs on any error path (Windows safe).
    let record_loop_res: Result<(usize, (u32, u32)), ToolCallResult> = (|| {
        let mut stream = if is_webp {
            match output::WebpStreamEncoder::new(&mut record_writer, fps) {
                Ok(s) => output::RecordingStreamEncoder::Webp(s),
                Err(e) => {
                    return Err(ToolCallResult {
                        content: vec![ToolContent::Text {
                            text: format!("Failed to initialize streaming WebP encoder: {e}"),
                        }],
                        is_error: true,
                    });
                }
            }
        } else {
            match output::GifStreamEncoder::new(&mut record_writer, fps) {
                Ok(s) => output::RecordingStreamEncoder::Gif(s),
                Err(e) => {
                    return Err(ToolCallResult {
                        content: vec![ToolContent::Text {
                            text: format!("Failed to initialize streaming GIF encoder: {e}"),
                        }],
                        is_error: true,
                    });
                }
            }
        };

        while start_time.elapsed() < target_duration {
            let frame_start = std::time::Instant::now();
            let captured = capture::capture_unified(target.clone(), None, CoordMode::Logical);

            let c = match captured {
                Ok(c) => c,
                Err(e) => {
                    return Err(capture_error_to_tool_result(
                        "Recording frame capture failed",
                        e,
                    ));
                }
            };

            let frame_img = c.image;
            let scale_factor = c.scale_factor;
            let crop_offset = c.crop_offset;
            let origin = Some(c.origin);

            let mut rgba = frame_img.into_rgba8();
            let frame_img = match crate::pipeline::process_recording_frame(
                &mut rgba,
                scale_factor,
                crop_offset,
                origin,
                &frame_options,
            ) {
                Ok(img) => img,
                Err(e) => {
                    return Err(ToolCallResult {
                        content: vec![ToolContent::Text {
                            text: format!("Recording frame processing failed: {}", e.message),
                        }],
                        is_error: true,
                    });
                }
            };
            let rgba = frame_img.into_rgba8();

            if let Err(e) = stream.encode_frame_owned(rgba) {
                return Err(ToolCallResult {
                    content: vec![ToolContent::Text {
                        text: format!("Failed to encode streaming frame: {e}"),
                    }],
                    is_error: true,
                });
            }

            let elapsed = frame_start.elapsed();
            if elapsed < interval {
                std::thread::sleep(interval - elapsed);
            }

            // Cap maximum frame iterations to prevent runaway recording loops
            if stream.frame_count() >= 900 {
                log::warn!("Recording reached maximum frame limit (900); stopping capture.");
                break;
            }
        }

        if stream.frame_count() == 0 {
            return Err(ToolCallResult {
                content: vec![ToolContent::Text {
                    text: "No frames captured during recording.".to_string(),
                }],
                is_error: true,
            });
        }

        let frame_count = stream.frame_count() as usize;
        let (width, height) = stream.dimensions().unwrap_or((0, 0));
        if let Err(e) = stream.finish() {
            return Err(ToolCallResult {
                content: vec![ToolContent::Text {
                    text: format!("Failed to finalize animation container: {e}"),
                }],
                is_error: true,
            });
        }

        Ok((frame_count, (width, height)))
    })();

    let (frame_count, (width, height)) = match record_loop_res {
        Ok(stats) => stats,
        Err(err_result) => {
            drop(record_writer);
            cleanup_temp_file(temp_file_path.as_deref());
            return err_result;
        }
    };

    let (total_size, anim_bytes) = match record_writer {
        RecordWriter::File {
            mut writer,
            temp_path,
            dest_path,
        } => {
            use std::io::Write;
            if let Err(e) = writer.flush() {
                drop(writer);
                cleanup_temp_file(Some(&temp_path));
                return ToolCallResult {
                    content: vec![ToolContent::Text {
                        text: format!("Failed to flush recorded temporary file: {e}"),
                    }],
                    is_error: true,
                };
            }
            drop(writer);

            let file_size = match std::fs::metadata(&temp_path) {
                Ok(m) => m.len(),
                Err(e) => {
                    cleanup_temp_file(Some(&temp_path));
                    return ToolCallResult {
                        content: vec![ToolContent::Text {
                            text: format!("Failed to read recorded temporary file metadata: {e}"),
                        }],
                        is_error: true,
                    };
                }
            };

            if file_size > MAX_RECORDING_BYTES as u64 {
                cleanup_temp_file(Some(&temp_path));
                return ToolCallResult {
                    content: vec![ToolContent::Text {
                        text: format!(
                            "Recorded animation size ({} MB) exceeds maximum allowed payload limit (100MB). Reduce duration or FPS.",
                            file_size / (1024 * 1024)
                        ),
                    }],
                    is_error: true,
                };
            }

            if let Err(e) = commit_temp_file_with_policy(&temp_path, &dest_path, allow_overwrite) {
                cleanup_temp_file(Some(&temp_path));
                let label = if is_webp { "WebP" } else { "GIF" };
                return ToolCallResult {
                    content: vec![ToolContent::Text {
                        text: format!(
                            "Failed to commit recorded {label} to '{}': {e}",
                            dest_path.display()
                        ),
                    }],
                    is_error: true,
                };
            }

            (file_size as usize, None)
        }
        RecordWriter::Memory { cursor, .. } => {
            let bytes = cursor.into_inner();
            if bytes.len() > MAX_RECORDING_BYTES {
                return ToolCallResult {
                    content: vec![ToolContent::Text {
                        text: format!(
                            "Recorded animation size ({} MB) exceeds maximum allowed payload limit (100MB). Reduce duration or FPS.",
                            bytes.len() / (1024 * 1024)
                        ),
                    }],
                    is_error: true,
                };
            }

            if let Some(ref p) = output_path {
                let parent = p.parent().unwrap_or_else(|| std::path::Path::new("."));
                if !parent.as_os_str().is_empty() && !parent.exists() {
                    let _ = std::fs::create_dir_all(parent);
                }

                let (temp_path, mut temp_file) = match create_unique_record_temp_file(parent) {
                    Ok(pair) => pair,
                    Err(e) => {
                        let label = if is_webp { "WebP" } else { "GIF" };
                        return ToolCallResult {
                            content: vec![ToolContent::Text {
                                text: format!(
                                    "Failed to create temporary file for recorded {label}: {e}"
                                ),
                            }],
                            is_error: true,
                        };
                    }
                };

                use std::io::Write;
                let write_res = temp_file.write_all(&bytes).and_then(|()| temp_file.flush());
                drop(temp_file);
                if let Err(e) = write_res {
                    cleanup_temp_file(Some(&temp_path));
                    let label = if is_webp { "WebP" } else { "GIF" };
                    return ToolCallResult {
                        content: vec![ToolContent::Text {
                            text: format!(
                                "Failed to write recorded {label} to temporary file: {e}"
                            ),
                        }],
                        is_error: true,
                    };
                }

                if let Err(e) = commit_temp_file_with_policy(&temp_path, p, allow_overwrite) {
                    cleanup_temp_file(Some(&temp_path));
                    let label = if is_webp { "WebP" } else { "GIF" };
                    return ToolCallResult {
                        content: vec![ToolContent::Text {
                            text: format!(
                                "Failed to commit recorded {label} to '{}': {e}",
                                p.display()
                            ),
                        }],
                        is_error: true,
                    };
                }
            }

            let len = bytes.len();
            (len, Some(bytes))
        }
    };

    let mut content = Vec::new();
    if return_base64 {
        if let Some(ref bytes) = anim_bytes {
            let b64 = base64_encode(bytes);
            content.push(ToolContent::Image {
                data: b64,
                mime_type: if is_webp {
                    "image/webp".to_string()
                } else {
                    "image/gif".to_string()
                },
            });
        }
    }

    let save_msg = output_path
        .as_ref()
        .map(|p| format!(" saved to '{}'", p.display()))
        .unwrap_or_default();
    let format_label = if is_webp {
        "animated WebP"
    } else {
        "animated GIF"
    };
    content.push(ToolContent::Text {
        text: format!(
            "Recorded {} frames ({}x{}) at {} FPS over {:.2}s ({} bytes, format: {}){save_msg}",
            frame_count,
            width,
            height,
            fps,
            start_time.elapsed().as_secs_f32(),
            total_size,
            format_label,
        ),
    });

    ToolCallResult {
        content,
        is_error: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_record_writer_file_and_memory_seek_write() {
        use std::io::{Read, Seek, Write};
        let mut mem = RecordWriter::Memory {
            cursor: std::io::Cursor::new(Vec::new()),
            max_bytes: MAX_RECORDING_BYTES,
        };
        mem.write_all(b"hello world").unwrap();
        mem.seek(std::io::SeekFrom::Start(0)).unwrap();
        let mut buf = Vec::new();
        if let RecordWriter::Memory { ref mut cursor, .. } = mem {
            cursor.read_to_end(&mut buf).unwrap();
        }
        assert_eq!(&buf, b"hello world");

        let temp_path =
            std::env::temp_dir().join(format!("rgc_rec_writer_test_{}.tmp", std::process::id()));
        {
            let file = std::fs::File::create(&temp_path).unwrap();
            let mut writer = RecordWriter::File {
                writer: std::io::BufWriter::new(file),
                temp_path: temp_path.clone(),
                dest_path: temp_path.clone(),
            };
            writer.write_all(b"disk streaming data").unwrap();
            writer.flush().unwrap();
            writer.seek(std::io::SeekFrom::Start(5)).unwrap();
            writer.write_all(b"_INJECTED_").unwrap();
            writer.flush().unwrap();
        }
        let read_bytes = std::fs::read(&temp_path).unwrap();
        assert_eq!(&read_bytes, b"disk _INJECTED_data");
        let _ = std::fs::remove_file(&temp_path);
    }

    #[test]
    fn test_record_writer_memory_enforces_limit_during_write() {
        use std::io::Write;
        let mut mem = RecordWriter::Memory {
            cursor: std::io::Cursor::new(Vec::new()),
            max_bytes: 16,
        };
        mem.write_all(&[1u8; 10]).unwrap();
        let err = mem.write_all(&[2u8; 7]).unwrap_err();
        assert!(err
            .to_string()
            .contains("exceeds maximum allowed payload limit"));
    }

    #[test]
    fn test_record_screen_rejects_invalid_scale_max_dimension_and_conflicting_targets() {
        // Invalid scale values
        for bad_scale in [
            serde_json::json!(0.0),
            serde_json::json!(-0.5),
            serde_json::json!(1.5),
            serde_json::json!("0.5"),
        ] {
            let res = execute_record_tool(&serde_json::json!({
                "durationSecs": 1.0,
                "scale": bad_scale
            }));
            assert!(res.is_error);
            let ToolContent::Text { text } = &res.content[0] else {
                panic!("expected text");
            };
            assert!(text.contains("Invalid scale"), "unexpected error: {text}");
        }

        // Invalid maxDimension values (including u32 overflow)
        for bad_dim in [
            serde_json::json!(0),
            serde_json::json!(20000),
            serde_json::json!((1u64 << 32) + 100),
            serde_json::json!("1024"),
        ] {
            let res = execute_record_tool(&serde_json::json!({
                "durationSecs": 1.0,
                "maxDimension": bad_dim
            }));
            assert!(res.is_error);
            let ToolContent::Text { text } = &res.content[0] else {
                panic!("expected text");
            };
            assert!(
                text.contains("Invalid maxDimension"),
                "unexpected error: {text}"
            );
        }

        // Conflicting targets must fail fast before recording
        for conflict in [
            serde_json::json!({ "durationSecs": 1.0, "allMonitors": true, "monitor": 0 }),
            serde_json::json!({ "durationSecs": 1.0, "allMonitors": true, "window": "Notepad" }),
            serde_json::json!({ "durationSecs": 1.0, "monitor": 0, "window": "Notepad" }),
        ] {
            let res = execute_record_tool(&conflict);
            assert!(res.is_error);
            let ToolContent::Text { text } = &res.content[0] else {
                panic!("expected text");
            };
            assert!(
                text.contains("Conflicting recording targets"),
                "unexpected error: {text}"
            );
        }
    }
}
