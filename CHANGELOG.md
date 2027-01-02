# Changelog

All notable changes to `rgc-cli` will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

---

## [2.13.4] - 2027-01-02

### Fixed
- **Wait Timeout Semantics & Template Matching Contracts**:
  - Added `waitSatisfied` to `CaptureResultJson` (CLI / `--stdio`) and `SessionResponseJson` (MCP `capture_session`), plus structured `Wait Status` output and timeout warnings in MCP `capture_screen`, so callers can distinguish satisfied waits from timeout fallback frames (`wait_change`, `wait_stable`, `wait_template`, `wait_window`).
  - Updated MCP `find_template` to return `is_error: true` when `waitTimeoutMs > 0` times out with zero matches (preserving non-error empty results for one-shot `waitTimeoutMs == 0` probes).
- **Privacy Redaction, Session Fingerprints & Standalone Accessibility**:
  - Eliminated UIA accessibility metadata leakage and double pixel redaction in wait-loop capture paths via `pre_applied_redactions` and `shift_redactions_for_crop`.
  - Enabled standalone `--accessibility` / `accessibility: true` extraction without requiring `--som`, preserving full privacy redaction filtering while omitting SoM visual overlays when `som: false`.
  - Hardened `--stdio` `diff_with_prev` cache keys and MCP `capture_session` `target_fingerprint` with resolved `window_id` and full privacy mask rules (`mask_regions`, `mask_windows`, `exclude_windows`, `allow_missing_mask`).
  - Omitted raw `session_id` values from diagnostic logs to satisfy CodeQL log-injection hygiene.
- **Cross-Platform HiDPI, Coordinates, Panorama & Regions**:
  - Fixed Linux/X11 HiDPI window fallback cropping (`compute_linux_physical_monitor_relative_crop`), mixed-DPI panorama layout (`PanoramaCoordMode::PerMonitorPhysical`), and `--list-monitors` physical unit normalization (`normalize_monitor_info_bounds`).
  - Fixed mixed-DPI macOS panorama gaps/overlaps (`PanoramaCoordMode::UnifiedLogical`) and replaced silent 16384px clamping with explicit `CanvasTooLarge` errors.
  - Added independent `image_scale_y` tracking in `CoordinateTransform` / `CoordinateSpaceInfo` to eliminate ~1px vertical rounding drift on downscaled images.
  - Added `resolve_crop_region_with_origin` so negative virtual-desktop crop origins work seamlessly on secondary monitors and multi-monitor panoramas while still rejecting out-of-bounds regions on non-negative canvases.
- **64-bit HWND, Action Verification, Stdio Resilience & Windows Capture**:
  - Widened `--hwnd`, `--stdio` `hwnd`, and MCP `hwnd` parsing to 64-bit (`u64`, 64-bit hex, and sign-extended negative `i64`/`isize`), rejecting silent truncation of arbitrary upper 32 bits.
  - Restricted `verify_action_change` pixel comparison to overlapping frame dimensions so mismatched frame sizes do not trigger false-positive diffs.
  - Kept persistent `--stdio` loops and LRU caches alive on oversized or invalid UTF-8 input lines instead of terminating the process.
  - Patched `xcap` on Windows with `PrintWindow` fallback (3s timeout cap + `SendMessageTimeoutW` hang protection) for owned popup windows.
  - Removed redundant `package.homepage` from `Cargo.toml`.

### Documentation
- Added `winget install vusiif.rgc-cli` instructions to `README.md` and `README_zh.md`.

---

## [2.13.3] - 2026-12-27

### Improved
- **MCP Tool Definition Quality (TDQS)**:
  - Added standard MCP `title` and 4-axis `annotations` (`readOnlyHint`, `destructiveHint`, `idempotentHint`, `openWorldHint`) across all 8 MCP tools (`list_monitors`, `list_windows`, `capture_screen`, `capture_session`, `record_screen`, `verify_action`, `find_template`, `doctor`).
  - Clarified explicit usage boundaries ("when to use / when not to use"), return JSON payloads, side-effect disclosures, and structured error contracts across all tool descriptions.
  - Replaced untyped `schema_any` fields (`hwnd`, `clickAt`, `drag`) with strict `oneOf` JSON Schemas and added machine-readable `minimum`, `maximum`, and `default` bounds on numeric parameters.
- **Security Automation**: Added Dependabot (`cargo` + `github-actions`) and CodeQL (`rust` + `actions`) workflows.

---

## [2.13.2] - 2026-12-27

### Changed
- **License**: Switched repository and crate licensing from `Apache-2.0` to `GPL-3.0-or-later`.
- **Distribution & Discoverability**:
  - Added Official MCP Registry manifest (`server.json`, `io.github.vusiif/rgc-cli`) and visible `mcp-name` verification entry in `README.md` for native Cargo (`crates.io`) MCP Registry publishing.
  - Added `glama.json` maintainer manifest and documented `cargo install`, `cargo binstall`, and `vusiif/scoop-bucket` installation methods.
  - Added an interactive first-screen visual demo (`assets/demo.gif`) showcasing real `--client-only`, `--mask :blackout`, `--som --a11y`, and `--diff-with --highlight-diff` outputs.

