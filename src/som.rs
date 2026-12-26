#![forbid(unsafe_code)]

use std::collections::VecDeque;

use image::{DynamicImage, Rgba};

use crate::api::UiElement;

const PALETTE: [Rgba<u8>; 6] = [
    Rgba([0, 229, 255, 255]),  // Vivid Cyan
    Rgba([118, 255, 3, 255]),  // Electric Lime
    Rgba([255, 214, 0, 255]),  // Bright Gold
    Rgba([255, 64, 129, 255]), // Hot Pink / Coral
    Rgba([41, 121, 255, 255]), // Electric Blue
    Rgba([224, 64, 251, 255]), // Bright Violet
];

/// Detect interactive UI elements (buttons, inputs, cards) using edge gradient analysis
/// and morphological clustering directly from an RGBA image.
/// Uses a 3-row sliding cache to achieve O(1) row memory overhead and maximum L1/L2 cache locality.
pub fn detect_ui_elements_from_rgba(
    rgba: &image::RgbaImage,
    threshold: u8,
    max_elements: usize,
) -> Vec<UiElement> {
    let width = rgba.width();
    let height = rgba.height();
    if width < 30 || height < 20 || max_elements == 0 {
        return Vec::new();
    }

    let grad_threshold = (threshold as u32).max(5) * 2;

    // Block size for spatial clustering: 4px for standard, 8px for 4K
    let block_size: u32 = if width >= 2560 || height >= 1440 {
        8
    } else {
        4
    };
    let grid_w = width.div_ceil(block_size);
    let grid_h = height.div_ceil(block_size);

    // Step 1: Detect edge pixels using 3-row sliding luminance cache
    let mut block_edges = vec![0u16; (grid_w * grid_h) as usize];

    let w = width as usize;
    let raw_bytes = rgba.as_raw();
    let stride = w * 4;

    let fill_lum_row = |row: u32, buf: &mut [u8], alpha_buf: &mut [u8]| {
        let offset = (row as usize) * stride;
        let slice = &raw_bytes[offset..offset + stride];
        for ((chunk, out_val), out_a) in slice
            .chunks_exact(4)
            .zip(buf.iter_mut())
            .zip(alpha_buf.iter_mut())
            .take(w)
        {
            let r = chunk[0] as u32;
            let g = chunk[1] as u32;
            let b = chunk[2] as u32;
            *out_val = ((r * 299 + g * 587 + b * 114) / 1000) as u8;
            *out_a = chunk[3];
        }
    };

    let mut prev_lum = vec![0u8; w];
    let mut curr_lum = vec![0u8; w];
    let mut next_lum = vec![0u8; w];
    let mut prev_alpha = vec![0u8; w];
    let mut curr_alpha = vec![0u8; w];
    let mut next_alpha = vec![0u8; w];

    fill_lum_row(0, &mut prev_lum, &mut prev_alpha);
    fill_lum_row(1, &mut curr_lum, &mut curr_alpha);

    for y in 1..height.saturating_sub(1) {
        fill_lum_row(y + 1, &mut next_lum, &mut next_alpha);
        let by = y / block_size;
        let by_stride = (by * grid_w) as usize;

        for x in 1..width.saturating_sub(1) {
            let xi = x as usize;
            // Skip transparent/redacted pixels and their 4-neighbor borders so transparent
            // privacy masks do not generate synthetic UI element boundaries.
            if curr_alpha[xi] == 0
                || curr_alpha[xi - 1] == 0
                || curr_alpha[xi + 1] == 0
                || prev_alpha[xi] == 0
                || next_alpha[xi] == 0
            {
                continue;
            }
            let dx = (curr_lum[xi + 1] as i32 - curr_lum[xi - 1] as i32).unsigned_abs();
            let dy = (next_lum[xi] as i32 - prev_lum[xi] as i32).unsigned_abs();

            if dx + dy >= grad_threshold {
                let bx = x / block_size;
                block_edges[by_stride + bx as usize] =
                    block_edges[by_stride + bx as usize].saturating_add(1);
            }
        }

        std::mem::swap(&mut prev_lum, &mut curr_lum);
        std::mem::swap(&mut curr_lum, &mut next_lum);
        std::mem::swap(&mut prev_alpha, &mut curr_alpha);
        std::mem::swap(&mut curr_alpha, &mut next_alpha);
    }

    // Step 2: Binary block mask with morphological dilation (connects borders with internal button text/icons)
    let mut dilated = vec![false; (grid_w * grid_h) as usize];
    for by in 0..grid_h {
        for bx in 0..grid_w {
            if block_edges[(by * grid_w + bx) as usize] >= 2 {
                let y_start = by.saturating_sub(1);
                let y_end = (by + 1).min(grid_h - 1);
                let x_start = bx.saturating_sub(1);
                let x_end = (bx + 1).min(grid_w - 1);
                for ny in y_start..=y_end {
                    let row = (ny * grid_w) as usize;
                    for nx in x_start..=x_end {
                        dilated[row + nx as usize] = true;
                    }
                }
            }
        }
    }

    // Step 3: Connected Component Labeling on block grid (BFS)
    let mut visited = vec![false; (grid_w * grid_h) as usize];
    let mut raw_boxes: Vec<(u32, u32, u32, u32)> = Vec::new();
    let mut queue = VecDeque::new();

    for start_by in 0..grid_h {
        for start_bx in 0..grid_w {
            let start_idx = (start_by * grid_w + start_bx) as usize;
            if !dilated[start_idx] || visited[start_idx] {
                continue;
            }

            let mut min_bx = start_bx;
            let mut max_bx = start_bx;
            let mut min_by = start_by;
            let mut max_by = start_by;

            queue.clear();
            queue.push_back((start_bx, start_by));
            visited[start_idx] = true;

            while let Some((cx, cy)) = queue.pop_front() {
                min_bx = min_bx.min(cx);
                max_bx = max_bx.max(cx);
                min_by = min_by.min(cy);
                max_by = max_by.max(cy);

                // 8-neighbor exploration
                for dy in -1i32..=1 {
                    for dx in -1i32..=1 {
                        if dx == 0 && dy == 0 {
                            continue;
                        }
                        let nx = cx as i32 + dx;
                        let ny = cy as i32 + dy;
                        if nx >= 0 && nx < grid_w as i32 && ny >= 0 && ny < grid_h as i32 {
                            let n_idx = (ny as u32 * grid_w + nx as u32) as usize;
                            if dilated[n_idx] && !visited[n_idx] {
                                visited[n_idx] = true;
                                queue.push_back((nx as u32, ny as u32));
                            }
                        }
                    }
                }
            }

            // Convert block coords to pixel coords
            let px_x = min_bx * block_size;
            let px_y = min_by * block_size;
            let px_w = ((max_bx - min_bx + 1) * block_size).min(width.saturating_sub(px_x));
            let px_h = ((max_by - min_by + 1) * block_size).min(height.saturating_sub(px_y));

            // Filtering heuristics for clickable UI elements
            if px_w < 20 || px_h < 14 {
                continue;
            }
            if px_w > (width as f32 * 0.95) as u32 && px_h > (height as f32 * 0.95) as u32 {
                // Entire screen / background window border
                continue;
            }
            let aspect = px_w as f32 / px_h as f32;
            if !(0.05..=25.0).contains(&aspect) {
                // Single line dividers
                continue;
            }

            raw_boxes.push((px_x, px_y, px_w, px_h));
        }
    }

    // Step 4: Non-Maximum Suppression (NMS) & duplicate suppression
    let mut filtered_boxes: Vec<(u32, u32, u32, u32)> = Vec::new();
    // Sort by area descending (u64 avoids overflow on 4K/panorama canvases)
    raw_boxes.sort_by_key(|b| std::cmp::Reverse((b.2 as u64) * (b.3 as u64)));

    for &(x1, y1, w1, h1) in &raw_boxes {
        let mut keep = true;
        let area1 = (w1 as u64) * (h1 as u64);
        for &(x2, y2, w2, h2) in &filtered_boxes {
            let ix0 = x1.max(x2);
            let iy0 = y1.max(y2);
            let ix1 = x1.saturating_add(w1).min(x2.saturating_add(w2));
            let iy1 = y1.saturating_add(h1).min(y2.saturating_add(h2));

            if ix1 > ix0 && iy1 > iy0 {
                let inter_area = ((ix1 - ix0) as u64) * ((iy1 - iy0) as u64);
                let union_area = area1 + ((w2 as u64) * (h2 as u64)) - inter_area;
                if union_area > 0 && (inter_area as f64 / union_area as f64) > 0.65 {
                    keep = false;
                    break;
                }
            }
        }
        if keep {
            filtered_boxes.push((x1, y1, w1, h1));
        }
    }

    // Step 5: Natural reading order sorting (strict total order: sort by y ascending,
    // then partition into consecutive 24px row bands and sort each band by x ascending).
    sort_boxes_reading_order(&mut filtered_boxes);

    // Step 6: Construct UiElement list with 1-based IDs capped at max_elements
    let mut elements = Vec::with_capacity(filtered_boxes.len().min(max_elements));
    for (idx, &(x, y, w, h)) in filtered_boxes.iter().take(max_elements).enumerate() {
        elements.push(UiElement::new((idx + 1) as u32, x, y, w, h));
    }

    elements
}

