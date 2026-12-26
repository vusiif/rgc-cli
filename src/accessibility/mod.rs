#![forbid(unsafe_code)]

//! Accessibility tree query and spatial fusion with Set-of-Mark (SoM) vision detection.
//!
//! Bridges visual perception with OS accessibility semantics:
//! 1. Represents structured accessibility nodes (role, label, state, screen bounding box).
//! 2. Performs geometric spatial fusion (IoU and containment matching) to associate
//!    visual element bounding boxes with OS accessibility semantic labels (e.g. "Button Save").
//! 3. Injects interactive accessibility controls that lack distinct visual borders.

use serde::{Deserialize, Serialize};

use crate::api::UiElement;
use crate::cli::MaskEffect;
use crate::coords::CoordinateTransform;

#[cfg(target_os = "windows")]
mod windows_uia;

/// Normalized accessibility node representing an OS desktop UI element.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccessibilityNode {
    /// Screen desktop X coordinate.
    pub screen_x: i32,
    /// Screen desktop Y coordinate.
    pub screen_y: i32,
    /// Width in screen pixels.
    pub width: u32,
    /// Height in screen pixels.
    pub height: u32,
    /// Control role (e.g., "Button", "Edit", "ComboBox", "CheckBox", "RadioButton", "MenuItem", "Hyperlink", "TabItem", "Window").
    pub role: String,
    /// Human-readable name or label (e.g., "Save", "Submit", "Search").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Whether the control is currently enabled for interaction.
    pub enabled: bool,
}

impl AccessibilityNode {
    pub fn new(
        screen_x: i32,
        screen_y: i32,
        width: u32,
        height: u32,
        role: impl Into<String>,
        label: Option<String>,
        enabled: bool,
    ) -> Self {
        Self {
            screen_x,
            screen_y,
            width,
            height,
            role: role.into(),
            label,
            enabled,
        }
    }

    /// Center X coordinate in screen desktop space.
    pub fn center_x(&self) -> i32 {
        ((self.screen_x as i64) + (self.width as i64) / 2).clamp(i32::MIN as i64, i32::MAX as i64)
            as i32
    }

    /// Center Y coordinate in screen desktop space.
    pub fn center_y(&self) -> i32 {
        ((self.screen_y as i64) + (self.height as i64) / 2).clamp(i32::MIN as i64, i32::MAX as i64)
            as i32
    }

    /// Bounding rectangle tuple (x, y, width, height).
    pub fn bounds(&self) -> (i32, i32, u32, u32) {
        (self.screen_x, self.screen_y, self.width, self.height)
    }

    /// Whether this node represents a typical interactive control eligible for click automation.
    pub fn is_interactive(&self) -> bool {
        const INTERACTIVE_ROLES: &[&str] = &[
            "button",
            "edit",
            "textbox",
            "combobox",
            "checkbox",
            "radiobutton",
            "menuitem",
            "hyperlink",
            "link",
            "tabitem",
            "splitbutton",
            "slider",
            "spinner",
            "listitem",
            "treeitem",
            "dataitem",
            "toggle",
        ];
        INTERACTIVE_ROLES
            .iter()
            .any(|role| self.role.eq_ignore_ascii_case(role))
    }
}

/// Calculate Intersection-over-Union (IoU) of two bounding rectangles in the same coordinate space.
pub fn calculate_rect_iou(r1: (i32, i32, u32, u32), r2: (i32, i32, u32, u32)) -> f32 {
    let (x1, y1, w1, h1) = r1;
    let (x2, y2, w2, h2) = r2;

    if w1 == 0 || h1 == 0 || w2 == 0 || h2 == 0 {
        return 0.0;
    }

    let left = (x1 as i64).max(x2 as i64);
    let top = (y1 as i64).max(y2 as i64);
    let right = ((x1 as i64) + (w1 as i64)).min((x2 as i64) + (w2 as i64));
    let bottom = ((y1 as i64) + (h1 as i64)).min((y2 as i64) + (h2 as i64));

    if right <= left || bottom <= top {
        return 0.0;
    }

    let intersection_area = ((right - left) as f64) * ((bottom - top) as f64);
    let area1 = (w1 as f64) * (h1 as f64);
    let area2 = (w2 as f64) * (h2 as f64);
    let union_area = area1 + area2 - intersection_area;

    if union_area <= 0.0 {
        0.0
    } else {
        (intersection_area / union_area) as f32
    }
}

/// Check if a 2D point is contained within a rectangle.
pub fn point_in_rect(px: i32, py: i32, rect: (i32, i32, u32, u32)) -> bool {
    let (rx, ry, rw, rh) = rect;
    let px64 = px as i64;
    let py64 = py as i64;
    let rx64 = rx as i64;
    let ry64 = ry as i64;
    px64 >= rx64 && px64 < (rx64 + rw as i64) && py64 >= ry64 && py64 < (ry64 + rh as i64)
}

