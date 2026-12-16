#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use image::{DynamicImage, RgbaImage};
use serde::Deserialize;
use serde_json::Value;

const DIMENSION_TOLERANCE_PX: u32 = 2;
#[cfg(debug_assertions)]
const DEFAULT_MAX_CAPTURE_LATENCY_MS: u128 = 4000;
#[cfg(not(debug_assertions))]
const DEFAULT_MAX_CAPTURE_LATENCY_MS: u128 = 1000;
const MIN_CANDIDATE_WINDOW_DIM: u32 = 100;

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WindowEntry {
    id: u32,
    #[serde(default)]
    hwnd: Option<String>,
    #[serde(default)]
    pid: u32,
    title: String,
    #[serde(default)]
    app_name: String,
    #[serde(default)]
    x: i32,
    #[serde(default)]
    y: i32,
    width: u32,
    height: u32,
    is_minimized: bool,
    #[serde(default)]
    is_maximized: bool,
    #[serde(default)]
    is_focused: bool,
    #[serde(default)]
    state: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PixelContentStats {
    total_pixels: u64,
    non_transparent_pixels: u64,
    non_black_visible_pixels: u64,
}

impl PixelContentStats {
    fn is_all_transparent(&self) -> bool {
        self.non_transparent_pixels == 0
    }

    fn is_all_black(&self) -> bool {
        self.non_black_visible_pixels == 0
    }
}

struct TempFileGuard {
    path: PathBuf,
}

impl TempFileGuard {
    fn new_png(prefix: &str) -> Self {
        let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
        let filename = format!("{prefix}_{}_{seq}.png", std::process::id());
        let path = std::env::temp_dir().join(filename);
        let _ = std::fs::remove_file(&path);
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn rgc_bin() -> &'static str {
    env!("CARGO_BIN_EXE_rgc-cli")
}

fn dimensions_within_tolerance(actual: (u32, u32), expected: (u32, u32), tolerance: u32) -> bool {
    actual.0.abs_diff(expected.0) <= tolerance && actual.1.abs_diff(expected.1) <= tolerance
}

fn analyze_rgba_pixels(rgba: &RgbaImage) -> PixelContentStats {
    let mut total_pixels: u64 = 0;
    let mut non_transparent_pixels: u64 = 0;
    let mut non_black_visible_pixels: u64 = 0;

    for pixel in rgba.pixels() {
        let [r, g, b, a] = pixel.0;
        total_pixels += 1;
        if a > 0 {
            non_transparent_pixels += 1;
            if r > 0 || g > 0 || b > 0 {
                non_black_visible_pixels += 1;
            }
        }
    }

    PixelContentStats {
        total_pixels,
        non_transparent_pixels,
        non_black_visible_pixels,
    }
}

fn analyze_image_content(img: &DynamicImage) -> PixelContentStats {
    let rgba = img.to_rgba8();
    analyze_rgba_pixels(&rgba)
}

fn is_deprioritized_system_window(w: &WindowEntry) -> bool {
    let title_lower = w.title.trim().to_lowercase();
    let app_lower = w.app_name.trim().to_lowercase();

    const IGNORED_TITLES: &[&str] = &[
        "program manager",
        "windows input experience",
        "microsoft text input application",
        "default ime",
        "msctfime ui",
        "nvidia geforce overlay",
        "amd software",
        "task switching",
    ];

    if IGNORED_TITLES.iter().any(|t| title_lower == *t) {
        return true;
    }

    app_lower.contains("textinputhost")
        || app_lower.contains("shellexperiencehost")
        || app_lower.contains("searchhost")
}

fn select_live_target_window<'a>(
    windows: &'a [WindowEntry],
    override_query: Option<&str>,
) -> Option<&'a WindowEntry> {
    if let Some(raw_query) = override_query {
        let query = raw_query.trim();
        if !query.is_empty() {
            if let Ok(target_id) = query.parse::<u32>() {
                if let Some(found) = windows.iter().find(|w| w.id == target_id) {
                    return Some(found);
                }
            }
            if let Some(hex_str) = query
                .strip_prefix("0x")
                .or_else(|| query.strip_prefix("0X"))
            {
                if let Ok(target_id) = u32::from_str_radix(hex_str, 16) {
                    if let Some(found) = windows.iter().find(|w| w.id == target_id) {
                        return Some(found);
                    }
                }
            }
            let query_lower = query.to_lowercase();
            if let Some(found) = windows.iter().find(|w| {
                !w.is_minimized
                    && (w.title.to_lowercase().contains(&query_lower)
                        || w.app_name.to_lowercase().contains(&query_lower))
            }) {
                return Some(found);
            }
        }
    }

    let eligible: Vec<&WindowEntry> = windows
        .iter()
        .filter(|w| {
            !w.is_minimized
                && w.width >= MIN_CANDIDATE_WINDOW_DIM
                && w.height >= MIN_CANDIDATE_WINDOW_DIM
                && !w.title.trim().is_empty()
        })
        .collect();

    if eligible.is_empty() {
        return None;
    }

    // Prefer normal application windows over shell/IME overlay windows, choosing the largest area.
    let preferred: Vec<&WindowEntry> = eligible
        .iter()
        .copied()
        .filter(|w| !is_deprioritized_system_window(w))
        .collect();

    let pool = if preferred.is_empty() {
        eligible
    } else {
        preferred
    };

    pool.into_iter()
        .max_by_key(|w| u64::from(w.width) * u64::from(w.height))
}

