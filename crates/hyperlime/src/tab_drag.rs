//! The pure decisions behind dragging a tab between windows.
//!
//! The winit glue in [`crate::app`] describes every visible window as a
//! [`WinGeom`] in one shared **logical** (scale-independent) screen space and
//! asks what a tab dragged to a screen point would do. Nothing here touches
//! winit, so it is tested with fake window rectangles.
//!
//! Winit reports positions in physical pixels of the monitor a window is on;
//! on a mixed-DPI desktop physical pixels of different windows are not
//! comparable. Everything is therefore converted per window with that
//! window's own scale factor ([`screen_point`], [`to_local`]).

/// An axis-aligned rectangle in logical screen units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    /// Left edge.
    pub x: f64,
    /// Top edge.
    pub y: f64,
    /// Width.
    pub w: f64,
    /// Height.
    pub h: f64,
}

impl Rect {
    /// True if the point lies inside (right / bottom edges excluded).
    pub fn contains(&self, p: (f64, f64)) -> bool {
        p.0 >= self.x && p.0 < self.x + self.w && p.1 >= self.y && p.1 < self.y + self.h
    }
}

/// A visible window as the drag logic sees it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WinGeom<K> {
    /// The window's identity.
    pub key: K,
    /// The whole window including its title bar.
    pub outer: Rect,
    /// The client (content) area.
    pub client: Rect,
    /// Physical pixels per logical unit of this window's monitor.
    pub scale: f64,
}

/// A window-local physical pixel position as a logical screen point.
/// `client_origin` is the logical position of the window's client area.
pub fn screen_point(client_origin: (f64, f64), scale: f64, local_px: (f32, f32)) -> (f64, f64) {
    (
        client_origin.0 + f64::from(local_px.0) / scale,
        client_origin.1 + f64::from(local_px.1) / scale,
    )
}

/// A logical screen point as physical pixels local to window `g`'s client.
pub fn to_local<K>(g: &WinGeom<K>, p: (f64, f64)) -> (f32, f32) {
    (
        ((p.0 - g.client.x) * g.scale) as f32,
        ((p.1 - g.client.y) * g.scale) as f32,
    )
}

/// The topmost window whose outer rectangle contains `p`. `windows` is
/// ordered topmost first (most recently focused first); minimised windows
/// must not be in it. Returns an index into `windows`.
pub fn window_at<K>(windows: &[WinGeom<K>], p: (f64, f64)) -> Option<usize> {
    windows.iter().position(|w| w.outer.contains(p))
}

/// What releasing the dragged tab at a point does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Outcome<K> {
    /// The pointer is over the window the drag started in: the in-window
    /// behaviour (reorder, move to a group, or nothing) applies.
    InSource,
    /// Move the tab into this other window.
    MoveTo(K),
    /// Over no window: tear the tab off into a new window at this point.
    TearOff((f64, f64)),
}

/// Decides what a tab dragged out of window `source` does at screen point
/// `p`. `windows` is ordered topmost first. If the source window is
/// covered by another window at `p`, that window wins.
pub fn decide<K: Copy + PartialEq>(source: K, windows: &[WinGeom<K>], p: (f64, f64)) -> Outcome<K> {
    match window_at(windows, p) {
        Some(i) if windows[i].key == source => Outcome::InSource,
        Some(i) => Outcome::MoveTo(windows[i].key),
        None => Outcome::TearOff(p),
    }
}

