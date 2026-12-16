#![forbid(unsafe_code)]
#![recursion_limit = "256"]
#![allow(clippy::chunks_exact_to_as_chunks)]

pub mod accessibility;
pub mod action;
pub mod api;
pub mod benchmark;
pub mod capture;
pub mod cli;
pub mod config;
pub mod coords;
pub mod doctor;
pub mod mcp;
pub mod output;
pub mod pipeline;
pub mod som;
pub mod stdio;
pub mod template;
pub mod transform;

use clap::Parser;
use cli::Cli;
use image::DynamicImage;
use log::debug;
use output::{
    ApiError, ApiResponse, CaptureResultJson, ErrorCode, ImageFormat, OutputDestination,
    RecordResultJson,
};
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;
use std::thread::sleep;
use std::time::{Duration, Instant};

fn main() -> ExitCode {
    let args = Cli::parse();

    let log_level = if args.verbose {
        "debug"
    } else if args.quiet {
        "error"
    } else {
        "warn"
    };

    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(log_level))
        .format_timestamp(None)
        .format_target(false)
        .init();

    debug!("Parsed CLI arguments: {:?}", args);

    let is_json = args.json;
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let exit_code = err.exit_code;
            if is_json {
                let response = ApiResponse::<()>::failure(err);
                if let Ok(json_str) = serde_json::to_string_pretty(&response) {
                    println!("{}", json_str);
                } else {
                    println!(
                        r#"{{"ok":false,"error":{{"errorCode":"UNKNOWN","message":"Failed to serialize error payload","exitCode":127}}}}"#
                    );
                }
            } else {
                eprintln!("Error: {}", err.message);
                if let Some(sug) = err.suggestion {
                    eprintln!("Suggestion: {}", sug);
                }
            }
            ExitCode::from(exit_code as u8)
        }
    }
}

fn capture_target_with_cache(
    args: &Cli,
    use_window_cache: bool,
) -> Result<capture::UnifiedCaptured, ApiError> {
    let win_opts = capture::WindowCaptureOptions {
        client_only: args.client_only,
        coords: args.coords,
        no_fallback: args.no_fallback,
        capture_timeout_ms: args.capture_timeout_ms,
        use_window_cache,
    };
    let target = if args.active_window {
        capture::CaptureTarget::ActiveWindow { options: win_opts }
    } else if args.all_monitors {
        capture::CaptureTarget::AllMonitors
    } else if args.has_window_selector() {
        capture::CaptureTarget::Window {
            selector: args.build_window_selector(),
            options: win_opts,
        }
    } else {
        capture::CaptureTarget::Monitor {
            index: args.monitor,
        }
    };

    capture::capture_unified(target, args.region.as_ref(), args.coords).map_err(Into::into)
}

fn capture_target(args: &Cli) -> Result<capture::UnifiedCaptured, ApiError> {
    capture_target_with_cache(args, false)
}

