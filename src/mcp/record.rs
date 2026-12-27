use crate::capture;
use crate::cli::CoordMode;
use crate::mcp::base64::base64_encode;
use crate::mcp::tools::{capture_error_to_tool_result, tool_error};
use crate::mcp::types::{ToolAnnotations, ToolCallResult, ToolContent, ToolDefinition};
use crate::mcp::validation::{
    build_object_schema, insert_cursor_props, insert_output_props, insert_privacy_props,
    insert_resize_props, insert_target_flag_props, insert_window_selector_props, parse_bool_arg,
    parse_mcp_capture_target, parse_mcp_output_path, parse_mcp_privacy_policy, parse_mcp_scale,
    parse_optional_u32_range, schema_enum, schema_int_range, schema_num_range, SchemaProps,
};
use crate::output;

/// Maximum permitted recorded animation payload size (100 MiB).
const MAX_RECORDING_BYTES: usize = 100 * 1024 * 1024;

/// Returns the MCP tool definition for `record_screen`.
pub fn get_record_tool_definition() -> ToolDefinition {
    let mut p = SchemaProps::new();
    p.insert(
        "durationSecs".into(),
        schema_num_range(
            "Recording duration in seconds (0.1 to 30.0).",
            Some(0.1),
            Some(30.0),
            None,
        ),
    );
    p.insert(
        "fps".into(),
        schema_int_range(
            "Target capture frame rate (1 to 30 FPS).",
            Some(1),
            Some(30),
            Some(5),
        ),
    );
    insert_window_selector_props(&mut p);
    insert_target_flag_props(&mut p, true, false, true);
    p.insert(
        "format".into(),
        schema_enum(
            &["gif", "webp"],
            "Animation format ('gif' or truecolor animated 'webp'). Inferred from outputPath if omitted, defaulting to 'gif'.",
        ),
    );
    insert_cursor_props(&mut p);
    insert_output_props(&mut p, true);
    insert_resize_props(&mut p);
    insert_privacy_props(&mut p, false);

    ToolDefinition {
        name: "record_screen".to_string(),
        title: Some("Record Animated Screen Clip".to_string()),
        description: "Record consecutive frames from a monitor, application window, or multi-monitor panorama over durationSecs and encode them into an animated GIF or truecolor Animated WebP (capped at 100 MiB). Use to capture animations, loading sequences, or UI transitions; use capture_screen for a single frame or capture_session for stateful diff loops. Returns JSON recording metadata (frames, actualFps, sizeBytes, path) plus inline Base64 animation when returnBase64 is enabled. Side effects: blocks for durationSecs, writes to outputPath only when provided (enforcing allowed_output_dirs and allowOverwrite=false by default), and may un-minimize a Windows window when restore=true. Applies fail-closed privacy redactions to every frame; fails on conflicting targets or size limit overflow.".to_string(),
        input_schema: build_object_schema(p, &["durationSecs"]),
        annotations: Some(ToolAnnotations {
            read_only_hint: false,
            destructive_hint: false,
            idempotent_hint: false,
            open_world_hint: false,
        }),
    }
}

enum RecordWriter {
    Memory {
        cursor: std::io::Cursor<Vec<u8>>,
        max_bytes: usize,
    },
    File {
        writer: output::BoundedFileWriter,
        temp_path: std::path::PathBuf,
        dest_path: std::path::PathBuf,
    },
}

impl RecordWriter {
    fn error_handle(&self) -> Option<std::sync::Arc<std::sync::Mutex<Option<String>>>> {
        match self {
            RecordWriter::Memory { .. } => None,
            RecordWriter::File { writer, .. } => Some(writer.error_handle()),
        }
    }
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
    output::create_unique_temp_file_io(parent, ".tmp_rec", ".tmp")
}

fn cleanup_temp_file(path: Option<&std::path::Path>) {
    if let Some(p) = path {
        let _ = std::fs::remove_file(p);
    }
}

/// Execute the `record_screen` MCP tool, sampling consecutive frames and encoding them as an animated GIF.
pub fn execute_record_tool(arguments: &serde_json::Value) -> ToolCallResult {
    execute_record_tool_inner(arguments).unwrap_or_else(|err| err)
}