/// Where a torn-off window opens (logical): its title bar under the
/// pointer, near the left end, the content size of the source window.
pub fn tear_off_geometry(p: (f64, f64), size: (f64, f64)) -> crate::workspace::Geometry {
    const TITLE_BAR: f64 = 28.0;
    crate::workspace::Geometry {
        x: (p.0 - 60.0).round(),
        y: (p.1 - TITLE_BAR / 2.0).round(),
        w: size.0.max(300.0),
        h: size.1.max(200.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn win(key: u32, x: f64, y: f64, w: f64, h: f64, scale: f64) -> WinGeom<u32> {
        WinGeom {
            key,
            outer: Rect { x, y, w, h },
            client: Rect {
                x,
                y: y + 28.0,
                w,
                h: h - 28.0,
            },
            scale,
        }
    }

    #[test]
    fn topmost_window_wins_where_windows_overlap() {
        // Ordered topmost first: 2 is in front of 1.
        let ws = [
            win(2, 100.0, 100.0, 400.0, 300.0, 1.0),
            win(1, 0.0, 0.0, 400.0, 300.0, 1.0),
        ];
        assert_eq!(window_at(&ws, (150.0, 150.0)), Some(0));
        assert_eq!(window_at(&ws, (50.0, 50.0)), Some(1));
        // Swap the focus order and the other one is on top.
        let ws = [ws[1], ws[0]];
        assert_eq!(window_at(&ws, (150.0, 150.0)), Some(0));
        assert_eq!(ws[0].key, 1);
        assert_eq!(window_at(&ws, (600.0, 600.0)), None);
    }

    #[test]
    fn decisions() {
        let ws = [
            win(2, 500.0, 0.0, 400.0, 300.0, 1.0),
            win(1, 0.0, 0.0, 400.0, 300.0, 1.0),
        ];
        assert_eq!(decide(1, &ws, (10.0, 10.0)), Outcome::InSource);
        // Its own title bar is still "itself".
        assert_eq!(decide(1, &ws, (10.0, 3.0)), Outcome::InSource);
        assert_eq!(decide(1, &ws, (510.0, 10.0)), Outcome::MoveTo(2));
        assert_eq!(decide(2, &ws, (10.0, 10.0)), Outcome::MoveTo(1));
        assert_eq!(
            decide(1, &ws, (450.0, 10.0)),
            Outcome::TearOff((450.0, 10.0))
        );
        assert_eq!(decide(1, &[], (1.0, 1.0)), Outcome::TearOff((1.0, 1.0)));
    }

    #[test]
    fn a_window_in_front_of_the_source_takes_the_drop() {
        let ws = [
            win(2, 100.0, 100.0, 200.0, 200.0, 1.0),
            win(1, 0.0, 0.0, 400.0, 400.0, 1.0),
        ];
        assert_eq!(decide(1, &ws, (150.0, 150.0)), Outcome::MoveTo(2));
        assert_eq!(decide(1, &ws, (50.0, 50.0)), Outcome::InSource);
    }

    #[test]
    fn scale_factors_convert_per_window() {
        // A retina window (scale 2) with its client at (100, 128) logical.
        let g = win(1, 100.0, 100.0, 400.0, 300.0, 2.0);
        // Local physical (400, 200) is logical (200, 100) into the client.
        let p = screen_point((g.client.x, g.client.y), g.scale, (400.0, 200.0));
        assert_eq!(p, (300.0, 228.0));
        assert_eq!(to_local(&g, p), (400.0, 200.0));
        // The same screen point seen by a 1x window next to it.
        let h = win(2, 250.0, 100.0, 400.0, 300.0, 1.0);
        assert_eq!(to_local(&h, p), (50.0, 100.0));
        // A 1.5x window.
        let k = win(3, 0.0, 0.0, 400.0, 300.0, 1.5);
        assert_eq!(to_local(&k, (100.0, 128.0)), (150.0, 150.0));
    }

    #[test]
    fn tear_off_window_opens_under_the_pointer() {
        let g = tear_off_geometry((800.0, 500.0), (1000.0, 700.0));
        assert_eq!((g.x, g.y, g.w, g.h), (740.0, 486.0, 1000.0, 700.0));
        let g = tear_off_geometry((0.0, 0.0), (10.0, 10.0));
        assert_eq!((g.w, g.h), (300.0, 200.0));
    }
}
