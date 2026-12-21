//! Pure mouse logic: click counting and drag selection.

use std::time::{Duration, Instant};

use hl_buffer::Buffer;
use hl_text::Region;

/// Max time between clicks of a multi-click.
const MULTI_CLICK: Duration = Duration::from_millis(400);
/// Max distance (physical px) between clicks of a multi-click.
const MULTI_CLICK_DIST: f32 = 6.0;

/// Interval between auto-scroll steps while a drag selection is held outside
/// the text area.
pub const AUTOSCROLL_TICK: Duration = Duration::from_millis(16);
/// Auto-scroll speed (logical px/s) as soon as the pointer is outside.
const AUTOSCROLL_BASE: f32 = 40.0;
/// Extra speed (logical px/s) per logical px the pointer is outside.
const AUTOSCROLL_PER_PX: f32 = 8.0;
/// Distance outside (logical px) beyond which the speed stops growing.
const AUTOSCROLL_MAX_DIST: f32 = 150.0;
/// Longest time one step may account for (a stalled event loop must not
/// make the view jump).
const AUTOSCROLL_MAX_DT: Duration = Duration::from_millis(100);

/// Signed distance of `pos` outside `lo..hi`: negative before `lo`, positive
/// past `hi`, zero inside.
pub fn overshoot(pos: f32, lo: f32, hi: f32) -> f32 {
    if pos < lo {
        pos - lo
    } else if pos > hi {
        pos - hi
    } else {
        0.0
    }
}

/// Physical pixels to scroll (signed like `overshoot_px`) for a pointer
/// `overshoot_px` physical pixels outside the text area, `dt` after the
/// previous step. The speed grows linearly with the distance and is clamped.
pub fn autoscroll_delta(overshoot_px: f32, scale: f32, dt: Duration) -> f32 {
    if overshoot_px == 0.0 {
        return 0.0;
    }
    let dist = (overshoot_px.abs() / scale).min(AUTOSCROLL_MAX_DIST);
    let speed = (AUTOSCROLL_BASE + AUTOSCROLL_PER_PX * dist) * scale;
    speed * dt.min(AUTOSCROLL_MAX_DT).as_secs_f32() * overshoot_px.signum()
}

/// Counts consecutive clicks (1, 2, 3, then back to 1).
#[derive(Clone, Copy, Debug, Default)]
pub struct ClickTracker {
    last: Option<(Instant, (f32, f32), u32)>,
}

impl ClickTracker {
    /// Register a click and return its multi-click count.
    pub fn register(&mut self, now: Instant, pos: (f32, f32)) -> u32 {
        let count = match self.last {
            Some((t, p, c))
                if now.duration_since(t) <= MULTI_CLICK
                    && (p.0 - pos.0).abs() <= MULTI_CLICK_DIST
                    && (p.1 - pos.1).abs() <= MULTI_CLICK_DIST =>
            {
                c % 3 + 1
            }
            _ => 1,
        };
        self.last = Some((now, pos, count));
        count
    }
}

/// What a drag selects by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Granularity {
    /// Characters.
    Char,
    /// Words.
    Word,
    /// Whole lines.
    Line,
}

impl Granularity {
    /// Granularity for a click count.
    pub fn for_count(count: u32) -> Self {
        match count {
            2 => Granularity::Word,
            3 => Granularity::Line,
            _ => Granularity::Char,
        }
    }
}

#[derive(PartialEq)]
enum Class {
    Space,
    Sep,
    Word,
}

fn class(c: char, seps: &str) -> Class {
    if c.is_whitespace() {
        Class::Space
    } else if seps.contains(c) {
        Class::Sep
    } else {
        Class::Word
    }
}

/// The unit (char, word or line) around `p`.
pub fn unit_at(buf: &Buffer, seps: &str, g: Granularity, p: usize) -> Region {
    let p = p.min(buf.len());
    match g {
        Granularity::Char => Region::point(p),
        Granularity::Line => buf.full_line_region(buf.line_of(p)),
        Granularity::Word => {
            let line = buf.line_region(buf.line_of(p));
            let at = |i: usize| buf.char_at(i).filter(|_| i >= line.a && i < line.b);
            let Some(cls) = at(p)
                .or_else(|| p.checked_sub(1).and_then(at))
                .map(|c| class(c, seps))
            else {
                return Region::point(p);
            };
            let anchor = if at(p).is_some() { p } else { p - 1 };
            let mut a = anchor;
            while a > line.a && at(a - 1).is_some_and(|c| class(c, seps) == cls) {
                a -= 1;
            }
            let mut b = anchor + 1;
            while at(b).is_some_and(|c| class(c, seps) == cls) {
                b += 1;
            }
            Region::new(a, b)
        }
    }
}

/// An in-progress mouse selection.
#[derive(Clone, Debug)]
pub struct Drag {
    /// Regions that stay as they are (for add-cursor and shift-click).
    pub base: Vec<Region>,
    /// The initial unit; the dragged region always covers it.
    pub anchor: Region,
    /// Selection granularity.
    pub gran: Granularity,
}