fn parse_json_stdout(stdout: &[u8], context: &str) -> Value {
    let text = String::from_utf8_lossy(stdout);
    serde_json::from_str::<Value>(text.trim())
        .unwrap_or_else(|err| panic!("{context}: failed to parse JSON stdout ({err}):\n{text}"))
}

// ============================================================================
// Headless CI smoke tests & pure unit tests (always run in `cargo test`)
// ============================================================================

#[test]
fn cli_help_and_version_succeed() {
    let help_out = Command::new(rgc_bin())
        .arg("--help")
        .output()
        .expect("failed to spawn rgc-cli --help");
    assert!(
        help_out.status.success(),
        "--help should exit 0, stderr: {}",
        String::from_utf8_lossy(&help_out.stderr)
    );
    let help_text = String::from_utf8_lossy(&help_out.stdout);
    assert!(help_text.contains("rgc-cli"));
    assert!(help_text.contains("--list-windows"));
    assert!(help_text.contains("--window"));
    assert!(help_text.contains("--hwnd"));
    assert!(help_text.contains("--pid"));
    assert!(help_text.contains("--process"));
    assert!(help_text.contains("--exact"));
    assert!(help_text.contains("--require-unique"));
    assert!(help_text.contains("--capture-timeout-ms"));
    assert!(help_text.contains("--png-compression"));
    assert!(help_text.contains("--json"));

    let version_out = Command::new(rgc_bin())
        .arg("--version")
        .output()
        .expect("failed to spawn rgc-cli --version");
    assert!(
        version_out.status.success(),
        "--version should exit 0, stderr: {}",
        String::from_utf8_lossy(&version_out.stderr)
    );
    let version_text = String::from_utf8_lossy(&version_out.stdout);
    assert!(version_text.contains("rgc-cli"));
}

#[test]
fn cli_invalid_and_conflicting_args_exit_nonzero() {
    let unknown_flag = Command::new(rgc_bin())
        .arg("--nonexistent-cli-flag-xyz")
        .output()
        .expect("failed to spawn rgc-cli with invalid flag");
    assert!(
        !unknown_flag.status.success(),
        "unknown flag must fail with non-zero exit code"
    );
    assert!(
        !unknown_flag.stderr.is_empty(),
        "unknown flag should write diagnostic error to stderr"
    );

    let conflicting = Command::new(rgc_bin())
        .args(["--window", "1234", "--monitor", "0"])
        .output()
        .expect("failed to spawn rgc-cli with conflicting flags");
    assert!(
        !conflicting.status.success(),
        "conflicting --window and --monitor must fail with non-zero exit code"
    );

    let orphan_exact = Command::new(rgc_bin())
        .arg("--exact")
        .output()
        .expect("failed to spawn rgc-cli --exact");
    assert!(
        !orphan_exact.status.success(),
        "--exact without a window selector must fail"
    );

    let bad_hwnd = Command::new(rgc_bin())
        .args(["--hwnd", "not_a_handle"])
        .output()
        .expect("failed to spawn rgc-cli --hwnd not_a_handle");
    assert!(
        !bad_hwnd.status.success(),
        "invalid --hwnd must fail"
    );
}