---

## [2.13.1] - 2026-12-26

### Security & Hardening
- **Full-Codebase Audit Hardening**:
  - Enforced strict config validation (`RgcConfig::validate`, `#[serde(deny_unknown_fields)]`), rejecting `max_dimension = 0` and unknown/invalid config or `--stdio` fields; ensured `RGC_ALLOWED_OUTPUT_DIRS` takes precedence over CWD config and applies centrally to image and recording outputs.
  - Hardened MCP input/output validation: strict RFC 4648 base64 decoding, unconditional symlink read checks, Windows ADS and drive-relative path rejection, strict privacy policy type checking, and bounded streaming file writes (`BoundedFileWriter`).
  - Eliminated non-Windows and UIA-fallback accessibility metadata leaks by passing `excluded_queries` into `query_xcap_fallback_nodes`, adding pre-traversal UIA window exclusion, and filtering higher-Z occluded UIA controls.
  - Fixed panic and DoS vectors in vision/action modules: non-transitive SoM `sort_by` panic (Rust 1.81+), unclipped Bresenham CPU DoS (Liang-Barsky clipping), `i32` overflow and 0x0 image panics in `action.rs`, >16384px panorama slice bounds checks, and `build.rs` cross-compilation/manifest fail-fast checks.
- **HiDPI, Vision, MCP & Packaging Fixes**:
  - Normalized `xcap 0.9.10` logical/physical monitor bounds on macOS Retina & Linux HiDPI; fixed `WindowHandleCache` lock-held drops, `--wait-template` + `--region` double-cropping, `capture_session` `som: true` default thresholds, transactional session reset, subscription poller shutdown hang, and JSON-RPC `-32700`/`-32600`/`id: null` compliance.
  - Upgraded template matching to true 2x box-downsampled pyramid + `f64` NCC + bounding-box IoU NMS + negative ROI clipping; moved SoM/template detection before overlays; fixed GIF encoder speed/trailer flushing and `Pixelate`/diff edge cases.
  - Added crates.io publishing metadata, `exclude` rules, and `[package.metadata.binstall]` overrides; updated 5 yanked `Cargo.lock` transitive dependencies; expanded CI/Release verification to 3 OSes with serialized `build -> publish` release jobs.
- **Dependency CVE Remediation**: Upgraded `serde_json` to `>= 1.0.157`, resolving `RUSTSEC-2026-0649`, `RUSTSEC-2026-0650`, and `RUSTSEC-2026-0659`.
- **Complete Privacy Redaction & Side-Channel Prevention**:
  - Updated `build_redactions` to mask all visible matching windows per rule instead of stopping at the top-1 match.
  - Added `pipeline::sanitize_raw_frame` and applied privacy masking before wait-loop diffing, template waiting, and click verification across CLI, `--stdio`, and MCP (`capture_screen` / `capture_session`).
  - Filtered `--som --a11y` accessibility nodes against Stage 2 redaction regions and excluded windows before fusion/JSON output.
- **Fail-Closed Config & CWD Hijack Protection**:
  - Added `RgcConfig::load_checked` to fail closed on unreadable/invalid auto-discovered configs and safely merge user-level and CWD configs without allowing CWD to weaken user privacy/security policies.
  - Locked `ACTIVE_CONFIG` once at startup, prevented `allow_missing_mask = false` from being weakened by requests, and enforced `security.max_dimension` as an unbypassable hard cap across CLI, `--stdio`, and MCP.
