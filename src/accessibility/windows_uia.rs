#![forbid(unsafe_code)]

//! Windows UI Automation (UIA) accessibility tree traversal.
//!
//! Uses `uiautomation` (safe wrapper over Windows COM `IUIAutomation`) inside a
//! short-lived worker thread with a bounded channel timeout so COM apartment
//! initialization never collides (`RPC_E_CHANGED_MODE`) with WinRT/WGC on the
//! main thread and unresponsive target applications can never stall capture.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use log::debug;
use uiautomation::core::{UIAutomation, UICacheRequest, UIElement, UITreeWalker};
use uiautomation::types::{ControlType, ElementMode, Handle, TreeScope, UIProperty};

use super::AccessibilityNode;

/// Maximum tree depth traversed from each window root (`depth = 0`).
pub(crate) const MAX_DEPTH: usize = 12;
/// Maximum accessibility nodes collected per query.
pub(crate) const MAX_NODES: usize = 500;
/// Maximum total UIA elements visited (including skipped structural wrappers) per query.
const MAX_VISITED: usize = 2000;
/// Inner traversal time budget shared across all walked windows.
pub(crate) const WALK_BUDGET: Duration = Duration::from_millis(150);
/// Outer thread guard timeout so a hung COM/UIA provider cannot stall capture.
pub(crate) const OUTER_TIMEOUT: Duration = Duration::from_millis(250);
/// Maximum concurrent in-flight Windows UIA worker threads allowed across queries.
pub(crate) const MAX_INFLIGHT_UIA_WORKERS: usize = 2;

/// Number of Windows UIA worker threads currently in flight (including detached timed-out threads).
static INFLIGHT_UIA_WORKERS: AtomicUsize = AtomicUsize::new(0);

/// RAII guard that tracks an in-flight UIA worker slot and releases it automatically on drop/panic.
pub(crate) struct InflightUiaGuard {
    counter: &'static AtomicUsize,
}

impl InflightUiaGuard {
    pub(crate) fn try_acquire(counter: &'static AtomicUsize, max: usize) -> Option<Self> {
        let mut current = counter.load(Ordering::Acquire);
        loop {
            if current >= max {
                return None;
            }
            match counter.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(Self { counter }),
                Err(observed) => current = observed,
            }
        }
    }
}

impl Drop for InflightUiaGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::Release);
    }
}

/// Convert Win32 UIA half-open `[left, right) x [top, bottom)` edges into `(x, y, width, height)`.
///
/// Note: We intentionally compute `right - left` and `bottom - top` directly instead of calling
/// `uiautomation::types::Rect::get_width()` / `get_height()`, which add `+ 1` and treat empty
/// Win32 rects (`right == left`) as 1x1.
pub(crate) fn rect_edges_to_bounds(
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
) -> Option<(i32, i32, u32, u32)> {
    let w = (right as i64) - (left as i64);
    let h = (bottom as i64) - (top as i64);
    if w <= 0 || h <= 0 {
        return None;
    }
    let width = u32::try_from(w).ok()?;
    let height = u32::try_from(h).ok()?;
    Some((left, top, width, height))
}

pub(crate) use super::rects_intersect;

/// Decide whether a UIA element branch should be pruned (neither emitted nor descended into).
pub(crate) fn should_prune_element(
    is_offscreen: bool,
    bounds: Option<(i32, i32, u32, u32)>,
    screen_bounds: Option<(i32, i32, u32, u32)>,
) -> bool {
    if is_offscreen {
        return true;
    }
    let Some(rect) = bounds else {
        return true;
    };
    if rect.2 == 0 || rect.3 == 0 {
        return true;
    }
    if let Some(clip) = screen_bounds {
        if !rects_intersect(rect, clip) {
            return true;
        }
    }
    false
}