#[test]
fn cli_json_error_envelope_contract_bad_args() {
    // `--json -o -` is rejected deterministically during early argument validation
    // without touching OS display/window backends, making it safe in headless CI.
    let output = Command::new(rgc_bin())
        .args(["--json", "-o", "-"])
        .output()
        .expect("failed to spawn rgc-cli --json -o -");

    assert_eq!(
        output.status.code(),
        Some(1),
        "BAD_ARGS must return exit code 1, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let envelope = parse_json_stdout(&output.stdout, "rgc-cli --json -o -");
    assert_eq!(envelope.get("ok").and_then(Value::as_bool), Some(false));
    assert!(
        envelope.get("data").is_none() || envelope.get("data") == Some(&Value::Null),
        "error envelope must not carry success data: {envelope}"
    );

    let err_obj = envelope
        .get("error")
        .and_then(Value::as_object)
        .expect("error envelope must include 'error' object");
    assert_eq!(
        err_obj.get("errorCode").and_then(Value::as_str),
        Some("BAD_ARGS")
    );
    assert_eq!(err_obj.get("exitCode").and_then(Value::as_i64), Some(1));
    assert_eq!(
        err_obj.get("stage").and_then(Value::as_str),
        Some("argument_validation")
    );
    assert!(
        err_obj
            .get("message")
            .and_then(Value::as_str)
            .is_some_and(|m| !m.is_empty()),
        "error.message must be non-empty"
    );
    assert!(
        err_obj
            .get("suggestion")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty()),
        "error.suggestion must be non-empty"
    );
}

