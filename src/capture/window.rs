use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use image::DynamicImage;
use log::{debug, warn};
use xcap::Window;

use crate::capture::crop::resolve_crop_region;
use crate::capture::screen::get_monitors;
use crate::capture::types::{
    format_hwnd, normalize_window_state, CaptureError, CaptureMethod, CapturedWindow, WindowInfo,
};
use crate::cli::{CoordMode, Region};

/// Default per-window capture timeout in milliseconds (matches xcap WGC default).
pub const DEFAULT_CAPTURE_TIMEOUT_MS: u64 = 3000;
/// Minimum allowed capture timeout in milliseconds.
pub const MIN_CAPTURE_TIMEOUT_MS: u64 = 100;
/// Maximum allowed capture timeout in milliseconds.
pub const MAX_CAPTURE_TIMEOUT_MS: u64 = 60_000;

/// Maximum concurrent in-flight timed-out capture worker threads allowed across persistent sessions.
const MAX_TIMED_OUT_CAPTURE_WORKERS: usize = 2;

/// Number of detached capture timeout worker threads currently alive.
static IN_FLIGHT_CAPTURE_WORKERS: AtomicUsize = AtomicUsize::new(0);

/// Short TTL for warm persistent window handle cache (keeps xcap's WGC GraphicsCaptureItem alive).
const WINDOW_CACHE_TTL: Duration = Duration::from_secs(3);
/// Maximum cached window handles retained concurrently in persistent sessions.
const MAX_CACHED_WINDOWS: usize = 32;
/// Maximum cached selector-to-ID mappings retained concurrently in persistent sessions.
const MAX_SELECTOR_CACHE_ENTRIES: usize = MAX_CACHED_WINDOWS * 2;
/// Backoff sleep before retrying direct capture after an immediate timeout failure (prevents CPU busy-spin).
const CAPTURE_RETRY_BACKOFF: Duration = Duration::from_millis(50);

use crate::coords::{platform_screen_coord_space, ScreenCoordSpace};

/// Options controlling single-window capture behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowCaptureOptions {
    pub client_only: bool,
    pub coords: CoordMode,
    pub no_fallback: bool,
    pub capture_timeout_ms: u64,
    pub use_window_cache: bool,
    /// Explicitly restore a minimized target window before capture (Windows only, default: false).
    pub restore: bool,
}

impl Default for WindowCaptureOptions {
    fn default() -> Self {
        Self {
            client_only: false,
            coords: CoordMode::Logical,
            no_fallback: false,
            capture_timeout_ms: DEFAULT_CAPTURE_TIMEOUT_MS,
            use_window_cache: false,
            restore: false,
        }
    }
}

/// Deterministic selector criteria for locating a desktop window.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct WindowSelector {
    /// Generic query: decimal ID, `0x`-prefixed hex HWND, window title, or app/process name.
    pub query: Option<String>,
    /// Explicit numeric window ID / HWND (`--hwnd`, supports 64-bit unsigned/hex and sign-extended `isize` handles).
    pub hwnd: Option<u64>,
    /// Process ID filter (`--pid`).
    pub pid: Option<u32>,
    /// Application / process name filter (`--process`).
    pub process: Option<String>,
    /// Native window class name filter (`--class-name`, Windows Win32 class name).
    pub class_name: Option<String>,
    /// Require exact case-insensitive equality instead of prefix/substring matching (`--exact`).
    pub exact: bool,
    /// Fail with `AmbiguousWindowMatch` when more than one candidate window matches (`--require-unique`).
    pub require_unique: bool,
    /// Include system noise / tiny utility windows instead of filtering them out (`--include-noise`).
    pub include_noise: bool,
}

impl WindowSelector {
    /// Construct a selector from a single legacy query string (ID, hex HWND, title, or app name).
    pub fn from_query(query: impl Into<String>) -> Self {
        Self {
            query: Some(query.into()),
            ..Default::default()
        }
    }

    /// Returns true if no targeting criteria (`query`, `hwnd`, `pid`, `process`, `class_name`) were provided.
    pub fn is_empty(&self) -> bool {
        self.hwnd.is_none()
            && self.pid.is_none()
            && self
                .query
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none()
            && self
                .process
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none()
            && self
                .class_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none()
    }

    /// Human-readable description of the selector criteria for diagnostics and error messages.
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if let Some(hwnd) = self.hwnd {
            if hwnd <= u32::MAX as u64 {
                parts.push(format!("hwnd=0x{:08X}", hwnd));
            } else {
                parts.push(format!("hwnd=0x{:016X}", hwnd));
            }
        }
        if let Some(pid) = self.pid {
            parts.push(format!("pid={pid}"));
        }
        if let Some(proc_name) = self
            .process
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            parts.push(format!("process={proc_name}"));
        }
        if let Some(class_name) = self
            .class_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            parts.push(format!("className={class_name}"));
        }
        if let Some(query) = self
            .query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if parts.is_empty() {
                return query.to_string();
            }
            parts.push(format!("query={query}"));
        }
        if parts.is_empty() {
            "<empty selector>".to_string()
        } else {
            parts.join(", ")
        }
    }

    /// Returns an explicit target window ID if this selector identifies a single ID/HWND directly
    /// with no additional filtering constraints (`pid`, `process`, `class_name`, or non-matching text `query`).
    fn direct_target_id(&self) -> Option<u32> {
        let has_process = self
            .process
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some();
        let has_class_name = self
            .class_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some();
        if self.pid.is_some() || has_process || has_class_name {
            return None;
        }

        let query_trimmed = self
            .query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if let Some(raw_hwnd) = self.hwnd {
            let id = normalize_hwnd_to_window_id(raw_hwnd)?;
            match query_trimmed {
                None => Some(id),
                Some(q) if parse_window_id(q) == Some(id) => Some(id),
                Some(_) => None,
            }
        } else {
            query_trimmed.and_then(parse_window_id)
        }
    }
}

/// Parse a 64-bit window handle (`HWND`) from decimal `u64`, signed 64-bit `isize` decimal
/// (e.g. sign-extended `-2147418080`), or `0x`/`0X`-prefixed hexadecimal (e.g. `"0x000B0CAC"` or
/// `"0xFFFFFFFF80010020"`).
pub fn parse_hwnd_u64(s: &str) -> Option<u64> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        if hex.is_empty() {
            return None;
        }
        u64::from_str_radix(hex, 16).ok()
    } else if trimmed.starts_with('-') {
        trimmed.parse::<i64>().ok().map(|v| v as u64)
    } else {
        trimmed.parse::<u64>().ok()
    }
}

/// Normalize a 64-bit window handle to the 32-bit `xcap::Window::id()` domain without silent
/// truncation of arbitrary high bits.
///
/// Per Win32 32/64-bit handle interoperability rules, valid 64-bit user-mode `HWND`s are
/// sign-extended 32-bit values (`0x0000_0000_xxxx_xxxx` or `0xFFFF_FFFF_8xxx_xxxx`). Handles with
/// other non-zero upper 32 bits return `None` instead of aliasing an unrelated window.
pub fn normalize_hwnd_to_window_id(hwnd: u64) -> Option<u32> {
    if hwnd <= u32::MAX as u64 || (hwnd as i64) == (hwnd as i32 as i64) {
        Some(hwnd as u32)
    } else {
        None
    }
}

/// Parse a window identifier from a decimal ID, signed 64-bit sign-extended `HWND`, or
/// `0x`/`0X`-prefixed hexadecimal `HWND` (e.g. `"724140"`, `"0x000B0CAC"`, `"0xFFFFFFFF80010020"`).
pub fn parse_window_id(s: &str) -> Option<u32> {
    parse_hwnd_u64(s).and_then(normalize_hwnd_to_window_id)
}

/// Clap value parser for `--hwnd <HEX|DEC>` accepting 64-bit unsigned, sign-extended negative
/// decimal, or `0x`-prefixed hexadecimal window handles.
pub fn parse_hwnd_arg(s: &str) -> Result<u64, String> {
    parse_hwnd_u64(s).ok_or_else(|| {
        format!(
            "Invalid window handle '{s}': expected decimal ID or 0x-prefixed hex HWND (e.g. 0x000B0CAC or 724140)"
        )
    })
}

/// Known OS/desktop shell noise window titles filtered out by default (case-insensitive exact match).
const NOISE_WINDOW_TITLES: &[&str] = &[
    "microsoft text input application",
    "program manager",
    "default ime",
    "hidden window",
    "msctfime ui",
    "windows input experience",
];

/// Returns true if a window title matches a known OS utility/shell noise window.
pub fn is_noise_window_title(title: &str) -> bool {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return false;
    }
    NOISE_WINDOW_TITLES
        .iter()
        .any(|noise| trimmed.eq_ignore_ascii_case(noise))
}

/// Returns true if a window should be treated as system/utility noise (tiny <=1x1 non-minimized
/// utility windows or known shell/IME noise titles).
pub fn is_noise_window(title: &str, width: u32, height: u32, is_minimized: bool) -> bool {
    (!is_minimized && (width <= 1 || height <= 1)) || is_noise_window_title(title)
}

fn normalize_process_name(name: &str) -> String {
    let lower = name.trim().to_ascii_lowercase();
    lower.strip_suffix(".exe").unwrap_or(&lower).to_string()
}

/// Score a case-insensitive text match:
/// - Exact equality: 100
/// - Prefix (`starts_with`): 80
/// - Substring (`contains`): 60
fn score_text_match(candidate_lower: &str, needle_lower: &str, exact_only: bool) -> Option<u32> {
    if candidate_lower == needle_lower {
        Some(100)
    } else if exact_only {
        None
    } else if candidate_lower.starts_with(needle_lower) {
        Some(80)
    } else if candidate_lower.contains(needle_lower) {
        Some(60)
    } else {
        None
    }
}

/// Internal abstraction over `xcap::Window` so window enumeration and deterministic selection
/// logic can be exhaustively unit-tested (including syscall call-count assertions) headlessly.
trait WindowCandidate {
    fn cand_id(&self) -> Option<u32>;
    fn cand_pid(&self) -> u32;
    fn cand_title(&self) -> String;
    fn cand_app_name(&self) -> String;
    fn cand_x(&self) -> i32;
    fn cand_y(&self) -> i32;
    fn cand_width(&self) -> u32;
    fn cand_height(&self) -> u32;
    fn cand_is_minimized(&self) -> bool;
    fn cand_is_maximized(&self) -> bool;
    fn cand_is_focused(&self) -> bool;
    fn batch_class_names(windows: &[Self], ids: &[u32]) -> HashMap<u32, String>
    where
        Self: Sized;
}

impl WindowCandidate for Window {
    fn cand_id(&self) -> Option<u32> {
        self.id().ok()
    }

    fn cand_pid(&self) -> u32 {
        self.pid().unwrap_or(0)
    }

    fn cand_title(&self) -> String {
        self.title().unwrap_or_default()
    }

    fn cand_app_name(&self) -> String {
        self.app_name().unwrap_or_default()
    }

    fn cand_x(&self) -> i32 {
        self.x().unwrap_or(0)
    }

    fn cand_y(&self) -> i32 {
        self.y().unwrap_or(0)
    }

    fn cand_width(&self) -> u32 {
        self.width().unwrap_or(0)
    }

    fn cand_height(&self) -> u32 {
        self.height().unwrap_or(0)
    }

    fn cand_is_minimized(&self) -> bool {
        self.is_minimized().unwrap_or(false)
    }

    fn cand_is_maximized(&self) -> bool {
        self.is_maximized().unwrap_or(false)
    }

    fn cand_is_focused(&self) -> bool {
        self.is_focused().unwrap_or(false)
    }

    fn batch_class_names(_windows: &[Self], ids: &[u32]) -> HashMap<u32, String> {
        crate::capture::win_uia_window::batch_query_window_class_names(
            ids,
            crate::capture::win_uia_window::DEFAULT_CLASS_NAME_QUERY_TIMEOUT,
        )
    }
}

fn cached_app_name<W: WindowCandidate>(
    w: &W,
    pid: u32,
    cache: &mut HashMap<u32, String>,
) -> String {
    if pid != 0 {
        if let Some(existing) = cache.get(&pid) {
            return existing.clone();
        }
        let app_name = w.cand_app_name();
        cache.insert(pid, app_name.clone());
        app_name
    } else {
        w.cand_app_name()
    }
}

fn candidate_to_window_info<W: WindowCandidate>(
    w: &W,
    pid_app_cache: &mut HashMap<u32, String>,
    class_names: &HashMap<u32, String>,
) -> WindowInfo {
    let id = w.cand_id().unwrap_or(0);
    let pid = w.cand_pid();
    let title = w.cand_title();
    let app_name = cached_app_name(w, pid, pid_app_cache);
    let class_name = class_names.get(&id).cloned();
    let x = w.cand_x();
    let y = w.cand_y();
    let width = w.cand_width();
    let height = w.cand_height();
    let is_minimized = w.cand_is_minimized();
    let raw_is_maximized = w.cand_is_maximized();
    let (is_maximized, state) = normalize_window_state(is_minimized, raw_is_maximized);
    let is_focused = w.cand_is_focused();

    WindowInfo {
        id,
        hwnd: format_hwnd(id),
        pid,
        title,
        app_name,
        class_name,
        x,
        y,
        width,
        height,
        is_minimized,
        is_maximized,
        is_focused,
        state,
    }
}