/// Map a Windows UIA [`ControlType`] to a normalized role name consistent with
/// [`AccessibilityNode::is_interactive`].
pub(crate) fn map_control_type_to_role(control_type: ControlType) -> &'static str {
    match control_type {
        ControlType::Button => "Button",
        ControlType::Calendar => "Calendar",
        ControlType::CheckBox => "CheckBox",
        ControlType::ComboBox => "ComboBox",
        ControlType::Edit => "Edit",
        ControlType::Hyperlink => "Hyperlink",
        ControlType::Image => "Image",
        ControlType::ListItem => "ListItem",
        ControlType::List => "List",
        ControlType::Menu => "Menu",
        ControlType::MenuBar => "MenuBar",
        ControlType::MenuItem => "MenuItem",
        ControlType::ProgressBar => "ProgressBar",
        ControlType::RadioButton => "RadioButton",
        ControlType::ScrollBar => "ScrollBar",
        ControlType::Slider => "Slider",
        ControlType::Spinner => "Spinner",
        ControlType::StatusBar => "StatusBar",
        ControlType::Tab => "Tab",
        ControlType::TabItem => "TabItem",
        ControlType::Text => "Text",
        ControlType::ToolBar => "ToolBar",
        ControlType::ToolTip => "ToolTip",
        ControlType::Tree => "Tree",
        ControlType::TreeItem => "TreeItem",
        ControlType::Custom => "Custom",
        ControlType::Group => "Group",
        ControlType::Thumb => "Thumb",
        ControlType::DataGrid => "DataGrid",
        ControlType::DataItem => "DataItem",
        ControlType::Document => "Document",
        ControlType::SplitButton => "SplitButton",
        ControlType::Window => "Window",
        ControlType::Pane => "Pane",
        ControlType::Header => "Header",
        ControlType::HeaderItem => "HeaderItem",
        ControlType::Table => "Table",
        ControlType::TitleBar => "TitleBar",
        ControlType::Separator => "Separator",
        ControlType::SemanticZoom => "SemanticZoom",
        ControlType::AppBar => "AppBar",
    }
}

/// Returns `true` if a visible element should be recorded in the output node list.
///
/// Unlabeled purely structural containers (`Pane`, `Group`, `Custom`, `Separator`, `Thumb`)
/// are still traversed for their descendants, but omitted from the emitted node list so they
/// do not consume the node cap or shadow interactive children during spatial fusion.
pub(crate) fn should_emit_node(role: &str, label: Option<&str>) -> bool {
    if label.is_some() {
        return true;
    }
    !matches!(role, "Pane" | "Group" | "Custom" | "Separator" | "Thumb")
}

/// Normalize a raw UIA element name into `Option<String>`, discarding empty/whitespace-only strings.
fn normalize_label(raw: String) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Build the `UICacheRequest` prefetching all 5 node properties in a single COM IPC round trip.
fn build_cache_request(automation: &UIAutomation) -> uiautomation::Result<UICacheRequest> {
    let request = automation.create_cache_request()?;
    request.add_property(UIProperty::Name)?;
    request.add_property(UIProperty::ControlType)?;
    request.add_property(UIProperty::BoundingRectangle)?;
    request.add_property(UIProperty::IsEnabled)?;
    request.add_property(UIProperty::IsOffscreen)?;
    request.set_tree_scope(TreeScope::Element)?;
    request.set_element_mode(ElementMode::Full)?;
    Ok(request)
}

/// Resolve a top-level window HWND into a cached UIA root element.
fn resolve_cached_root(
    automation: &UIAutomation,
    hwnd_u32: u32,
    cache_request: &UICacheRequest,
) -> uiautomation::Result<UIElement> {
    let handle = Handle::from(hwnd_u32 as isize);
    automation
        .element_from_handle_build_cache(handle, cache_request)
        .or_else(|_| {
            automation
                .element_from_handle(handle)?
                .build_updated_cache(cache_request)
        })
}