/// Calculate what percentage of `inner` is covered by `outer`.
pub fn containment_ratio(inner: (i32, i32, u32, u32), outer: (i32, i32, u32, u32)) -> f32 {
    let (ix, iy, iw, ih) = inner;
    let (ox, oy, ow, oh) = outer;

    if iw == 0 || ih == 0 || ow == 0 || oh == 0 {
        return 0.0;
    }

    let left = (ix as i64).max(ox as i64);
    let top = (iy as i64).max(oy as i64);
    let right = ((ix as i64) + (iw as i64)).min((ox as i64) + (ow as i64));
    let bottom = ((iy as i64) + (ih as i64)).min((oy as i64) + (oh as i64));

    if right <= left || bottom <= top {
        return 0.0;
    }

    let intersection_area = ((right - left) as f64) * ((bottom - top) as f64);
    let inner_area = (iw as f64) * (ih as f64);

    (intersection_area / inner_area) as f32
}

/// Check if two `(x, y, width, height)` rectangles have a non-empty intersection.
pub(crate) fn rects_intersect(a: (i32, i32, u32, u32), b: (i32, i32, u32, u32)) -> bool {
    let (ax, ay, aw, ah) = a;
    let (bx, by, bw, bh) = b;
    if aw == 0 || ah == 0 || bw == 0 || bh == 0 {
        return false;
    }
    let a_right = (ax as i64) + (aw as i64);
    let a_bottom = (ay as i64) + (ah as i64);
    let b_right = (bx as i64) + (bw as i64);
    let b_bottom = (by as i64) + (bh as i64);
    (ax as i64) < b_right
        && a_right > (bx as i64)
        && (ay as i64) < b_bottom
        && a_bottom > (by as i64)
}

/// Remove any accessibility node whose screen bounds intersect a redacted canvas region (mapped
/// to OS screen space via `transform`) or whose label/title matches an excluded window rule
/// (case-insensitive substring).
pub fn filter_redacted_a11y_nodes(
    nodes: Vec<AccessibilityNode>,
    redactions: &[(u32, u32, u32, u32, MaskEffect)],
    transform: &CoordinateTransform,
    excluded_window_titles: &[String],
) -> Vec<AccessibilityNode> {
    let excluded_lower: Vec<String> = excluded_window_titles
        .iter()
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    if redactions.is_empty() && excluded_lower.is_empty() {
        return nodes;
    }

    // Use outward rounding (floor for top-left, ceil for bottom-right) when mapping canvas
    // redactions back to screen coordinates so fractional scales never shrink a privacy mask.
    let scale = transform.screen_coord_scale();
    let screen_redactions: Vec<(i32, i32, u32, u32)> = redactions
        .iter()
        .filter_map(|&(rx, ry, rw, rh, _)| {
            if rw == 0 || rh == 0 {
                return None;
            }
            let phys_x0 = (rx as f64) + (transform.crop_offset.0 as f64);
            let phys_y0 = (ry as f64) + (transform.crop_offset.1 as f64);
            let phys_x1 = (rx.saturating_add(rw) as f64) + (transform.crop_offset.0 as f64);
            let phys_y1 = (ry.saturating_add(rh) as f64) + (transform.crop_offset.1 as f64);

            let sx0 = ((transform.screen_origin.0 as f64) + (phys_x0 / scale).floor())
                .clamp(i32::MIN as f64, i32::MAX as f64) as i32;
            let sy0 = ((transform.screen_origin.1 as f64) + (phys_y0 / scale).floor())
                .clamp(i32::MIN as f64, i32::MAX as f64) as i32;
            let sx1 = ((transform.screen_origin.0 as f64) + (phys_x1 / scale).ceil())
                .clamp(i32::MIN as f64, i32::MAX as f64) as i32;
            let sy1 = ((transform.screen_origin.1 as f64) + (phys_y1 / scale).ceil())
                .clamp(i32::MIN as f64, i32::MAX as f64) as i32;

            let left = sx0.min(sx1);
            let top = sy0.min(sy1);
            let w = (sx1 as i64 - sx0 as i64)
                .unsigned_abs()
                .clamp(1, u32::MAX as u64) as u32;
            let h = (sy1 as i64 - sy0 as i64)
                .unsigned_abs()
                .clamp(1, u32::MAX as u64) as u32;
            Some((left, top, w, h))
        })
        .collect();

    nodes
        .into_iter()
        .filter(|node| {
            if !excluded_lower.is_empty() {
                if let Some(ref label) = node.label {
                    let label_lower = label.to_lowercase();
                    if excluded_lower.iter().any(|rule| label_lower.contains(rule)) {
                        return false;
                    }
                }
            }

            let bounds = node.bounds();
            !screen_redactions
                .iter()
                .any(|&red| rects_intersect(bounds, red))
        })
        .collect()
}