fn collect_window_infos_generic<W: WindowCandidate>(
    windows: &[W],
    include_noise: bool,
) -> Vec<WindowInfo> {
    let mut infos = Vec::with_capacity(windows.len());
    let mut pid_app_cache: HashMap<u32, String> = HashMap::new();

    for w in windows {
        let Some(id) = w.cand_id() else {
            continue;
        };
        // Check zero-sized utility windows BEFORE calling expensive `app_name()` (GetFileVersionInfoW).
        let width = w.cand_width();
        let height = w.cand_height();
        if width == 0 || height == 0 {
            continue;
        }

        let is_minimized = w.cand_is_minimized();
        if !include_noise && !is_minimized && (width <= 1 || height <= 1) {
            continue;
        }

        let title = w.cand_title();
        if !include_noise && is_noise_window_title(&title) {
            continue;
        }

        let pid = w.cand_pid();
        let app_name = cached_app_name(w, pid, &mut pid_app_cache);

        if title.is_empty() && app_name.is_empty() {
            continue;
        }

        let x = w.cand_x();
        let y = w.cand_y();
        let raw_is_maximized = w.cand_is_maximized();
        let (is_maximized, state) = normalize_window_state(is_minimized, raw_is_maximized);
        let is_focused = w.cand_is_focused();

        infos.push(WindowInfo {
            id,
            hwnd: format_hwnd(id),
            pid,
            title,
            app_name,
            class_name: None,
            x,
            y,
            width,
            height,
            is_minimized,
            is_maximized,
            is_focused,
            state,
        });
    }

    if !infos.is_empty() {
        let ids: Vec<u32> = infos.iter().map(|info| info.id).collect();
        let mut class_map = W::batch_class_names(windows, &ids);
        if !class_map.is_empty() {
            for info in &mut infos {
                info.class_name = class_map.remove(&info.id);
            }
        }
    }

    infos
}

/// Retrieve all open desktop windows from the system.
pub fn get_windows() -> Result<Vec<Window>, CaptureError> {
    Window::all().map_err(CaptureError::ListWindowsFailed)
}

/// Retrieve friendly display information for desktop windows, optionally including noise/utility windows.
pub fn get_window_infos_with_options(include_noise: bool) -> Result<Vec<WindowInfo>, CaptureError> {
    let windows = get_windows()?;
    Ok(collect_window_infos_generic(&windows, include_noise))
}

/// Retrieve friendly display information for all visible, non-empty desktop windows (filtering OS noise).
pub fn get_window_infos() -> Result<Vec<WindowInfo>, CaptureError> {
    get_window_infos_with_options(false)
}

struct RankedMatch {
    idx: usize,
    score: u32,
    is_minimized: bool,
    title_len: usize,
}

fn finalize_ranked_matches<W: WindowCandidate>(
    windows: &[W],
    mut matches: Vec<RankedMatch>,
    selector: &WindowSelector,
    pid_app_cache: &mut HashMap<u32, String>,
    class_names: Option<&HashMap<u32, String>>,
) -> Result<usize, CaptureError> {
    if matches.is_empty() {
        return Err(CaptureError::WindowNotFound(selector.describe()));
    }

    // Exact matches (score == 100) take precedence over prefix/substring matches when non-empty.
    if matches.iter().any(|m| m.score == 100) {
        matches.retain(|m| m.score == 100);
    }

    // Rank by score DESC (100 > 80 > 60), non-minimized first, shorter title length first.
    matches.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.is_minimized.cmp(&b.is_minimized))
            .then_with(|| a.title_len.cmp(&b.title_len))
    });

    if matches.len() > 1 && selector.require_unique {
        let owned_class_names;
        let resolved_class_names = match class_names {
            Some(map) => map,
            None => {
                let ids: Vec<u32> = matches
                    .iter()
                    .filter_map(|m| windows[m.idx].cand_id())
                    .collect();
                owned_class_names = W::batch_class_names(windows, &ids);
                &owned_class_names
            }
        };
        let candidates = matches
            .iter()
            .map(|m| candidate_to_window_info(&windows[m.idx], pid_app_cache, resolved_class_names))
            .collect();
        return Err(CaptureError::AmbiguousWindowMatch {
            query: selector.describe(),
            candidates,
        });
    }

    Ok(matches[0].idx)
}

fn select_window_index_generic<W: WindowCandidate>(
    windows: &[W],
    selector: &WindowSelector,
) -> Result<usize, CaptureError> {
    let query_trimmed = selector
        .query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let proc_trimmed = selector
        .process
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let class_trimmed = selector
        .class_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if selector.hwnd.is_none()
        && selector.pid.is_none()
        && proc_trimmed.is_none()
        && class_trimmed.is_none()
        && query_trimmed.is_none()
    {
        return Err(CaptureError::WindowNotFound(selector.describe()));
    }

    let mut pid_app_cache: HashMap<u32, String> = HashMap::new();
    let mut class_names_cache: Option<HashMap<u32, String>> = None;
    let proc_norm = proc_trimmed.map(normalize_process_name);
    let class_lower = class_trimmed.map(|c| c.to_lowercase());
    let query_lower = query_trimmed.map(|q| q.to_lowercase());

    // Pass 1 (Fast-Path): Explicit `--hwnd` or numeric/hex ID in `query`.
    // Checks ONLY `cand_id()` across windows before touching `title()`, `app_name()`, or `class_name`.
    // Never applies noise filtering so explicit ID/HWND lookups always succeed.
    let explicit_id = if let Some(raw_hwnd) = selector.hwnd {
        let Some(id) = normalize_hwnd_to_window_id(raw_hwnd) else {
            return Err(CaptureError::WindowNotFound(selector.describe()));
        };
        Some(id)
    } else {
        query_trimmed.and_then(parse_window_id)
    };

    if let Some(target_id) = explicit_id {
        let mut id_matches = Vec::new();
        for (idx, w) in windows.iter().enumerate() {
            if w.cand_id() != Some(target_id) {
                continue;
            }
            if let Some(target_pid) = selector.pid {
                if w.cand_pid() != target_pid {
                    continue;
                }
            }
            if let Some(ref p_norm) = proc_norm {
                let pid = w.cand_pid();
                let app = cached_app_name(w, pid, &mut pid_app_cache);
                let app_norm = normalize_process_name(&app);
                if score_text_match(&app_norm, p_norm, selector.exact).is_none() {
                    continue;
                }
            }
            if let Some(ref cn_low) = class_lower {
                let map = class_names_cache
                    .get_or_insert_with(|| W::batch_class_names(windows, &[target_id]));
                let Some(cand_cn) = map.get(&target_id) else {
                    continue;
                };
                if score_text_match(&cand_cn.to_lowercase(), cn_low, selector.exact).is_none() {
                    continue;
                }
            }
            // If `--hwnd` was combined with a non-ID text `query`, verify the text constraint too.
            if selector.hwnd.is_some() {
                if let (Some(q_raw), Some(ref q_low)) = (query_trimmed, &query_lower) {
                    if parse_window_id(q_raw) != Some(target_id) {
                        let title_low = w.cand_title().to_lowercase();
                        let title_ok =
                            score_text_match(&title_low, q_low, selector.exact).is_some();
                        if !title_ok {
                            let pid = w.cand_pid();
                            let app_low =
                                cached_app_name(w, pid, &mut pid_app_cache).to_lowercase();
                            if score_text_match(&app_low, q_low, selector.exact).is_none() {
                                continue;
                            }
                        }
                    }
                }
            }

            id_matches.push(RankedMatch {
                idx,
                score: 100,
                is_minimized: false,
                title_len: 0,
            });
        }

        if !id_matches.is_empty() {
            if id_matches.len() == 1 {
                return Ok(id_matches[0].idx);
            }
            for m in &mut id_matches {
                m.is_minimized = windows[m.idx].cand_is_minimized();
                m.title_len = windows[m.idx].cand_title().chars().count();
            }
            return finalize_ranked_matches(
                windows,
                id_matches,
                selector,
                &mut pid_app_cache,
                class_names_cache.as_ref(),
            );
        }

        // If `--hwnd` was explicitly supplied and no window matched that handle, fail immediately.
        if selector.hwnd.is_some() {
            return Err(CaptureError::WindowNotFound(selector.describe()));
        }
    }

    // Pre-fetch class names in a single batched COM call ONLY when `--class-name` is requested,
    // scoped to non-noise windows that already pass cheap PID / process / title checks.
    if class_lower.is_some() {
        let candidate_ids: Vec<u32> = windows
            .iter()
            .filter(|w| {
                if let Some(target_pid) = selector.pid {
                    if w.cand_pid() != target_pid {
                        return false;
                    }
                }
                if !selector.include_noise {
                    let title = w.cand_title();
                    if is_noise_window(
                        &title,
                        w.cand_width(),
                        w.cand_height(),
                        w.cand_is_minimized(),
                    ) {
                        return false;
                    }
                }
                if let Some(ref p_norm) = proc_norm {
                    let pid = w.cand_pid();
                    let app = cached_app_name(*w, pid, &mut pid_app_cache);
                    let app_norm = normalize_process_name(&app);
                    if score_text_match(&app_norm, p_norm, selector.exact).is_none() {
                        return false;
                    }
                }
                true
            })
            .filter_map(|w| w.cand_id())
            .collect();
        class_names_cache = Some(W::batch_class_names(windows, &candidate_ids));
    }

    // Pass 2: Filter by `--pid` (fast syscall), `--class-name` (single batched query when requested),
    // `--process` (cached by PID), then `query` (checking `title` before `app_name`).
    let mut ranked = Vec::new();
    for (idx, w) in windows.iter().enumerate() {
        // 1. Fast PID filter before touching title/app_name.
        if let Some(target_pid) = selector.pid {
            if w.cand_pid() != target_pid {
                continue;
            }
        }

        // 2. Class name filter (uses pre-fetched batch map; zero calls when not requested).
        let class_score = if let Some(ref cn_low) = class_lower {
            let Some(id) = w.cand_id() else {
                continue;
            };
            let Some(cand_cn) = class_names_cache.as_ref().and_then(|m| m.get(&id)) else {
                continue;
            };
            let Some(s) = score_text_match(&cand_cn.to_lowercase(), cn_low, selector.exact) else {
                continue;
            };
            Some(s)
        } else {
            None
        };

        // 3. Process name filter (cached per PID).
        let mut cached_app_for_window: Option<String> = None;
        let proc_score = if let Some(ref p_norm) = proc_norm {
            let pid = w.cand_pid();
            let app = cached_app_name(w, pid, &mut pid_app_cache);
            let app_norm = normalize_process_name(&app);
            let Some(s) = score_text_match(&app_norm, p_norm, selector.exact) else {
                continue;
            };
            cached_app_for_window = Some(app);
            Some(s)
        } else {
            None
        };

        let base_score = match (class_score, proc_score) {
            (Some(cs), Some(ps)) => Some(cs.min(ps)),
            (Some(cs), None) => Some(cs),
            (None, Some(ps)) => Some(ps),
            (None, None) => None,
        };

        // 4. Query text filter: check `title` before `app_name`.
        let (title_for_check, final_score) = if let Some(ref q_low) = query_lower {
            let title = w.cand_title();
            if !selector.include_noise && is_noise_window_title(&title) {
                continue;
            }
            let title_low = title.to_lowercase();
            let title_score = score_text_match(&title_low, q_low, selector.exact);

            let query_score = if let Some(ts) = title_score {
                // Only short-circuit app_name lookup when title already achieved an exact (100) match;
                // otherwise check PID-cached app_name so an exact app match is not outscored unfairly.
                if ts == 100 {
                    ts
                } else {
                    let app = match cached_app_for_window {
                        Some(ref a) => a.as_str(),
                        None => {
                            let pid = w.cand_pid();
                            let a = cached_app_name(w, pid, &mut pid_app_cache);
                            cached_app_for_window = Some(a);
                            cached_app_for_window.as_deref().unwrap_or("")
                        }
                    };
                    let app_low = app.to_lowercase();
                    let app_s = score_text_match(&app_low, q_low, selector.exact).unwrap_or(0);
                    ts.max(app_s)
                }
            } else {
                let app = match cached_app_for_window {
                    Some(a) => a,
                    None => {
                        let pid = w.cand_pid();
                        cached_app_name(w, pid, &mut pid_app_cache)
                    }
                };
                let app_low = app.to_lowercase();
                match score_text_match(&app_low, q_low, selector.exact) {
                    Some(s) => s,
                    None => continue,
                }
            };

            let combined = match base_score {
                Some(bs) => query_score.min(bs),
                None => query_score,
            };
            (title, combined)
        } else {
            let title = w.cand_title();
            if !selector.include_noise && is_noise_window_title(&title) {
                continue;
            }
            (title, base_score.unwrap_or(100))
        };

        let is_minimized = w.cand_is_minimized();
        if !selector.include_noise {
            let width = w.cand_width();
            let height = w.cand_height();
            if is_noise_window(&title_for_check, width, height, is_minimized) {
                continue;
            }
        }

        ranked.push(RankedMatch {
            idx,
            score: final_score,
            is_minimized,
            title_len: title_for_check.chars().count(),
        });
    }

    finalize_ranked_matches(
        windows,
        ranked,
        selector,
        &mut pid_app_cache,
        class_names_cache.as_ref(),
    )
}

/// Select a window matching deterministic `WindowSelector` criteria (HWND/ID, PID, process, title/app,
/// `--exact`, `--require-unique`, noise filtering, and scored tie-breaking).
pub fn select_window<'a>(
    windows: &'a [Window],
    selector: &WindowSelector,
) -> Result<&'a Window, CaptureError> {
    let idx = select_window_index_generic(windows, selector)?;
    Ok(&windows[idx])
}