/// Inspect a cached UIA element, returning `None` if its branch should be pruned or
/// `Some(Option<AccessibilityNode>)` if traversal should continue (inner `Some` to emit).
fn inspect_cached_element(
    element: &UIElement,
    screen_bounds: Option<(i32, i32, u32, u32)>,
) -> Option<Option<AccessibilityNode>> {
    let is_offscreen = element.is_cached_offscreen().unwrap_or(false);
    if is_offscreen {
        return None;
    }

    let bounds = element.get_cached_bounding_rectangle().ok().and_then(|r| {
        rect_edges_to_bounds(r.get_left(), r.get_top(), r.get_right(), r.get_bottom())
    });

    let role = element
        .get_cached_control_type()
        .map(map_control_type_to_role)
        .unwrap_or("Custom");

    // Do not prune descendants of structural wrappers (e.g. Electron/WPF Pane/Group/Custom/Document)
    // solely because the wrapper itself reports an empty (0,0,0,0) bounding rectangle.
    let Some((x, y, width, height)) = bounds else {
        return if matches!(role, "Pane" | "Group" | "Custom" | "Document" | "Window") {
            Some(None)
        } else {
            None
        };
    };

    if should_prune_element(false, Some((x, y, width, height)), screen_bounds) {
        return None;
    }

    let label = element.get_cached_name().ok().and_then(normalize_label);
    let enabled = element.is_cached_enabled().unwrap_or(true);

    if should_emit_node(role, label.as_deref()) {
        Some(Some(AccessibilityNode::new(
            x, y, width, height, role, label, enabled,
        )))
    } else {
        Some(None)
    }
}

/// Breadth-first traversal of a window's UIA control tree with strict depth, node, and time caps.
fn walk_window_tree(
    root: UIElement,
    walker: &UITreeWalker,
    cache_request: &UICacheRequest,
    screen_bounds: Option<(i32, i32, u32, u32)>,
    start: Instant,
    visited: &mut usize,
    nodes: &mut Vec<AccessibilityNode>,
) {
    if nodes.len() >= MAX_NODES || *visited >= MAX_VISITED || start.elapsed() >= WALK_BUDGET {
        return;
    }

    *visited += 1;
    let Some(root_node) = inspect_cached_element(&root, screen_bounds) else {
        return;
    };
    if let Some(node) = root_node {
        nodes.push(node);
    }

    let mut queue: VecDeque<(UIElement, usize)> = VecDeque::new();
    queue.push_back((root, 0));

    while let Some((current, depth)) = queue.pop_front() {
        if nodes.len() >= MAX_NODES || *visited >= MAX_VISITED || start.elapsed() >= WALK_BUDGET {
            break;
        }
        if depth >= MAX_DEPTH {
            continue;
        }

        let Ok(mut child) = walker.get_first_child_build_cache(&current, cache_request) else {
            continue;
        };

        loop {
            if nodes.len() >= MAX_NODES || *visited >= MAX_VISITED || start.elapsed() >= WALK_BUDGET
            {
                break;
            }

            *visited += 1;
            if let Some(maybe_node) = inspect_cached_element(&child, screen_bounds) {
                if let Some(node) = maybe_node {
                    nodes.push(node);
                }
                if depth + 1 < MAX_DEPTH && nodes.len() < MAX_NODES {
                    queue.push_back((child.clone(), depth + 1));
                }
            }

            if nodes.len() >= MAX_NODES || *visited >= MAX_VISITED || start.elapsed() >= WALK_BUDGET
            {
                break;
            }

            match walker.get_next_sibling_build_cache(&child, cache_request) {
                Ok(next) => child = next,
                Err(_) => break,
            }
        }
    }
}

/// Top-level window candidate with its bounds and higher-Z occluding window rects.
struct WalkableWindow {
    hwnd: u32,
    occluders: Vec<(i32, i32, u32, u32)>,
}

/// Returns `true` if `rect` is completely contained within `occluder`.
fn rect_fully_covered_by(rect: (i32, i32, u32, u32), occluder: (i32, i32, u32, u32)) -> bool {
    let (rx, ry, rw, rh) = rect;
    let (ox, oy, ow, oh) = occluder;
    let rx0 = rx as i64;
    let ry0 = ry as i64;
    let rx1 = rx0 + rw as i64;
    let ry1 = ry0 + rh as i64;
    let ox0 = ox as i64;
    let oy0 = oy as i64;
    let ox1 = ox0 + ow as i64;
    let oy1 = oy0 + oh as i64;
    rx0 >= ox0 && ry0 >= oy0 && rx1 <= ox1 && ry1 <= oy1
}