/// Fuse detected visual UI elements with accessibility nodes.
///
/// Modifies visual elements in place by attaching `role`, `label`, and `enabled` attributes.
/// If `inject_missing` is true, high-value interactive accessibility controls that were
/// missed by edge/visual clustering are transformed into image space and appended as `UiElement`.
///
/// Returns the number of fused and injected elements.
pub fn fuse_accessibility_and_vision(
    elements: &mut Vec<UiElement>,
    a11y_nodes: &[AccessibilityNode],
    transform: &CoordinateTransform,
    inject_missing: bool,
) -> usize {
    if a11y_nodes.is_empty() {
        return 0;
    }

    let mut matched_nodes = vec![false; a11y_nodes.len()];
    let mut fused_count = 0;

    // 1. Associate each visual element with the closest matching accessibility node in screen space
    for elem in elements.iter_mut() {
        let elem_screen_cx = match elem.screen_center_x {
            Some(cx) => cx,
            None => {
                let (cx, _) = transform.image_to_screen(elem.center_x, elem.center_y);
                cx
            }
        };
        let elem_screen_cy = match elem.screen_center_y {
            Some(cy) => cy,
            None => {
                let (_, cy) = transform.image_to_screen(elem.center_x, elem.center_y);
                cy
            }
        };

        let (screen_tl_x, screen_tl_y) = transform.image_to_screen(elem.x, elem.y);
        let (screen_br_x, screen_br_y) = transform.image_to_screen(
            elem.x.saturating_add(elem.width),
            elem.y.saturating_add(elem.height),
        );

        let elem_screen_w = ((screen_br_x as i64) - (screen_tl_x as i64))
            .unsigned_abs()
            .min(u32::MAX as u64) as u32;
        let elem_screen_h = ((screen_br_y as i64) - (screen_tl_y as i64))
            .unsigned_abs()
            .min(u32::MAX as u64) as u32;
        let elem_rect = (screen_tl_x, screen_tl_y, elem_screen_w, elem_screen_h);

        let mut best_score = 0.0f32;
        let mut best_idx = None;

        for (idx, node) in a11y_nodes.iter().enumerate() {
            let node_rect = node.bounds();
            let iou = calculate_rect_iou(elem_rect, node_rect);

            // Prevent giant non-interactive containers (Window, Pane, Group, etc.) from hijacking
            // small visual controls purely via center-containment without genuine geometric overlap.
            if !node.is_interactive() && iou < 0.4 {
                continue;
            }

            let contains_center = point_in_rect(elem_screen_cx, elem_screen_cy, node_rect);
            let contain_ratio = containment_ratio(elem_rect, node_rect);

            // Compute composite match score
            let mut score = iou * 0.6;
            if contains_center {
                score += 0.25;
            }
            if contain_ratio > 0.6 {
                score += 0.15;
            }

            // Prefer interactive controls over giant root windows or background frames
            if node.is_interactive() {
                score += 0.1;
            }

            if score > best_score && score >= 0.20 {
                best_score = score;
                best_idx = Some(idx);
            }
        }

        if let Some(idx) = best_idx {
            let node = &a11y_nodes[idx];
            elem.role = Some(node.role.clone());
            elem.label = node.label.clone();
            elem.enabled = Some(node.enabled);
            elem.source = Some("hybrid".to_string());
            matched_nodes[idx] = true;
            fused_count += 1;
        }
    }

    // 2. Optionally inject unmatched interactive accessibility nodes into the UiElement set
    if inject_missing {
        let (output_w, output_h) = transform.output_size;
        let max_id = elements.iter().map(|e| e.id).max().unwrap_or(0);
        let mut next_id = max_id + 1;

        for (idx, node) in a11y_nodes.iter().enumerate() {
            if matched_nodes[idx] || !node.is_interactive() {
                continue;
            }

            // Check if node is large enough to be an interactive target
            if node.width < 8 || node.height < 8 {
                continue;
            }

            // Map screen coordinates back to image space
            let (img_tl_x, img_tl_y) = transform.screen_to_image(node.screen_x, node.screen_y);
            let br_screen_x = ((node.screen_x as i64) + (node.width as i64))
                .clamp(i32::MIN as i64, i32::MAX as i64) as i32;
            let br_screen_y = ((node.screen_y as i64) + (node.height as i64))
                .clamp(i32::MIN as i64, i32::MAX as i64) as i32;
            let (img_br_x, img_br_y) = transform.screen_to_image(br_screen_x, br_screen_y);

            // Clamp to output image boundary
            let img_x0 = img_tl_x.clamp(0, output_w as i32) as u32;
            let img_y0 = img_tl_y.clamp(0, output_h as i32) as u32;
            let img_x1 = img_br_x.clamp(0, output_w as i32) as u32;
            let img_y1 = img_br_y.clamp(0, output_h as i32) as u32;

            if img_x1 <= img_x0 || img_y1 <= img_y0 {
                continue;
            }

            let width = img_x1 - img_x0;
            let height = img_y1 - img_y0;

            if width < 6 || height < 6 {
                continue;
            }

            let mut injected = UiElement::new(next_id, img_x0, img_y0, width, height);
            injected.role = Some(node.role.clone());
            injected.label = node.label.clone();
            injected.enabled = Some(node.enabled);
            injected.source = Some("accessibility".to_string());

            let (sc_x, sc_y) = transform.image_to_screen(injected.center_x, injected.center_y);
            let (st_x, st_y) = transform.image_to_screen(injected.x, injected.y);
            injected.screen_center_x = Some(sc_x);
            injected.screen_center_y = Some(sc_y);
            injected.screen_x = Some(st_x);
            injected.screen_y = Some(st_y);

            elements.push(injected);
            next_id += 1;
            fused_count += 1;
        }
    }

    fused_count
}

