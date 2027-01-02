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
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread::sleep;
use std::time::{Duration, Instant};

const MAX_RECORDING_FRAMES: u32 = 900;
const MAX_RECORDING_BYTES: u64 = 100 * 1024 * 1024;

/// Safely open and decode an image from disk with decompression-bomb protection limits.
fn open_bounded_image(path: &Path) -> Result<DynamicImage, String> {
    mcp::validation::load_bounded_image_file(path)
}

fn has_privacy_rules(args: &Cli) -> bool {
    !args.mask.is_empty() || !args.mask_window.is_empty() || !args.exclude_window.is_empty()
}

/// Sanitize a captured frame with configured privacy masks/excludes before wait-loop diffing,
/// template matching, or click verification so masked regions cannot leak via side channels.
fn sanitize_captured_for_wait(
    args: &Cli,
    mut captured: capture::UnifiedCaptured,
) -> Result<capture::UnifiedCaptured, ApiError> {
    if !has_privacy_rules(args) {
        return Ok(captured);
    }

    let policy = config::PrivacyPolicy {
        mask_windows: args.mask_window.clone(),
        exclude_windows: args.exclude_window.clone(),
        mask_regions: args.mask.clone(),
        allow_missing_mask: args.allow_missing_mask,
    };
    let (sanitized_image, redactions) = pipeline::sanitize_raw_frame_with_redactions(
        captured.image,
        captured.scale_factor,
        captured.crop_offset,
        Some(captured.origin),
        args.coords,
        &policy,
    )?;
    captured.image = sanitized_image;
    captured.pre_applied_redactions = Some(redactions);
    Ok(captured)
}

fn capture_target_for_wait(args: &Cli) -> Result<capture::UnifiedCaptured, ApiError> {
    let captured = capture_target(args)?;
    sanitize_captured_for_wait(args, captured)
}

use output::BoundedFileWriter;

struct TempFileCleanup(Option<PathBuf>);

impl TempFileCleanup {
    fn new() -> Self {
        Self(None)
    }