fn run(mut args: Cli) -> Result<(), ApiError> {
    // Load configuration file if present
    if let Some(ref config_path) = args.config {
        let cfg = config::RgcConfig::load_explicit(config_path).map_err(|e| {
            ApiError::new(ErrorCode::BadArgs, e)
                .with_stage("config_load")
                .with_suggestion(
                    "Verify that the path passed to --config exists and contains valid TOML.",
                )
        })?;
        config::set_active_config(cfg.clone());
        apply_config_to_cli(&mut args, &cfg);
    } else if let Some(cfg) = config::RgcConfig::load(None) {
        config::set_active_config(cfg.clone());
        apply_config_to_cli(&mut args, &cfg);
    }

    // 0. Handle shell completions generation
    if let Some(shell) = args.completions {
        use clap::CommandFactory;
        let mut cmd = Cli::command();
        clap_complete::generate(shell, &mut cmd, "rgc-cli", &mut std::io::stdout());
        return Ok(());
    }

    // 0. Handle MCP stdio server mode
    if args.mcp {
        mcp::run_mcp_server()
            .map_err(|e| ApiError::new(ErrorCode::IoError, format!("MCP server error: {e}")))?;
        return Ok(());
    }

    // 0.2. Handle persistent JSONL stdio pipe mode
    if args.stdio {
        stdio::run_stdio_server()
            .map_err(|e| ApiError::new(ErrorCode::IoError, format!("Stdio server error: {e}")))?;
        return Ok(());
    }

    // 0.5. Handle benchmark diagnostic mode
    if let Some(runs) = args.benchmark {
        benchmark::run_benchmark(runs, args.json)
            .map_err(|e| ApiError::new(ErrorCode::CaptureFailed, e))?;
        return Ok(());
    }

    // 1. Handle system diagnostics if requested
    if args.doctor {
        let report = doctor::run_doctor();
        if args.json {
            return print_json_success(report);
        }

        println!("[rgc-cli Diagnostics Report]");
        println!("{:-<65}", "");
        println!("Operating System:    {} ({})", report.os, report.arch);
        println!("Capture Backend:     {}", report.backend);
        println!("Monitors Detected:   {}", report.monitors_detected);
        if let Some(prim) = report.primary_monitor {
            println!("Primary Display:     {}", prim);
        }
        println!("Windows Detected:    {}", report.windows_detected);
        println!(
            "Clipboard Access:    {}",
            if report.clipboard_available {
                "Available"
            } else {
                "Unavailable"
            }
        );
        println!(
            "Supported Formats:   {}",
            report.supported_formats.join(", ")
        );
        println!("Subsystem Status:    {}", report.status);
        println!("{:-<65}", "");
        return Ok(());
    }

    // 2. Handle monitor listing if requested
    if args.list_monitors {
        let monitors = capture::get_monitor_infos()?;

        if args.json {
            return print_json_success(monitors);
        }

        if monitors.is_empty() {
            println!("No monitors detected.");
            return Ok(());
        }

        println!("Available Monitors (total: {}):", monitors.len());
        println!("{:-<60}", "");
        for m in monitors {
            let primary_tag = if m.is_primary { " [Primary]" } else { "" };
            println!("[{}] {}{}", m.index, m.name, primary_tag);
            println!("    Resolution:   {} x {}", m.width, m.height);
            println!("    Scale Factor: {:.2}x", m.scale_factor);
            println!("{:-<60}", "");
        }
        return Ok(());
    }

    // 2.1 Handle window listing if requested
    if args.list_windows {
        let windows = capture::get_window_infos_with_options(args.include_noise)?;

        if args.json {
            return print_json_success(windows);
        }

        if windows.is_empty() {
            println!("No active application windows detected.");
            return Ok(());
        }

        println!("Available Windows (total: {}):", windows.len());
        println!("{:-<75}", "");
        for w in windows {
            let app = if w.app_name.is_empty() {
                "Unknown"
            } else {
                &w.app_name
            };
            let hwnd_part = w
                .hwnd
                .as_deref()
                .map(|h| format!(" | HWND: {h}"))
                .unwrap_or_default();
            let focused_tag = if w.is_focused { " [Focused]" } else { "" };
            println!(
                "[ID: {}{} | PID: {}] {} ({})",
                w.id, hwnd_part, w.pid, w.title, app
            );
            println!(
                "    Position:     {}, {} ({} x {})",
                w.x, w.y, w.width, w.height
            );
            println!("    State:        {}{}", w.state, focused_tag);
            println!("{:-<75}", "");
        }
        return Ok(());
    }

    // 3. Determine output destination and validate arguments early
    let destination = output::determine_output_destination(
        args.output.as_deref(),
        args.output_file.as_deref(),
        args.output_dir.as_deref(),
    )?;

    let is_stdout = destination == OutputDestination::Stdout;

    if args.open && is_stdout {
        return Err(ApiError::new(
            ErrorCode::BadArgs,
            "Cannot use '--open' when streaming screenshot to stdout ('-o -').",
        )
        .with_stage("argument_validation")
        .with_suggestion("Omit '-o -' or specify a file path instead of stdout to use --open."));
    }

    if args.open
        && (args.clipboard || args.base64)
        && destination == OutputDestination::Auto
        && args.output.is_none()
        && args.output_file.is_none()
        && args.output_dir.is_none()
    {
        return Err(ApiError::new(
            ErrorCode::BadArgs,
            "Cannot use '--open' in clipboard-only or base64-only mode: no file was saved to disk.",
        )
        .with_stage("argument_validation")
        .with_suggestion(
            "Specify an output file destination with -o or --output-file when using --open.",
        ));
    }

    // R-01: Prohibit combining --json with -o - (stdout) to prevent stream corruption
    if is_stdout && args.json {
        return Err(ApiError::new(
            ErrorCode::BadArgs,
            "Cannot combine '--json' with standard output streaming ('-o -'). \
             Binary image stream and structured JSON text cannot both occupy stdout.",
        )
        .with_stage("argument_validation")
        .with_suggestion(
            "To retrieve structured JSON metadata, save to a file or directory instead of stdout.",
        ));
    }

    if is_stdout && args.record.is_some() {
        return Err(ApiError::new(
            ErrorCode::BadArgs,
            "Cannot stream continuous recording to stdout ('-o -'). \
             Specify an output file destination (.gif) or directory with -o, --output-file, or --output-dir.",
        )
        .with_stage("argument_validation")
        .with_suggestion("Provide a target output path (e.g. -o recording.gif or --output-dir ./frames)."));
    }

    if is_stdout && args.watch.is_some() && !args.json {
        return Err(ApiError::new(
            ErrorCode::BadArgs,
            "Cannot stream raw binary images to stdout in '--watch' mode. \
             Use '--json' to stream newline-delimited event JSON, or specify a directory via '--output-dir'.",
        )
        .with_stage("argument_validation")
        .with_suggestion("Add '--json' or '--output-dir <DIR>' when using '--watch'."));
    }

    // Infer image format and validate against file extension if explicit format provided
    let format = output::validate_and_infer_format(&destination, args.format)?;

    // 2.5 Handle continuous recording if requested
    if let Some(record_secs) = args.record {
        return run_recording(&args, record_secs, destination);
    }

    // 2.6 Handle watch mode if requested
    if let Some(interval_ms) = args.watch {
        return run_watch_mode(&args, interval_ms, destination);
    }

    // 3. Handle delayed capture if requested
    if let Some(delay_ms) = args.delay {
        if delay_ms > 0 {
            if !args.quiet && !args.json {
                if is_stdout {
                    eprintln!("Waiting {} ms before capturing...", delay_ms);
                } else {
                    println!("Waiting {} ms before capturing...", delay_ms);
                }
            }
            sleep(Duration::from_millis(delay_ms));
        }
    }

    // 4. Perform capture (with optional verify-click or wait-change detection loop)
    let (raw_captured, action_verification) = if let Some(ref verify_str) = args.verify_click {
        let click_marker = action::parse_click_marker(verify_str).map_err(|e| {
            ApiError::new(ErrorCode::BadArgs, e)
                .with_stage("verify_click_parsing")
                .with_suggestion("Ensure --verify-click is passed in 'X,Y' or 'X,Y,LABEL' format.")
        })?;

        if !args.quiet && !args.json {
            if is_stdout {
                eprintln!(
                    "Verifying action at ({}, {}) within radius {}px (timeout: {} ms)...",
                    click_marker.x, click_marker.y, args.verify_radius, args.verify_timeout
                );
            } else {
                println!(
                    "Verifying action at ({}, {}) within radius {}px (timeout: {} ms)...",
                    click_marker.x, click_marker.y, args.verify_radius, args.verify_timeout
                );
            }
        }

        let baseline = capture_target(&args)?;
        sleep(Duration::from_millis(args.verify_timeout));
        let follow_up = capture_target(&args)?;

        let verification = action::verify_action_change(
            &baseline.image,
            &follow_up.image,
            click_marker.x,
            click_marker.y,
            args.verify_radius,
            args.verify_threshold,
        );

        (follow_up, Some((click_marker, verification)))
    } else if let Some(ref win_query) = args.wait_window {
        let timeout = Duration::from_millis(args.wait_timeout);
        let interval = Duration::from_millis(args.wait_interval.max(10));

        if !args.quiet && !args.json {
            let msg = format!(
                "Waiting for window '{win_query}' to appear (timeout: {} ms)...",
                args.wait_timeout
            );
            if is_stdout {
                eprintln!("{msg}");
            } else {
                println!("{msg}");
            }
        }

        let selector = args.build_window_selector();
        let captured = capture::wait_for_window_selector_capture(
            &selector,
            args.region.as_ref(),
            capture::WindowCaptureOptions {
                client_only: args.client_only,
                coords: args.coords,
                no_fallback: args.no_fallback,
                capture_timeout_ms: args.capture_timeout_ms,
                use_window_cache: false,
            },
            timeout,
            interval,
        )
        .map_err(ApiError::from)?;

        (captured, None)
    } else if let Some(ref tpl_path) = args.wait_template {
        let timeout = Duration::from_millis(args.wait_timeout);
        let interval = Duration::from_millis(args.wait_interval.max(10));
        let tpl_img = image::open(tpl_path).map_err(|e| {
            ApiError::new(
                ErrorCode::BadArgs,
                format!(
                    "Failed to open template image '{}': {e}",
                    tpl_path.display()
                ),
            )
            .with_stage("template_matching")
            .with_suggestion("Ensure the path points to a valid image file.")
        })?;

        if !args.quiet && !args.json {
            let msg = format!(
                "Waiting for template '{}' to appear (timeout: {} ms)...",
                tpl_path.display(),
                args.wait_timeout
            );
            if is_stdout {
                eprintln!("{msg}");
            } else {
                println!("{msg}");
            }
        }

        let (captured, matches) = template::wait_for_template_matches(
            || capture_target(&args),
            &tpl_img,
            args.template_threshold,
            args.template_max_matches,
            args.region.as_ref(),
            timeout,
            interval,
        )?;

        if matches.is_empty() {
            debug!(
                "No template matches found before timeout ({:?}), proceeding with latest frame",
                timeout
            );
        }

        (captured, None)
    } else if let Some(stable_ms) = args.wait_stable {
        let timeout = Duration::from_millis(args.wait_timeout);
        let interval = Duration::from_millis(args.wait_interval.max(10));
        let stable_duration = Duration::from_millis(stable_ms);

        if !args.quiet && !args.json {
            let msg = format!(
                "Waiting for visual stability for {} ms (timeout: {} ms)...",
                stable_ms, args.wait_timeout
            );
            if is_stdout {
                eprintln!("{msg}");
            } else {
                println!("{msg}");
            }
        }

        let (captured, stabilized) = capture::wait_for_visual_stability(
            || capture_target(&args),
            args.diff_threshold,
            stable_duration,
            timeout,
            interval,
        )?;

        if !stabilized {
            debug!(
                "Screen did not stabilize before timeout ({:?}), proceeding with latest frame",
                timeout
            );
        }

        (captured, None)
    } else if args.wait_change {
        let timeout = Duration::from_millis(args.wait_timeout);
        let interval = Duration::from_millis(args.wait_interval.max(10));

        if !args.quiet && !args.json {
            if is_stdout {
                eprintln!(
                    "Waiting for screen visual change (timeout: {} ms)...",
                    args.wait_timeout
                );
            } else {
                println!(
                    "Waiting for screen visual change (timeout: {} ms)...",
                    args.wait_timeout
                );
            }
        }

        let (captured, detected_change) = capture::wait_for_visual_change(
            || capture_target(&args),
            args.diff_threshold,
            timeout,
            interval,
        )?;

        if !detected_change {
            debug!(
                "No visual change detected before timeout ({:?}), proceeding with latest frame",
                timeout
            );
        }

        (captured, None)
    } else {
        (capture_target(&args)?, None)
    };

    // Parse click markers and drag trajectories
    let mut clicks = Vec::new();
    for c_str in &args.click_at {
        let c = action::parse_click_marker(c_str).map_err(|e| {
            ApiError::new(ErrorCode::BadArgs, e)
                .with_stage("click_at_parsing")
                .with_suggestion("Ensure --click-at is formatted as 'X,Y' or 'X,Y,LABEL'.")
        })?;
        clicks.push(c);
    }

    let mut drags = Vec::new();
    for d_str in &args.drag {
        let d = action::parse_drag_marker(d_str).map_err(|e| {
            ApiError::new(ErrorCode::BadArgs, e)
                .with_stage("drag_parsing")
                .with_suggestion(
                    "Ensure --drag is formatted as 'X1,Y1,X2,Y2' or 'X1,Y1,X2,Y2,LABEL'.",
                )
        })?;
        drags.push(d);
    }

    let action_verification_result =
        if let Some((verify_click_marker, verification)) = action_verification {
            if !clicks
                .iter()
                .any(|c| c.x == verify_click_marker.x && c.y == verify_click_marker.y)
            {
                clicks.push(action::ClickMarker {
                    x: verify_click_marker.x,
                    y: verify_click_marker.y,
                    label: Some(
                        if verification.verified {
                            "ACTION OK"
                        } else {
                            "NO CHANGE"
                        }
                        .to_string(),
                    ),
                });
            }
            Some(verification)
        } else {
            None
        };

    let diff_ref = if let Some(ref diff_path) = args.diff_with {
        let ref_image = image::open(diff_path).map_err(|e| {
            ApiError::new(
                ErrorCode::BadArgs,
                format!(
                    "Failed to open diff reference image '{}': {e}",
                    diff_path.display()
                ),
            )
            .with_stage("diff_comparison")
            .with_suggestion("Check that the reference path points to a valid readable image.")
        })?;
        Some(ref_image)
    } else {
        None
    };

    let template_match = if let Some(ref tpl_path) = args.find_template {
        let tpl_img = image::open(tpl_path).map_err(|e| {
            ApiError::new(
                ErrorCode::BadArgs,
                format!(
                    "Failed to open template image '{}': {e}",
                    tpl_path.display()
                ),
            )
            .with_stage("template_matching")
            .with_suggestion("Ensure the path points to a valid image file (PNG, JPG, WebP).")
        })?;
        Some(template::TemplateMatchOptions {
            template: tpl_img,
            threshold: args.template_threshold,
            max_matches: args.template_max_matches,
            highlight: args.highlight_template,
        })
    } else {
        None
    };

    let diff_ref_for_tiles = if args.tile_diff {
        diff_ref.clone()
    } else {
        None
    };

    let pipeline_options = pipeline::PipelineOptions {
        cursor: args.cursor,
        highlight_cursor: args.highlight_cursor,
        manual_masks: args.mask.clone(),
        mask_windows: args.mask_window.clone(),
        exclude_windows: args.exclude_window.clone(),
        allow_missing_mask: args.allow_missing_mask,
        coords_mode: args.coords,
        scale: args.scale,
        max_dimension: args.max_dimension,
        diff_ref,
        diff_ref_arc: None,
        retain_pre_diff_image: false,
        diff_threshold: args.diff_threshold,
        crop_changed: args.crop_changed,
        highlight_diff: args.highlight_diff,
        grid: args.grid,
        timestamp: args.timestamp,
        tag: args.tag.clone(),
        som: args.som,
        som_threshold: args.som_threshold,
        som_max_elements: args.som_max_elements,
        accessibility: args.accessibility,
        a11y_nodes_override: None,
        template_match,
        clicks,
        drags,
        global_cursor_override: None,
        screen_coord_space_override: None,
        target_window_id: raw_captured.window_id,
        around_cursor: args.around_cursor,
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

    let dynamic_image = pipeline_result.image;
    let cursor_info = pipeline_result.cursor;
    let diff_result = pipeline_result.diff;
    let detected_elements = pipeline_result.elements;
    let template_matches = pipeline_result.matches;
    let clicks = pipeline_result.clicks.unwrap_or_default();
    let drags = pipeline_result.drags.unwrap_or_default();
    let coordinates_info = Some(pipeline_result.coordinates);
    let capture_method = pipeline_result.capture_method;
    let capture_warnings = pipeline_result.warnings;

    if !args.quiet && !args.json {
        for warning in &capture_warnings {
            eprintln!("Warning: {warning}");
        }
    }

    let tile_diff_result = if args.tile_diff {
        diff_ref_for_tiles.as_ref().map(|ref_image| {
            crate::transform::calculate_tile_diff(
                &dynamic_image,
                ref_image,
                args.diff_threshold,
                args.tile_size,
            )
        })
    } else {
        None
    };

    let img_width = dynamic_image.width();
    let img_height = dynamic_image.height();

    // 5. Handle clipboard export if requested
    if args.clipboard {
        output::copy_to_clipboard(&dynamic_image)?;
        if !args.quiet && !args.json {
            if is_stdout {
                eprintln!("Screenshot successfully copied to clipboard.");
            } else {
                println!("Screenshot successfully copied to clipboard.");
            }
        }
    }

    // 6. Output handling:
    let mut saved_path_buf = None;
    let mut file_size_bytes = None;

    if is_stdout {
        output::write_to_stdout_with_options(
            &dynamic_image,
            format,
            args.quality,
            args.png_compression,
        )?;
    } else if destination != OutputDestination::Auto || (!args.clipboard && !args.base64) {
        let saved_path = output::save_image_with_options(
            &dynamic_image,
            &destination,
            format,
            args.quality,
            args.png_compression,
        )?;

        if let Ok(meta) = fs::metadata(&saved_path) {
            file_size_bytes = Some(meta.len());
        }

        if !args.quiet && !args.json {
            println!("Screenshot successfully saved to: {}", saved_path.display());
            if let Some(ref diff) = diff_result {
                println!(
                    "Diff Analysis: changed={}, changedPixels={} ({:.2}%), bbox={:?}",
                    diff.changed, diff.changed_pixels, diff.changed_percent, diff.bbox
                );
            }
            if let Some(ref t_diff) = tile_diff_result {
                println!(
                    "Spatial Tile Diff: {} changed tiles ({:.2}% area, tile size: {}px)",
                    t_diff.changed_tiles_count, t_diff.changed_percent, t_diff.tile_size
                );
            }
            if let Some(ref elems) = detected_elements {
                println!(
                    "Set-of-Mark (SoM): detected {} interactive UI elements",
                    elems.len()
                );
            }
            if let Some(ref matches) = template_matches {
                if !matches.is_empty() {
                    println!("Template Matches: found {} occurrences", matches.len());
                    for (idx, m) in matches.iter().enumerate() {
                        let scx = m
                            .screen_center_x
                            .map(|v| v.to_string())
                            .unwrap_or_else(|| "N/A".to_string());
                        let scy = m
                            .screen_center_y
                            .map(|v| v.to_string())
                            .unwrap_or_else(|| "N/A".to_string());
                        println!(
                            "  [{}] ({}, {}) {}x{} (conf: {:.1}%) -> Screen Click: ({}, {})",
                            idx + 1,
                            m.x,
                            m.y,
                            m.width,
                            m.height,
                            m.confidence * 100.0,
                            scx,
                            scy
                        );
                    }
                } else {
                    println!(
                        "Template Matches: no match found above threshold {:.2}",
                        args.template_threshold
                    );
                }
            }
            if let Some(ref ver) = action_verification_result {
                println!(
                    "Action Verification: verified={} ({} pixels changed in ROI, {:.2}%), bbox={:?}",
                    ver.verified, ver.changed_pixels, ver.change_percent, ver.bbox
                );
            }
        }

        if args.open {
            output::open_file_in_viewer(&saved_path)?;
        }

        saved_path_buf = Some(saved_path);
    }

    // 7. Handle JSON output mode
    if args.json {
        let (image_base64, mime_type) = if args.base64 {
            let (b64, mime, encoded_len) = output::encode_image_base64_with_options(
                &dynamic_image,
                format,
                args.quality,
                args.png_compression,
            )?;
            if file_size_bytes.is_none() {
                file_size_bytes = Some(encoded_len);
            }
            (Some(b64), Some(mime.to_string()))
        } else {
            (None, None)
        };

        let result_payload = CaptureResultJson {
            status: "success".to_string(),
            path: saved_path_buf.map(|p| p.display().to_string()),
            width: img_width,
            height: img_height,
            format,
            clipboard: args.clipboard,
            size_bytes: file_size_bytes,
            diff: diff_result,
            cursor: cursor_info,
            elements: detected_elements,
            action_verification: action_verification_result,
            clicks: if clicks.is_empty() {
                None
            } else {
                Some(clicks)
            },
            drags: if drags.is_empty() { None } else { Some(drags) },
            coordinates: coordinates_info,
            matches: template_matches,
            tiles: tile_diff_result.map(|t| t.tiles),
            image_base64,
            mime_type,
            capture_method,
            warnings: if capture_warnings.is_empty() {
                None
            } else {
                Some(capture_warnings)
            },
        };
        print_json_success(result_payload)?;
    }

    Ok(())
}

fn run_recording(
    args: &Cli,
    record_secs: f32,
    destination: OutputDestination,
) -> Result<(), ApiError> {
    // Verify destination format: only GIF or WebP file or directory destination is supported
    if let OutputDestination::File(ref path) = destination {
        let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
        if !ext.eq_ignore_ascii_case("gif") && !ext.eq_ignore_ascii_case("webp") {
            return Err(ApiError::new(
                ErrorCode::BadArgs,
                format!(
                    "Unsupported output format for screen recording: '{}'. Recording to a single file supports animated WebP (.webp) or animated GIF (.gif), or specify an output directory (--output-dir) to save an image sequence.",
                    path.display()
                ),
            )
            .with_stage("argument_validation")
            .with_suggestion("Change file extension to .webp or .gif (e.g. -o recording.webp) or use --output-dir ./frames."));
        }
    }

    if let Some(delay_ms) = args.delay {
        if delay_ms > 0 {
            if !args.quiet && !args.json {
                println!("Waiting {} ms before recording...", delay_ms);
            }
            sleep(Duration::from_millis(delay_ms));
        }
    }

    let fps = args.fps.clamp(1, 30);
    let interval = Duration::from_secs_f32(1.0 / fps as f32);
    let total_duration = Duration::from_secs_f32(record_secs.max(0.1));
    let start_time = Instant::now();

    if !args.quiet && !args.json {
        println!(
            "Recording screen for {:.1}s at {} FPS (sampling every {} ms)...",
            record_secs,
            fps,
            interval.as_millis()
        );
    }

    enum RecordTarget {
        Directory(PathBuf),
        Animation {
            path: PathBuf,
            stream: output::RecordingStreamEncoder<std::io::BufWriter<std::fs::File>>,
            is_webp: bool,
        },
    }

    let mut record_target = match destination {
        OutputDestination::Directory(ref dir) => {
            if !dir.exists() {
                fs::create_dir_all(dir).map_err(|e| {
                    ApiError::new(
                        ErrorCode::SaveFailed,
                        format!("Failed to create output directory: {e}"),
                    )
                })?;
            }
            RecordTarget::Directory(dir.clone())
        }
        OutputDestination::File(p) => {
            let is_webp = p
                .extension()
                .and_then(|ext| ext.to_str())
                .map(|ext| ext.eq_ignore_ascii_case("webp"))
                .unwrap_or(args.format == Some(ImageFormat::Webp));
            let stream =
                output::RecordingStreamEncoder::create_file(&p, fps, is_webp).map_err(|e| {
                    ApiError::new(
                        ErrorCode::SaveFailed,
                        format!("Failed to initialize streaming recording encoder: {e}"),
                    )
                })?;
            RecordTarget::Animation {
                path: p,
                stream,
                is_webp,
            }
        }
        _ => {
            let format = if args.format == Some(ImageFormat::Webp) {
                ImageFormat::Webp
            } else {
                ImageFormat::Gif
            };
            let path = PathBuf::from(output::generate_default_filename(format));
            let is_webp = format == ImageFormat::Webp;
            let stream =
                output::RecordingStreamEncoder::create_file(&path, fps, is_webp).map_err(|e| {
                    ApiError::new(
                        ErrorCode::SaveFailed,
                        format!("Failed to initialize streaming recording encoder: {e}"),
                    )
                })?;
            RecordTarget::Animation {
                path,
                stream,
                is_webp,
            }
        }
    };

    let frame_options = pipeline::RecordingFrameOptions {
        cursor: args.cursor,
        highlight_cursor: args.highlight_cursor,
        manual_masks: args.mask.clone(),
        mask_windows: args.mask_window.clone(),
        exclude_windows: args.exclude_window.clone(),
        allow_missing_mask: args.allow_missing_mask,
        coords_mode: args.coords,
        scale: args.scale,
        max_dimension: args.max_dimension,
        grid: args.grid,
        timestamp: args.timestamp,
        tag: args.tag.clone(),
        som: args.som,
        som_threshold: args.som_threshold,
        som_max_elements: args.som_max_elements,
    };

    let mut frame_count = 0u32;
    let mut stream_dims = (0u32, 0u32);

    while start_time.elapsed() < total_duration {
        let frame_start = Instant::now();
        let raw = capture_target_with_cache(args, true)?;

        let mut rgba = raw.image.into_rgba8();
        let frame_img = pipeline::process_recording_frame(
            &mut rgba,
            raw.scale_factor,
            raw.crop_offset,
            Some(raw.origin),
            &frame_options,
        )?;
        let rgba = frame_img.into_rgba8();

        stream_dims = (rgba.width(), rgba.height());
        frame_count += 1;

        match record_target {
            RecordTarget::Animation { ref mut stream, .. } => {
                stream.encode_frame(&rgba).map_err(|e| {
                    ApiError::new(
                        ErrorCode::SaveFailed,
                        format!("Failed to encode streaming recording frame #{frame_count}: {e}"),
                    )
                })?;
            }
            RecordTarget::Directory(ref dir) => {
                let filename = format!("frame_{:04}.png", frame_count);
                let frame_path = dir.join(filename);
                output::save_image_with_options(
                    &DynamicImage::ImageRgba8(rgba),
                    &OutputDestination::File(frame_path),
                    ImageFormat::Png,
                    None,
                    args.png_compression,
                )?;
            }
        }

        let elapsed = frame_start.elapsed();
        if elapsed < interval {
            sleep(interval - elapsed);
        }
    }

    if frame_count == 0 {
        return Err(ApiError::new(
            ErrorCode::CaptureFailed,
            "No frames captured during recording.",
        ));
    }

    let (saved_path_buf, file_size_bytes) = match record_target {
        RecordTarget::Animation {
            path,
            mut stream,
            is_webp,
        } => {
            stream.finish().map_err(|e| {
                ApiError::new(
                    ErrorCode::SaveFailed,
                    format!("Failed to finalize recording stream: {e}"),
                )
            })?;
            let size = fs::metadata(&path).ok().map(|m| m.len());
            if !args.quiet && !args.json {
                let label = if is_webp {
                    "animated WebP"
                } else {
                    "animated GIF"
                };
                println!("Recording saved as {label}: {}", path.display());
            }
            (path, size)
        }
        RecordTarget::Directory(dir) => {
            if !args.quiet && !args.json {
                println!(
                    "Recorded {} frames saved to directory: {}",
                    frame_count,
                    dir.display()
                );
            }
            (dir, None)
        }
    };

    if args.json {
        let rec_json = RecordResultJson {
            status: "success".to_string(),
            path: saved_path_buf.display().to_string(),
            frame_count,
            duration_secs: start_time.elapsed().as_secs_f32(),
            fps,
            width: stream_dims.0,
            height: stream_dims.1,
            size_bytes: file_size_bytes,
        };
        print_json_success(rec_json)?;
    }

    Ok(())
}

fn print_json_success<T: serde::Serialize>(data: T) -> Result<(), ApiError> {
    let response = ApiResponse::success(data);
    let json_str = serde_json::to_string_pretty(&response).map_err(|e| {
        ApiError::new(
            ErrorCode::EncodeFailed,
            format!("JSON serialization failed: {e}"),
        )
    })?;
    println!("{}", json_str);
    Ok(())
}

fn apply_config_to_cli(args: &mut Cli, cfg: &config::RgcConfig) {
    let policy = config::PrivacyPolicy::from_config_and_request(
        &cfg.privacy,
        &args.mask_window,
        &args.exclude_window,
        &args.mask,
        if args.allow_missing_mask {
            Some(true)
        } else {
            None
        },
    );
    args.mask_window = policy.mask_windows;
    args.exclude_window = policy.exclude_windows;
    args.mask = policy.mask_regions;
    args.allow_missing_mask = policy.allow_missing_mask;

    if !args.accessibility {
        if let Some(a) = cfg.defaults.accessibility {
            args.accessibility = a;
        }
    }

    if !args.som {
        if let Some(s) = cfg.defaults.som {
            args.som = s;
        }
    }

    if args.scale.is_none() {
        args.scale = cfg.defaults.scale;
    }

    if args.max_dimension.is_none() {
        args.max_dimension = cfg.security.max_dimension;
    }

    if !args.cursor {
        if let Some(c) = cfg.defaults.cursor {
            args.cursor = c;
        }
    }

    if !cfg.security.allowed_output_dirs.is_empty()
        && std::env::var("RGC_ALLOWED_OUTPUT_DIRS").is_err()
    {
        std::env::set_var(
            "RGC_ALLOWED_OUTPUT_DIRS",
            cfg.security.allowed_output_dirs.join(","),
        );
    }
}

/// Structured JSON representation of a visual change event in watch mode.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchEventJson {
    pub event: &'static str,
    pub index: u32,
    pub changed_pixels: u64,
    pub changed_percent: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bbox: Option<transform::DiffBBox>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub timestamp: String,
}