/// Collect visible, non-minimized top-level window HWNDs intersecting `screen_bounds`,
/// skipping excluded/redacted windows and windows fully occluded by higher-Z windows.
fn collect_matching_window_hwnds(
    screen_bounds: Option<(i32, i32, u32, u32)>,
    excluded_queries: &[String],
) -> Result<Vec<WalkableWindow>, String> {
    let windows =
        crate::capture::window::get_windows().map_err(|e| format!("get_windows failed: {e}"))?;
    let mut results = Vec::new();
    let mut higher_z_rects: Vec<(i32, i32, u32, u32)> = Vec::new();

    for w in windows {
        let Ok(id) = w.id() else {
            continue;
        };
        if id == 0 || w.is_minimized().unwrap_or(false) {
            continue;
        }
        let width = w.width().unwrap_or(0);
        let height = w.height().unwrap_or(0);
        if width <= 1 || height <= 1 {
            continue;
        }
        let x = w.x().unwrap_or(0);
        let y = w.y().unwrap_or(0);
        let win_rect = (x, y, width, height);
        if let Some(clip) = screen_bounds {
            if !rects_intersect(win_rect, clip) {
                continue;
            }
        }
        let title = w.title().unwrap_or_default();
        if crate::capture::window::is_noise_window_title(&title) {
            continue;
        }
        let app_name = if !excluded_queries.is_empty() {
            w.app_name().unwrap_or_default()
        } else {
            String::new()
        };
        let is_excluded =
            super::window_matches_any_exclusion(id, &title, &app_name, excluded_queries);

        if !is_excluded {
            let fully_occluded = higher_z_rects
                .iter()
                .any(|&occ| rect_fully_covered_by(win_rect, occ));
            if !fully_occluded {
                let occluders: Vec<(i32, i32, u32, u32)> = higher_z_rects
                    .iter()
                    .copied()
                    .filter(|&occ| rects_intersect(win_rect, occ))
                    .collect();
                results.push(WalkableWindow {
                    hwnd: id,
                    occluders,
                });
            }
        }

        // Record this window's footprint as a higher-Z occluder for subsequent background windows.
        higher_z_rects.push(win_rect);
    }

    Ok(results)
}

/// Execute the UIA query on a dedicated worker thread with its own COM apartment.
fn query_windows_uia_worker(
    screen_bounds: Option<(i32, i32, u32, u32)>,
    target_window_id: Option<u32>,
    excluded_queries: &[String],
) -> Result<Vec<AccessibilityNode>, String> {
    let start = Instant::now();
    let automation = UIAutomation::new()
        .or_else(|_| UIAutomation::new_direct())
        .map_err(|e| format!("UIAutomation initialization failed: {e}"))?;
    let cache_request = build_cache_request(&automation)
        .map_err(|e| format!("UICacheRequest creation failed: {e}"))?;
    let walker = automation
        .get_control_view_walker()
        .map_err(|e| format!("ControlViewWalker creation failed: {e}"))?;

    let mut nodes = Vec::new();
    let mut visited = 0usize;

    if let Some(hwnd_u32) = target_window_id {
        if !excluded_queries.is_empty() {
            if let Ok(windows) = crate::capture::window::get_windows() {
                if let Some(win) = windows.iter().find(|w| w.id().ok() == Some(hwnd_u32)) {
                    let title = win.title().unwrap_or_default();
                    let app = win.app_name().unwrap_or_default();
                    if super::window_matches_any_exclusion(hwnd_u32, &title, &app, excluded_queries)
                    {
                        return Ok(nodes);
                    }
                }
            }
        }
        let root = resolve_cached_root(&automation, hwnd_u32, &cache_request)
            .map_err(|e| format!("element_from_handle(0x{hwnd_u32:08X}) failed: {e}"))?;
        walk_window_tree(
            root,
            &walker,
            &cache_request,
            screen_bounds,
            start,
            &mut visited,
            &mut nodes,
        );
        return Ok(nodes);
    }

    let walkable = collect_matching_window_hwnds(screen_bounds, excluded_queries)?;
    if walkable.is_empty() {
        return Ok(nodes);
    }

    let mut had_error = false;
    for win in walkable {
        if nodes.len() >= MAX_NODES || visited >= MAX_VISITED || start.elapsed() >= WALK_BUDGET {
            break;
        }
        let start_idx = nodes.len();
        match resolve_cached_root(&automation, win.hwnd, &cache_request) {
            Ok(root) => {
                walk_window_tree(
                    root,
                    &walker,
                    &cache_request,
                    screen_bounds,
                    start,
                    &mut visited,
                    &mut nodes,
                );
                // Filter out controls whose center point is occluded by a higher-Z foreground window.
                if !win.occluders.is_empty() {
                    let mut idx = start_idx;
                    while idx < nodes.len() {
                        let cx = nodes[idx].center_x();
                        let cy = nodes[idx].center_y();
                        if win
                            .occluders
                            .iter()
                            .any(|&occ| super::point_in_rect(cx, cy, occ))
                        {
                            nodes.swap_remove(idx);
                        } else {
                            idx += 1;
                        }
                    }
                }
            }
            Err(e) => {
                had_error = true;
                debug!("Skipping UIA root for HWND 0x{:08X}: {e}", win.hwnd);
            }
        }
    }

    if nodes.is_empty() && had_error {
        return Err("UIA yielded 0 nodes after root resolution errors".to_string());
    }

    Ok(nodes)
}