    fn arm(&mut self, path: PathBuf) {
        self.0 = Some(path);
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for TempFileCleanup {
    fn drop(&mut self) {
        if let Some(ref path) = self.0 {
            let _ = fs::remove_file(path);
        }
    }
}

fn create_recording_temp_file(dest_path: &Path) -> Result<(PathBuf, fs::File), ApiError> {
    let parent = match dest_path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    if !parent.exists() {
        fs::create_dir_all(parent).map_err(|e| {
            ApiError::new(
                ErrorCode::SaveFailed,
                format!(
                    "Failed to create output directory '{}': {e}",
                    parent.display()
                ),
            )
        })?;
    }

    output::create_unique_temp_file_io(parent, ".tmp_rgc_rec", ".tmp").map_err(|e| {
        ApiError::new(
            ErrorCode::SaveFailed,
            format!(
                "Failed to create temporary recording file in '{}': {e}",
                parent.display()
            ),
        )
    })
}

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
        restore: args.restore,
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
    // Load configuration file if present and always lock ACTIVE_CONFIG once at boot
    let cfg = if let Some(ref config_path) = args.config {
        config::RgcConfig::load_explicit(config_path).map_err(|e| {
            ApiError::new(ErrorCode::BadArgs, e)
                .with_stage("config_load")
                .with_suggestion(
                    "Verify that the path passed to --config exists and contains valid TOML.",
                )
        })?
    } else {
        config::RgcConfig::load_checked(None)
            .map_err(|e| {
                ApiError::new(ErrorCode::BadArgs, e)
                    .with_stage("config_load")
                    .with_suggestion(
                        "Fix the invalid TOML syntax or privacy rules in your rgc.toml configuration file.",
                    )
            })?
            .unwrap_or_default()
    };
    config::set_active_config(cfg.clone());
    apply_config_to_cli(&mut args, &cfg);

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
            if let Some(ref class_name) = w.class_name {
                println!("    Class:        {class_name}");
            }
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

    // R-01: Prohibit combining --json with -o - (stdout) for binary image captures
    // (watch mode with --json streams NDJSON event lines, handled below).
    if is_stdout && args.json && args.watch.is_none() {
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
    let (raw_captured, action_verification, wait_satisfied) = if let Some(ref verify_str) =
        args.verify_click
    {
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

        let baseline = capture_target_for_wait(&args)?;
        sleep(Duration::from_millis(args.verify_timeout));
        let follow_up = capture_target_for_wait(&args)?;

        let verification = action::verify_action_change(
            &baseline.image,
            &follow_up.image,
            click_marker.x,
            click_marker.y,
            args.verify_radius,
            args.verify_threshold,
        );

        (follow_up, Some((click_marker, verification)), None)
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
                restore: args.restore,
            },
            timeout,
            interval,
        )
        .map_err(ApiError::from)?;

        (captured, None, Some(true))
    } else if let Some(ref tpl_path) = args.wait_template {
        let timeout = Duration::from_millis(args.wait_timeout);
        let interval = Duration::from_millis(args.wait_interval.max(10));
        let tpl_img = open_bounded_image(tpl_path).map_err(|e| {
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

        // capture_target_for_wait already crops the frame to `args.region`; pass `None` for
        // template ROI so non-zero region origins are not double-cropped out of bounds.
        let (mut captured, matches) = template::wait_for_template_matches(
            || capture_target_for_wait(&args),
            &tpl_img,
            args.template_threshold,
            args.template_max_matches,
            None,
            timeout,
            interval,
        )?;

        let matched = !matches.is_empty();
        if !matched {
            debug!(
                "No template matches found before timeout ({:?}), proceeding with latest frame",
                timeout
            );
            captured.warnings.push(format!(
                "wait_template timed out after {} ms before finding a match; returning latest frame",
                args.wait_timeout
            ));
        }

        (captured, None, Some(matched))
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

        let (mut captured, stabilized) = capture::wait_for_visual_stability(
            || capture_target_for_wait(&args),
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
            captured.warnings.push(format!(
                "wait_stable timed out after {} ms before screen stabilized; returning latest frame",
                args.wait_timeout
            ));
        }

        (captured, None, Some(stabilized))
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

        let (mut captured, detected_change) = capture::wait_for_visual_change(
            || capture_target_for_wait(&args),
            args.diff_threshold,
            timeout,
            interval,
        )?;

        if !detected_change {
            debug!(
                "No visual change detected before timeout ({:?}), proceeding with latest frame",
                timeout
            );
            captured.warnings.push(format!(
                "wait_change timed out after {} ms before visual change was detected; returning latest frame",
                args.wait_timeout
            ));
        }

        (captured, None, Some(detected_change))
    } else {
        (capture_target(&args)?, None, None)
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
        let ref_image = open_bounded_image(diff_path).map_err(|e| {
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
        let tpl_img = open_bounded_image(tpl_path).map_err(|e| {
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

    let diff_ref_arc = diff_ref.map(std::sync::Arc::new);

    let pipeline_options = pipeline::PipelineOptions {
        cursor: args.cursor,
        highlight_cursor: args.highlight_cursor,
        manual_masks: args.mask.clone(),
        mask_windows: args.mask_window.clone(),
        exclude_windows: args.exclude_window.clone(),
        allow_missing_mask: args.allow_missing_mask,
        pre_applied_redactions: raw_captured.pre_applied_redactions,
        coords_mode: args.coords,
        scale: args.scale,
        max_dimension: args.max_dimension,
        diff_ref: None,
        diff_ref_arc,
        retain_pre_diff_image: args.tile_diff,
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
    let pre_diff_image = pipeline_result.pre_diff_image;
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
        pipeline_options.diff_ref_arc.as_deref().map(|ref_image| {
            let tile_source = pre_diff_image.as_ref().unwrap_or(&dynamic_image);
            crate::transform::calculate_tile_diff(
                tile_source,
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
            wait_satisfied,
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
            dest_path: PathBuf,
            temp_path: PathBuf,
            stream: Box<output::RecordingStreamEncoder<BoundedFileWriter>>,
            is_webp: bool,
        },
    }

    // Declared BEFORE `record_target` so on any error path `record_target` (owning the encoder and
    // file handle) is dropped first, closing the OS handle before `temp_guard` deletes the temp file.
    let mut temp_guard = TempFileCleanup::new();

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
        OutputDestination::File(dest_path) => {
            mcp::validation::enforce_allowed_output_path(&dest_path).map_err(|msg| {
                ApiError::new(ErrorCode::BadArgs, msg).with_stage("recording_path")
            })?;
            let is_webp = dest_path
                .extension()
                .and_then(|ext| ext.to_str())
                .map(|ext| ext.eq_ignore_ascii_case("webp"))
                .unwrap_or(args.format == Some(ImageFormat::Webp));
            let (temp_path, file) = create_recording_temp_file(&dest_path)?;
            temp_guard.arm(temp_path.clone());
            let writer = BoundedFileWriter::new(file, MAX_RECORDING_BYTES);
            let err_handle = writer.error_handle();
            let stream = if is_webp {
                output::RecordingStreamEncoder::Webp(
                    output::WebpStreamEncoder::new(writer, fps).map_err(|e| {
                        ApiError::new(
                            ErrorCode::SaveFailed,
                            format!("Failed to initialize streaming WebP encoder: {e}"),
                        )
                    })?,
                )
            } else {
                output::RecordingStreamEncoder::Gif(
                    output::GifStreamEncoder::new_with_error_handle(writer, fps, Some(err_handle))
                        .map_err(|e| {
                            ApiError::new(
                                ErrorCode::SaveFailed,
                                format!("Failed to initialize streaming GIF encoder: {e}"),
                            )
                        })?,
                )
            };
            RecordTarget::Animation {
                dest_path,
                temp_path,
                stream: Box::new(stream),
                is_webp,
            }
        }
        _ => {
            let format = if args.format == Some(ImageFormat::Webp) {
                ImageFormat::Webp
            } else {
                ImageFormat::Gif
            };
            let dest_path = PathBuf::from(output::generate_default_filename(format));
            mcp::validation::enforce_allowed_output_path(&dest_path).map_err(|msg| {
                ApiError::new(ErrorCode::BadArgs, msg).with_stage("recording_path")
            })?;
            let is_webp = format == ImageFormat::Webp;
            let (temp_path, file) = create_recording_temp_file(&dest_path)?;
            temp_guard.arm(temp_path.clone());
            let writer = BoundedFileWriter::new(file, MAX_RECORDING_BYTES);
            let err_handle = writer.error_handle();
            let stream = if is_webp {
                output::RecordingStreamEncoder::Webp(
                    output::WebpStreamEncoder::new(writer, fps).map_err(|e| {
                        ApiError::new(
                            ErrorCode::SaveFailed,
                            format!("Failed to initialize streaming WebP encoder: {e}"),
                        )
                    })?,
                )
            } else {
                output::RecordingStreamEncoder::Gif(
                    output::GifStreamEncoder::new_with_error_handle(writer, fps, Some(err_handle))
                        .map_err(|e| {
                            ApiError::new(
                                ErrorCode::SaveFailed,
                                format!("Failed to initialize streaming GIF encoder: {e}"),
                            )
                        })?,
                )
            };
            RecordTarget::Animation {
                dest_path,
                temp_path,
                stream: Box::new(stream),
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
    let mut total_dir_bytes = 0u64;
    let mut stream_dims = (0u32, 0u32);

    while start_time.elapsed() < total_duration && frame_count < MAX_RECORDING_FRAMES {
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
                stream.encode_frame_owned(rgba).map_err(|e| {
                    ApiError::new(
                        ErrorCode::SaveFailed,
                        format!("Failed to encode streaming recording frame #{frame_count}: {e}"),
                    )
                })?;
            }
            RecordTarget::Directory(ref dir) => {
                let filename = format!("frame_{:04}.png", frame_count);
                let frame_path = dir.join(filename);
                let saved_frame = output::save_image_with_options(
                    &DynamicImage::ImageRgba8(rgba),
                    &OutputDestination::File(frame_path),
                    ImageFormat::Png,
                    None,
                    args.png_compression,
                )?;
                if let Ok(meta) = fs::metadata(&saved_frame) {
                    total_dir_bytes = total_dir_bytes.saturating_add(meta.len());
                    if total_dir_bytes > MAX_RECORDING_BYTES {
                        return Err(ApiError::new(
                            ErrorCode::SaveFailed,
                            format!(
                                "Recorded frame sequence exceeded maximum allowed size ({} MB)",
                                MAX_RECORDING_BYTES / (1024 * 1024)
                            ),
                        ));
                    }
                }
            }
        }

        if frame_count >= MAX_RECORDING_FRAMES {
            log::warn!(
                "Recording reached maximum frame limit ({}); stopping capture.",
                MAX_RECORDING_FRAMES
            );
            break;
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
            dest_path,
            temp_path,
            mut stream,
            is_webp,
        } => {
            stream.finish().map_err(|e| {
                ApiError::new(
                    ErrorCode::SaveFailed,
                    format!("Failed to finalize recording stream: {e}"),
                )
            })?;
            // Explicitly drop encoder & underlying file handle BEFORE reading metadata or renaming
            // so GIF trailers are flushed and Windows does not reject rename/remove on open handles.
            drop(stream);

            let size = fs::metadata(&temp_path)
                .map_err(|e| {
                    ApiError::new(
                        ErrorCode::SaveFailed,
                        format!(
                            "Failed to read finalized recording metadata '{}': {e}",
                            temp_path.display()
                        ),
                    )
                })?
                .len();

            if size > MAX_RECORDING_BYTES {
                return Err(ApiError::new(
                    ErrorCode::SaveFailed,
                    format!(
                        "Recorded animation size ({} MB) exceeds maximum allowed limit ({} MB). Reduce duration or FPS.",
                        size / (1024 * 1024),
                        MAX_RECORDING_BYTES / (1024 * 1024)
                    ),
                ));
            }

            output::commit_temp_file_with_policy(&temp_path, &dest_path, true).map_err(
                |commit_err| {
                    ApiError::new(
                        ErrorCode::SaveFailed,
                        format!(
                            "Failed to commit recorded animation to '{}': {commit_err}",
                            dest_path.display()
                        ),
                    )
                },
            )?;
            temp_guard.disarm();

            if !args.quiet && !args.json {
                let label = if is_webp {
                    "animated WebP"
                } else {
                    "animated GIF"
                };
                println!("Recording saved as {label}: {}", dest_path.display());
            }
            (dest_path, Some(size))
        }
        RecordTarget::Directory(dir) => {
            if !args.quiet && !args.json {
                println!(
                    "Recorded {} frames saved to directory: {}",
                    frame_count,
                    dir.display()
                );
            }
            (dir, Some(total_dir_bytes))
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

    if args.scale.is_none() && args.max_dimension.is_none() {
        args.scale = cfg
            .defaults
            .scale
            .filter(|s| s.is_finite() && *s > 0.0 && *s <= 1.0);
    }

    if args.format.is_none() {
        if let Some(ref fmt) = cfg.defaults.format {
            args.format = match fmt.trim().to_ascii_lowercase().as_str() {
                "png" => Some(ImageFormat::Png),
                "jpg" | "jpeg" => Some(ImageFormat::Jpeg),
                "webp" => Some(ImageFormat::Webp),
                "gif" => Some(ImageFormat::Gif),
                _ => None,
            };
        }
    }

    if args.quality.is_none() {
        args.quality = cfg.defaults.quality.filter(|q| (1..=100).contains(q));
    }

    if let Some(limit) = cfg.security.max_dimension.filter(|&d| d > 0) {
        args.max_dimension = Some(args.max_dimension.map_or(limit, |req| req.min(limit)));
    }

    if !args.cursor {
        if let Some(c) = cfg.defaults.cursor {
            args.cursor = c;
        }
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
        pre_applied_redactions: captured.pre_applied_redactions,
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
        let sleep_dur = if let Some(t) = timeout {
            let remaining = t.saturating_sub(start_time.elapsed());
            if remaining.is_zero() {
                if !args.quiet && !args.json {
                    println!("Watch mode timed out after {:?}", t);
                }
                break;
            }
            interval.min(remaining)
        } else {
            interval
        };

        sleep(sleep_dur);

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
                    let mut out = std::io::stdout().lock();
                    if let Err(e) = writeln!(out, "{json_line}").and_then(|()| out.flush()) {
                        if e.kind() == std::io::ErrorKind::BrokenPipe {
                            break;
                        }
                        return Err(ApiError::new(
                            ErrorCode::IoError,
                            format!("Failed writing watch JSON event: {e}"),
                        ));
                    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Seek;

    #[test]
    fn test_apply_config_to_cli_enforces_security_max_dimension_cap() {
        let mut cfg = config::RgcConfig::default();
        cfg.security.max_dimension = Some(1024);

        // Request exceeding limit gets clamped down to limit
        let mut args_high = Cli::try_parse_from(["rgc-cli", "--max-dimension", "4096"]).unwrap();
        apply_config_to_cli(&mut args_high, &cfg);
        assert_eq!(args_high.max_dimension, Some(1024));

        // Request below limit keeps the stricter requested value
        let mut args_low = Cli::try_parse_from(["rgc-cli", "--max-dimension", "512"]).unwrap();
        apply_config_to_cli(&mut args_low, &cfg);
        assert_eq!(args_low.max_dimension, Some(512));

        // Unspecified request inherits security limit
        let mut args_none = Cli::try_parse_from(["rgc-cli"]).unwrap();
        apply_config_to_cli(&mut args_none, &cfg);
        assert_eq!(args_none.max_dimension, Some(1024));
    }

    #[test]
    fn test_bounded_file_writer_and_temp_cleanup_guard() {
        let dir = std::env::temp_dir();
        let dest = dir.join(format!("rgc_test_rec_{}.gif", std::process::id()));

        let (temp_path, file) = create_recording_temp_file(&dest).unwrap();
        assert!(temp_path.exists());

        {
            let mut guard = TempFileCleanup::new();
            guard.arm(temp_path.clone());
            let mut writer = BoundedFileWriter::new(file, 16);
            writer.write_all(&[1u8; 10]).unwrap();
            assert!(writer.write_all(&[2u8; 10]).is_err());
            // Seeking back allows overwriting within bounds
            writer.seek(std::io::SeekFrom::Start(4)).unwrap();
            writer.write_all(&[3u8; 4]).unwrap();
            writer.flush().unwrap();
            // `writer` drops before `guard`, so Windows file handle is closed prior to deletion
        }

        assert!(
            !temp_path.exists(),
            "TempFileCleanup must delete temp file on drop when not disarmed"
        );
    }

    #[test]
    fn test_sanitize_captured_for_wait_redacts_masked_region() {
        let args = Cli::try_parse_from(["rgc-cli", "--mask", "0,0,20,20:blackout"]).unwrap();
        let mut rgba = image::RgbaImage::new(40, 40);
        for p in rgba.pixels_mut() {
            *p = image::Rgba([255, 255, 255, 255]);
        }
        let captured = capture::UnifiedCaptured {
            image: DynamicImage::ImageRgba8(rgba),
            scale_factor: 1.0,
            crop_offset: (0, 0),
            origin: (0, 0),
            capture_method: capture::CaptureMethod::DirectMonitor,
            warnings: Vec::new(),
            window_id: None,
            pre_applied_redactions: None,
        };

        let sanitized = sanitize_captured_for_wait(&args, captured).unwrap();
        let out_rgba = sanitized.image.to_rgba8();
        assert_eq!(out_rgba.get_pixel(5, 5), &image::Rgba([0, 0, 0, 255]));
        assert_eq!(
            out_rgba.get_pixel(30, 30),
            &image::Rgba([255, 255, 255, 255])
        );
    }

    #[test]
    fn test_open_bounded_image_reads_valid_png() {
        let path = std::env::temp_dir().join(format!("rgc_bounded_img_{}.png", std::process::id()));
        let img = DynamicImage::new_rgba8(16, 12);
        img.save(&path).unwrap();

        let loaded = open_bounded_image(&path).unwrap();
        assert_eq!((loaded.width(), loaded.height()), (16, 12));
        let _ = fs::remove_file(&path);
    }
}