/// Fallback accessibility enumeration using `xcap` top-level windows.
///
/// Used on non-Windows platforms and on Windows only when UIA initialization fails,
/// times out, or yields zero nodes after an error.
pub(crate) fn query_xcap_fallback_nodes(
    screen_bounds: Option<(i32, i32, u32, u32)>,
    target_window_id: Option<u32>,
    excluded_queries: &[String],
) -> Vec<AccessibilityNode> {
    let mut nodes = Vec::new();

    if let Ok(windows) = crate::capture::window::get_windows() {
        for w in windows {
            let win_id = w.id().unwrap_or(0);
            if let Some(target_id) = target_window_id {
                if w.id().ok() != Some(target_id) {
                    continue;
                }
            }

            let is_minimized = w.is_minimized().unwrap_or(false);
            let width = w.width().unwrap_or(0);
            let height = w.height().unwrap_or(0);
            if is_minimized || width == 0 || height == 0 {
                continue;
            }

            let x = w.x().unwrap_or(0);
            let y = w.y().unwrap_or(0);

            // Filter by screen capture area if bounded before reading title/app metadata
            if let Some((sx, sy, sw, sh)) = screen_bounds {
                if !rects_intersect((x, y, width, height), (sx, sy, sw, sh)) {
                    continue;
                }
            }

            let title = w.title().unwrap_or_default();
            let app_name = if !excluded_queries.is_empty() || title.is_empty() {
                w.app_name().unwrap_or_default()
            } else {
                String::new()
            };
            if window_matches_any_exclusion(win_id, &title, &app_name, excluded_queries) {
                continue;
            }

            let label = if !title.is_empty() {
                Some(title)
            } else {
                if app_name.is_empty() {
                    continue;
                }
                Some(app_name)
            };

            nodes.push(AccessibilityNode::new(
                x, y, width, height, "Window", label, true,
            ));
        }
    }

    nodes
}

/// Check whether a top-level window matches any excluded/masked window query rule
/// (by exact numeric/hex ID or case-insensitive substring on title / app_name).
pub(crate) fn window_matches_any_exclusion(
    win_id: u32,
    title: &str,
    app_name: &str,
    excluded_queries: &[String],
) -> bool {
    if excluded_queries.is_empty() {
        return false;
    }
    let title_low = title.to_lowercase();
    let app_low = app_name.to_lowercase();
    for raw in excluded_queries {
        let q = raw.trim();
        if q.is_empty() {
            continue;
        }
        if let Some(parsed_id) = crate::capture::window::parse_window_id(q) {
            if win_id == parsed_id {
                return true;
            }
        }
        let q_low = q.to_lowercase();
        if title_low.contains(&q_low) || app_low.contains(&q_low) {
            return true;
        }
    }
    false
}

/// Retrieve system accessibility nodes intersecting with the target screen capture area,
/// optionally scoped to a specific target window handle/ID and excluding redacted/excluded windows
/// before UIA traversal.
pub fn query_system_accessibility_nodes_filtered(
    screen_bounds: Option<(i32, i32, u32, u32)>,
    target_window_id: Option<u32>,
    excluded_queries: &[String],
) -> Vec<AccessibilityNode> {
    #[cfg(target_os = "windows")]
    {
        windows_uia::query_windows_uia_nodes(screen_bounds, target_window_id, excluded_queries)
    }
    #[cfg(not(target_os = "windows"))]
    {
        query_xcap_fallback_nodes(screen_bounds, target_window_id, excluded_queries)
    }
}