/// Compute monitor-relative crop bounds `(x, y, width, height)` for a window in an explicit coordinate space.
///
/// - In [`ScreenCoordSpace::Physical`] (Windows), window and monitor bounds are already in physical pixels,
///   so `scale_factor` is NOT applied again (preventing DPI double-scaling).
/// - In [`ScreenCoordSpace::Logical`] (macOS), logical window coordinates are scaled by `scale_factor`
///   into physical monitor pixel bounds.
///
/// Returns `None` if the window has zero area or does not overlap the monitor.
#[allow(clippy::too_many_arguments)]
pub fn compute_monitor_relative_window_crop_in_space(
    win_x: i32,
    win_y: i32,
    win_w: u32,
    win_h: u32,
    mon_x: i32,
    mon_y: i32,
    mon_w: u32,
    mon_h: u32,
    scale_factor: f32,
    coord_space: ScreenCoordSpace,
) -> Option<(u32, u32, u32, u32)> {
    if win_w == 0 || win_h == 0 || mon_w == 0 || mon_h == 0 {
        return None;
    }

    let dx = (win_x as i64) - (mon_x as i64);
    let dy = (win_y as i64) - (mon_y as i64);

    let (rel_x, rel_y, crop_w, crop_h) = match coord_space {
        ScreenCoordSpace::Physical => (dx, dy, win_w as i64, win_h as i64),
        ScreenCoordSpace::Logical => {
            let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
                scale_factor as f64
            } else {
                1.0
            };
            (
                (dx as f64 * scale).round() as i64,
                (dy as f64 * scale).round() as i64,
                (win_w as f64 * scale).round() as i64,
                (win_h as f64 * scale).round() as i64,
            )
        }
    };

    let max_w = mon_w as i64;
    let max_h = mon_h as i64;

    let x0 = rel_x.clamp(0, max_w);
    let y0 = rel_y.clamp(0, max_h);
    let x1 = (rel_x + crop_w).clamp(0, max_w);
    let y1 = (rel_y + crop_h).clamp(0, max_h);

    if x1 <= x0 || y1 <= y0 {
        return None;
    }

    Some((x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32))
}

/// Compute unscaled 1:1 monitor-relative crop bounds `(x, y, width, height)` when window and
/// monitor bounds already share the same coordinate unit.
///
/// Used by `capture_window_via_monitor_crop` on Windows (both physical) and macOS (both logical),
/// where `xcap::Monitor::capture_region` accepts coordinates in the same native unit as
/// `window.x()/y()/width()/height()` and `monitor.x()/y()/width()/height()`.
#[allow(clippy::too_many_arguments)]
#[cfg_attr(target_os = "linux", allow(dead_code))]
fn compute_same_unit_monitor_relative_crop(
    win_x: i32,
    win_y: i32,
    win_w: u32,
    win_h: u32,
    mon_x: i32,
    mon_y: i32,
    mon_w: u32,
    mon_h: u32,
) -> Option<(u32, u32, u32, u32)> {
    compute_monitor_relative_window_crop_in_space(
        win_x,
        win_y,
        win_w,
        win_h,
        mon_x,
        mon_y,
        mon_w,
        mon_h,
        1.0,
        ScreenCoordSpace::Physical,
    )
}

/// Result of computing a physical-pixel fallback monitor crop: `((x, y, w, h), (clipped_left, clipped_top))`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
type FallbackMonitorCrop = ((u32, u32, u32, u32), (u32, u32));

/// Compute physical-pixel monitor-relative crop bounds and `(clipped_left, clipped_top)` when
/// window bounds (`win_*`) are physical pixels while monitor bounds (`mon_*`) are reported in
/// logical units scaled by `scale_factor` (Linux X11 `xcap` convention).
#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn compute_linux_physical_monitor_relative_crop(
    win_x: i32,
    win_y: i32,
    win_w: u32,
    win_h: u32,
    mon_x: i32,
    mon_y: i32,
    mon_w: u32,
    mon_h: u32,
    scale_factor: f32,
) -> Option<FallbackMonitorCrop> {
    if win_w == 0 || win_h == 0 || mon_w == 0 || mon_h == 0 {
        return None;
    }

    let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor as f64
    } else {
        1.0
    };
    let phys_mon_x = (mon_x as f64 * scale).round() as i64;
    let phys_mon_y = (mon_y as f64 * scale).round() as i64;
    let phys_mon_w = ((mon_w as f64) * scale).round().clamp(1.0, u32::MAX as f64) as i64;
    let phys_mon_h = ((mon_h as f64) * scale).round().clamp(1.0, u32::MAX as f64) as i64;

    let rel_x = (win_x as i64) - phys_mon_x;
    let rel_y = (win_y as i64) - phys_mon_y;

    let x0 = rel_x.clamp(0, phys_mon_w);
    let y0 = rel_y.clamp(0, phys_mon_h);
    let x1 = (rel_x + win_w as i64).clamp(0, phys_mon_w);
    let y1 = (rel_y + win_h as i64).clamp(0, phys_mon_h);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }

    let clipped_left = (phys_mon_x - win_x as i64).clamp(0, u32::MAX as i64) as u32;
    let clipped_top = (phys_mon_y - win_y as i64).clamp(0, u32::MAX as i64) as u32;

    Some((
        (x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32),
        (clipped_left, clipped_top),
    ))
}

fn capture_window_via_monitor_crop(
    target: &Window,
) -> Result<(image::RgbaImage, (u32, u32)), String> {
    let win_x = target.x().map_err(|e| format!("window.x(): {e}"))?;
    let win_y = target.y().map_err(|e| format!("window.y(): {e}"))?;
    let win_w = target.width().map_err(|e| format!("window.width(): {e}"))?;
    let win_h = target
        .height()
        .map_err(|e| format!("window.height(): {e}"))?;

    let monitor = target
        .current_monitor()
        .map_err(|e| format!("window.current_monitor(): {e}"))?;
    let mon_x = monitor.x().unwrap_or(0);
    let mon_y = monitor.y().unwrap_or(0);
    let mon_w = monitor
        .width()
        .map_err(|e| format!("monitor.width(): {e}"))?;
    let mon_h = monitor
        .height()
        .map_err(|e| format!("monitor.height(): {e}"))?;
    let scale_factor = monitor.scale_factor().unwrap_or(1.0);

    #[cfg(target_os = "linux")]
    {
        // On Linux/X11, `xcap::Monitor::x/y/width/height` are divided by `scale_factor` (logical)
        // while `Window::x/y/width/height` and `Monitor::capture_image()` are physical pixels.
        // Convert monitor bounds to physical pixels and crop from the physical monitor capture
        // directly (avoiding xcap's logical-vs-physical `capture_region` mismatch on HiDPI).
        let ((crop_x, crop_y, crop_w, crop_h), (clipped_left, clipped_top)) =
            compute_linux_physical_monitor_relative_crop(
                win_x,
                win_y,
                win_w,
                win_h,
                mon_x,
                mon_y,
                mon_w,
                mon_h,
                scale_factor,
            )
            .ok_or_else(|| {
                format!(
                    "window bounds ({win_x}, {win_y}, {win_w}x{win_h}) do not overlap monitor ({mon_x}, {mon_y}, {mon_w}x{mon_h}, scale={scale_factor})"
                )
            })?;

        debug!(
            "Fallback Linux physical monitor crop: x={}, y={}, w={}, h={} (scale={}, win=({}, {}) {}x{}, mon_logical=({}, {}) {}x{})",
            crop_x, crop_y, crop_w, crop_h, scale_factor, win_x, win_y, win_w, win_h, mon_x, mon_y, mon_w, mon_h
        );
        let raw_mon = monitor
            .capture_image()
            .map_err(|e| format!("monitor.capture_image(): {e}"))?;
        let actual_w = raw_mon.width();
        let actual_h = raw_mon.height();
        let x0 = crop_x.min(actual_w);
        let y0 = crop_y.min(actual_h);
        let x1 = crop_x.saturating_add(crop_w).min(actual_w);
        let y1 = crop_y.saturating_add(crop_h).min(actual_h);
        if x1 <= x0 || y1 <= y0 {
            return Err(format!(
                "computed physical fallback crop ({crop_x}, {crop_y}, {crop_w}x{crop_h}) lies outside captured monitor ({actual_w}x{actual_h})"
            ));
        }
        let cropped = image::imageops::crop_imm(&raw_mon, x0, y0, x1 - x0, y1 - y0).to_image();
        Ok((cropped, (clipped_left, clipped_top)))
    }

    #[cfg(not(target_os = "linux"))]
    {
        // On Windows (physical) and macOS (logical), `xcap::Monitor::capture_region` expects
        // coordinates in the same unit as monitor.width()/height() and window.x()/y()/width()/height().
        let (crop_x, crop_y, crop_w, crop_h) = compute_same_unit_monitor_relative_crop(
            win_x, win_y, win_w, win_h, mon_x, mon_y, mon_w, mon_h,
        )
        .ok_or_else(|| {
            format!(
                "window bounds ({win_x}, {win_y}, {win_w}x{win_h}) do not overlap monitor ({mon_x}, {mon_y}, {mon_w}x{mon_h})"
            )
        })?;

        debug!(
            "Fallback monitor-region crop: x={}, y={}, w={}, h={} (scale={}, win=({}, {}) {}x{}, mon=({}, {}) {}x{})",
            crop_x, crop_y, crop_w, crop_h, scale_factor, win_x, win_y, win_w, win_h, mon_x, mon_y, mon_w, mon_h
        );
        let raw = monitor
            .capture_region(crop_x, crop_y, crop_w, crop_h)
            .map_err(|e| format!("monitor.capture_region(): {e}"))?;

        // Track left/top clipping offset if the window extended past the monitor's origin edge.
        let clip_scale = match platform_screen_coord_space() {
            ScreenCoordSpace::Physical => 1.0,
            ScreenCoordSpace::Logical => {
                if scale_factor.is_finite() && scale_factor > 0.0 {
                    scale_factor as f64
                } else {
                    1.0
                }
            }
        };
        let clipped_left =
            (((mon_x as i64) - (win_x as i64)).max(0) as f64 * clip_scale).round() as u32;
        let clipped_top =
            (((mon_y as i64) - (win_y as i64)).max(0) as f64 * clip_scale).round() as u32;

        Ok((raw, (clipped_left, clipped_top)))
    }
}

struct RawWindowCapture {
    image: DynamicImage,
    capture_method: CaptureMethod,
    warnings: Vec<String>,
    fallback_crop_offset: (u32, u32),
}

enum DirectCaptureOutcome {
    Ok(image::RgbaImage),
    TimedOut { timeout_ms: u64 },
    Failed(xcap::XCapError),
}

fn is_xcap_timeout_error(err: &xcap::XCapError) -> bool {
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("timed out") || msg.contains("timeout")
}

/// RAII guard ensuring `IN_FLIGHT_CAPTURE_WORKERS` is decremented when a spawned worker exits.
struct CaptureWorkerGuard;