impl Drag {
    /// The drag a press at offset `p` starts. A plain press selects the
    /// unit (character, word or line, by the click `count`) at `p`. With
    /// `primary` that unit is added to `existing`; with `shift` on a single
    /// click the selection extends from the last existing region to `p`.
    pub fn for_press(
        buf: &Buffer,
        seps: &str,
        count: u32,
        primary: bool,
        shift: bool,
        existing: Vec<Region>,
        p: usize,
    ) -> Drag {
        let gran = Granularity::for_count(count);
        if primary {
            Drag {
                base: existing,
                anchor: unit_at(buf, seps, gran, p),
                gran,
            }
        } else if shift && count == 1 && !existing.is_empty() {
            let mut base = existing;
            let last = base.pop().expect("non-empty");
            Drag {
                base,
                anchor: Region::point(last.a),
                gran,
            }
        } else {
            Drag {
                base: Vec::new(),
                anchor: unit_at(buf, seps, gran, p),
                gran,
            }
        }
    }

    /// The dragged region when the pointer is at `p`.
    pub fn region_at(&self, buf: &Buffer, seps: &str, p: usize) -> Region {
        let unit = unit_at(buf, seps, self.gran, p);
        if unit.begin() < self.anchor.begin() {
            Region::new(self.anchor.end(), unit.begin())
        } else {
            Region::new(self.anchor.begin(), unit.end())
        }
    }

    /// All regions for a pointer at `p`.
    pub fn regions_at(&self, buf: &Buffer, seps: &str, p: usize) -> Vec<Region> {
        let mut v = self.base.clone();
        v.push(self.region_at(buf, seps, p));
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEPS: &str = ".()";

    #[test]
    fn click_counting() {
        let mut t = ClickTracker::default();
        let t0 = Instant::now();
        assert_eq!(t.register(t0, (10.0, 10.0)), 1);
        assert_eq!(t.register(t0 + Duration::from_millis(100), (11.0, 10.0)), 2);
        assert_eq!(t.register(t0 + Duration::from_millis(200), (11.0, 10.0)), 3);
        assert_eq!(t.register(t0 + Duration::from_millis(300), (11.0, 10.0)), 1);
        assert_eq!(t.register(t0 + Duration::from_millis(900), (11.0, 10.0)), 1);
        assert_eq!(t.register(t0 + Duration::from_millis(950), (90.0, 10.0)), 1);
    }

    #[test]
    fn overshoot_is_signed_distance_outside() {
        assert_eq!(overshoot(50.0, 0.0, 100.0), 0.0);
        assert_eq!(overshoot(0.0, 0.0, 100.0), 0.0);
        assert_eq!(overshoot(-7.0, 0.0, 100.0), -7.0);
        assert_eq!(overshoot(130.0, 0.0, 100.0), 30.0);
    }

    #[test]
    fn autoscroll_speed_and_direction() {
        let dt = AUTOSCROLL_TICK;
        assert_eq!(autoscroll_delta(0.0, 2.0, dt), 0.0);
        let near = autoscroll_delta(10.0, 1.0, dt);
        let far = autoscroll_delta(100.0, 1.0, dt);
        assert!(near > 0.0 && far > near);
        // Symmetric, and signed like the overshoot.
        assert_eq!(autoscroll_delta(-100.0, 1.0, dt), -far);
        // Proportional: doubling the distance adds a fixed amount per px.
        let d = |o| autoscroll_delta(o, 1.0, Duration::from_secs(1).min(AUTOSCROLL_MAX_DT));
        assert!((d(100.0) - d(50.0) - (d(50.0) - d(0.5)) * 50.0 / 49.5).abs() < 0.01);
        // Clamped far outside.
        assert_eq!(
            autoscroll_delta(150.0, 1.0, dt),
            autoscroll_delta(5000.0, 1.0, dt)
        );
        // The same logical distance on a 2x display moves twice the pixels.
        assert!(
            (autoscroll_delta(20.0, 2.0, dt) - 2.0 * autoscroll_delta(10.0, 1.0, dt)).abs() < 1e-4
        );
        // Long stalls are capped.
        assert_eq!(
            autoscroll_delta(30.0, 1.0, Duration::from_secs(5)),
            autoscroll_delta(30.0, 1.0, AUTOSCROLL_MAX_DT)
        );
    }

    #[test]
    fn word_and_line_units() {
        let b = Buffer::from_str("foo.bar baz\nnext");
        assert_eq!(unit_at(&b, SEPS, Granularity::Word, 5), Region::new(4, 7));
        assert_eq!(unit_at(&b, SEPS, Granularity::Word, 3), Region::new(3, 4));
        assert_eq!(unit_at(&b, SEPS, Granularity::Word, 11), Region::new(8, 11));
        assert_eq!(unit_at(&b, SEPS, Granularity::Line, 5), Region::new(0, 12));
        assert_eq!(unit_at(&b, SEPS, Granularity::Char, 5), Region::point(5));
    }

    #[test]
    fn drag_extends_both_ways() {
        let b = Buffer::from_str("foo bar baz");
        let d = Drag {
            base: vec![],
            anchor: Region::new(4, 7),
            gran: Granularity::Word,
        };
        assert_eq!(d.region_at(&b, SEPS, 9), Region::new(4, 11));
        assert_eq!(d.region_at(&b, SEPS, 1), Region::new(7, 0));
        let c = Drag {
            base: vec![Region::point(0)],
            anchor: Region::point(5),
            gran: Granularity::Char,
        };
        assert_eq!(
            c.regions_at(&b, SEPS, 2),
            vec![Region::point(0), Region::new(5, 2)]
        );
    }
}
