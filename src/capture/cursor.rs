#[cfg(not(target_os = "linux"))]
use mouse_position::mouse_position::Mouse;

use crate::api::CursorInfo;
use crate::coords::{CoordinateTransform, ScreenCoordSpace};

/// Retrieve the current global OS desktop coordinates of the mouse cursor.
/// Returns `None` if the platform or environment cannot query the cursor position.
pub fn get_global_cursor_position() -> Option<(i32, i32)> {
    #[cfg(target_os = "linux")]
    {
        // Use pure-safe `x11rb` instead of `mouse_position` (which calls `XDefaultScreen(NULL)`
        // and SIGSEGVs when `XOpenDisplay` fails on headless/Wayland/saturated X11 servers).
        use x11rb::connection::Connection;
        use x11rb::protocol::xproto;

        let (conn, screen_num) = x11rb::connect(None).ok()?;
        let root = conn.setup().roots.get(screen_num)?.root;
        let reply = xproto::query_pointer(&conn, root).ok()?.reply().ok()?;
        Some((i32::from(reply.root_x), i32::from(reply.root_y)))
    }
    #[cfg(not(target_os = "linux"))]
    {
        match Mouse::get_mouse_position() {
            Mouse::Position { x, y } => Some((x, y)),
            Mouse::Error => None,
        }
    }
}

/// Project global cursor position onto a captured canvas in an explicit OS screen coordinate space.
///
/// Delegates to [`CoordinateTransform::screen_to_canvas`] so cursor projection and image-to-screen
/// coordinate transforms remain guaranteed consistent across Physical (Windows/Linux PerMonitorV2)
/// and Logical (macOS Retina) desktop spaces.
pub fn resolve_cursor_on_canvas_in_space(
    cursor_global: Option<(i32, i32)>,
    origin: (i32, i32),
    scale_factor: f32,
    crop_offset: (u32, u32),
    canvas_size: (u32, u32),
    coord_space: ScreenCoordSpace,
) -> Option<CursorInfo> {
    let (gx, gy) = cursor_global?;
    let transform = CoordinateTransform::new(
        origin,
        scale_factor,
        crop_offset,
        1.0,
        (0, 0),
        canvas_size,
        canvas_size,
    )
    .with_screen_coord_space(coord_space);

    let (px, py) = transform.screen_to_canvas(gx, gy);
    let visible = transform.is_image_coord_visible(px, py);

    Some(CursorInfo {
        x: px,
        y: py,
        visible,
        screen_x: Some(gx),
        screen_y: Some(gy),
        canvas_x: Some(px),
        canvas_y: Some(py),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coords::platform_screen_coord_space;

    #[test]
    fn test_resolve_cursor_on_canvas_inside() {
        let resolved = resolve_cursor_on_canvas_in_space(
            Some((500, 300)),
            (100, 100),
            1.0,
            (0, 0),
            (1920, 1080),
            platform_screen_coord_space(),
        );
        assert_eq!(
            resolved,
            Some(CursorInfo {
                x: 400,
                y: 200,
                visible: true,
                screen_x: Some(500),
                screen_y: Some(300),
                canvas_x: Some(400),
                canvas_y: Some(200),
            })
        );
    }

    #[test]
    fn test_resolve_cursor_on_canvas_logical_scaled_and_cropped() {
        // macOS Retina logical screen coordinates: (300 - 100) * 1.5 - 50 = 250, (200 - 100) * 1.5 - 20 = 130
        let resolved = resolve_cursor_on_canvas_in_space(
            Some((300, 200)),
            (100, 100),
            1.5,
            (50, 20),
            (800, 600),
            ScreenCoordSpace::Logical,
        );
        assert_eq!(
            resolved,
            Some(CursorInfo {
                x: 250,
                y: 130,
                visible: true,
                screen_x: Some(300),
                screen_y: Some(200),
                canvas_x: Some(250),
                canvas_y: Some(130),
            })
        );
    }

    #[test]
    fn test_resolve_cursor_on_canvas_physical_150_dpi() {
        // Reproduces live Windows 10 150% DPI PerMonitorV2 capture:
        // Window at physical origin (177, 2) with 2228x1417 physical canvas, cursor at (2401, 793).
        // Must NOT multiply (2401 - 177) by 1.5 (= 3336, out of bounds); maps 1:1 to (2224, 791).
        let resolved = resolve_cursor_on_canvas_in_space(
            Some((2401, 793)),
            (177, 2),
            1.5,
            (0, 0),
            (2228, 1417),
            ScreenCoordSpace::Physical,
        );
        assert_eq!(
            resolved,
            Some(CursorInfo {
                x: 2224,
                y: 791,
                visible: true,
                screen_x: Some(2401),
                screen_y: Some(793),
                canvas_x: Some(2224),
                canvas_y: Some(791),
            })
        );
    }

    #[test]
    fn test_resolve_cursor_on_canvas_outside() {
        let resolved = resolve_cursor_on_canvas_in_space(
            Some((50, 50)),
            (100, 100),
            1.0,
            (0, 0),
            (800, 600),
            platform_screen_coord_space(),
        );
        assert_eq!(
            resolved,
            Some(CursorInfo {
                x: -50,
                y: -50,
                visible: false,
                screen_x: Some(50),
                screen_y: Some(50),
                canvas_x: Some(-50),
                canvas_y: Some(-50),
            })
        );
    }

    #[test]
    fn test_resolve_cursor_none() {
        assert_eq!(
            resolve_cursor_on_canvas_in_space(
                None,
                (0, 0),
                1.0,
                (0, 0),
                (100, 100),
                platform_screen_coord_space(),
            ),
            None
        );
    }
}