impl Drop for CaptureWorkerGuard {
    fn drop(&mut self) {
        IN_FLIGHT_CAPTURE_WORKERS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Reserve a worker slot up to `MAX_TIMED_OUT_CAPTURE_WORKERS` lock-free.
fn try_acquire_capture_worker_slot() -> bool {
    let mut current = IN_FLIGHT_CAPTURE_WORKERS.load(Ordering::Acquire);
    loop {
        if current >= MAX_TIMED_OUT_CAPTURE_WORKERS {
            return false;
        }
        match IN_FLIGHT_CAPTURE_WORKERS.compare_exchange_weak(
            current,
            current + 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return true,
            Err(actual) => current = actual,
        }
    }
}

/// Pure-safe bounded-timeout capture attempt using `std::thread::spawn` + `mpsc::sync_channel(1)`
/// + `rx.recv_timeout(timeout)` with an `AtomicUsize` cap on in-flight workers.
fn capture_image_spawned_with_timeout(
    target: &Window,
    timeout: Duration,
    reported_timeout_ms: u64,
) -> DirectCaptureOutcome {
    if !try_acquire_capture_worker_slot() {
        warn!(
            "Skipping capture worker spawn because {} timed-out capture workers are still in-flight",
            MAX_TIMED_OUT_CAPTURE_WORKERS
        );
        return DirectCaptureOutcome::TimedOut {
            timeout_ms: reported_timeout_ms,
        };
    }

    let cloned_target = target.clone();
    let (tx, rx) = mpsc::sync_channel(1);

    let spawn_res = std::thread::Builder::new()
        .name("rgc-window-capture".to_string())
        .spawn(move || {
            let _guard = CaptureWorkerGuard;
            let res = cloned_target.capture_image();
            let _ = tx.send(res);
        });

    if let Err(err) = spawn_res {
        IN_FLIGHT_CAPTURE_WORKERS.fetch_sub(1, Ordering::AcqRel);
        warn!("Failed to spawn capture timeout worker thread: {err}; falling back to direct call");
        return match target.capture_image() {
            Ok(img) => DirectCaptureOutcome::Ok(img),
            Err(e) if is_xcap_timeout_error(&e) => DirectCaptureOutcome::TimedOut {
                timeout_ms: reported_timeout_ms,
            },
            Err(e) => DirectCaptureOutcome::Failed(e),
        };
    }

    match rx.recv_timeout(timeout) {
        Ok(Ok(img)) => DirectCaptureOutcome::Ok(img),
        Ok(Err(e)) if is_xcap_timeout_error(&e) => DirectCaptureOutcome::TimedOut {
            timeout_ms: reported_timeout_ms,
        },
        Ok(Err(e)) => DirectCaptureOutcome::Failed(e),
        Err(mpsc::RecvTimeoutError::Timeout) => DirectCaptureOutcome::TimedOut {
            timeout_ms: reported_timeout_ms,
        },
        Err(mpsc::RecvTimeoutError::Disconnected) => DirectCaptureOutcome::Failed(
            xcap::XCapError::new("window capture worker terminated unexpectedly"),
        ),
    }
}

/// Capture raw RGBA image from `target` respecting `timeout_ms`.
///
/// - When `timeout_ms == DEFAULT_CAPTURE_TIMEOUT_MS` (3000ms), borrows `&Window` directly with
///   zero `.clone()` or thread spawn so xcap's `WINDOW_GRAPHICS_CAPTURE_ITEM` cache stays warm.
/// - When `timeout_ms < 3000ms`, enforces the shorter deadline via bounded worker thread.
/// - When `timeout_ms > 3000ms`, retries on xcap timeout errors while deadline remains.
fn capture_image_with_timeout(target: &Window, timeout_ms: u64) -> DirectCaptureOutcome {
    let clamped_ms = timeout_ms.clamp(MIN_CAPTURE_TIMEOUT_MS, MAX_CAPTURE_TIMEOUT_MS);

    if clamped_ms == DEFAULT_CAPTURE_TIMEOUT_MS {
        return match target.capture_image() {
            Ok(img) => DirectCaptureOutcome::Ok(img),
            Err(e) if is_xcap_timeout_error(&e) => DirectCaptureOutcome::TimedOut {
                timeout_ms: clamped_ms,
            },
            Err(e) => DirectCaptureOutcome::Failed(e),
        };
    }

    if clamped_ms < DEFAULT_CAPTURE_TIMEOUT_MS {
        return capture_image_spawned_with_timeout(
            target,
            Duration::from_millis(clamped_ms),
            clamped_ms,
        );
    }

    // timeout_ms > 3000ms: retry direct capture while time budget remains.
    let start = Instant::now();
    let deadline = Duration::from_millis(clamped_ms);
    loop {
        let elapsed = start.elapsed();
        if elapsed >= deadline {
            return DirectCaptureOutcome::TimedOut {
                timeout_ms: clamped_ms,
            };
        }
        let remaining = deadline.saturating_sub(elapsed);

        let attempt = if remaining >= Duration::from_millis(DEFAULT_CAPTURE_TIMEOUT_MS) {
            match target.capture_image() {
                Ok(img) => DirectCaptureOutcome::Ok(img),
                Err(e) if is_xcap_timeout_error(&e) => DirectCaptureOutcome::TimedOut {
                    timeout_ms: clamped_ms,
                },
                Err(e) => DirectCaptureOutcome::Failed(e),
            }
        } else {
            capture_image_spawned_with_timeout(target, remaining, clamped_ms)
        };

        match attempt {
            DirectCaptureOutcome::Ok(img) => return DirectCaptureOutcome::Ok(img),
            DirectCaptureOutcome::Failed(e) => return DirectCaptureOutcome::Failed(e),
            DirectCaptureOutcome::TimedOut { .. } => {
                let elapsed = start.elapsed();
                if elapsed >= deadline {
                    return DirectCaptureOutcome::TimedOut {
                        timeout_ms: clamped_ms,
                    };
                }
                let backoff = CAPTURE_RETRY_BACKOFF.min(deadline.saturating_sub(elapsed));
                if !backoff.is_zero() {
                    std::thread::sleep(backoff);
                }
            }
        }
    }
}

fn capture_target_image(
    target: &Window,
    no_fallback: bool,
    capture_timeout_ms: u64,
) -> Result<RawWindowCapture, CaptureError> {
    match capture_image_with_timeout(target, capture_timeout_ms) {
        DirectCaptureOutcome::Ok(raw) => Ok(RawWindowCapture {
            image: DynamicImage::ImageRgba8(raw),
            capture_method: CaptureMethod::DirectWindow,
            warnings: Vec::new(),
            fallback_crop_offset: (0, 0),
        }),
        DirectCaptureOutcome::TimedOut { timeout_ms } => {
            if no_fallback {
                warn!(
                    "Direct window capture timed out after {timeout_ms} ms; fallback disabled by --no-fallback"
                );
                return Err(CaptureError::CaptureTimeout { timeout_ms });
            }
            warn!(
                "Direct window capture timed out after {timeout_ms} ms; falling back to monitor-region crop"
            );
            match capture_window_via_monitor_crop(target) {
                Ok((raw, clip_offset)) => {
                    let warning = format!(
                        "Direct window capture timed out after {timeout_ms} ms; fell back to monitor-region crop. Captured image may include occluding windows or overlays."
                    );
                    Ok(RawWindowCapture {
                        image: DynamicImage::ImageRgba8(raw),
                        capture_method: CaptureMethod::MonitorCropFallback,
                        warnings: vec![warning],
                        fallback_crop_offset: clip_offset,
                    })
                }
                Err(fallback_err) => {
                    warn!("Monitor-region crop fallback also failed after timeout: {fallback_err}");
                    Err(CaptureError::CaptureTimeout { timeout_ms })
                }
            }
        }
        DirectCaptureOutcome::Failed(err) => {
            if no_fallback {
                warn!("Direct window capture failed ({err}); fallback disabled by --no-fallback");
                return Err(CaptureError::WindowCaptureFailedNoFallback(err));
            }
            warn!("Direct window capture failed ({err}); falling back to monitor-region crop");
            match capture_window_via_monitor_crop(target) {
                Ok((raw, clip_offset)) => {
                    let warning = format!(
                        "Direct window capture failed ({err}); fell back to monitor-region crop. Captured image may include occluding windows or overlays."
                    );
                    Ok(RawWindowCapture {
                        image: DynamicImage::ImageRgba8(raw),
                        capture_method: CaptureMethod::MonitorCropFallback,
                        warnings: vec![warning],
                        fallback_crop_offset: clip_offset,
                    })
                }
                Err(fallback_err) => {
                    warn!("Monitor-region crop fallback also failed: {fallback_err}");
                    Err(CaptureError::WindowCaptureFailed(err))
                }
            }
        }
    }
}

/// Persistent short-TTL cache holding live `Arc<xcap::Window>` handles by window ID so xcap's
/// internal `WINDOW_GRAPHICS_CAPTURE_ITEM` cache stays warm across consecutive MCP / `--stdio`
/// calls without holding the global mutex across blocking OS capture calls.
type CachedHandleLookup<W> = (Option<(u32, Arc<W>)>, Vec<Arc<W>>);

struct WindowHandleCache<W = Window> {
    windows: HashMap<u32, (Arc<W>, Instant)>,
    selector_to_id: HashMap<WindowSelector, (u32, Instant)>,
}

impl<W> Default for WindowHandleCache<W> {
    fn default() -> Self {
        Self {
            windows: HashMap::new(),
            selector_to_id: HashMap::new(),
        }
    }
}

impl<W> WindowHandleCache<W> {
    fn prune_expired(&mut self, now: Instant) -> Vec<Arc<W>> {
        let mut evicted = Vec::new();
        self.windows.retain(|_, (handle, ts)| {
            if now.saturating_duration_since(*ts) < WINDOW_CACHE_TTL {
                true
            } else {
                evicted.push(Arc::clone(handle));
                false
            }
        });
        self.selector_to_id
            .retain(|_, (_, ts)| now.saturating_duration_since(*ts) < WINDOW_CACHE_TTL);
        evicted
    }

    fn evict_capacity_if_needed(&mut self) -> Vec<Arc<W>> {
        let mut evicted = Vec::new();
        while self.windows.len() >= MAX_CACHED_WINDOWS {
            if let Some(oldest_id) = self
                .windows
                .iter()
                .min_by_key(|(_, (_, ts))| *ts)
                .map(|(id, _)| *id)
            {
                if let Some((handle, _)) = self.windows.remove(&oldest_id) {
                    evicted.push(handle);
                }
                self.selector_to_id.retain(|_, (id, _)| *id != oldest_id);
            } else {
                break;
            }
        }
        evicted
    }

    fn evict_selector_capacity_if_needed(&mut self) {
        while self.selector_to_id.len() >= MAX_SELECTOR_CACHE_ENTRIES {
            if let Some(oldest_selector) = self
                .selector_to_id
                .iter()
                .min_by_key(|(_, (_, ts))| *ts)
                .map(|(sel, _)| sel.clone())
            {
                self.selector_to_id.remove(&oldest_selector);
            } else {
                break;
            }
        }
    }

    fn insert_entry(
        &mut self,
        id: u32,
        selector: WindowSelector,
        handle: Arc<W>,
        now: Instant,
    ) -> Vec<Arc<W>> {
        let mut evicted = self.prune_expired(now);
        if !self.windows.contains_key(&id) {
            evicted.extend(self.evict_capacity_if_needed());
        }
        if let Some((old, _)) = self.windows.insert(id, (handle, now)) {
            evicted.push(old);
        }

        if !self.selector_to_id.contains_key(&selector) {
            self.evict_selector_capacity_if_needed();
        }
        self.selector_to_id.insert(selector, (id, now));
        evicted
    }

    fn resolve_cached_id(
        &mut self,
        selector: &WindowSelector,
        now: Instant,
    ) -> (Option<u32>, Vec<Arc<W>>) {
        let evicted = self.prune_expired(now);
        if let Some(id) = selector.direct_target_id() {
            if self.windows.contains_key(&id) {
                return (Some(id), evicted);
            }
        }
        if let Some(&(id, _)) = self.selector_to_id.get(selector) {
            if self.windows.contains_key(&id) {
                return (Some(id), evicted);
            }
        }
        (None, evicted)
    }

    fn resolve_cached_handle(
        &mut self,
        selector: &WindowSelector,
        now: Instant,
    ) -> CachedHandleLookup<W> {
        let (cached_id, evicted) = self.resolve_cached_id(selector, now);
        let hit = cached_id.and_then(|id| {
            self.windows
                .get(&id)
                .map(|(handle, _)| (id, Arc::clone(handle)))
        });
        (hit, evicted)
    }

    fn refresh_ttl(&mut self, id: u32, selector: &WindowSelector, now: Instant) {
        if let Some((_, ts)) = self.windows.get_mut(&id) {
            *ts = now;
        }
        if let Some((_, ts)) = self.selector_to_id.get_mut(selector) {
            *ts = now;
        }
    }

    fn evict(&mut self, id: u32, selector: &WindowSelector) -> Option<Arc<W>> {
        let removed = self.windows.remove(&id).map(|(handle, _)| handle);
        self.selector_to_id.remove(selector);
        self.selector_to_id.retain(|_, (mapped, _)| *mapped != id);
        removed
    }

    fn evict_selector_on_minimized(&mut self, selector: &WindowSelector) {
        if selector.direct_target_id().is_none() {
            self.selector_to_id.remove(selector);
        }
    }
}

static GLOBAL_WINDOW_CACHE: OnceLock<Mutex<WindowHandleCache>> = OnceLock::new();

fn window_handle_cache() -> &'static Mutex<WindowHandleCache> {
    GLOBAL_WINDOW_CACHE.get_or_init(|| Mutex::new(WindowHandleCache::default()))
}

fn lock_window_cache() -> MutexGuard<'static, WindowHandleCache> {
    window_handle_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Compute non-transparent bounding box and client area inset to trim system drop shadows and titlebars.
pub fn calculate_client_area_bounds(
    rgba: &image::RgbaImage,
    scale_factor: f32,
    remove_titlebar: bool,
) -> (u32, u32, u32, u32) {
    let (w, h) = (rgba.width(), rgba.height());
    if w == 0 || h == 0 {
        return (0, 0, w, h);
    }

    // 1. Detect non-transparent content boundary using edge-shrink scan
    let stride = (w as usize) * 4;
    let raw = rgba.as_raw();

    // Find top-most row with alpha >= 32
    let mut min_y = h;
    for y in 0..h {
        let row = &raw[(y as usize) * stride..((y as usize) + 1) * stride];
        if row.chunks_exact(4).any(|px| px[3] >= 32) {
            min_y = y;
            break;
        }
    }

    if min_y == h {
        return (0, 0, w, h);
    }

    // Find bottom-most row with alpha >= 32
    let mut max_y = min_y;
    for y in (min_y..h).rev() {
        let row = &raw[(y as usize) * stride..((y as usize) + 1) * stride];
        if row.chunks_exact(4).any(|px| px[3] >= 32) {
            max_y = y;
            break;
        }
    }

    // Find left-most and right-most x across min_y..=max_y
    let mut min_x = w;
    let mut max_x = 0;
    for y in min_y..=max_y {
        let row = &raw[(y as usize) * stride..((y as usize) + 1) * stride];
        // Scan left edge only up to current min_x
        for (x, px) in row.chunks_exact(4).enumerate().take(min_x as usize) {
            if px[3] >= 32 {
                min_x = x as u32;
                break;
            }
        }
        // Scan right edge only down to current max_x
        for (x_offset, px) in row.chunks_exact(4).rev().enumerate() {
            let x = (w - 1).saturating_sub(x_offset as u32);
            if x <= max_x {
                break;
            }
            if px[3] >= 32 {
                max_x = x;
                break;
            }
        }
    }

    let (content_x, content_y, content_w, content_h) = if min_x <= max_x && min_y <= max_y {
        let cw = (max_x - min_x + 1).max(1);
        let ch = (max_y - min_y + 1).max(1);
        (min_x, min_y, cw, ch)
    } else {
        (0, 0, w, h)
    };

    // 2. Optionally remove standard OS window titlebar if requested
    if remove_titlebar {
        // Standard Windows/macOS titlebar height is ~32px scaled
        let titlebar_h = ((32.0 * scale_factor).round() as u32).min(content_h.saturating_sub(40));
        (
            content_x,
            content_y + titlebar_h,
            content_w,
            content_h.saturating_sub(titlebar_h).max(1),
        )
    } else {
        (content_x, content_y, content_w, content_h)
    }
}

/// Essential monitor geometry and DPI scale for multi-monitor window resolution.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MonitorBounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f32,
    pub is_primary: bool,
}