fn execute_record_tool_inner(
    arguments: &serde_json::Value,
) -> Result<ToolCallResult, ToolCallResult> {
    let duration_secs = match arguments.get("durationSecs").and_then(|v| v.as_f64()) {
        Some(d) if d.is_finite() && (0.1..=30.0).contains(&d) => d as f32,
        _ => {
            return Err(tool_error(
                "Missing or invalid 'durationSecs' parameter: must be a finite number between 0.1 and 30.0 seconds.",
            ));
        }
    };

    let fps = parse_optional_u32_range(arguments, "fps", 1, 30)
        .map_err(tool_error)?
        .unwrap_or(5);
    let target = parse_mcp_capture_target(arguments, CoordMode::Logical, true, false, true, true)
        .map_err(tool_error)?;
    let cursor_flag = parse_bool_arg(arguments, "cursor", false);
    let highlight_cursor_flag = parse_bool_arg(arguments, "highlightCursor", false);
    let scale = parse_mcp_scale(arguments).map_err(tool_error)?;
    let max_dimension =
        parse_optional_u32_range(arguments, "maxDimension", 1, 16384).map_err(tool_error)?;
    let allow_overwrite = parse_bool_arg(arguments, "allowOverwrite", false);
    let output_path =
        parse_mcp_output_path(arguments, &["gif", "webp"], allow_overwrite).map_err(tool_error)?;
    let return_base64 = parse_bool_arg(arguments, "returnBase64", output_path.is_none());
    if output_path.is_none() && !return_base64 {
        return Err(tool_error(
            "Invalid recording output configuration: either 'outputPath' must be set or 'returnBase64' must be true.",
        ));
    }

    let explicit_format = match arguments.get("format") {
        Some(v) if !v.is_null() => {
            let s = v.as_str().ok_or_else(|| {
                tool_error("Invalid 'format' parameter: expected 'gif' or 'webp'.")
            })?;
            match s.trim().to_ascii_lowercase().as_str() {
                "gif" => Some(false),
                "webp" => Some(true),
                other => {
                    return Err(tool_error(format!(
                        "Invalid 'format' parameter '{other}': expected 'gif' or 'webp'."
                    )));
                }
            }
        }
        _ => None,
    };

    let is_webp = if let Some(ref p) = output_path {
        let ext_is_webp = p
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("webp"))
            .unwrap_or(false);
        if let Some(exp_webp) = explicit_format {
            if exp_webp != ext_is_webp {
                return Err(tool_error(format!(
                    "Format mismatch: 'format' contradicts outputPath extension '{}'.",
                    p.display()
                )));
            }
        }
        ext_is_webp
    } else {
        explicit_format.unwrap_or(false)
    };

    // Validate privacy policy BEFORE creating any directories or temp files on disk.
    let privacy_policy = parse_mcp_privacy_policy(arguments).map_err(tool_error)?;

    // Pre-flight fail-fast check: ensure output directory can be created before capturing
    if let Some(ref p) = output_path {
        let parent = p.parent().unwrap_or_else(|| std::path::Path::new("."));
        if !parent.as_os_str().is_empty() && !parent.exists() {
            std::fs::create_dir_all(parent).map_err(|e| {
                tool_error(format!(
                    "Failed to create output directory '{}': {e}",
                    parent.display()
                ))
            })?;
        }
    }

    let interval = std::time::Duration::from_secs_f32(1.0 / fps as f32);
    let target_duration = std::time::Duration::from_secs_f32(duration_secs);

    let (mut record_writer, temp_file_path) = match (&output_path, return_base64) {
        (Some(p), false) => {
            let parent = p.parent().unwrap_or_else(|| std::path::Path::new("."));
            let (temp_path, file) = create_unique_record_temp_file(parent).map_err(|e| {
                tool_error(format!("Failed to create temporary recording file: {e}"))
            })?;
            (
                RecordWriter::File {
                    writer: output::BoundedFileWriter::new(file, MAX_RECORDING_BYTES as u64),
                    temp_path: temp_path.clone(),
                    dest_path: p.clone(),
                },
                Some(temp_path),
            )
        }
        _ => (
            RecordWriter::Memory {
                cursor: std::io::Cursor::new(Vec::new()),
                max_bytes: MAX_RECORDING_BYTES,
            },
            None,
        ),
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

    // Scope the streaming encoder borrow inside a closure so `stream` is ALWAYS dropped before
    // `record_writer` is dropped and `cleanup_temp_file` runs on any error path (Windows safe).
    let record_loop_res: Result<(usize, (u32, u32), f32), ToolCallResult> = (|| {
        let err_handle = record_writer.error_handle();
        let mut stream = if is_webp {
            output::RecordingStreamEncoder::Webp(
                output::WebpStreamEncoder::new(&mut record_writer, fps).map_err(|e| {
                    tool_error(format!("Failed to initialize streaming WebP encoder: {e}"))
                })?,
            )
        } else {
            output::RecordingStreamEncoder::Gif(
                output::GifStreamEncoder::new_with_error_handle(
                    &mut record_writer,
                    fps,
                    err_handle,
                )
                .map_err(|e| {
                    tool_error(format!("Failed to initialize streaming GIF encoder: {e}"))
                })?,
            )
        };

        // Start duration timer after temp file & encoder initialization so short recordings
        // (e.g. 0.1s) always capture at least one frame.
        let start_time = std::time::Instant::now();
        while stream.frame_count() == 0 || start_time.elapsed() < target_duration {
            let frame_start = std::time::Instant::now();
            let c = capture::capture_unified(target.clone(), None, CoordMode::Logical)
                .map_err(|e| capture_error_to_tool_result("Recording frame capture failed", e))?;

            let mut rgba = c.image.into_rgba8();
            let frame_img = crate::pipeline::process_recording_frame(
                &mut rgba,
                c.scale_factor,
                c.crop_offset,
                Some(c.origin),
                &frame_options,
            )
            .map_err(|e| tool_error(format!("Recording frame processing failed: {}", e.message)))?;

            stream
                .encode_frame_owned(frame_img.into_rgba8())
                .map_err(|e| tool_error(format!("Failed to encode streaming frame: {e}")))?;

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
            return Err(tool_error("No frames captured during recording."));
        }

        let frame_count = stream.frame_count() as usize;
        let (width, height) = stream.dimensions().unwrap_or((0, 0));
        let elapsed_secs = start_time.elapsed().as_secs_f32();
        stream
            .finish()
            .map_err(|e| tool_error(format!("Failed to finalize animation container: {e}")))?;

        Ok((frame_count, (width, height), elapsed_secs))
    })();

    let (frame_count, (width, height), elapsed_secs) = match record_loop_res {
        Ok(stats) => stats,
        Err(err_result) => {
            drop(record_writer);
            cleanup_temp_file(temp_file_path.as_deref());
            return Err(err_result);
        }
    };

    let label = if is_webp { "WebP" } else { "GIF" };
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
                return Err(tool_error(format!(
                    "Failed to flush recorded temporary file: {e}"
                )));
            }
            drop(writer);

            let file_size = match std::fs::metadata(&temp_path) {
                Ok(m) => m.len(),
                Err(e) => {
                    cleanup_temp_file(Some(&temp_path));
                    return Err(tool_error(format!(
                        "Failed to read recorded temporary file metadata: {e}"
                    )));
                }
            };

            if file_size > MAX_RECORDING_BYTES as u64 {
                cleanup_temp_file(Some(&temp_path));
                return Err(tool_error(format!(
                    "Recorded animation size ({} MB) exceeds maximum allowed payload limit (100MB). Reduce duration or FPS.",
                    file_size / (1024 * 1024)
                )));
            }

            if let Err(e) =
                output::commit_temp_file_with_policy(&temp_path, &dest_path, allow_overwrite)
            {
                cleanup_temp_file(Some(&temp_path));
                return Err(tool_error(format!(
                    "Failed to commit recorded {label} to '{}': {e}",
                    dest_path.display()
                )));
            }

            (file_size as usize, None)
        }
        RecordWriter::Memory { cursor, .. } => {
            let bytes = cursor.into_inner();
            if bytes.len() > MAX_RECORDING_BYTES {
                return Err(tool_error(format!(
                    "Recorded animation size ({} MB) exceeds maximum allowed payload limit (100MB). Reduce duration or FPS.",
                    bytes.len() / (1024 * 1024)
                )));
            }

            if let Some(ref p) = output_path {
                let parent = p.parent().unwrap_or_else(|| std::path::Path::new("."));
                if !parent.as_os_str().is_empty() && !parent.exists() {
                    let _ = std::fs::create_dir_all(parent);
                }

                let (temp_path, mut temp_file) =
                    create_unique_record_temp_file(parent).map_err(|e| {
                        tool_error(format!(
                            "Failed to create temporary file for recorded {label}: {e}"
                        ))
                    })?;

                use std::io::Write;
                let write_res = temp_file.write_all(&bytes).and_then(|()| temp_file.flush());
                drop(temp_file);
                if let Err(e) = write_res {
                    cleanup_temp_file(Some(&temp_path));
                    return Err(tool_error(format!(
                        "Failed to write recorded {label} to temporary file: {e}"
                    )));
                }

                if let Err(e) = output::commit_temp_file_with_policy(&temp_path, p, allow_overwrite)
                {
                    cleanup_temp_file(Some(&temp_path));
                    return Err(tool_error(format!(
                        "Failed to commit recorded {label} to '{}': {e}",
                        p.display()
                    )));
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
            frame_count, width, height, fps, elapsed_secs, total_size, format_label,
        ),
    });

    Ok(ToolCallResult {
        content,
        is_error: false,
    })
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
                writer: output::BoundedFileWriter::new(file, MAX_RECORDING_BYTES as u64),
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