#[test]
fn cli_json_error_envelope_contract_missing_config() {
    let missing_cfg = std::env::temp_dir().join(format!(
        "rgc_cli_missing_config_{}.toml",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&missing_cfg);

    let output = Command::new(rgc_bin())
        .args(["--json", "--config"])
        .arg(&missing_cfg)
        .output()
        .expect("failed to spawn rgc-cli --json --config <missing>");

    assert_eq!(output.status.code(), Some(1));
    let envelope = parse_json_stdout(&output.stdout, "rgc-cli --json --config <missing>");
    assert_eq!(envelope.get("ok").and_then(Value::as_bool), Some(false));
    assert_eq!(
        envelope.pointer("/error/errorCode").and_then(Value::as_str),
        Some("BAD_ARGS")
    );
    assert_eq!(
        envelope.pointer("/error/stage").and_then(Value::as_str),
        Some("config_load")
    );
}

#[test]
fn pixel_validation_classifies_black_transparent_and_visible_images() {
    let all_transparent =
        DynamicImage::ImageRgba8(RgbaImage::from_pixel(8, 8, image::Rgba([120, 200, 50, 0])));
    let stats = analyze_image_content(&all_transparent);
    assert!(stats.is_all_transparent());
    assert!(stats.is_all_black());

    let all_black =
        DynamicImage::ImageRgba8(RgbaImage::from_pixel(8, 8, image::Rgba([0, 0, 0, 255])));
    let stats = analyze_image_content(&all_black);
    assert!(!stats.is_all_transparent());
    assert!(stats.is_all_black());

    let mut visible = RgbaImage::from_pixel(8, 8, image::Rgba([0, 0, 0, 255]));
    visible.put_pixel(3, 4, image::Rgba([10, 20, 30, 255]));
    let stats = analyze_image_content(&DynamicImage::ImageRgba8(visible));
    assert_eq!(stats.total_pixels, 64);
    assert_eq!(stats.non_transparent_pixels, 64);
    assert_eq!(stats.non_black_visible_pixels, 1);
    assert!(!stats.is_all_transparent());
    assert!(!stats.is_all_black());
}

#[test]
fn dimension_tolerance_helper_enforces_two_pixel_bound() {
    assert!(dimensions_within_tolerance(
        (2228, 1417),
        (2228, 1417),
        DIMENSION_TOLERANCE_PX
    ));
    assert!(dimensions_within_tolerance(
        (2226, 1419),
        (2228, 1417),
        DIMENSION_TOLERANCE_PX
    ));
    assert!(!dimensions_within_tolerance(
        (2225, 1417),
        (2228, 1417),
        DIMENSION_TOLERANCE_PX
    ));
    assert!(!dimensions_within_tolerance(
        (2169, 1370),
        (2228, 1417),
        DIMENSION_TOLERANCE_PX
    ));
}

#[test]
fn window_selection_prefers_non_minimized_app_window() {
    let windows = vec![
        WindowEntry {
            id: 1,
            hwnd: Some("0x00000001".to_string()),
            pid: 100,
            title: "Program Manager".to_string(),
            app_name: "Explorer".to_string(),
            x: 0,
            y: 0,
            width: 2560,
            height: 1440,
            is_minimized: false,
            is_maximized: false,
            is_focused: false,
            state: "normal".to_string(),
        },
        WindowEntry {
            id: 2,
            hwnd: Some("0x00000002".to_string()),
            pid: 200,
            title: "Minimized Editor".to_string(),
            app_name: "Code".to_string(),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            is_minimized: true,
            is_maximized: false,
            is_focused: false,
            state: "minimized".to_string(),
        },
        WindowEntry {
            id: 3,
            hwnd: Some("0x00000003".to_string()),
            pid: 300,
            title: "Terminal".to_string(),
            app_name: "WindowsTerminal".to_string(),
            x: 100,
            y: 100,
            width: 1408,
            height: 804,
            is_minimized: false,
            is_maximized: false,
            is_focused: true,
            state: "normal".to_string(),
        },
    ];

    let chosen = select_live_target_window(&windows, None).expect("should pick visible app window");
    assert_eq!(chosen.id, 3);

    let chosen_hex =
        select_live_target_window(&windows, Some("0x3")).expect("should match hex window ID");
    assert_eq!(chosen_hex.id, 3);
}

// ============================================================================
// Live desktop regression tests (run via `--ignored --nocapture`)
// ============================================================================

#[test]
#[ignore = "requires an active interactive desktop session; run with: cargo test --test live_window_capture -- --ignored --nocapture"]
fn live_list_windows_json_returns_valid_windows() {
    let start = Instant::now();
    let output = Command::new(rgc_bin())
        .args(["--list-windows", "--json"])
        .output()
        .expect("failed to run rgc-cli --list-windows --json");
    let elapsed_ms = start.elapsed().as_millis();

    assert!(
        output.status.success(),
        "--list-windows --json exited with {:?}\nstdout: {}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let envelope = parse_json_stdout(&output.stdout, "--list-windows --json");
    assert_eq!(envelope.get("ok").and_then(Value::as_bool), Some(true));

    let windows: Vec<WindowEntry> = serde_json::from_value(
        envelope
            .get("data")
            .cloned()
            .expect("missing 'data' array in --list-windows --json"),
    )
    .expect("failed to deserialize WindowEntry list");

    println!(
        "[live_list_windows] enumerated {} windows in {} ms",
        windows.len(),
        elapsed_ms
    );

    assert!(
        !windows.is_empty(),
        "expected at least one desktop window in interactive session"
    );

    for w in &windows {
        assert!(
            w.width > 0 && w.height > 0,
            "window {} has zero dimension",
            w.id
        );
        assert!(
            matches!(w.state.as_str(), "normal" | "minimized" | "maximized"),
            "window {} has unexpected state {:?}",
            w.id,
            w.state
        );
        assert!(
            !(w.is_minimized && w.is_maximized),
            "window {} cannot be both minimized and maximized",
            w.id
        );
        #[cfg(target_os = "windows")]
        {
            assert_eq!(
                w.hwnd.as_deref(),
                Some(format!("0x{:08X}", w.id).as_str()),
                "window {} missing formatted hex HWND",
                w.id
            );
            assert!(w.pid > 0, "window {} missing non-zero PID", w.id);
        }
    }
    let _ = windows.iter().any(|w| w.is_focused);
}

#[test]
#[ignore = "requires an active interactive desktop session; run with: cargo test --test live_window_capture -- --ignored --nocapture"]
fn live_single_window_capture_regression() {
    // 1. Enumerate desktop windows via compiled rgc-cli binary.
    let list_output = Command::new(rgc_bin())
        .args(["--list-windows", "--json"])
        .output()
        .expect("failed to run rgc-cli --list-windows --json");

    assert!(
        list_output.status.success(),
        "--list-windows --json failed with {:?}\nstderr: {}",
        list_output.status.code(),
        String::from_utf8_lossy(&list_output.stderr)
    );

    let list_envelope = parse_json_stdout(&list_output.stdout, "--list-windows --json");
    assert_eq!(list_envelope.get("ok").and_then(Value::as_bool), Some(true));

    let windows: Vec<WindowEntry> = serde_json::from_value(
        list_envelope
            .get("data")
            .cloned()
            .expect("missing 'data' in --list-windows --json"),
    )
    .expect("failed to deserialize window list");

    let override_query = std::env::var("RGC_LIVE_TEST_WINDOW").ok();
    let target = select_live_target_window(&windows, override_query.as_deref()).unwrap_or_else(
        || {
            panic!(
                "no eligible visible non-minimized window (>= {MIN_CANDIDATE_WINDOW_DIM}x{MIN_CANDIDATE_WINDOW_DIM}) found among {} listed windows",
                windows.len()
            )
        },
    );

    println!(
        "[live_window_capture] target window: id={} (0x{:X}) title={:?} app={:?} bounds=({}, {}) {}x{}",
        target.id, target.id, target.title, target.app_name, target.x, target.y, target.width, target.height
    );

    // 2. Capture selected window via CLI into a temporary PNG file.
    let temp_png = TempFileGuard::new_png("rgc_live_window_capture");
    let max_latency_ms: u128 = std::env::var("RGC_LIVE_MAX_LATENCY_MS")
        .ok()
        .and_then(|v| v.parse::<u128>().ok())
        .unwrap_or(DEFAULT_MAX_CAPTURE_LATENCY_MS);

    let capture_start = Instant::now();
    let capture_output = Command::new(rgc_bin())
        .args(["-w", &target.id.to_string(), "--json", "-o"])
        .arg(temp_png.path())
        .output()
        .expect("failed to run rgc-cli single-window capture");
    let elapsed_ms = capture_start.elapsed().as_millis();

    let stderr_text = String::from_utf8_lossy(&capture_output.stderr);

    // (a) Exit status 0 and ok=true.
    assert!(
        capture_output.status.success(),
        "capture failed with exit {:?} in {} ms\nstdout: {}\nstderr: {}",
        capture_output.status.code(),
        elapsed_ms,
        String::from_utf8_lossy(&capture_output.stdout),
        stderr_text
    );

    let envelope = parse_json_stdout(&capture_output.stdout, "single-window capture --json");
    assert_eq!(
        envelope.get("ok").and_then(Value::as_bool),
        Some(true),
        "expected ok=true in JSON response: {envelope}"
    );

    let data = envelope
        .get("data")
        .and_then(Value::as_object)
        .expect("missing 'data' object in capture response");

    assert_eq!(
        data.get("status").and_then(Value::as_str),
        Some("success"),
        "expected data.status == \"success\": {envelope}"
    );

    let meta_width = data
        .get("width")
        .and_then(Value::as_u64)
        .expect("missing numeric data.width") as u32;
    let meta_height = data
        .get("height")
        .and_then(Value::as_u64)
        .expect("missing numeric data.height") as u32;
    let meta_size = data.get("sizeBytes").and_then(Value::as_u64);
    let capture_method = data.get("captureMethod").and_then(Value::as_str);
    let warnings = data.get("warnings");

    println!(
        "[live_window_capture] captured in {} ms (threshold < {} ms) | dims={}x{} | window={}x{} | captureMethod={} | sizeBytes={:?}",
        elapsed_ms,
        max_latency_ms,
        meta_width,
        meta_height,
        target.width,
        target.height,
        capture_method.unwrap_or("<not reported>"),
        meta_size
    );
    if let Some(w) = warnings {
        println!("[live_window_capture] warnings: {w}");
    }
    if !stderr_text.trim().is_empty() {
        println!("[live_window_capture] stderr: {}", stderr_text.trim());
    }

    // (b) Latency threshold assertion.
    assert!(
        elapsed_ms < max_latency_ms,
        "single-window capture took {} ms, exceeding {} ms threshold (possible WGC timeout or fallback regression)",
        elapsed_ms,
        max_latency_ms
    );

    // (c) Output PNG exists, decodes cleanly, matches metadata and window physical dimensions,
    // and is neither all-black nor all-transparent.
    assert!(
        temp_png.path().exists(),
        "expected output PNG file at {}",
        temp_png.path().display()
    );
    let actual_file_size = std::fs::metadata(temp_png.path())
        .expect("failed to stat output PNG")
        .len();
    assert!(actual_file_size > 0, "output PNG file is empty");
    if let Some(reported_size) = meta_size {
        assert_eq!(
            actual_file_size, reported_size,
            "file size on disk must match JSON sizeBytes"
        );
    }

    let decoded = image::open(temp_png.path()).unwrap_or_else(|e| {
        panic!(
            "failed to decode output PNG {}: {e}",
            temp_png.path().display()
        )
    });
    let (img_w, img_h) = (decoded.width(), decoded.height());

    assert_eq!(
        (img_w, img_h),
        (meta_width, meta_height),
        "decoded PNG dimensions must match JSON metadata width/height"
    );

    #[cfg(target_os = "windows")]
    {
        assert!(
            dimensions_within_tolerance(
                (img_w, img_h),
                (target.width, target.height),
                DIMENSION_TOLERANCE_PX
            ),
            "decoded PNG dimensions {}x{} diverged from window physical dimensions {}x{} beyond {}px tolerance",
            img_w,
            img_h,
            target.width,
            target.height,
            DIMENSION_TOLERANCE_PX
        );
    }

    #[cfg(not(target_os = "windows"))]
    {
        let scale = data
            .get("coordinates")
            .and_then(|c| c.get("scaleFactor"))
            .and_then(Value::as_f64)
            .unwrap_or(1.0);
        let scaled_expected = (
            (f64::from(target.width) * scale).round() as u32,
            (f64::from(target.height) * scale).round() as u32,
        );
        assert!(
            dimensions_within_tolerance(
                (img_w, img_h),
                (target.width, target.height),
                DIMENSION_TOLERANCE_PX
            ) || dimensions_within_tolerance(
                (img_w, img_h),
                scaled_expected,
                DIMENSION_TOLERANCE_PX
            ),
            "decoded PNG dimensions {}x{} diverged from window dimensions {}x{} (or scaled {}x{}) beyond {}px tolerance",
            img_w,
            img_h,
            target.width,
            target.height,
            scaled_expected.0,
            scaled_expected.1,
            DIMENSION_TOLERANCE_PX
        );
    }

    let stats = analyze_image_content(&decoded);
    let non_transparent_pct = if stats.total_pixels > 0 {
        (stats.non_transparent_pixels as f64 / stats.total_pixels as f64) * 100.0
    } else {
        0.0
    };
    let non_black_pct = if stats.total_pixels > 0 {
        (stats.non_black_visible_pixels as f64 / stats.total_pixels as f64) * 100.0
    } else {
        0.0
    };
    println!(
        "[live_window_capture] pixels={} | non-transparent={:.2}% | non-black={:.2}%",
        stats.total_pixels, non_transparent_pct, non_black_pct
    );

    assert!(
        !stats.is_all_transparent(),
        "captured window image is completely transparent (all alpha == 0)"
    );
    assert!(
        !stats.is_all_black(),
        "captured window image is completely black (all visible RGB == 0)"
    );

    // (d) If captureMethod is reported (Phase 1 T1.4), verify direct capture path.
    if let Some(method) = capture_method {
        assert_eq!(
            method, "direct_window",
            "expected captureMethod == \"direct_window\", got \"{method}\" (silent fallback detected)"
        );
    }
}