/// Determine the most appropriate monitor DPI scale factor for a window in an explicit coordinate space.
///
/// - In [`ScreenCoordSpace::Physical`] (Windows), both window and monitor bounds are in physical pixels
///   and overlap is computed directly without dividing `m.width` / `m.height` by `scale_factor`.
/// - In [`ScreenCoordSpace::Logical`] (macOS), monitor physical dimensions are divided by `scale_factor`
///   to obtain logical desktop extents before intersecting with logical window coordinates.
pub fn find_best_monitor_scale_factor_in_space(
    monitors: &[MonitorBounds],
    win_x: i32,
    win_y: i32,
    win_w: u32,
    win_h: u32,
    coord_space: ScreenCoordSpace,
) -> f32 {
    if monitors.is_empty() {
        return 1.0;
    }

    // Both `MonitorBounds` and `win_x/y/w/h` are already normalized into `coord_space`
    // (physical pixels on Windows/Linux, logical points on macOS — xcap::Monitor::width/height
    // on macOS already returns logical points, so we must NOT divide by scale_factor again).
    let monitor_extent = |m: &MonitorBounds| -> (i64, i64) {
        let _ = coord_space;
        (m.width as i64, m.height as i64)
    };

    let mut best_overlap_area: u64 = 0;
    let mut best_overlap_scale = None;

    let win_x64 = win_x as i64;
    let win_y64 = win_y as i64;
    let win_r = win_x64 + (win_w as i64);
    let win_b = win_y64 + (win_h as i64);

    for m in monitors {
        let (ext_w, ext_h) = monitor_extent(m);
        let mon_x = m.x as i64;
        let mon_y = m.y as i64;
        let mon_r = mon_x + ext_w;
        let mon_b = mon_y + ext_h;

        let overlap_x0 = mon_x.max(win_x64);
        let overlap_y0 = mon_y.max(win_y64);
        let overlap_x1 = mon_r.min(win_r);
        let overlap_y1 = mon_b.min(win_b);

        if overlap_x1 > overlap_x0 && overlap_y1 > overlap_y0 {
            let area = (overlap_x1 - overlap_x0) as u64 * (overlap_y1 - overlap_y0) as u64;
            if area > best_overlap_area {
                best_overlap_area = area;
                best_overlap_scale = Some(m.scale_factor);
            }
        }
    }

    if let Some(scale) = best_overlap_scale {
        return if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
    }

    // Fallback 1: Test point containment of window center
    let center_x = win_x64 + (win_w as i64) / 2;
    let center_y = win_y64 + (win_h as i64) / 2;

    for m in monitors {
        let (ext_w, ext_h) = monitor_extent(m);
        let mon_x = m.x as i64;
        let mon_y = m.y as i64;

        if center_x >= mon_x
            && center_x < mon_x + ext_w
            && center_y >= mon_y
            && center_y < mon_y + ext_h
        {
            return if m.scale_factor.is_finite() && m.scale_factor > 0.0 {
                m.scale_factor
            } else {
                1.0
            };
        }
    }

    // Fallback 2: Primary monitor
    if let Some(primary) = monitors.iter().find(|m| m.is_primary) {
        if primary.scale_factor.is_finite() && primary.scale_factor > 0.0 {
            return primary.scale_factor;
        }
    }

    // Fallback 3: First monitor or 1.0
    monitors
        .first()
        .map(|m| {
            if m.scale_factor.is_finite() && m.scale_factor > 0.0 {
                m.scale_factor
            } else {
                1.0
            }
        })
        .unwrap_or(1.0)
}

/// Determine the most appropriate monitor DPI scale factor for a window given its geometry
/// using the current platform's native coordinate space.
pub fn find_best_monitor_scale_factor(
    monitors: &[MonitorBounds],
    win_x: i32,
    win_y: i32,
    win_w: u32,
    win_h: u32,
) -> f32 {
    find_best_monitor_scale_factor_in_space(
        monitors,
        win_x,
        win_y,
        win_w,
        win_h,
        platform_screen_coord_space(),
    )
}

/// Ensure a target window is not minimized before capture, optionally attempting explicit
/// programmatic restore (`--restore`) and waiting for non-minimized geometry within a bounded budget.
#[allow(clippy::too_many_arguments)]
fn ensure_window_not_minimized_with<R, P>(
    id: u32,
    title: &str,
    is_minimized: bool,
    restore: bool,
    capture_timeout_ms: u64,
    poll_interval: Duration,
    restore_fn: R,
    is_ready_fn: P,
) -> Result<Option<String>, CaptureError>
where
    R: FnOnce(u32, Duration) -> Result<(), crate::capture::win_uia_window::RestoreWindowError>,
    P: FnMut() -> bool,
{
    if !is_minimized {
        return Ok(None);
    }
    if !restore {
        return Err(CaptureError::WindowMinimized(id, title.to_string()));
    }

    let restore_budget = Duration::from_millis(capture_timeout_ms.clamp(
        MIN_CAPTURE_TIMEOUT_MS,
        crate::capture::win_uia_window::DEFAULT_RESTORE_MAX_WAIT_MS,
    ));
    let started = Instant::now();

    restore_fn(id, restore_budget).map_err(|err| CaptureError::WindowRestoreFailed {
        id,
        title: title.to_string(),
        reason: err.to_string(),
    })?;

    let remaining = restore_budget.saturating_sub(started.elapsed());
    if !crate::capture::win_uia_window::wait_until_window_restored(
        remaining,
        poll_interval,
        is_ready_fn,
    ) {
        return Err(CaptureError::WindowRestoreFailed {
            id,
            title: title.to_string(),
            reason: format!(
                "window remained minimized after restore request (waited {} ms)",
                restore_budget.as_millis()
            ),
        });
    }

    Ok(Some(format!(
        "Window #{id} ('{title}') was minimized and automatically restored via --restore."
    )))
}

/// Capture screenshot of an application window instance with explicit options.
pub fn capture_window_instance_with_options(
    target: &Window,
    region: Option<&Region>,
    options: WindowCaptureOptions,
) -> Result<CapturedWindow, CaptureError> {
    let is_minimized = target.is_minimized().unwrap_or(false);
    let title = target.title().unwrap_or_else(|_| "Untitled".to_string());
    let id = target.id().unwrap_or(0);

    let restore_warning = ensure_window_not_minimized_with(
        id,
        &title,
        is_minimized,
        options.restore,
        options.capture_timeout_ms,
        crate::capture::win_uia_window::RESTORE_POLL_INTERVAL,
        crate::capture::win_uia_window::restore_minimized_window,
        || {
            !target.is_minimized().unwrap_or(true)
                && target.width().unwrap_or(0) > 1
                && target.height().unwrap_or(0) > 1
        },
    )?;

    let win_x = target.x().unwrap_or(0);
    let win_y = target.y().unwrap_or(0);
    let win_w = target.width().unwrap_or(0);
    let win_h = target.height().unwrap_or(0);

    debug!(
        "Capturing window id={}, title={:?}, bounds=({}, {}) {}x{}, no_fallback={}, restore={}, timeout_ms={}",
        id, title, win_x, win_y, win_w, win_h, options.no_fallback, options.restore, options.capture_timeout_ms
    );
    let raw_capture =
        capture_target_image(target, options.no_fallback, options.capture_timeout_ms)?;
    let mut img = raw_capture.image;
    let capture_method = raw_capture.capture_method;
    let mut warnings = raw_capture.warnings;
    if let Some(warning) = restore_warning {
        warnings.insert(0, warning);
    }
    let fallback_crop_offset = raw_capture.fallback_crop_offset;

    // Fast path: query the window's containing monitor directly (avoids full monitor enumeration).
    let scale_factor = target
        .current_monitor()
        .ok()
        .and_then(|m| m.scale_factor().ok())
        .filter(|s| s.is_finite() && *s > 0.0)
        .unwrap_or_else(|| {
            get_monitors()
                .ok()
                .map(|monitors| {
                    let bounds: Vec<MonitorBounds> = monitors
                        .iter()
                        .map(|m| {
                            let raw_x = m.x().unwrap_or(0);
                            let raw_y = m.y().unwrap_or(0);
                            let raw_w = m.width().unwrap_or(0);
                            let raw_h = m.height().unwrap_or(0);
                            let scale = m.scale_factor().unwrap_or(1.0);
                            #[cfg(target_os = "linux")]
                            let (mx, my, mw, mh) = {
                                let (px, py, pw, ph) =
                                    crate::capture::screen::monitor_bounds_to_physical(
                                        raw_x, raw_y, raw_w, raw_h, scale,
                                    );
                                (
                                    px.clamp(i32::MIN as i64, i32::MAX as i64) as i32,
                                    py.clamp(i32::MIN as i64, i32::MAX as i64) as i32,
                                    pw,
                                    ph,
                                )
                            };
                            #[cfg(not(target_os = "linux"))]
                            let (mx, my, mw, mh) = (raw_x, raw_y, raw_w, raw_h);
                            MonitorBounds {
                                x: mx,
                                y: my,
                                width: mw,
                                height: mh,
                                scale_factor: scale,
                                is_primary: m.is_primary().unwrap_or(false),
                            }
                        })
                        .collect();
                    find_best_monitor_scale_factor(&bounds, win_x, win_y, win_w, win_h)
                })
                .unwrap_or(1.0)
        });

    let mut base_crop_offset = fallback_crop_offset;

    // Apply client-only trimming if requested (borrow RGBA zero-copy when already RGBA8)
    if options.client_only {
        let rgba_cow = crate::transform::borrow_or_convert_rgba8(&img);
        let (cx, cy, cw, ch) = calculate_client_area_bounds(&rgba_cow, scale_factor, true);
        let (orig_w, orig_h) = (rgba_cow.width(), rgba_cow.height());
        drop(rgba_cow);
        if (cx, cy, cw, ch) != (0, 0, orig_w, orig_h) {
            debug!(
                "Applying client-only trim: x={}, y={}, w={}, h={}",
                cx, cy, cw, ch
            );
            let cropped = image::imageops::crop_imm(&img, cx, cy, cw, ch).to_image();
            img = DynamicImage::ImageRgba8(cropped);
            base_crop_offset = (base_crop_offset.0 + cx, base_crop_offset.1 + cy);
        }
    }

    if let Some(r) = region {
        let actual_w = img.width();
        let actual_h = img.height();
        let (rx, ry, rw, rh) =
            resolve_crop_region(r, options.coords, scale_factor, actual_w, actual_h)?;
        debug!(
            "Cropping window image to region: x={}, y={}, w={}, h={} (coords={:?}, scale={})",
            rx, ry, rw, rh, options.coords, scale_factor
        );
        let cropped = image::imageops::crop_imm(&img, rx, ry, rw, rh).to_image();
        Ok(CapturedWindow {
            window_id: id,
            image: DynamicImage::ImageRgba8(cropped),
            scale_factor,
            crop_offset: (base_crop_offset.0 + rx, base_crop_offset.1 + ry),
            window_origin: (win_x, win_y),
            capture_method,
            warnings,
        })
    } else {
        Ok(CapturedWindow {
            window_id: id,
            image: img,
            scale_factor,
            crop_offset: base_crop_offset,
            window_origin: (win_x, win_y),
            capture_method,
            warnings,
        })
    }
}

/// Find the currently focused/active desktop window.
/// Scans desktop windows for one reporting `is_focused() == Ok(true)` and not minimized.
pub fn find_active_window(windows: &[Window]) -> Result<&Window, CaptureError> {
    for w in windows {
        if w.is_focused().unwrap_or(false) && !w.is_minimized().unwrap_or(false) {
            let width = w.width().unwrap_or(0);
            let height = w.height().unwrap_or(0);
            if width > 0 && height > 0 {
                return Ok(w);
            }
        }
    }
    Err(CaptureError::ActiveWindowNotFound)
}

/// Capture screenshot of the currently active/focused window with explicit options.
pub fn capture_active_window_with_opts(
    region: Option<&Region>,
    options: WindowCaptureOptions,
) -> Result<CapturedWindow, CaptureError> {
    let windows = get_windows()?;
    let target = find_active_window(&windows)?;
    capture_window_instance_with_options(target, region, options)
}

/// Capture screenshot of an application window resolved by a deterministic [`WindowSelector`].
///
/// When `options.use_window_cache` is true (e.g. MCP / `--stdio` persistent sessions) and
/// `!selector.require_unique`, reuses a short-TTL (`3s`) handle cache borrowing `&Window` without
/// cloning/dropping so xcap's WGC `GraphicsCaptureItem` stays warm across consecutive captures.
pub fn capture_window_by_selector(
    selector: &WindowSelector,
    region: Option<&Region>,
    options: WindowCaptureOptions,
) -> Result<CapturedWindow, CaptureError> {
    let allow_cache = options.use_window_cache && !selector.require_unique;

    if allow_cache {
        let now = Instant::now();
        let (cached_hit, expired_handles) = {
            let mut guard = lock_window_cache();
            guard.resolve_cached_handle(selector, now)
        };
        // Drop evicted handles strictly outside `GLOBAL_WINDOW_CACHE` lock to avoid blocking
        // other callers on xcap's global `WINDOW_GRAPHICS_CAPTURE_ITEM` mutex.
        drop(expired_handles);

        if let Some((cached_id, cached_win)) = cached_hit {
            match capture_window_instance_with_options(&cached_win, region, options) {
                Ok(captured) => {
                    let mut guard = lock_window_cache();
                    guard.refresh_ttl(cached_id, selector, Instant::now());
                    return Ok(captured);
                }
                Err(CaptureError::WindowMinimized(id, title)) => {
                    let mut guard = lock_window_cache();
                    guard.evict_selector_on_minimized(selector);
                    return Err(CaptureError::WindowMinimized(id, title));
                }
                Err(CaptureError::WindowRestoreFailed { id, title, reason }) => {
                    let evicted = {
                        let mut guard = lock_window_cache();
                        guard.evict(cached_id, selector)
                    };
                    drop(evicted);
                    return Err(CaptureError::WindowRestoreFailed { id, title, reason });
                }
                // Non-staleness errors must return immediately instead of triggering redundant
                // re-enumeration and a second full capture timeout.
                Err(
                    e @ (CaptureError::CaptureTimeout { .. }
                    | CaptureError::WindowCaptureFailedNoFallback(_)
                    | CaptureError::RegionOutOfBounds { .. }
                    | CaptureError::InvalidScaleFactor(_)),
                ) => {
                    return Err(e);
                }
                Err(_) => {
                    debug!(
                        "Cached window handle id={} failed or went stale; evicting and refreshing",
                        cached_id
                    );
                    let evicted = {
                        let mut guard = lock_window_cache();
                        guard.evict(cached_id, selector)
                    };
                    drop(evicted);
                }
            }
        }

        let mut windows = get_windows()?;
        let selected_idx = select_window_index_generic(&windows, selector)?;
        let target = windows.swap_remove(selected_idx);
        let id = target.id().unwrap_or(0);
        drop(windows);

        let arc_target = Arc::new(target);
        let res = capture_window_instance_with_options(&arc_target, region, options);
        if res.is_ok() && id != 0 {
            let evicted = {
                let mut guard = lock_window_cache();
                guard.insert_entry(id, selector.clone(), arc_target, Instant::now())
            };
            drop(evicted);
        }
        return res;
    }

    let windows = get_windows()?;
    let target = select_window(&windows, selector)?;
    capture_window_instance_with_options(target, region, options)
}