/// Sort bounding boxes `(x, y, w, h)` in natural reading order without violating strict weak ordering.
fn sort_boxes_reading_order(boxes: &mut [(u32, u32, u32, u32)]) {
    const BAND_THRESHOLD: u32 = 24;
    boxes.sort_by_key(|&(x, y, _, _)| (y, x));
    let mut band_start = 0usize;
    while band_start < boxes.len() {
        let anchor_y = boxes[band_start].1;
        let mut band_end = band_start + 1;
        while band_end < boxes.len() && boxes[band_end].1.saturating_sub(anchor_y) <= BAND_THRESHOLD
        {
            band_end += 1;
        }
        boxes[band_start..band_end].sort_by_key(|&(x, y, _, _)| (x, y));
        band_start = band_end;
    }
}

/// Detect interactive UI elements (buttons, inputs, cards) using edge gradient analysis
/// and morphological clustering on a dynamic image.
pub fn detect_ui_elements(
    image: &DynamicImage,
    threshold: u8,
    max_elements: usize,
) -> Vec<UiElement> {
    let cow = crate::transform::borrow_or_convert_rgba8(image);
    detect_ui_elements_from_rgba(&cow, threshold, max_elements)
}

/// Render high-contrast Set-of-Mark (SoM) visual bounding boxes and numbered badges onto an RGBA canvas in-place.
pub fn draw_som_overlay_in_place(rgba: &mut image::RgbaImage, elements: &[UiElement]) {
    if elements.is_empty() {
        return;
    }

    let img_w = rgba.width();

    for elem in elements {
        let color = PALETTE[((elem.id.saturating_sub(1)) as usize) % PALETTE.len()];
        let Some((x0, y0)) = crate::transform::draw_rect_border_in_place(
            rgba,
            elem.x,
            elem.y,
            elem.width,
            elem.height,
            2,
            color,
        ) else {
            continue;
        };

        // Draw numbered badge at top-left of the box
        let badge_text = format!("{}", elem.id);
        let badge_w = (badge_text.chars().count() as u32) * 4 + 1;
        let label_x = x0.min(img_w.saturating_sub(badge_w));
        let label_y = if y0 >= 8 { y0.saturating_sub(8) } else { y0 };
        let label_fg = Rgba([0, 0, 0, 255]); // Black text
        let label_bg = color; // Matching vivid badge background

        crate::transform::draw_label_3x5(rgba, label_x, label_y, &badge_text, label_fg, label_bg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::RgbaImage;

    #[test]
    fn test_detect_ui_elements_synthetic() {
        // Create 400x300 dark gray canvas
        let mut img = RgbaImage::from_pixel(400, 300, Rgba([30, 30, 30, 255]));

        // Draw button 1 at (50, 50) with size 100x40 (bright white)
        for y in 50..90 {
            for x in 50..150 {
                img.put_pixel(x, y, Rgba([240, 240, 240, 255]));
            }
        }

        // Draw button 2 at (220, 50) with size 120x40 (bright cyan)
        for y in 50..90 {
            for x in 220..340 {
                img.put_pixel(x, y, Rgba([0, 200, 255, 255]));
            }
        }

        let dynamic = DynamicImage::ImageRgba8(img);
        let elements = detect_ui_elements(&dynamic, 25, 10);

        assert_eq!(elements.len(), 2);
        assert_eq!(elements[0].id, 1);
        assert_eq!(elements[1].id, 2);

        // Check center coords of element 1 (around x=100, y=70)
        assert!((elements[0].center_x as i32 - 100).abs() <= 8);
        assert!((elements[0].center_y as i32 - 70).abs() <= 8);

        // Check center coords of element 2 (around x=280, y=70)
        assert!((elements[1].center_x as i32 - 280).abs() <= 8);
        assert!((elements[1].center_y as i32 - 70).abs() <= 8);
    }

    #[test]
    fn test_draw_som_overlay() {
        let mut rgba = RgbaImage::from_pixel(200, 200, Rgba([0, 0, 0, 255]));
        let elements = vec![UiElement::new(1, 20, 20, 80, 40)];

        draw_som_overlay_in_place(&mut rgba, &elements);

        // Border at (20, 20) should have cyan color from PALETTE[0]
        assert_eq!(rgba.get_pixel(20, 20), &PALETTE[0]);
    }

    #[test]
    fn test_detect_ui_elements_tiny_canvas() {
        let tiny = DynamicImage::ImageRgba8(RgbaImage::new(10, 10));
        let elements = detect_ui_elements(&tiny, 25, 10);
        assert!(elements.is_empty());
    }

    #[test]
    fn test_reading_order_sort_handles_staggered_masonry_without_panic() {
        // Previously triggered Rust 1.81+ driftsort panic due to non-transitive comparator
        // (A=(100,0), B=(50,20), C=(0,40) formed a cycle).
        let mut boxes: Vec<(u32, u32, u32, u32)> =
            (0..40).map(|i| (400 - i * 9, i * 15, 40, 20)).collect();
        boxes.push((100, 0, 40, 20));
        boxes.push((50, 20, 40, 20));
        boxes.push((0, 40, 40, 20));

        sort_boxes_reading_order(&mut boxes);
        assert_eq!(boxes.len(), 43);
    }

    #[test]
    fn test_detect_ui_elements_ignores_transparent_redactions() {
        let mut img = RgbaImage::from_pixel(200, 150, Rgba([240, 240, 240, 255]));
        // Punch a transparent hole (simulating MaskEffect::Transparent)
        for y in 40..90 {
            for x in 40..140 {
                img.put_pixel(x, y, Rgba([0, 0, 0, 0]));
            }
        }
        let elements = detect_ui_elements_from_rgba(&img, 25, 10);
        assert!(elements.is_empty());
    }
}