- **Path Safety, UNC Blocking & Exclusive File Output**:
  - Blocked UNC network paths (`\\server\...`, `//server/...`) and Windows device/extended prefixes (`\\.\`, `\\?\`) across MCP output and untrusted image input validation, canonicalizing parent ancestors even when directory whitelists are empty.
  - Added `output::save_image_with_policy` using exclusive `create_new(true)` temp files and atomic no-clobber commits when `allowOverwrite=false`; added `image::Limits` bounds to CLI reference/template loading (`--diff-with`, `--find-template`, `--wait-template`).
- **DoS / OOM & Resource Bounds**:
  - Capped `templateMaxMatches` (`1..=100` at API boundaries, `<= 256` inside `src/template.rs`), `waitTimeoutMs` (`<= 60_000`), `--tile-size` (`1..=1024`), `record_screen` `scale`/`maxDimension` and streaming memory size, `resources/subscribe` count (`<= 32` with URI whitelist), and in-flight Windows UIA worker threads (`<= 2`).

### Fixed
- **Window Handle Cache Concurrency & Selector Integrity**:
  - Stored `Arc<Window>` in `WindowHandleCache` so the global `Mutex` is released before executing OS window capture; tightened `WindowSelector::direct_target_id()` so composite `--hwnd` + `--pid`/`--process`/`-w` filters cannot be bypassed; bounded `selector_to_id` capacity and added retry backoff in timeout loops.
- **MCP Protocol, Recording, Diff & Coordinate Correctness**:
  - Added `allowOverwrite` to `verify_action` JSON schema and inferred output format from `outputPath` instead of hardcoding PNG.
  - Fixed `read_bounded_line` multi-byte UTF-8 boundary splitting and stopped `resources/subscribe` from emitting notifications when resource fingerprinting returns `None`.
  - Fixed `--tile-diff` in CLI (`src/main.rs`) to compare against Stage 3 pre-transform image instead of post-Stage 8 scaled/annotated output; fixed `panorama.rs` `i64 -> u32` clamping truncation; fixed `GifStreamEncoder::finish()` trailer flushing and Windows temp-file cleanup order in recordings; fixed `SessionManager` eviction byte accounting and partially cropped SoM screen coordinates; prevented non-interactive accessibility containers from hijacking visual SoM elements and eliminated per-iteration `to_lowercase()` allocations.
  - Hardened `TEMPLATE_CACHE` with full-buffer + color-type fingerprinting and a 64 MiB LRU byte budget.
- **CI & Release Workflows**:
  - Enforced `--locked` builds/tests, MSRV `1.89` checks, and release pre-flight `fmt`/`clippy`/`test`/tag-version verification in `.github/workflows/ci.yml` and `.github/workflows/release.yml`.

- **Windows Per-Monitor V2 DPI Awareness & WGC 3s Timeout Elimination**:
  - Embedded a Windows `PerMonitorV2` DPI awareness manifest via `winres::WindowsResource::set_manifest` in `build.rs` (preserving `#![forbid(unsafe_code)]`), eliminating `xcap` WGC `ROI out of bounds` double-scaling and the resulting 3000 ms frame-arrival channel timeout on High-DPI displays.
- **Physical vs. Logical Window Coordinate Alignment**:
  - Introduced `WindowCoordSpace` (`Physical` on Windows/Linux, `Logical` on macOS) in `src/capture/window.rs` and `src/capture/redaction.rs`, fixing double DPI scaling in monitor-crop fallback (`compute_monitor_relative_window_crop`), multi-monitor DPI resolution (`find_best_monitor_scale_factor`), and `--mask-window` redaction bounds.
- **Cross-Platform Window State Normalization**:
  - Guarded against `xcap 0.9.10`'s Linux `is_maximized()` bug by normalizing `is_maximized = if is_minimized { false } else { raw }` and computing `WindowState` with `Minimized` taking precedence.

### Features
- **Explicit Capture Path Transparency & Strict Mode**:
  - Added `captureMethod` (`direct_window`, `monitor_crop_fallback`, `direct_monitor`, `all_monitors_panorama`) and `warnings` fields across CLI JSON, `--stdio`, and MCP capture responses.
  - Added `--no-fallback` (CLI) and `noFallback` (MCP / `--stdio`) to fail fast instead of silently falling back to monitor-region cropping.
- **Deterministic Window Discovery & Selection**:
  - Enriched `WindowInfo` (`--list-windows` / MCP `list_windows`) with `hwnd` (Windows hex), `pid`, `isMaximized`, `isFocused`, and `state` (`normal`/`minimized`/`maximized`).
  - Added composable deterministic selectors across CLI, MCP, and `--stdio`: `--hwnd <HEX|DEC>` (and `0x`-prefixed hex support in `-w`), `--pid <PID>`, `--process <NAME>`, `--exact`, `--require-unique`, and `--include-noise`.
  - Added default OS/shell noise filtering (tiny `<=1x1` non-minimized windows and system IME/shell titles, bypassed on explicit ID/HWND) and scored match ranking (Exact 100 > Prefix 80 > Substring 60, non-minimized and shorter titles first).
- **Structured Error Contracts & Per-Window Capture Timeout**:
  - Added `ApiError.details` and dedicated error codes: `AMBIGUOUS_WINDOW_MATCH` (exit code 13, returning `details.candidates`), `CAPTURE_TIMEOUT` (exit code 14), and `WINDOW_MINIMIZED` (exit code 15, returning `details` with `id`, `hwnd`, `title`, `state`).
  - Added pure-safe `--capture-timeout-ms <100-60000>` / `captureTimeoutMs` with bounded in-flight timeout worker guards for persistent MCP / `--stdio` processes.
- **PNG Compression Presets**:
  - Added `--png-compression <fast|balanced|best>` (CLI) and `pngCompression` (MCP / `--stdio`).
- **Windows UI Automation (UIA) Real Accessibility Tree (`--som --a11y`)**:
  - Integrated pure-safe `uiautomation 0.25` (sharing existing `windows 0.62` with zero duplicate `windows` crate builds and preserving `#![forbid(unsafe_code)]`) in `src/accessibility/windows_uia.rs`.
  - Runs UIA traversal inside a dedicated short-lived COM apartment thread guarded by a 250 ms timeout, `UICacheRequest` prefetching (`Name`, `ControlType`, `BoundingRectangle`, `IsEnabled`, `IsOffscreen`), and strict traversal budgets (`max_depth=12`, `max_nodes=500`, `150ms`), querying target windows directly via `element_from_handle` when `target_window_id` is present.
- **End-to-End Physical vs. Logical Coordinate Calibration**:
  - Added `ScreenCoordSpace` (`physical` on Windows/Linux under `PerMonitorV2`, `logical` on macOS) to `CoordinateTransform` and `CoordinateSpaceInfo` (`screenCoordSpace`), decoupling display DPI metadata (`screenScaleFactor`) from screen-to-canvas coordinate scaling.
  - Fixed 1.5x double-scaling drift for `cursor` projection and `--som --a11y` bounding boxes on High-DPI Windows across `--client-only`, `--scale`, `--max-dimension`, and `--crop-changed` pipelines.

### Performance & Testing
- **Window Enumeration & Persistent Capture Hot Paths**:
  - Split ID/HWND selection into a Pass-1 fast path avoiding `title()`/`app_name()` calls on unrelated windows; added per-call `pid -> app_name` caching and zero-size early skipping to eliminate redundant Windows `GetFileVersionInfoW` disk I/O.
  - Added a short-TTL (3s) `WindowHandleCache` in MCP / `--stdio` that borrows `&Window` without clone-and-drop, keeping `xcap`'s `WINDOW_GRAPHICS_CAPTURE_ITEM` warm (~35–41 ms steady-state single-window Base64 capture).
- **Lossless Opaque PNG Fast-Strip**:
  - Added opaque RGBA8-to-RGB8 fast-stripping in `src/output.rs` before `PngEncoder`, reducing PNG payload size and scanline encoding overhead without quality loss.
- **Live Regression Gate & Benchmark Script**:
  - Added `tests/live_window_capture.rs` (headless CLI contract tests + `#[ignore]` live desktop regression assertions) and `scripts/bench_compare.ps1` for repeatable Windows `rgc-cli` vs `wgccli` benchmarking.

---

## [2.13.0] - 2026-11-24

### Security & Hardening
- **Universal Privacy Redaction Coverage (P0-01)**:
  - Unified privacy enforcement across all capture pathways: `--watch` mode, MCP `screen://*` visual resources, MCP `verify_action`, and MCP `find_template` pre-sanitizing images before comparison or output.
- **Strict Configuration Enforcement (P0-02 & P0-03)**:
  - Added global `ACTIVE_CONFIG` propagation ensuring explicit `--config` settings bind to both CLI and MCP workflows.
  - Hardened `load_explicit` to halt on unreadable or invalid configuration files rather than silently falling back to defaults.
  - Introduced `PrivacyConfig.strict`, preventing request parameters (`allowMissingMask=true`) from downgrading privacy constraints.
- **Transactional State Management & Resource Protection (P1-01 to P1-06)**:
  - Ensured `capture_session` baselines commit only after successful disk writing and Base64 encoding.
  - Re-projected, clipped, and translated Set-of-Mark (SoM) element bounding boxes upon difference cropping.
  - Added target fingerprinting (`target_fingerprint`) to auto-reset session baselines when target windows, monitors, or scale factors change.
  - Bounded MCP standard input reading with `read_bounded_line` (16MB cap) and enforced a global 256MB session memory cache limit with LRU eviction and zero-copy `Arc<DynamicImage>` sharing.

### Performance & Algorithms
- **Vectorized Template Matching (`f32`)**:
  - Replaced `f64` grayscale buffers with `f32`, halving memory footprint and accelerating Normalized Cross-Correlation (NCC) with CPU FMA auto-vectorization.
- **Lazy Integral Image Evaluation**:
  - Integral image buffers are allocated only for fully opaque templates; transparent cutouts skip integral image computation entirely, saving ~133MB per 4K frame.
- **Thread-Safe Template Caching (`TemplateCache`)**:
  - Cached pre-normalized template features globally to eliminate repetitive variance calculations across consecutive frames.
- **ROI Sub-Region Search**:
  - Implemented `find_template_matches_in_roi` with automatic desktop coordinate re-projection, exposed via the MCP `region` parameter.
- **Spatial Tile Difference Engine**:
  - Introduced `calculate_tile_diff` and `DiffTile`, decomposing UI changes into discrete blocks with row-stride fast-paths (`c_slice == r_slice`) for memory-speed comparison.
- **16x16 Grid Resource Sampling**:
  - Replaced linear byte sampling with 256-tile spatial grid sampling, eliminating notification blind spots.

### Features
- **Smart Conditional Waiting**:
  - `--wait-stable <MS>` (and MCP `waitStableMs`): Automatically waits until visual changes settle for `<MS>` ms before capturing, eliminating half-rendered transition frames.
  - `--wait-window <QUERY>`: Polls until a target window appears and is ready, eliminating cold-start race conditions.
  - `--wait-template <IMAGE_PATH>` (and MCP `waitTimeoutMs`): Waits until a target template or icon renders on screen.
- **Tile Diff CLI & JSON Integration**:
  - Added `--tile-diff` and `--tile-size <PIXELS>` (default: 32) to compute discrete spatial diff tiles against `--diff-with`.
  - Extended `CaptureResultJson` with `tiles: Option<Vec<DiffTile>>` for machine-readable JSON consumers.

---

## [2.12.0] - 2026-11-24

### Security & Privacy
- **High-DPI Privacy Redaction Mapping**:
  - Introduced `scale_factor` to `resolve_window_mask_bounds` in `src/capture/redaction.rs`, mapping logical window coordinates to physical canvas space and eliminating the 75% unmasked sensitive window leak on High-DPI / 4K displays.
- **Decompression Bomb DoS Defense**:
  - Hardened `load_untrusted_image_input` in `src/mcp/tools.rs` with `image::Limits` (16384x16384 max dimension, 256MB max memory allocation) to abort malicious decompression before allocating memory.
  - Hardened Base64 detection heuristics with `!trimmed.contains('.')` to prevent local file paths from being misidentified as Base64 strings.

### Fixed & Hardened
- **Accessibility Coordinate Calibration**:
  - Corrected screen bounds calculation for Accessibility semantic queries in `src/pipeline.rs` from multiplying by `scale_factor` to dividing by `scale`, restoring alignment with the desktop logical coordinate space.
- **Stateful SessionManager LRU Eviction**:
  - Decoupled TTL pruning from capacity limits in `src/mcp/session.rs`. Calling `get()` refreshes access timestamps and never evicts active sessions; updating existing keys replaces records in place without evicting other sessions.
- **Multi-Monitor Mixed DPI Window Geometry**:
  - Implemented `find_best_monitor_scale_factor` using 2D intersection area (overlap) matching in `src/capture/window.rs`, eliminating miscalculated window DPI and improper titlebar trimming when capturing windows on secondary monitors.
- **Streaming WebP Chunk Validation**:
  - Hardened `extract_frame_subchunks` in `src/output.rs` with integer overflow protection (`checked_add`), forward progression checks, and trailing metadata chunk stripping (EXIF/XMP/ICCP) to avoid corrupting `ANMF` frame payloads.
- **MCP Recording Fail-Fast**:
  - Added pre-flight destination directory existence and writability validation to `execute_record_tool`, failing immediately rather than after completing a multi-second recording.

### Performance & Architecture
- **Zero-Copy Recording Frame Pipeline**:
  - Eliminated redundant 33MB full-canvas RGBA buffer cloning in `process_recording_frame` using `std::mem::take`, saving ~1.65 GB heap allocation per 5-second recording.
- **Unified Capture Dispatch & Visual Change Polling**:
  - Introduced `CaptureTarget`, `UnifiedCaptured`, and `capture_unified` in `src/capture/dispatch.rs`, eliminating repetitive dispatch implementations across CLI and MCP endpoints.
  - Centralized visual change detection into `wait_for_visual_change`.

---

## [2.11.1] - 2026-11-23

### Fixed
- **Unified CLI & MCP Privacy Policy Inheritance (P0-1)**:
  - Introduced `config::PrivacyPolicy` guaranteeing that default privacy configurations (`mask_windows`, `exclude_windows`, `mask_regions`, `allow_missing_mask`) from `rgc.toml` are universally inherited across CLI, `capture_screen`, `capture_session`, and `record_screen`.
  - Request-level privacy arguments are unioned with configured sensitive targets rather than overwriting or bypassing them.
- **Strict Privacy Mask Resolution & Window State Modeling (P0-2)**:
  - Modeled privacy mask resolution explicitly (`MaskResolutionStatus::Applied`, `NotVisible`, `NotFound`, `Error`).
  - Strict mode (`allow_missing_mask = false`) now fails closed with `CaptureError::MaskWindowResolutionFailed` upon window attribute query errors or minimization ambiguity.
- **Client-Area Coordinate Offset Single-Compensation (P1-1)**:
  - Corrected window origin and crop offset handling in `capture_window_with_options` under `--client-only`, eliminating double-compensation of `(cx, cy)` in `CoordinateTransform::screen_to_canvas` and `canvas_to_screen`.
- **Session Diff-Crop Coordinate Space Recalibration (P1-2)**:
  - Recalculated `CoordinateTransform` and `CoordinateSpaceInfo` when `capture_session` crops to `diff_bbox` (`diffOnly=true`), ensuring returned pixel coordinates map precisely back to physical desktop space.
- **Session Output Format Matching (P1-3)**:
  - Dynamically infer image format from `outputPath` extension or explicit `format` parameter in `capture_session`, eliminating mismatched PNG byte output when requesting WebP or JPEG.
- **MCP Output Directory Whitelist Fail-Closed Enforcement (P1-4)**:
  - Hardened `validate_mcp_output_path` so that if `RGC_ALLOWED_OUTPUT_DIRS` is set but all paths fail canonicalization, writes fail closed with an explicit error rather than silently bypassing restrictions.
- **MSRV Dependency Alignment (P1-5)**:
  - Aligned package `rust-version = "1.88"` with dependency lockfile requirements.
- **MCP Record Screen Schema & Duration Validation Consistency (P1-6)**:
  - Added missing parameters (`allowOverwrite`, `excludeWindows`, `allowMissingMask`) to `record_screen` JSON schema.
  - Aligned duration validation to explicitly enforce the 0.1s to 30.0s recording window with informative errors instead of silent clamping.

---

## [2.11.0] - 2026-11-23

### Added
- **Animated WebP Recording (`src/output.rs`, `--record SECS -o rec.webp`, `--format webp`)**:
  - Pure Rust streaming Animated WebP encoder (`WebpStreamEncoder<W: Write + Seek>`) packaging incremental frames into standard RFC 9649 RIFF WebP containers (`VP8X`, `ANIM`, `ANMF`).
  - Full truecolor (24-bit color + 8-bit alpha) recording, overcoming legacy GIF's 256-color palette constraint with vastly superior compression efficiency and crystal-clear visual fidelity.
  - Unified `RecordingStreamEncoder` dynamically multiplexing between GIF and WebP streaming pipelines across file targets and memory buffers.
  - Extended MCP `record_screen` tool to accept `outputPath` with `.webp` extension or `format: "webp"`, returning truecolor Animated WebP base64 payloads (`image/webp`).
- **Application Window Client-Area Trimming (`src/capture/window.rs`, `--client-only`)**:
  - Developed pure-Rust, zero-unsafe client area detection (`calculate_client_area_bounds`) inspecting alpha falloff to remove Windows DWM / macOS translucent drop shadows and blur margins.
  - Automatically calculates and trims standard DPI-scaled OS window titlebars, outputting exclusively the inner application working area.
  - Automatic coordinate recalibration: offsets are transparently folded into `window_origin` and `crop_offset`, guaranteeing downstream coordinate transforms and AI agent interaction points remain perfectly aligned with physical screen space.
  - Integrated into CLI `--client-only` (paired with `-w` / `--window`), MCP `capture_screen` (`clientOnly: bool`), and MCP `record_screen` (`clientOnly: bool`).

---

## [2.10.0] - 2026-11-23

### Added
- **Visual Template & Icon Matching (`src/template.rs`, `--find-template <PATH>`)**:
  - Implemented high-performance Normalized Cross-Correlation (NCC) with 2D integral image acceleration ($O(1)$ patch variance and local energy computation).
  - Multi-scale pyramid coarse-to-fine search enabling sub-15ms icon location even across 2K/4K high-resolution canvases.
  - Alpha transparency awareness: correctly computes correlation across arbitrary non-rectangular foreground icons while ignoring transparent padding.
  - Non-Maximum Suppression (NMS) for multi-match retrieval (`--template-max-matches N`).
  - Automatic desktop coordinate projection: returns `screenCenterX`, `screenCenterY`, `screenX`, `screenY` on every `TemplateMatchResult`.
  - Visual match highlighting: `--highlight-template` overlays vivid violet bounding boxes and confidence score badges (`98%`).
- **Dedicated MCP Tool (`find_template`)**:
  - Added standalone `find_template` MCP tool accepting image file paths or base64 data URIs, enabling AI agents to query icon locations with zero context overhead.
  - Integrated `findTemplate`, `templateThreshold`, `templateMaxMatches`, and `highlightTemplate` into `capture_screen` MCP tool.

---

## [2.9.0] - 2026-11-23

### Added
- **OS Accessibility Tree & Set-of-Mark Spatial Fusion (`src/accessibility/mod.rs`, `--accessibility` / `--a11y`)**:
  - Bridges visual UI edge clustering with OS desktop accessibility semantics (roles, labels, interaction states).
  - Implemented IoU (Intersection-over-Union) and geometric containment fusion algorithms to attach semantic metadata (`role`, `label`, `enabled`, `source`) onto visual `UiElement` bounding boxes.
  - Automatically injects high-value interactive accessibility controls (e.g., buttons, edit inputs, checkboxes) missed by vision into the Set-of-Mark element set with coordinate mapping.
  - Supported across CLI (`--accessibility`, `--a11y`), configuration file (`defaults.accessibility`), and MCP `capture_screen` tool (`accessibility: true`).
- **Performance & Latency Benchmark Diagnostic Mode (`src/benchmark.rs`, `--benchmark [RUNS]`)**:
  - Measures end-to-end screen capture overhead: native display capture latency, image pipeline processing latency (downscaling, diff, overlays), SoM edge clustering latency, and image encoder throughput (PNG, JPEG, WebP) in Megapixels/sec and compressed byte size.
  - Provides formatted diagnostic output tables and structured JSON reports (`--json`) for automated performance profiling and CI verification.
- **Window Exclusion & Redaction (`--exclude-window <QUERY>`)**:
  - Excludes and blacks out specified windows (by title substring or ID) from desktop panorama or monitor captures.
  - Configurable via CLI `--exclude-window`, configuration profiles `[privacy] exclude_windows = [...]`, and MCP tool arguments (`excludeWindows: [...]`).

---

## [2.8.0] - 2026-11-23

### Added
- **Stateful Incremental Screen Session (`capture_session` MCP Tool, `src/mcp/session.rs`)**:
  - In-memory session store (`SessionManager`) caching previous visual states across calls with 15-minute TTL eviction and LRU capacity protection.
  - Automatically calculates visual deltas against the session baseline; returns cropped diff deltas when changes occur, and omits heavy base64 payloads entirely when unchanged, slashing agent vision token consumption and disk I/O.
- **Continuous Watch Mode (`--watch [INTERVAL_MS]`)**:
  - Periodically polls the screen and emits structured change notifications only when visual differences exceed threshold and minimum percentage change.
  - Supports `--json` for newline-delimited event streams (`WatchEventJson`), `--output-dir` / `-o` for saving visual change snapshots, and `--watch-count` / `--watch-timeout` for bounded automated workflows.
- **Privacy Profiles & Configuration File Support (`rgc.toml`, `src/config.rs`)**:
  - Automatically loads configuration from `--config <PATH>`, `./rgc.toml`, or `~/.config/rgc/config.toml`.
  - Enables project-level and user-level default sensitive window masking (`mask_windows`), coordinate region redactions, security directory white-listing, and default capture parameters.

---

## [2.7.0] - 2026-11-23

### Added
- **Unified Coordinate Transformation System (`CoordinateTransform`, `coords.rs`)**:
  - Implemented bidirectional coordinate transformations across ScreenSpace (OS desktop virtual pixels and DPI scaling), CanvasSpace (unscaled raw capture pixels), and ImageSpace (final exported image pixels with downscaling and diff cropping).
  - JSON metadata now provides `coordinates` (`CoordinateSpaceInfo`), explicit `screenCenterX` / `screenCenterY` / `screenX` / `screenY` on `UiElement` (Set-of-Mark), and mapped cursor coordinates (`screenX`, `screenY`, `canvasX`, `canvasY`, `x`, `y`, `visible`) on `CursorInfo` for zero-ambiguity AI click automation.
- **Unified Capture & Processing Pipeline (`CapturePipeline`, `pipeline.rs`)**:
  - Consolidated scattered image transformation stages in CLI (`main.rs`) and MCP server (`mcp/tools.rs`, `mcp/record.rs`) into a single deterministic image pipeline: Cursor -> Redactions -> Scaling -> Diff & Crop -> Highlighting -> Grid -> Watermark -> Set-of-Mark -> Action markers -> Coordinate mapping.
  - Eliminated redundant code paths, ensuring 100% behavior parity between CLI and MCP server tools.
- **MCP Resource Bounds & Output Directory Enforcement**:
  - Added support for `RGC_ALLOWED_OUTPUT_DIRS` directory restriction in MCP file outputs.
  - Added maximum dimension protection (`maxDimension <= 16384`) in `capture_screen` to guard against memory allocation exhaustion.

---

## [2.6.2] - 2026-11-23

### Added
- **Streaming GIF Recording Encoder (`GifStreamEncoder`)**:
  - Replaced in-memory buffering of all raw capture frames with an incremental streaming encoder.
  - Slashes peak recording memory footprint from $O(N)$ (hundreds of megabytes in long captures) to constant $O(1)$ by quantizing and flushing frames on-the-fly.
  - Applied to both the CLI (`--record`) and MCP server (`record_screen`).
- **TOCTOU-Free Atomic File Output**:
  - Collision-free automatic filename resolution (`resolve_unique_auto_path`) now uses atomic `create_new(true)` handles, eliminating Time-of-Check to Time-of-Use race conditions.
  - Image file writing (`save_image`) writes to temporary staging files first and commits atomically (via atomic rename with copy fallback), preventing corrupted partial outputs on interruption.
- **MCP Output Path Security Hardening (`validate_mcp_output_path`)**:
  - Output paths in MCP tools (`capture_screen`, `record_screen`, `verify_action`) are strictly validated against directory traversal (`..`), null bytes, and non-whitelisted extensions.
  - Prevents unintended file overwrites unless explicitly enabled via `allowOverwrite`.
- **Dynamic MCP Resource Notification Filtering**:
  - Screen and diagnostic resource change notifications compute ultrafast (< 0.1ms) fingerprint hashes prior to dispatching updates.
  - Suppresses noisy `notifications/resources/updated` broadcasts when screen contents and topologies are unchanged.
- **Fail-Closed Window Privacy Redaction Policy**:
  - Missing or minimized target windows in `--mask-window` fail closed with an explicit error to prevent accidental exposure of sensitive background pixels, with an optional `--allow-missing-mask` bypass.

### Fixed
- **Diff Crop Coordinate Mapping**:
  - Corrected coordinate translation when combining diff highlighting (`--highlight-diff`) with cropped regions (`--crop`), accurately mapping global screen delta bounding boxes into cropped local frame coordinates.

---

## [2.6.0] - 2026-11-21

### Added
- **Mouse Cursor Overlay & Focus Halo (`--cursor`, `--highlight-cursor`)**:
  - Accurate cross-platform mouse pointer rendering on screen captures.
  - Optional visual focus halo ring around the cursor to draw attention in GUI walkthroughs and provide visual grounding for AI agents.
- **Continuous Screen Recording (`--record <SECS>`, `--fps <N>`)**:
  - Sample screens, active windows, or multi-monitor panoramas over duration.
  - Encode directly into animated GIFs or extract numbered frame sequences.
  - Configurable framerates (1–30 FPS) with cursor tracking.
- **Set-of-Mark (SoM) Interactive UI Detection (`--som`, `--som-threshold`, `--som-max-elements`)**:
  - Pure Safe Rust UI element detection using edge gradients and adaptive contrast analysis.
  - Overlays high-contrast numbered badges directly on interactive elements.
  - Returns bounding boxes, centers, and labels via `--json` for zero-shot AI vision navigation.
- **Action Verification Overlays (`--verify-click <X,Y>`, `--verify-radius`, `--verify-timeout`)**:
  - Closed-loop UI interaction verification comparing visual state before and after actions.
  - Visual ripple indicator at interaction coordinates and highlighted bounding box of detected changes.
- **MCP Expansion (Model Context Protocol)**:
  - `record_screen`: Duration-based recording tool emitting animated GIF data.
  - `verify_action`: Pre/post action validation tool returning delta statistics.
  - `detect_ui_elements`: Set-of-Mark UI element identification tool with coordinate metadata.
  - `resources/subscribe` & `notifications/resources/updated`: Event notification subscriptions for display topology and window changes.

### Changed
- **SIMD-Accelerated Panorama Stitching**: Multi-monitor stitching now copies contiguous memory rows directly via SIMD `memcpy`, slashing stitching latency from ~180ms to < 2ms (50x–100x speedup).
- **Hardware-Accelerated Privacy Redaction**: Blackout and transparent window redaction utilize direct row-level hardware `memset` and 4-byte chunk writing, eliminating millions of bounds assertions.
- **Equal-Row Diff Short-Circuiting**: Accelerated row comparison in `calculate_image_diff` skips 90%+ of unchanged desktop pixels at hardware `memcmp` speeds.
- **Zero-Copy Clipboard Pipelines**: Screen captures copied to clipboard borrow RGBA slices directly, saving 33MB heap allocations per 4K capture.
- **Vectorized SIMD Base64 Encoding**: Vectorized 3-byte chunking without conditional branching delivers a 3x–5x encoding throughput increase for image payloads.
- **JSON-RPC Stdio Buffer Pooling**: MCP server reuses line buffers, eliminating heap churn across high-frequency agent requests.

### Fixed
- **Headless Linux CI Screen Capture**: Mock display fallback in headless CI environments prevents test runner failures when no display server is attached.
- **Cross-Platform Test Shell Execution**: Test steps in CI workflow explicitly target standard bash across all operating systems.

---

## [2.5.0] - 2026-11-20

### Added
- Responsive change detection (`--wait-change`, `--wait-timeout`, `--wait-interval`).
- Diff highlighting (`--highlight-diff`) with high-contrast boundary boxes.
- Watermarking (`--timestamp`, `--tag`) with zero-dependency pure Safe Rust 3x5 ASCII bitmap font.
- MCP Prompts protocol (`prompts/list`, `prompts/get`) with 3 agent workflow templates.

---

## [2.2.0] - 2026-10-31

### Added
- Multi-platform CI/CD automation for Windows, Linux, and macOS.
- Image downsampling (`--scale`, `--max-dimension`) and quality compression (`--quality`).
- Auto-open viewer support (`--view`).
- Shell completions generation (`--completions <SHELL>`).
- Windows executable metadata and icons via `winres`.

---

## [2.1.0] - 2026-10-15

### Added
- MCP (Model Context Protocol) JSON-RPC 2.0 stdio server (`--mcp`).
- System diagnostics subcommand (`doctor`).
- Multi-monitor panorama capture (`--all-monitors`).
- High-DPI coordinate scaling aware cropping.

---

## [2.0.0] - 2026-10-13

### Added
- Complete pure Rust rewrite (`rgc-cli`).
- Pure cross-platform support (Windows, macOS, Linux).
- Pure-Rust WebP format support.
- System clipboard export (`--clipboard`).
- Standard output streaming (`-o -`).