/// Wait until an application window matching `selector` appears, is not minimized, and can be captured,
/// or until `timeout` expires, with explicit capture options.
pub fn wait_for_window_by_selector(
    selector: &WindowSelector,
    region: Option<&Region>,
    options: WindowCaptureOptions,
    timeout: Duration,
    interval: Duration,
) -> Result<CapturedWindow, CaptureError> {
    let start_time = Instant::now();
    let poll_interval = interval.max(Duration::from_millis(50));

    loop {
        let remaining_ms = timeout
            .saturating_sub(start_time.elapsed())
            .as_millis()
            .min(u64::MAX as u128) as u64;
        let mut attempt_opts = options;
        if remaining_ms > 0 {
            attempt_opts.capture_timeout_ms =
                attempt_opts.capture_timeout_ms.min(remaining_ms.max(100));
        }

        match capture_window_by_selector(selector, region, attempt_opts) {
            Ok(captured) => return Ok(captured),
            // Immediately propagate non-transient / configuration errors rather than retrying until timeout.
            Err(
                e @ (CaptureError::AmbiguousWindowMatch { .. }
                | CaptureError::RegionOutOfBounds { .. }
                | CaptureError::InvalidScaleFactor(_)
                | CaptureError::WindowRestoreFailed { .. }
                | CaptureError::ListWindowsFailed(_)
                | CaptureError::WindowCaptureFailedNoFallback(_)),
            ) => return Err(e),
            Err(e) => {
                let remaining = timeout.saturating_sub(start_time.elapsed());
                if remaining.is_zero() {
                    return Err(e);
                }
                std::thread::sleep(poll_interval.min(remaining));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_capture_window_nonexistent() {
        let err = capture_window_by_selector(
            &WindowSelector::from_query("nonexistent_test_window_query_123456"),
            None,
            WindowCaptureOptions::default(),
        )
        .unwrap_err();
        match err {
            CaptureError::WindowNotFound(_) | CaptureError::ListWindowsFailed(_) => {}
            other => panic!("Expected WindowNotFound or ListWindowsFailed, got: {other:?}"),
        }
    }

    #[test]
    fn test_wait_for_window_timeout_nonexistent() {
        let err = wait_for_window_by_selector(
            &WindowSelector::from_query("nonexistent_test_window_query_123456"),
            None,
            WindowCaptureOptions::default(),
            Duration::from_millis(50),
            Duration::from_millis(10),
        )
        .unwrap_err();
        match err {
            CaptureError::WindowNotFound(_) | CaptureError::ListWindowsFailed(_) => {}
            other => panic!("Expected WindowNotFound or ListWindowsFailed, got: {other:?}"),
        }
    }

    #[test]
    fn test_calculate_client_area_bounds() {
        let mut rgba = image::RgbaImage::new(100, 100);
        // Put transparent outer shadow margin of 10px on all sides
        // Inner content from (10, 10) to (89, 89) -> 80x80
        for y in 10..90 {
            for x in 10..90 {
                rgba.put_pixel(x, y, image::Rgba([200, 200, 200, 255]));
            }
        }

        // Without titlebar removal: trims 10px shadows
        let (cx, cy, cw, ch) = calculate_client_area_bounds(&rgba, 1.0, false);
        assert_eq!((cx, cy, cw, ch), (10, 10, 80, 80));

        // With titlebar removal (32px * 1.0 = 32px):
        let (tx, ty, tw, th) = calculate_client_area_bounds(&rgba, 1.0, true);
        assert_eq!((tx, ty, tw, th), (10, 10 + 32, 80, 80 - 32));
    }

    #[test]
    fn test_find_best_monitor_scale_factor_multi_monitor() {
        // Monitor 1: Primary 1080p at (0, 0), physical 1920x1080, scale 1.0 (logical 1920x1080)
        let m1 = MonitorBounds {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            scale_factor: 1.0,
            is_primary: true,
        };
        // Monitor 2: Secondary 4K at (1920, 0), physical 3840x2160, scale 2.0 (logical 1920x1080: span 1920..3840)
        let m2 = MonitorBounds {
            x: 1920,
            y: 0,
            width: 3840,
            height: 2160,
            scale_factor: 2.0,
            is_primary: false,
        };
        let monitors = vec![m1, m2];

        // 1. Window entirely on Monitor 1
        assert_eq!(
            find_best_monitor_scale_factor(&monitors, 100, 100, 800, 600),
            1.0
        );

        // 2. Window entirely on Monitor 2 (x = 2200, width = 800)
        assert_eq!(
            find_best_monitor_scale_factor(&monitors, 2200, 100, 800, 600),
            2.0
        );

        // 3. Window spanning both monitors: mostly on Monitor 2
        // Window from x = 1800 to 2600 (width = 800):
        // Overlap with Monitor 1: 1800..1920 = 120px
        // Overlap with Monitor 2: 1920..2600 = 680px
        assert_eq!(
            find_best_monitor_scale_factor(&monitors, 1800, 100, 800, 600),
            2.0
        );

        // 4. Window spanning both monitors: mostly on Monitor 1
        // Window from x = 1300 to 2000 (width = 700):
        // Overlap with Monitor 1: 1300..1920 = 620px
        // Overlap with Monitor 2: 1920..2000 = 80px
        assert_eq!(
            find_best_monitor_scale_factor(&monitors, 1300, 100, 700, 600),
            1.0
        );

        // 5. Zero-dimension window at (2500, 500) (inside Monitor 2)
        assert_eq!(
            find_best_monitor_scale_factor(&monitors, 2500, 500, 0, 0),
            2.0
        );

        // 6. Window completely outside all monitors (off-screen) -> falls back to primary monitor
        assert_eq!(
            find_best_monitor_scale_factor(&monitors, -5000, -5000, 100, 100),
            1.0
        );

        // 7. Empty monitors list -> fallback to 1.0
        assert_eq!(find_best_monitor_scale_factor(&[], 100, 100, 800, 600), 1.0);
    }

    #[test]
    fn test_compute_monitor_relative_window_crop_physical_windows_no_double_scaling() {
        // 1. Standard 1.0x DPI window inside primary monitor
        assert_eq!(
            compute_monitor_relative_window_crop_in_space(
                100,
                200,
                800,
                600,
                0,
                0,
                1920,
                1080,
                1.0,
                ScreenCoordSpace::Physical
            ),
            Some((100, 200, 800, 600))
        );

        // 2. Regression test for Windows 150% DPI double-scaling bug:
        // Electron window at physical (261, 10, 2228x1417) on 2560x1440 @ 1.5x MUST NOT be multiplied by 1.5 again
        assert_eq!(
            compute_monitor_relative_window_crop_in_space(
                261,
                10,
                2228,
                1417,
                0,
                0,
                2560,
                1440,
                1.5,
                ScreenCoordSpace::Physical
            ),
            Some((261, 10, 2228, 1417))
        );

        // Window extending slightly past bottom edge at (261, 47, 2228x1417) on 2560x1440 @ 1.5x:
        // Clamps bottom to 1440 (height = 1393), NOT shifted to (391, 70) / 2169x1370!
        assert_eq!(
            compute_monitor_relative_window_crop_in_space(
                261,
                47,
                2228,
                1417,
                0,
                0,
                2560,
                1440,
                1.5,
                ScreenCoordSpace::Physical
            ),
            Some((261, 47, 2228, 1393))
        );

        // 3. Secondary monitor at (2560, 0) @ 125% DPI and left negative monitor at (-1920, 0) @ 200% DPI
        assert_eq!(
            compute_monitor_relative_window_crop_in_space(
                2660,
                120,
                1200,
                800,
                2560,
                0,
                1920,
                1080,
                1.25,
                ScreenCoordSpace::Physical
            ),
            Some((100, 120, 1200, 800))
        );
        assert_eq!(
            compute_monitor_relative_window_crop_in_space(
                -1820,
                50,
                1000,
                700,
                -1920,
                0,
                1920,
                1080,
                2.0,
                ScreenCoordSpace::Physical
            ),
            Some((100, 50, 1000, 700))
        );

        // 4. Partially off-screen window on left/top edge gets clamped cleanly
        assert_eq!(
            compute_monitor_relative_window_crop_in_space(
                -10,
                -20,
                200,
                100,
                0,
                0,
                1920,
                1080,
                1.5,
                ScreenCoordSpace::Physical
            ),
            Some((0, 0, 190, 80))
        );

        // 5. Completely off-screen or zero-size window returns None
        assert_eq!(
            compute_monitor_relative_window_crop_in_space(
                3000,
                0,
                400,
                300,
                0,
                0,
                1920,
                1080,
                1.5,
                ScreenCoordSpace::Physical
            ),
            None
        );
        assert_eq!(
            compute_monitor_relative_window_crop_in_space(
                100,
                100,
                0,
                300,
                0,
                0,
                1920,
                1080,
                1.5,
                ScreenCoordSpace::Physical
            ),
            None
        );
    }

    #[test]
    fn test_compute_monitor_relative_window_crop_logical_macos_scaling() {
        // 1. macOS 2.0x Retina logical window -> physical monitor pixels
        assert_eq!(
            compute_monitor_relative_window_crop_in_space(
                100,
                50,
                800,
                600,
                0,
                0,
                2880,
                1800,
                2.0,
                ScreenCoordSpace::Logical
            ),
            Some((200, 100, 1600, 1200))
        );

        // 2. Fractional 150% DPI (1.4997071) logical maximized window -> clamped to 2560x1440 physical
        assert_eq!(
            compute_monitor_relative_window_crop_in_space(
                0,
                0,
                1708,
                961,
                0,
                0,
                2560,
                1440,
                1.499_707_1,
                ScreenCoordSpace::Logical
            ),
            Some((0, 0, 2560, 1440))
        );

        // 3. Partially off-screen logical window clamped cleanly
        assert_eq!(
            compute_monitor_relative_window_crop_in_space(
                -10,
                -20,
                200,
                100,
                0,
                0,
                1920,
                1080,
                2.0,
                ScreenCoordSpace::Logical
            ),
            Some((0, 0, 380, 160))
        );
    }

    #[test]
    fn test_find_best_monitor_scale_factor_physical_windows_heterogeneous_dpi() {
        // Windows heterogeneous multi-monitor (physical coordinates):
        // Monitor 1: Primary 2560x1440 @ 1.5x at (0, 0) -> physical span 0..2560
        // Monitor 2: Secondary 1920x1080 @ 1.0x at (2560, 0) -> physical span 2560..4480
        // Monitor 3: Secondary 4K 3840x2160 @ 2.0x at (4480, 0) -> physical span 4480..8320
        let monitors = vec![
            MonitorBounds {
                x: 0,
                y: 0,
                width: 2560,
                height: 1440,
                scale_factor: 1.5,
                is_primary: true,
            },
            MonitorBounds {
                x: 2560,
                y: 0,
                width: 1920,
                height: 1080,
                scale_factor: 1.0,
                is_primary: false,
            },
            MonitorBounds {
                x: 4480,
                y: 0,
                width: 3840,
                height: 2160,
                scale_factor: 2.0,
                is_primary: false,
            },
        ];

        // Window in the right portion of Monitor 1 (1800..2500) — previously fell into dead zone (> 2560/1.5 = 1707)
        assert_eq!(
            find_best_monitor_scale_factor_in_space(
                &monitors,
                1800,
                100,
                700,
                600,
                ScreenCoordSpace::Physical
            ),
            1.5
        );

        // Window on Monitor 2 (2700..3500)
        assert_eq!(
            find_best_monitor_scale_factor_in_space(
                &monitors,
                2700,
                100,
                800,
                600,
                ScreenCoordSpace::Physical
            ),
            1.0
        );

        // Window in far-right half of 4K Monitor 3 (6800..7800) — previously missed Monitor 3 when width was divided by 2.0
        assert_eq!(
            find_best_monitor_scale_factor_in_space(
                &monitors,
                6800,
                200,
                1000,
                800,
                ScreenCoordSpace::Physical
            ),
            2.0
        );
    }

    #[test]
    fn test_compute_monitor_relative_window_crop_platform_default() {
        let space = platform_screen_coord_space();
        // Platform default space works cleanly at 1.0x on all OSes
        assert_eq!(
            compute_monitor_relative_window_crop_in_space(
                100, 200, 800, 600, 0, 0, 1920, 1080, 1.0, space
            ),
            Some((100, 200, 800, 600))
        );
        #[cfg(not(target_os = "macos"))]
        assert_eq!(
            compute_monitor_relative_window_crop_in_space(
                261, 10, 2228, 1417, 0, 0, 2560, 1440, 1.5, space
            ),
            Some((261, 10, 2228, 1417))
        );
        #[cfg(target_os = "macos")]
        assert_eq!(
            compute_monitor_relative_window_crop_in_space(
                100, 50, 800, 600, 0, 0, 2880, 1800, 2.0, space
            ),
            Some((200, 100, 1600, 1200))
        );
    }

    struct MockWindow {
        id: u32,
        pid: u32,
        title: String,
        app_name: String,
        class_name: Option<String>,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        is_minimized: bool,
        is_maximized: bool,
        is_focused: bool,
        title_calls: std::cell::Cell<usize>,
        app_name_calls: std::cell::Cell<usize>,
        class_name_calls: std::cell::Cell<usize>,
    }

    impl MockWindow {
        fn new(id: u32, pid: u32, title: &str, app_name: &str) -> Self {
            Self {
                id,
                pid,
                title: title.to_string(),
                app_name: app_name.to_string(),
                class_name: None,
                x: 100,
                y: 100,
                width: 1200,
                height: 800,
                is_minimized: false,
                is_maximized: false,
                is_focused: false,
                title_calls: std::cell::Cell::new(0),
                app_name_calls: std::cell::Cell::new(0),
                class_name_calls: std::cell::Cell::new(0),
            }
        }

        fn with_class_name(mut self, class_name: &str) -> Self {
            self.class_name = Some(class_name.to_string());
            self
        }
    }

    impl WindowCandidate for MockWindow {
        fn cand_id(&self) -> Option<u32> {
            Some(self.id)
        }
        fn cand_pid(&self) -> u32 {
            self.pid
        }
        fn cand_title(&self) -> String {
            self.title_calls.set(self.title_calls.get() + 1);
            self.title.clone()
        }
        fn cand_app_name(&self) -> String {
            self.app_name_calls.set(self.app_name_calls.get() + 1);
            self.app_name.clone()
        }
        fn cand_x(&self) -> i32 {
            self.x
        }
        fn cand_y(&self) -> i32 {
            self.y
        }
        fn cand_width(&self) -> u32 {
            self.width
        }
        fn cand_height(&self) -> u32 {
            self.height
        }
        fn cand_is_minimized(&self) -> bool {
            self.is_minimized
        }
        fn cand_is_maximized(&self) -> bool {
            self.is_maximized
        }
        fn cand_is_focused(&self) -> bool {
            self.is_focused
        }
        fn batch_class_names(windows: &[Self], ids: &[u32]) -> HashMap<u32, String> {
            let mut out = HashMap::new();
            for w in windows {
                if ids.contains(&w.id) {
                    w.class_name_calls.set(w.class_name_calls.get() + 1);
                    if let Some(ref cn) = w.class_name {
                        out.insert(w.id, cn.clone());
                    }
                }
            }
            out
        }
    }

    #[test]
    fn test_parse_window_id_and_hwnd() {
        assert_eq!(parse_window_id("724140"), Some(724_140));
        assert_eq!(parse_window_id(" 0x000B0CAC "), Some(0x000B_0CAC));
        assert_eq!(parse_window_id("0X000b0cac"), Some(0x000B_0CAC));
        assert_eq!(parse_window_id("0x0"), Some(0));
        assert_eq!(parse_window_id(""), None);
        assert_eq!(parse_window_id("0x"), None);
        assert_eq!(parse_window_id("0xZZZ"), None);
        assert_eq!(parse_window_id("Code"), None);
        assert!(parse_hwnd_arg("0x000B0CAC").is_ok());
        assert!(parse_hwnd_arg("not-a-handle").is_err());
    }

    #[test]
    fn test_window_info_state_normalization_and_serde_compat() {
        use crate::capture::types::WindowState;

        // Linux xcap 0.9.10 bug guard: minimized takes precedence and forces is_maximized=false.
        assert_eq!(
            normalize_window_state(true, true),
            (false, WindowState::Minimized)
        );
        assert_eq!(
            normalize_window_state(true, false),
            (false, WindowState::Minimized)
        );
        assert_eq!(
            normalize_window_state(false, true),
            (true, WindowState::Maximized)
        );
        assert_eq!(
            normalize_window_state(false, false),
            (false, WindowState::Normal)
        );

        // Backward-compatible deserialization from legacy JSON without new fields
        let legacy_json = r#"{
            "id": 100,
            "title": "Legacy",
            "appName": "App",
            "x": 0,
            "y": 0,
            "width": 800,
            "height": 600,
            "isMinimized": false
        }"#;
        let parsed: WindowInfo = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(parsed.id, 100);
        assert_eq!(parsed.pid, 0);
        assert_eq!(parsed.hwnd, None);
        assert!(!parsed.is_maximized);
        assert!(!parsed.is_focused);
        assert_eq!(parsed.state, WindowState::Normal);
    }

    #[test]
    fn test_collect_window_infos_caches_app_name_by_pid_and_filters_noise() {
        let mut zero_win = MockWindow::new(1, 100, "Zero", "ZeroApp");
        zero_win.width = 0;
        zero_win.height = 0;

        let mut tiny_win = MockWindow::new(2, 101, "Tiny", "TinyApp");
        tiny_win.width = 1;
        tiny_win.height = 1;

        let noise_win = MockWindow::new(3, 102, "Program Manager", "Explorer");
        let ime_win = MockWindow::new(4, 103, "Default IME", "Explorer");

        let mut code_a = MockWindow::new(10, 5000, "main.rs - VS Code", "Code");
        code_a.is_focused = true;
        code_a.is_maximized = true;
        let code_b = MockWindow::new(11, 5000, "lib.rs - VS Code", "Code");

        let windows = vec![zero_win, tiny_win, noise_win, ime_win, code_a, code_b];
        let infos = collect_window_infos_generic(&windows, false);

        assert_eq!(infos.len(), 2);
        assert_eq!(infos[0].id, 10);
        assert_eq!(infos[0].pid, 5000);
        assert!(infos[0].is_focused);
        assert!(infos[0].is_maximized);
        assert_eq!(
            infos[0].state,
            crate::capture::types::WindowState::Maximized
        );
        assert_eq!(infos[1].id, 11);
        assert_eq!(infos[1].app_name, "Code");

        // Zero-sized, 1x1, and noise windows MUST NOT trigger expensive app_name() calls.
        assert_eq!(windows[0].app_name_calls.get(), 0);
        assert_eq!(windows[1].app_name_calls.get(), 0);
        assert_eq!(windows[2].app_name_calls.get(), 0);
        assert_eq!(windows[3].app_name_calls.get(), 0);
        // Shared PID 5000 invokes app_name() only ONCE across both windows!
        assert_eq!(
            windows[4].app_name_calls.get() + windows[5].app_name_calls.get(),
            1
        );

        // With include_noise = true, 1x1 + noise titles are returned (zero-sized still omitted).
        let infos_all = collect_window_infos_generic(&windows, true);
        assert_eq!(infos_all.len(), 5);
    }

    #[test]
    fn test_select_window_fast_path_id_and_hex_hwnd_zero_text_calls() {
        let windows = vec![
            MockWindow::new(100, 10, "Program Manager", "Explorer"),
            MockWindow::new(0x000B_0CAC, 20, "Antigravity", "Electron"),
            MockWindow::new(200, 30, "Terminal", "WindowsTerminal"),
        ];

        // Hex HWND via `-w 0x000B0CAC` hits Pass 1 with ZERO title/app_name/class_name calls!
        let idx = select_window_index_generic(&windows, &WindowSelector::from_query("0x000B0CAC"))
            .expect("should resolve hex HWND");
        assert_eq!(idx, 1);
        for w in &windows {
            assert_eq!(w.title_calls.get(), 0);
            assert_eq!(w.app_name_calls.get(), 0);
            assert_eq!(w.class_name_calls.get(), 0);
        }

        // Explicit ID/HWND bypasses noise filtering (even for "Program Manager").
        let sel_hwnd = WindowSelector {
            hwnd: Some(100),
            ..Default::default()
        };
        let idx_noise =
            select_window_index_generic(&windows, &sel_hwnd).expect("explicit hwnd bypasses noise");
        assert_eq!(idx_noise, 0);
    }

    #[test]
    fn test_select_window_pid_process_exact_and_short_circuits() {
        let windows = vec![
            MockWindow::new(1, 1000, "Docs - Chrome", "Google Chrome"),
            MockWindow::new(2, 2000, "Code", "Code.exe"),
            MockWindow::new(3, 2000, "Code Workspace", "Code.exe"),
        ];

        // --pid skips title()/app_name() on non-matching PID 1000
        let sel_pid_exact = WindowSelector {
            pid: Some(2000),
            query: Some("code".to_string()),
            exact: true,
            ..Default::default()
        };
        let idx = select_window_index_generic(&windows, &sel_pid_exact).unwrap();
        assert_eq!(idx, 1);
        assert_eq!(windows[0].title_calls.get(), 0);
        assert_eq!(windows[0].app_name_calls.get(), 0);
        // Window 2 matched exact title "Code", so app_name() was never needed!
        assert_eq!(windows[1].app_name_calls.get(), 0);

        // --process normalizes optional `.exe` suffix and caches app_name per PID
        let sel_proc = WindowSelector {
            process: Some("code".to_string()),
            require_unique: true,
            ..Default::default()
        };
        let err = select_window_index_generic(&windows, &sel_proc).unwrap_err();
        match err {
            CaptureError::AmbiguousWindowMatch { candidates, .. } => {
                assert_eq!(candidates.len(), 2);
                // Shorter title ("Code") ranked before longer ("Code Workspace")
                assert_eq!(candidates[0].id, 2);
                assert_eq!(candidates[1].id, 3);
            }
            other => panic!("Expected AmbiguousWindowMatch, got {other:?}"),
        }
    }

    #[test]
    fn test_select_window_scored_tie_breaking_and_require_unique_api_error() {
        let mut minimized_prefix = MockWindow::new(1, 10, "Term Min", "AppA");
        minimized_prefix.is_minimized = true;
        let visible_sub = MockWindow::new(2, 11, "My Term Window", "AppB");
        let visible_prefix_long = MockWindow::new(3, 12, "Term Longer Title", "AppC");
        let visible_prefix_short = MockWindow::new(4, 13, "Term Short", "AppD");

        let windows = vec![
            minimized_prefix,
            visible_sub,
            visible_prefix_long,
            visible_prefix_short,
        ];

        // Non-unique: prefix (80) beats substring (60), non-minimized beats minimized, shorter title beats longer
        let idx = select_window_index_generic(&windows, &WindowSelector::from_query("term"))
            .expect("should pick highest-ranked match");
        assert_eq!(windows[idx].id, 4);

        // Require unique: fails with structured AmbiguousWindowMatch (exit 13) and ranked candidates
        let sel_unique = WindowSelector {
            query: Some("term".to_string()),
            require_unique: true,
            ..Default::default()
        };
        let err = select_window_index_generic(&windows, &sel_unique).unwrap_err();
        let api_err = crate::api::ApiError::from(err);
        assert_eq!(
            api_err.error_code,
            crate::api::ErrorCode::AmbiguousWindowMatch
        );
        assert_eq!(api_err.exit_code, 13);
        assert_eq!(api_err.stage.as_deref(), Some("window_selection"));
        let details = api_err.details.expect("details must include candidates");
        let candidates = details["candidates"].as_array().unwrap();
        assert_eq!(candidates.len(), 4);
        assert_eq!(candidates[0]["id"], 4); // prefix 80, visible, shorter
        assert_eq!(candidates[1]["id"], 3); // prefix 80, visible, longer
        assert_eq!(candidates[2]["id"], 1); // prefix 80, minimized
        assert_eq!(candidates[3]["id"], 2); // substring 60
    }

    #[test]
    fn test_select_window_class_name_filtering_exact_combo_and_zero_calls_when_unused() {
        let windows = vec![
            MockWindow::new(1, 1000, "Docs - Chrome", "chrome.exe")
                .with_class_name("Chrome_WidgetWin_1"),
            MockWindow::new(2, 1000, "Settings - Chrome", "chrome.exe")
                .with_class_name("Chrome_WidgetWin_1"),
            MockWindow::new(3, 2000, "Untitled - Notepad", "notepad.exe")
                .with_class_name("Notepad"),
            MockWindow::new(4, 3000, "Notepad++", "notepad++.exe").with_class_name("Notepad++"),
        ];

        // 1. Selecting without `class_name` triggers ZERO class-name lookups.
        let idx_no_class =
            select_window_index_generic(&windows, &WindowSelector::from_query("Untitled"))
                .expect("should match title without class lookup");
        assert_eq!(idx_no_class, 2);
        for w in &windows {
            assert_eq!(w.class_name_calls.get(), 0);
        }

        // 2. Exact class name match distinguishes "Notepad" from "Notepad++".
        let sel_exact = WindowSelector {
            class_name: Some("notepad".to_string()),
            exact: true,
            require_unique: true,
            ..Default::default()
        };
        let idx_exact = select_window_index_generic(&windows, &sel_exact).unwrap();
        assert_eq!(idx_exact, 2);

        // 3. Explicit --hwnd combined with mismatching --class-name fails fast.
        let sel_hwnd_mismatch = WindowSelector {
            hwnd: Some(3),
            class_name: Some("Chrome_WidgetWin_1".to_string()),
            ..Default::default()
        };
        assert!(matches!(
            select_window_index_generic(&windows, &sel_hwnd_mismatch),
            Err(CaptureError::WindowNotFound(_))
        ));

        // 4. Explicit --hwnd combined with matching --class-name succeeds.
        let sel_hwnd_ok = WindowSelector {
            hwnd: Some(3),
            class_name: Some("Notepad".to_string()),
            exact: true,
            ..Default::default()
        };
        assert_eq!(
            select_window_index_generic(&windows, &sel_hwnd_ok).unwrap(),
            2
        );

        // 5. Ambiguous --class-name + --require-unique populates className on returned candidates.
        let sel_ambig = WindowSelector {
            class_name: Some("Chrome_WidgetWin_1".to_string()),
            require_unique: true,
            ..Default::default()
        };
        let err = select_window_index_generic(&windows, &sel_ambig).unwrap_err();
        match err {
            CaptureError::AmbiguousWindowMatch { candidates, .. } => {
                assert_eq!(candidates.len(), 2);
                assert_eq!(
                    candidates[0].class_name.as_deref(),
                    Some("Chrome_WidgetWin_1")
                );
                assert_eq!(
                    candidates[1].class_name.as_deref(),
                    Some("Chrome_WidgetWin_1")
                );
            }
            other => panic!("Expected AmbiguousWindowMatch, got {other:?}"),
        }
    }

    #[test]
    fn test_collect_window_infos_populates_class_name_for_kept_windows_only() {
        let mut zero_win = MockWindow::new(1, 100, "Zero", "ZeroApp").with_class_name("ZeroClass");
        zero_win.width = 0;
        zero_win.height = 0;

        let noise_win =
            MockWindow::new(2, 101, "Program Manager", "Explorer").with_class_name("Progman");
        let app_win =
            MockWindow::new(3, 102, "Editor", "Code").with_class_name("Chrome_WidgetWin_1");

        let windows = vec![zero_win, noise_win, app_win];
        let infos = collect_window_infos_generic(&windows, false);

        assert_eq!(infos.len(), 1);
        assert_eq!(infos[0].id, 3);
        assert_eq!(infos[0].class_name.as_deref(), Some("Chrome_WidgetWin_1"));
        assert_eq!(windows[0].class_name_calls.get(), 0);
        assert_eq!(windows[1].class_name_calls.get(), 0);
        assert_eq!(windows[2].class_name_calls.get(), 1);
    }

    #[test]
    fn test_window_minimized_and_timeout_error_contracts() {
        let min_err = crate::api::ApiError::from(CaptureError::WindowMinimized(
            0x000B_0CAC,
            "Notepad".to_string(),
        ));
        assert_eq!(min_err.error_code, crate::api::ErrorCode::WindowMinimized);
        assert_eq!(min_err.exit_code, 15);
        assert_eq!(min_err.stage.as_deref(), Some("window_capture"));
        let min_details = min_err
            .details
            .expect("WindowMinimized must include details");
        assert_eq!(min_details["id"], 0x000B_0CAC);
        assert_eq!(min_details["title"], "Notepad");
        assert_eq!(min_details["state"], "minimized");
        #[cfg(target_os = "windows")]
        assert_eq!(min_details["hwnd"], "0x000B0CAC");

        let timeout_err =
            crate::api::ApiError::from(CaptureError::CaptureTimeout { timeout_ms: 1500 });
        assert_eq!(
            timeout_err.error_code,
            crate::api::ErrorCode::CaptureTimeout
        );
        assert_eq!(timeout_err.exit_code, 14);
        assert_eq!(timeout_err.details.unwrap()["timeoutMs"], 1500);

        let restore_err = crate::api::ApiError::from(CaptureError::WindowRestoreFailed {
            id: 0x000B_0CAC,
            title: "Notepad".to_string(),
            reason: "unsupported pattern".to_string(),
        });
        assert_eq!(
            restore_err.error_code,
            crate::api::ErrorCode::WindowMinimized
        );
        assert_eq!(restore_err.exit_code, 15);
        let restore_details = restore_err.details.expect("restore error details");
        assert_eq!(restore_details["restoreAttempted"], true);
        assert_eq!(restore_details["restoreError"], "unsupported pattern");
        assert_eq!(restore_details["state"], "minimized");
    }

    #[test]
    fn test_ensure_window_not_minimized_restore_state_machine() {
        use crate::capture::win_uia_window::RestoreWindowError;

        // 1. Non-minimized window: zero restore calls, returns Ok(None)
        let mut restore_called = false;
        let res = ensure_window_not_minimized_with(
            42,
            "App",
            false,
            true,
            3000,
            Duration::from_millis(5),
            |_, _| {
                restore_called = true;
                Ok(())
            },
            || true,
        )
        .unwrap();
        assert!(res.is_none());
        assert!(!restore_called);

        // 2. Minimized with restore=false: fails fast with WindowMinimized and zero restore calls
        let err = ensure_window_not_minimized_with(
            42,
            "App",
            true,
            false,
            3000,
            Duration::from_millis(5),
            |_, _| {
                restore_called = true;
                Ok(())
            },
            || true,
        )
        .unwrap_err();
        assert!(matches!(err, CaptureError::WindowMinimized(42, _)));
        assert!(!restore_called);

        // 3. Minimized with restore=true: succeeds after 2 polls and returns transparent warning
        let mut polls = 0usize;
        let warning = ensure_window_not_minimized_with(
            42,
            "App",
            true,
            true,
            500,
            Duration::from_millis(5),
            |hwnd, _| {
                assert_eq!(hwnd, 42);
                Ok(())
            },
            || {
                polls += 1;
                polls >= 2
            },
        )
        .unwrap()
        .expect("restore warning expected");
        assert!(warning.contains("--restore"));
        assert_eq!(polls, 2);

        // 4. Restore call itself fails (e.g. unsupported pattern or non-Windows platform)
        let err_pat = ensure_window_not_minimized_with(
            42,
            "App",
            true,
            true,
            500,
            Duration::from_millis(5),
            |_, _| Err(RestoreWindowError::UnsupportedPattern("no pattern".into())),
            || true,
        )
        .unwrap_err();
        assert!(matches!(
            err_pat,
            CaptureError::WindowRestoreFailed { id: 42, .. }
        ));

        // 5. Restore call succeeds but window stays minimized until budget expires
        let err_stuck = ensure_window_not_minimized_with(
            42,
            "App",
            true,
            true,
            100,
            Duration::from_millis(10),
            |_, _| Ok(()),
            || false,
        )
        .unwrap_err();
        assert!(matches!(
            err_stuck,
            CaptureError::WindowRestoreFailed { id: 42, .. }
        ));
    }

    #[test]
    fn test_direct_target_id_rejects_composite_selectors() {
        // Pure HWND or pure ID query is a direct target.
        assert_eq!(
            WindowSelector {
                hwnd: Some(0x1234),
                ..Default::default()
            }
            .direct_target_id(),
            Some(0x1234)
        );
        assert_eq!(
            WindowSelector::from_query("0x00001234").direct_target_id(),
            Some(0x1234)
        );
        // HWND + matching query ID is still a direct target.
        assert_eq!(
            WindowSelector {
                hwnd: Some(0x1234),
                query: Some("0x1234".to_string()),
                ..Default::default()
            }
            .direct_target_id(),
            Some(0x1234)
        );
        // HWND + class_name is a composite selector and must NOT bypass validation via direct_target_id().
        assert_eq!(
            WindowSelector {
                hwnd: Some(0x1234),
                class_name: Some("Notepad".to_string()),
                ..Default::default()
            }
            .direct_target_id(),
            None
        );
        // HWND + whitespace-only process/query is still a direct target.
        assert_eq!(
            WindowSelector {
                hwnd: Some(42),
                process: Some("   ".to_string()),
                query: Some("  ".to_string()),
                ..Default::default()
            }
            .direct_target_id(),
            Some(42)
        );

        // Composite selectors MUST NOT return Some(id) so they cannot bypass filtering in cache.
        assert_eq!(
            WindowSelector {
                hwnd: Some(0x1234),
                pid: Some(9999),
                ..Default::default()
            }
            .direct_target_id(),
            None
        );
        assert_eq!(
            WindowSelector {
                hwnd: Some(0x1234),
                process: Some("notepad".to_string()),
                ..Default::default()
            }
            .direct_target_id(),
            None
        );
        assert_eq!(
            WindowSelector {
                hwnd: Some(0x1234),
                query: Some("Notepad".to_string()),
                ..Default::default()
            }
            .direct_target_id(),
            None
        );
        assert_eq!(
            WindowSelector {
                hwnd: Some(0x1234),
                query: Some("9999".to_string()),
                ..Default::default()
            }
            .direct_target_id(),
            None
        );
        assert_eq!(
            WindowSelector {
                pid: Some(9999),
                query: Some("0x1234".to_string()),
                ..Default::default()
            }
            .direct_target_id(),
            None
        );
    }

    #[test]
    fn test_window_handle_cache_bounds_and_composite_selector_isolation() {
        let mut cache: WindowHandleCache<u32> = WindowHandleCache::default();
        let base = Instant::now();

        // Insert window 100 under pure HWND selector; composite selector with pid must NOT hit it.
        cache.insert_entry(
            100,
            WindowSelector {
                hwnd: Some(100),
                ..Default::default()
            },
            Arc::new(100),
            base,
        );
        assert_eq!(
            cache
                .resolve_cached_id(
                    &WindowSelector {
                        hwnd: Some(100),
                        ..Default::default()
                    },
                    base
                )
                .0,
            Some(100)
        );
        assert_eq!(
            cache
                .resolve_cached_id(
                    &WindowSelector {
                        hwnd: Some(100),
                        pid: Some(12345),
                        ..Default::default()
                    },
                    base
                )
                .0,
            None
        );

        // Non-direct selector evicted on WindowMinimized while direct ID stays intact.
        let title_sel = WindowSelector::from_query("SharedTitle");
        cache.insert_entry(100, title_sel.clone(), Arc::new(100), base);
        assert_eq!(cache.resolve_cached_id(&title_sel, base).0, Some(100));
        cache.evict_selector_on_minimized(&title_sel);
        assert_eq!(cache.resolve_cached_id(&title_sel, base).0, None);
        assert_eq!(
            cache
                .resolve_cached_id(
                    &WindowSelector {
                        hwnd: Some(100),
                        ..Default::default()
                    },
                    base
                )
                .0,
            Some(100)
        );

        // Verify window handle capacity bound (MAX_CACHED_WINDOWS) evicts oldest entries.
        let mut cap_cache: WindowHandleCache<u32> = WindowHandleCache::default();
        for i in 0..(MAX_CACHED_WINDOWS + 10) {
            let id = (i + 1) as u32;
            let ts = base + Duration::from_millis(i as u64);
            cap_cache.insert_entry(
                id,
                WindowSelector::from_query(format!("win-{id}")),
                Arc::new(id),
                ts,
            );
        }
        assert_eq!(cap_cache.windows.len(), MAX_CACHED_WINDOWS);
        assert!(!cap_cache.windows.contains_key(&1));
        assert!(cap_cache
            .windows
            .contains_key(&((MAX_CACHED_WINDOWS + 10) as u32)));

        // Verify selector_to_id capacity bound (MAX_SELECTOR_CACHE_ENTRIES) evicts oldest mappings.
        let mut sel_cache: WindowHandleCache<u32> = WindowHandleCache::default();
        for i in 0..(MAX_SELECTOR_CACHE_ENTRIES + 15) {
            let ts = base + Duration::from_millis(i as u64);
            sel_cache.insert_entry(
                1,
                WindowSelector::from_query(format!("alias-{i}")),
                Arc::new(1),
                ts,
            );
        }
        assert_eq!(sel_cache.windows.len(), 1);
        assert_eq!(sel_cache.selector_to_id.len(), MAX_SELECTOR_CACHE_ENTRIES);
        assert!(!sel_cache
            .selector_to_id
            .contains_key(&WindowSelector::from_query("alias-0")));
        assert!(sel_cache
            .selector_to_id
            .contains_key(&WindowSelector::from_query(format!(
                "alias-{}",
                MAX_SELECTOR_CACHE_ENTRIES + 14
            ))));
    }

    #[test]
    fn test_compute_linux_physical_monitor_relative_crop_hidpi() {
        // Logical monitor (960, 0, 1280x720) at 1.5x -> physical (1440, 0, 1920x1080).
        let ((cx, cy, cw, ch), (cl, ct)) = compute_linux_physical_monitor_relative_crop(
            1640, 100, 800, 600, 960, 0, 1280, 720, 1.5,
        )
        .expect("physical window inside HiDPI monitor must overlap");
        assert_eq!((cx, cy, cw, ch), (200, 100, 800, 600));
        assert_eq!((cl, ct), (0, 0));

        // Window extending 100px left and 20px above the HiDPI monitor's physical origin.
        let ((cx2, cy2, cw2, ch2), (cl2, ct2)) = compute_linux_physical_monitor_relative_crop(
            1340, -20, 400, 300, 960, 0, 1280, 720, 1.5,
        )
        .expect("partially overlapping physical window must clip cleanly");
        assert_eq!((cx2, cy2, cw2, ch2), (0, 0, 300, 280));
        assert_eq!((cl2, ct2), (100, 20));

        // Physical window completely on left monitor (0..1440) must NOT overlap right monitor.
        assert!(compute_linux_physical_monitor_relative_crop(
            0, 0, 1000, 600, 960, 0, 1280, 720, 1.5,
        )
        .is_none());
    }

    #[test]
    fn test_parse_hwnd_64bit_and_sign_extended_handling() {
        // Standard 32-bit decimal and hex handles
        assert_eq!(parse_hwnd_arg("0x000B0CAC").unwrap(), 0x000B_0CAC);
        assert_eq!(normalize_hwnd_to_window_id(0x000B_0CAC), Some(0x000B_0CAC));

        // Win32 sign-extended 64-bit HWND (both hex and negative decimal isize form)
        let sign_ext_hex = parse_hwnd_arg("0xFFFFFFFF80010020").unwrap();
        let sign_ext_neg = parse_hwnd_arg("-2147418080").unwrap();
        assert_eq!(sign_ext_hex, 0xFFFF_FFFF_8001_0020);
        assert_eq!(sign_ext_neg, 0xFFFF_FFFF_8001_0020);
        assert_eq!(normalize_hwnd_to_window_id(sign_ext_hex), Some(0x8001_0020));
        assert_eq!(parse_window_id("0xFFFFFFFF80010020"), Some(0x8001_0020));
        assert_eq!(parse_window_id("-2147418080"), Some(0x8001_0020));

        // Non-sign-extended upper 32 bits must parse as u64 but NEVER silently truncate to low 32 bits
        let high_bits = parse_hwnd_arg("0x0000000100000042").unwrap();
        assert_eq!(high_bits, 0x0000_0001_0000_0042);
        assert_eq!(normalize_hwnd_to_window_id(high_bits), None);
        assert_eq!(parse_window_id("0x0000000100000042"), None);

        // Selection with sign-extended HWND matches 0x8001_0020; arbitrary upper bits return WindowNotFound
        let candidates = vec![
            MockWindow::new(0x8001_0020, 100, "Target", "app"),
            MockWindow::new(0x0000_0042, 101, "Other", "other"),
        ];
        let matched = select_window_index_generic(
            &candidates,
            &WindowSelector {
                hwnd: Some(sign_ext_neg),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(matched, 0);

        let err = select_window_index_generic(
            &candidates,
            &WindowSelector {
                hwnd: Some(high_bits),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(matches!(err, CaptureError::WindowNotFound(_)));
    }
}