/// Retrieve system accessibility nodes intersecting with the target screen capture area,
/// optionally scoped to a specific target window handle/ID.
pub fn query_system_accessibility_nodes_for_window(
    screen_bounds: Option<(i32, i32, u32, u32)>,
    target_window_id: Option<u32>,
) -> Vec<AccessibilityNode> {
    query_system_accessibility_nodes_filtered(screen_bounds, target_window_id, &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_calculate_rect_iou() {
        // Completely identical boxes
        let r1 = (100, 100, 50, 50);
        let r2 = (100, 100, 50, 50);
        assert!((calculate_rect_iou(r1, r2) - 1.0).abs() < 1e-4);

        // Completely disjoint boxes
        let r3 = (200, 200, 50, 50);
        assert_eq!(calculate_rect_iou(r1, r3), 0.0);

        // Half overlap along X
        let r4 = (125, 100, 50, 50);
        let iou = calculate_rect_iou(r1, r4);
        // intersection = 25 * 50 = 1250, union = 2500 + 2500 - 1250 = 3750, iou = 1250/3750 = 0.3333
        assert!((iou - 0.3333).abs() < 1e-3);
    }

    #[test]
    fn test_point_in_rect() {
        let rect = (50, 50, 100, 100);
        assert!(point_in_rect(50, 50, rect));
        assert!(point_in_rect(100, 100, rect));
        assert!(point_in_rect(149, 149, rect));
        assert!(!point_in_rect(49, 50, rect));
        assert!(!point_in_rect(150, 150, rect));
    }

    #[test]
    fn test_containment_ratio() {
        let inner = (10, 10, 20, 20); // area 400
        let outer = (0, 0, 100, 100); // contains inner completely
        assert!((containment_ratio(inner, outer) - 1.0).abs() < 1e-4);

        let outer_half = (10, 10, 10, 20); // overlaps half of inner (area 200)
        assert!((containment_ratio(inner, outer_half) - 0.5).abs() < 1e-4);
    }

    #[test]
    fn test_fuse_accessibility_and_vision() {
        let transform = CoordinateTransform::identity((1920, 1080));

        // Create visual elements
        let mut elements = vec![
            UiElement::new(1, 100, 100, 80, 30),  // Vision button
            UiElement::new(2, 500, 500, 200, 40), // Vision input
        ];

        // Ensure screen coordinates are set
        for e in &mut elements {
            e.screen_center_x = Some(e.center_x as i32);
            e.screen_center_y = Some(e.center_y as i32);
            e.screen_x = Some(e.x as i32);
            e.screen_y = Some(e.y as i32);
        }

        // Accessibility nodes
        let a11y_nodes = vec![
            AccessibilityNode::new(98, 98, 84, 34, "Button", Some("Submit".to_string()), true),
            AccessibilityNode::new(
                495,
                495,
                210,
                45,
                "Edit",
                Some("Username".to_string()),
                true,
            ),
            AccessibilityNode::new(800, 800, 60, 30, "Button", Some("Cancel".to_string()), true), // Missed by vision
        ];

        let count = fuse_accessibility_and_vision(&mut elements, &a11y_nodes, &transform, true);
        assert_eq!(count, 3); // 2 fused + 1 injected
        assert_eq!(elements.len(), 3);

        // Verify fused element 1
        assert_eq!(elements[0].role.as_deref(), Some("Button"));
        assert_eq!(elements[0].label.as_deref(), Some("Submit"));
        assert_eq!(elements[0].source.as_deref(), Some("hybrid"));

        // Verify fused element 2
        assert_eq!(elements[1].role.as_deref(), Some("Edit"));
        assert_eq!(elements[1].label.as_deref(), Some("Username"));
        assert_eq!(elements[1].source.as_deref(), Some("hybrid"));

        // Verify injected element 3
        assert_eq!(elements[2].id, 3);
        assert_eq!(elements[2].role.as_deref(), Some("Button"));
        assert_eq!(elements[2].label.as_deref(), Some("Cancel"));
        assert_eq!(elements[2].source.as_deref(), Some("accessibility"));
    }

    #[test]
    fn test_is_interactive_roles() {
        let interactive_roles = [
            "Button",
            "button",
            "Edit",
            "TextBox",
            "ComboBox",
            "CheckBox",
            "RadioButton",
            "MenuItem",
            "Hyperlink",
            "Link",
            "TabItem",
            "SplitButton",
            "Slider",
            "Spinner",
            "ListItem",
            "TreeItem",
            "DataItem",
            "Toggle",
        ];
        for role in interactive_roles {
            let node = AccessibilityNode::new(0, 0, 40, 20, role, None, true);
            assert!(
                node.is_interactive(),
                "expected role '{role}' to be interactive"
            );
        }

        let non_interactive_roles = [
            "Window",
            "Pane",
            "Group",
            "Text",
            "Image",
            "ToolBar",
            "MenuBar",
            "StatusBar",
            "TitleBar",
            "ScrollBar",
            "Separator",
            "Custom",
        ];
        for role in non_interactive_roles {
            let node = AccessibilityNode::new(0, 0, 100, 40, role, None, true);
            assert!(
                !node.is_interactive(),
                "expected role '{role}' to be non-interactive"
            );
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn test_windows_uia_control_type_mapping() {
        use uiautomation::types::ControlType;

        let interactive_types = [
            (ControlType::Button, "Button"),
            (ControlType::Edit, "Edit"),
            (ControlType::ComboBox, "ComboBox"),
            (ControlType::CheckBox, "CheckBox"),
            (ControlType::RadioButton, "RadioButton"),
            (ControlType::MenuItem, "MenuItem"),
            (ControlType::Hyperlink, "Hyperlink"),
            (ControlType::TabItem, "TabItem"),
            (ControlType::SplitButton, "SplitButton"),
            (ControlType::Slider, "Slider"),
            (ControlType::Spinner, "Spinner"),
            (ControlType::ListItem, "ListItem"),
            (ControlType::TreeItem, "TreeItem"),
            (ControlType::DataItem, "DataItem"),
        ];

        for (control_type, expected_role) in interactive_types {
            let mapped = windows_uia::map_control_type_to_role(control_type);
            assert_eq!(mapped, expected_role);
            let node = AccessibilityNode::new(0, 0, 20, 20, mapped, None, true);
            assert!(
                node.is_interactive(),
                "mapped role '{mapped}' for {control_type:?} should be interactive"
            );
        }

        assert_eq!(
            windows_uia::map_control_type_to_role(ControlType::Window),
            "Window"
        );
        assert_eq!(
            windows_uia::map_control_type_to_role(ControlType::Pane),
            "Pane"
        );
        assert_eq!(
            windows_uia::map_control_type_to_role(ControlType::Text),
            "Text"
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn test_windows_uia_rect_conversion_and_pruning() {
        // Exact half-open Win32 rect math (no +1 inflation)
        assert_eq!(
            windows_uia::rect_edges_to_bounds(10, 20, 110, 70),
            Some((10, 20, 100, 50))
        );
        // Multi-monitor negative coordinates
        assert_eq!(
            windows_uia::rect_edges_to_bounds(-1920, -100, -1820, 0),
            Some((-1920, -100, 100, 100))
        );
        // Empty and inverted rects rejected
        assert_eq!(windows_uia::rect_edges_to_bounds(10, 20, 10, 70), None);
        assert_eq!(windows_uia::rect_edges_to_bounds(10, 20, 110, 20), None);
        assert_eq!(windows_uia::rect_edges_to_bounds(50, 20, 10, 70), None);

        // Rect intersection
        let screen = (0, 0, 1920, 1080);
        assert!(windows_uia::rects_intersect((100, 100, 50, 30), screen));
        assert!(windows_uia::rects_intersect((-10, 100, 20, 30), screen));
        assert!(!windows_uia::rects_intersect((1920, 0, 50, 30), screen));
        assert!(!windows_uia::rects_intersect((-50, 0, 50, 30), screen));
        assert!(!windows_uia::rects_intersect((100, 100, 0, 30), screen));

        // Pruning logic
        assert!(windows_uia::should_prune_element(
            true,
            Some((100, 100, 50, 30)),
            Some(screen)
        ));
        assert!(windows_uia::should_prune_element(false, None, Some(screen)));
        assert!(windows_uia::should_prune_element(
            false,
            Some((100, 100, 0, 30)),
            Some(screen)
        ));
        assert!(windows_uia::should_prune_element(
            false,
            Some((2000, 100, 50, 30)),
            Some(screen)
        ));
        assert!(!windows_uia::should_prune_element(
            false,
            Some((100, 100, 50, 30)),
            Some(screen)
        ));
        assert!(!windows_uia::should_prune_element(
            false,
            Some((-500, 100, 50, 30)),
            None
        ));

        // Node emission filtering for anonymous structural wrappers
        assert!(!windows_uia::should_emit_node("Pane", None));
        assert!(!windows_uia::should_emit_node("Group", None));
        assert!(!windows_uia::should_emit_node("Custom", None));
        assert!(windows_uia::should_emit_node("Pane", Some("Toolbar Host")));
        assert!(windows_uia::should_emit_node("Button", None));
        assert!(windows_uia::should_emit_node("Window", None));
    }

    #[test]
    fn test_fuse_does_not_hijack_small_button_with_giant_container() {
        let transform = CoordinateTransform::identity((1920, 1080));

        // Small visual button at (100, 100, 80, 30) and a visual text badge at (300, 300, 100, 40)
        let mut elements = vec![
            UiElement::new(1, 100, 100, 80, 30),
            UiElement::new(2, 300, 300, 100, 40),
        ];
        for e in &mut elements {
            e.screen_center_x = Some(e.center_x as i32);
            e.screen_center_y = Some(e.center_y as i32);
            e.screen_x = Some(e.x as i32);
            e.screen_y = Some(e.y as i32);
        }

        // Giant root Window and Pane contain element 1 completely (contains_center=true, contain_ratio=1.0),
        // while a tightly matching non-interactive Text node overlaps element 2 with IoU > 0.4.
        let a11y_nodes = vec![
            AccessibilityNode::new(
                0,
                0,
                1920,
                1080,
                "Window",
                Some("App Root".to_string()),
                true,
            ),
            AccessibilityNode::new(
                50,
                50,
                800,
                600,
                "Pane",
                Some("Content Host".to_string()),
                true,
            ),
            AccessibilityNode::new(
                302,
                302,
                96,
                36,
                "Text",
                Some("Status Label".to_string()),
                true,
            ),
        ];

        let count = fuse_accessibility_and_vision(&mut elements, &a11y_nodes, &transform, false);
        assert_eq!(count, 1, "Only closely matching Text node should fuse");

        // Element 1 must NOT be hijacked by giant Window/Pane
        assert!(elements[0].role.is_none());
        assert!(elements[0].label.is_none());
        assert_eq!(elements[0].source.as_deref(), Some("vision"));

        // Element 2 matches closely overlapping Text node (IoU >= 0.4)
        assert_eq!(elements[1].role.as_deref(), Some("Text"));
        assert_eq!(elements[1].label.as_deref(), Some("Status Label"));
        assert_eq!(elements[1].source.as_deref(), Some("hybrid"));
    }

    #[test]
    fn test_filter_redacted_a11y_nodes_by_bounds_and_excluded_titles() {
        use crate::coords::ScreenCoordSpace;

        // Physical 1.5x with origin (100, 50), crop (20, 30), image_scale 0.5
        // Canvas redaction (100, 80, 120, 40) -> screen (100+20+100, 50+30+80) = (220, 160, 120, 40)
        let phys_tf = CoordinateTransform::new(
            (100, 50),
            1.5,
            (20, 30),
            0.5,
            (0, 0),
            (800, 600),
            (400, 300),
        )
        .with_screen_coord_space(ScreenCoordSpace::Physical);

        let nodes = vec![
            // Inside redacted area (screen 220..340, 160..200) -> MUST be removed
            AccessibilityNode::new(
                230,
                170,
                50,
                20,
                "Button",
                Some("Copy Password".to_string()),
                true,
            ),
            // Partially intersecting redacted area -> MUST be removed
            AccessibilityNode::new(
                330,
                190,
                40,
                30,
                "Edit",
                Some("Secret Token".to_string()),
                true,
            ),
            // Edge-adjacent outside redacted area (starts at x=340) -> MUST be kept
            AccessibilityNode::new(
                340,
                160,
                60,
                30,
                "Button",
                Some("Public Save".to_string()),
                true,
            ),
            // Outside redacted area, but label matches excluded window title (case-insensitive) -> MUST be removed
            AccessibilityNode::new(
                500,
                400,
                120,
                40,
                "Window",
                Some("1PASSWORD Vault".to_string()),
                true,
            ),
            // Outside redacted area and non-excluded -> MUST be kept
            AccessibilityNode::new(500, 500, 80, 30, "Button", Some("OK".to_string()), true),
        ];

        let redactions = vec![(100, 80, 120, 40, MaskEffect::Blackout)];
        let excluded = vec!["1password".to_string()];

        let filtered = filter_redacted_a11y_nodes(nodes, &redactions, &phys_tf, &excluded);
        let labels: Vec<Option<&str>> = filtered.iter().map(|n| n.label.as_deref()).collect();
        assert_eq!(labels, vec![Some("Public Save"), Some("OK")]);

        // Logical 2.0x (macOS Retina): origin (100, 50), crop (16, 64), canvas redaction (200, 100, 160, 80)
        // -> screen logical (100 + 216/2, 50 + 164/2) = (208, 132), size (80, 40)
        let logical_tf = CoordinateTransform::new(
            (100, 50),
            2.0,
            (16, 64),
            0.5,
            (0, 0),
            (1600, 1000),
            (800, 500),
        )
        .with_screen_coord_space(ScreenCoordSpace::Logical);

        let logical_nodes = vec![
            AccessibilityNode::new(
                220,
                140,
                30,
                20,
                "Button",
                Some("Redacted".to_string()),
                true,
            ),
            AccessibilityNode::new(
                300,
                140,
                30,
                20,
                "Button",
                Some("Visible".to_string()),
                true,
            ),
        ];
        let logical_filtered = filter_redacted_a11y_nodes(
            logical_nodes,
            &[(200, 100, 160, 80, MaskEffect::Blur)],
            &logical_tf,
            &[],
        );
        assert_eq!(logical_filtered.len(), 1);
        assert_eq!(logical_filtered[0].label.as_deref(), Some("Visible"));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn test_windows_uia_inflight_worker_cap_and_raii_release() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        static TEST_INFLIGHT: AtomicUsize = AtomicUsize::new(0);

        let g1 = windows_uia::InflightUiaGuard::try_acquire(
            &TEST_INFLIGHT,
            windows_uia::MAX_INFLIGHT_UIA_WORKERS,
        )
        .expect("First slot should succeed");
        let g2 = windows_uia::InflightUiaGuard::try_acquire(
            &TEST_INFLIGHT,
            windows_uia::MAX_INFLIGHT_UIA_WORKERS,
        )
        .expect("Second slot should succeed");
        assert_eq!(TEST_INFLIGHT.load(Ordering::Acquire), 2);

        // Cap reached -> must refuse 3rd acquire
        assert!(windows_uia::InflightUiaGuard::try_acquire(
            &TEST_INFLIGHT,
            windows_uia::MAX_INFLIGHT_UIA_WORKERS,
        )
        .is_none());

        // Dropping one guard releases its slot
        drop(g1);
        assert_eq!(TEST_INFLIGHT.load(Ordering::Acquire), 1);

        // Panic while holding a guard still releases its slot via RAII Drop
        let panic_res = std::panic::catch_unwind(|| {
            let _g3 = windows_uia::InflightUiaGuard::try_acquire(
                &TEST_INFLIGHT,
                windows_uia::MAX_INFLIGHT_UIA_WORKERS,
            )
            .expect("Slot should be available after drop");
            assert_eq!(TEST_INFLIGHT.load(Ordering::Acquire), 2);
            panic!("simulated UIA worker panic");
        });
        assert!(panic_res.is_err());
        assert_eq!(TEST_INFLIGHT.load(Ordering::Acquire), 1);

        drop(g2);
        assert_eq!(TEST_INFLIGHT.load(Ordering::Acquire), 0);
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "Requires a live Windows desktop session with visible windows"]
    fn test_live_windows_uia_query() {
        use std::collections::BTreeMap;
        use std::time::Instant;

        let windows = crate::capture::window::get_window_infos()
            .expect("failed to enumerate live desktop windows");
        let candidates: Vec<_> = windows
            .into_iter()
            .filter(|w| !w.is_minimized && w.width >= 200 && w.height >= 150)
            .collect();
        assert!(
            !candidates.is_empty(),
            "expected at least one visible non-minimized desktop window"
        );

        // Try focused window first, then other visible windows until we find one exposing UIA controls.
        let mut ordered = candidates;
        ordered.sort_by_key(|w| (!w.is_focused, std::cmp::Reverse(w.width * w.height)));

        let mut best_result = None;
        for win in ordered.iter().take(5) {
            let bounds = Some((win.x, win.y, win.width, win.height));
            let start = Instant::now();
            let nodes = query_system_accessibility_nodes_for_window(bounds, Some(win.id));
            let elapsed = start.elapsed();

            let interactive_count = nodes.iter().filter(|n| n.is_interactive()).count();
            let non_window_count = nodes.iter().filter(|n| n.role != "Window").count();

            let mut roles: BTreeMap<String, usize> = BTreeMap::new();
            for n in &nodes {
                *roles.entry(n.role.clone()).or_insert(0) += 1;
            }

            println!(
                "UIA live window '{}' (0x{:08X}): total={} interactive={} non_window={} elapsed_ms={} roles={:?}",
                win.title,
                win.id,
                nodes.len(),
                interactive_count,
                non_window_count,
                elapsed.as_millis(),
                roles
            );

            // Even if a specific app triggers the 250ms timeout + xcap fallback, it must never hang.
            assert!(
                elapsed.as_millis() < 500,
                "UIA query (including fallback) for '{}' took too long: {}ms",
                win.title,
                elapsed.as_millis()
            );

            if interactive_count > 0
                && non_window_count > 0
                && elapsed.as_millis() < 250
                && best_result.is_none()
            {
                best_result = Some((
                    win.title.clone(),
                    nodes.len(),
                    interactive_count,
                    elapsed,
                    roles,
                ));
            }
        }

        let (title, total, interactive, elapsed, roles) = best_result.expect(
            "expected at least one live desktop window to return interactive UIA controls within 250ms (not just 'Window')",
        );
        assert!(total > 1);
        assert!(interactive > 0);
        assert!(elapsed.as_millis() < 250);
        println!(
            "PASS live Windows UIA: window='{}' total={} interactive={} elapsed={}ms roles={:?}",
            title,
            total,
            interactive,
            elapsed.as_millis(),
            roles
        );

        // Also verify monitor/region-scoped query (`target_window_id = None`) stays bounded.
        let region_bounds = ordered.first().map(|w| (w.x, w.y, w.width, w.height));
        let region_start = Instant::now();
        let region_nodes = query_system_accessibility_nodes_for_window(region_bounds, None);
        let region_elapsed = region_start.elapsed();
        let region_interactive = region_nodes.iter().filter(|n| n.is_interactive()).count();
        println!(
            "UIA live region (target_window_id=None): total={} interactive={} elapsed_ms={}",
            region_nodes.len(),
            region_interactive,
            region_elapsed.as_millis()
        );
        assert!(
            !region_nodes.is_empty(),
            "expected non-empty nodes for region-scoped live UIA query"
        );
        assert!(
            region_elapsed.as_millis() < 500,
            "region-scoped UIA query exceeded 500ms upper bound: {}ms",
            region_elapsed.as_millis()
        );
    }
}