fn capture_and_sanitize_target(args: &Cli) -> Result<image::DynamicImage, ApiError> {
    let captured = capture_target_with_cache(args, true)?;

    let pipeline_options = pipeline::PipelineOptions {
        cursor: args.cursor,
        highlight_cursor: args.highlight_cursor,
        manual_masks: args.mask.clone(),
        mask_windows: args.mask_window.clone(),
        exclude_windows: args.exclude_window.clone(),
        allow_missing_mask: args.allow_missing_mask,
        coords_mode: args.coords,
        scale: args.scale,
        max_dimension: args.max_dimension,
        around_cursor: args.around_cursor,
        target_window_id: captured.window_id,
        ..Default::default()
    };
    let res = pipeline::execute_image_pipeline(
        captured.image,
        captured.scale_factor,
        captured.crop_offset,
        Some(captured.origin),
        &pipeline_options,
    )?;
    Ok(res.image)
}

fn run_watch_mode(
    args: &Cli,
    interval_ms: u64,
    destination: OutputDestination,
) -> Result<(), ApiError> {
    let interval = Duration::from_millis(interval_ms.max(20));
    let start_time = Instant::now();
    let timeout = args
        .watch_timeout
        .map(|s| Duration::from_secs_f32(s.max(0.1)));

    if !args.quiet && !args.json {
        println!(
            "Starting watch mode (interval: {} ms, threshold: {}, min_change: {:.2}%)...",
            interval_ms, args.watch_threshold, args.watch_min_percent
        );
    }

    let mut baseline = capture_and_sanitize_target(args)?;
    let mut event_count = 0u32;
    let format = output::validate_and_infer_format(&destination, args.format)?;

    loop {
        if let Some(t) = timeout {
            if start_time.elapsed() >= t {
                if !args.quiet && !args.json {
                    println!("Watch mode timed out after {:?}", t);
                }
                break;
            }
        }

        sleep(interval);

        let current = capture_and_sanitize_target(args)?;
        let diff = output::calculate_image_diff(&current, &baseline, args.watch_threshold);

        if diff.changed && diff.changed_percent >= args.watch_min_percent {
            event_count += 1;
            let now_str = chrono::Local::now()
                .format("%Y-%m-%d %H:%M:%S%.3f")
                .to_string();

            let saved_path_str = match &destination {
                OutputDestination::Directory(dir) => {
                    let filename = format!(
                        "change_{:04}_{}.{}",
                        event_count,
                        chrono::Local::now().format("%H%M%S"),
                        format.extension()
                    );
                    let out_path = dir.join(filename);
                    let dest = OutputDestination::File(out_path.clone());
                    output::save_image_with_options(
                        &current,
                        &dest,
                        format,
                        args.quality,
                        args.png_compression,
                    )?;
                    Some(out_path.display().to_string())
                }
                OutputDestination::File(p) => {
                    output::save_image_with_options(
                        &current,
                        &destination,
                        format,
                        args.quality,
                        args.png_compression,
                    )?;
                    Some(p.display().to_string())
                }
                _ => None,
            };

            if args.json {
                let event_json = WatchEventJson {
                    event: "change",
                    index: event_count,
                    changed_pixels: diff.changed_pixels,
                    changed_percent: diff.changed_percent,
                    bbox: diff.bbox,
                    path: saved_path_str,
                    timestamp: now_str,
                };
                if let Ok(json_line) = serde_json::to_string(&event_json) {
                    println!("{}", json_line);
                }
            } else if !args.quiet {
                println!(
                    "[{}] Change #{} detected: {:.2}% pixels changed, bbox: {:?}",
                    now_str, event_count, diff.changed_percent, diff.bbox
                );
            }

            baseline = current;

            if let Some(limit) = args.watch_count {
                if event_count >= limit {
                    if !args.quiet && !args.json {
                        println!(
                            "Reached target change count ({}), exiting watch mode.",
                            limit
                        );
                    }
                    break;
                }
            }
        }
    }

    Ok(())
}