/// Query real Windows UI Automation accessibility nodes for a target window or screen region.
///
/// Spawns a short-lived worker thread guarded by a 250 ms timeout to isolate COM apartment
/// initialization from WinRT/WGC on the main thread and prevent unresponsive apps from stalling
/// capture. Gracefully falls back to `xcap` top-level window enumeration only when UIA
/// initialization fails, times out, or yields 0 nodes on error.
pub(super) fn query_windows_uia_nodes(
    screen_bounds: Option<(i32, i32, u32, u32)>,
    target_window_id: Option<u32>,
    excluded_queries: &[String],
) -> Vec<AccessibilityNode> {
    let Some(guard) =
        InflightUiaGuard::try_acquire(&INFLIGHT_UIA_WORKERS, MAX_INFLIGHT_UIA_WORKERS)
    else {
        debug!(
            "In-flight Windows UIA worker cap ({MAX_INFLIGHT_UIA_WORKERS}) reached; using xcap fallback"
        );
        return super::query_xcap_fallback_nodes(screen_bounds, target_window_id, excluded_queries);
    };

    let (tx, rx) = mpsc::sync_channel::<Result<Vec<AccessibilityNode>, String>>(1);
    let owned_excluded: Vec<String> = excluded_queries.to_vec();

    let spawn_result = thread::Builder::new()
        .name("rgc-uia-query".to_string())
        .spawn(move || {
            let _guard = guard;
            let result = query_windows_uia_worker(screen_bounds, target_window_id, &owned_excluded);
            let _ = tx.try_send(result);
        });

    if let Err(err) = spawn_result {
        debug!("Failed to spawn Windows UIA worker thread ({err}); using xcap fallback");
        return super::query_xcap_fallback_nodes(screen_bounds, target_window_id, excluded_queries);
    }

    match rx.recv_timeout(OUTER_TIMEOUT) {
        Ok(Ok(nodes)) => nodes,
        Ok(Err(err)) => {
            debug!("Windows UIA query failed ({err}); falling back to xcap window enumeration");
            super::query_xcap_fallback_nodes(screen_bounds, target_window_id, excluded_queries)
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            debug!(
                "Windows UIA query timed out after {}ms; falling back to xcap window enumeration",
                OUTER_TIMEOUT.as_millis()
            );
            super::query_xcap_fallback_nodes(screen_bounds, target_window_id, excluded_queries)
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            debug!(
                "Windows UIA worker exited unexpectedly; falling back to xcap window enumeration"
            );
            super::query_xcap_fallback_nodes(screen_bounds, target_window_id, excluded_queries)
        }
    }
}
