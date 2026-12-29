//! Where the corner marks go that close in on what will be recorded during
//! the countdown.

use visor_core::Rect;

/// How far outside a window or an area the marks end up.
const GAP: f64 = 8.0;
/// How far inside a whole display they end up, clear of the menu bar.
const INSET: f64 = 40.0;
/// How far they come from: on a display there's only room within it.
const TRAVEL: f64 = 72.0;
const DISPLAY_TRAVEL: f64 = 36.0;

/// Where the marks end up and how far they travel to get there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Marks {
    /// The overlay's place, in global logical coordinates.
    pub overlay: Rect,
    /// What the marks close in on, within the overlay.
    pub target: Rect,
    pub travel: f64,
}

/// The marks for a recording of `captured`, on the one of `displays` its
/// middle is on. `None` if it isn't on any, or is too small to mark.
pub(super) fn around(captured: Rect, displays: &[Rect]) -> Option<Marks> {
    let (x, y) = (
        captured.x + captured.width / 2.0,
        captured.y + captured.height / 2.0,
    );
    let display = *displays
        .iter()
        .find(|d| x >= d.x && x < d.x + d.width && y >= d.y && y < d.y + d.height)?;
    let (target, travel) = if captured == display {
        (grown(display, -INSET), DISPLAY_TRAVEL)
    } else {
        // Kept in sight where it reaches the display's edge or beyond.
        let room = grown(display, -GAP / 2.0);
        (common(grown(captured, GAP), room), TRAVEL)
    };
    if target.width < GAP * 4.0 || target.height < GAP * 4.0 {
        return None;
    }
    let overlay = common(grown(target, travel), display);
    Some(Marks {
        overlay,
        target: Rect {
            x: target.x - overlay.x,
            y: target.y - overlay.y,
            ..target
        },
        travel,
    })
}

fn grown(r: Rect, by: f64) -> Rect {
    Rect {
        x: r.x - by,
        y: r.y - by,
        width: r.width + by * 2.0,
        height: r.height + by * 2.0,
    }
}

/// What `a` and `b` share.
fn common(a: Rect, b: Rect) -> Rect {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    Rect {
        x,
        y,
        width: (a.x + a.width).min(b.x + b.width) - x,
        height: (a.y + a.height).min(b.y + b.height) - y,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, width: f64, height: f64) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    const MAIN: Rect = Rect {
        x: 0.0,
        y: 0.0,
        width: 1000.0,
        height: 800.0,
    };
    const LEFT: Rect = Rect {
        x: -600.0,
        y: 100.0,
        width: 600.0,
        height: 400.0,
    };

    #[test]
    fn an_area_is_marked_from_just_outside_it() {
        let m = around(rect(200.0, 200.0, 300.0, 200.0), &[MAIN, LEFT]).unwrap();
        assert_eq!(m.overlay, rect(120.0, 120.0, 460.0, 360.0));
        assert_eq!(m.target, rect(72.0, 72.0, 316.0, 216.0));
    }

    #[test]
    fn a_whole_display_is_marked_within_it() {
        let m = around(LEFT, &[MAIN, LEFT]).unwrap();
        assert_eq!(m.overlay, rect(-596.0, 104.0, 592.0, 392.0));
        assert_eq!(m.target, rect(36.0, 36.0, 520.0, 320.0));
    }

    #[test]
    fn a_window_past_the_displays_edge_keeps_its_marks_in_sight() {
        let m = around(rect(-50.0, 300.0, 400.0, 900.0), &[MAIN]);
        // Its middle is on the display, its left and bottom edges aren't.
        let m = m.unwrap();
        assert_eq!(m.overlay.x + m.target.x, 4.0);
        assert_eq!(m.overlay.y + m.target.y + m.target.height, 796.0);
        assert!(m.overlay.x >= 0.0 && m.overlay.y + m.overlay.height <= 800.0);
    }

    #[test]
    fn nothing_is_marked_off_every_display() {
        assert_eq!(around(rect(5000.0, 0.0, 100.0, 100.0), &[MAIN]), None);
    }
}
