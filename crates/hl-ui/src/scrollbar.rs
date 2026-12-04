//! Overlay scroll bars: thin thumbs over the content that show while
//! scrolling (or while the pointer is over one), stay for [`HOLD`], then
//! fade out over [`FADE`] — the macOS behaviour, shared by the editor and
//! the sidebar.

use std::time::{Duration, Instant};

use crate::geom::Rect;

/// How long the bars stay fully visible after the last scroll.
pub const HOLD: Duration = Duration::from_millis(1000);
/// How long they take to fade out.
pub const FADE: Duration = Duration::from_millis(300);
/// Redraw interval while fading.
pub const FADE_STEP: Duration = Duration::from_millis(16);
/// The thumb's opacity when fully shown.
pub const ALPHA: u8 = 0x55;

/// Thumb thickness in logical px.
const THICKNESS: f32 = 7.0;
/// Gap between the thumb and the edge in logical px.
const MARGIN: f32 = 2.0;
/// Extra grab area in front of the thumb in logical px.
const SLOP: f32 = 4.0;
/// Shortest thumb in logical px.
const MIN_THUMB: f32 = 24.0;

/// When the bars were last used, and whether a drag holds them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Fade {
    used: Option<Instant>,
    held: bool,
}

impl Fade {
    /// The bars were used at `now`: show them (again) from then.
    pub fn touch(&mut self, now: Instant) {
        self.used = Some(now);
    }

    /// Keep them fully visible (dragging a thumb) or let them fade from
    /// `now` (the drag ended).
    pub fn hold(&mut self, on: bool, now: Instant) {
        if self.held && !on {
            self.used = Some(now);
        }
        self.held = on;
    }

    /// Whether a drag holds them.
    pub fn held(&self) -> bool {
        self.held
    }

    /// How visible they are at `now`: 0 hidden, 1 shown.
    pub fn visibility(&self, now: Instant) -> f32 {
        if self.held {
            return 1.0;
        }
        let Some(at) = self.used else {
            return 0.0;
        };
        let e = now.saturating_duration_since(at);
        if e <= HOLD {
            1.0
        } else {
            1.0 - ((e - HOLD).as_secs_f32() / FADE.as_secs_f32()).min(1.0)
        }
    }

    /// The thumb opacity at `now` (`ALPHA` when fully shown).
    pub fn alpha(&self, now: Instant) -> u8 {
        (f32::from(ALPHA) * self.visibility(now)).round() as u8
    }

    /// Advances the fade: whether to redraw now, and when to look again
    /// (`None`: nothing pending).
    pub fn tick(&mut self, now: Instant) -> (bool, Option<Instant>) {
        if self.held {
            return (false, None);
        }
        let Some(at) = self.used else {
            return (false, None);
        };
        let fade_from = at + HOLD;
        if now < fade_from {
            return (false, Some(fade_from));
        }
        if now < fade_from + FADE {
            (true, Some(now + FADE_STEP))
        } else {
            self.used = None;
            (true, None)
        }
    }
}

/// One overlay bar along an edge of `view`: vertical at the right edge,
/// horizontal at the bottom. Physical px.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bar {
    /// Vertical (scrolls y) or horizontal (scrolls x).
    pub vertical: bool,
    /// The track: the thumb moves inside it.
    pub track: Rect,
    /// Thumb length along the track.
    pub thumb_len: f32,
    /// The largest scroll offset.
    pub max: f32,
    slop: f32,
}

impl Bar {
    /// The bar for content of length `content` shown in `view` (along the
    /// bar's axis); `None` when it fits. `end_gap` shortens the track at its
    /// far end (room for the other bar in the corner).
    pub fn new(vertical: bool, view: Rect, content: f32, end_gap: f32, scale: f32) -> Option<Self> {
        let len = if vertical { view.h } else { view.w };
        let max = content - len;
        if max <= 0.5 || len <= 0.0 {
            return None;
        }
        let t = (THICKNESS * scale).round();
        let m = (MARGIN * scale).round();
        let track = if vertical {
            Rect::new(
                view.x + view.w - m - t,
                view.y,
                t,
                (view.h - end_gap).max(0.0),
            )
        } else {
            Rect::new(
                view.x,
                view.y + view.h - m - t,
                (view.w - end_gap).max(0.0),
                t,
            )
        };
        let track_len = if vertical { track.h } else { track.w };
        let thumb_len = (track_len * len / content)
            .max((MIN_THUMB * scale).round())
            .min(track_len);
        Some(Self {
            vertical,
            track,
            thumb_len,
            max,
            slop: (SLOP * scale).round(),
        })
    }

    /// Room the bar takes at its edge (thickness plus margin).
    pub fn thickness(scale: f32) -> f32 {
        ((THICKNESS + MARGIN) * scale).round()
    }

    fn track_len(&self) -> f32 {
        if self.vertical {
            self.track.h
        } else {
            self.track.w
        }
    }

    fn track_start(&self) -> f32 {
        if self.vertical {
            self.track.y
        } else {
            self.track.x
        }
    }

    /// The thumb at scroll offset `offset`.
    pub fn thumb(&self, offset: f32) -> Rect {
        let free = (self.track_len() - self.thumb_len).max(0.0);
        let at = self.track_start() + (offset / self.max).clamp(0.0, 1.0) * free;
        if self.vertical {
            Rect::new(self.track.x, at, self.track.w, self.thumb_len)
        } else {
            Rect::new(at, self.track.y, self.thumb_len, self.track.h)
        }
    }

    /// Whether `(x, y)` is on the bar (its track widened by a little slop
    /// towards the content).
    pub fn hit(&self, x: f32, y: f32) -> bool {
        let t = self.track;
        if self.vertical {
            x >= t.x - self.slop && x <= t.x + t.w + self.slop && y >= t.y && y < t.y + t.h
        } else {
            y >= t.y - self.slop && y <= t.y + t.h + self.slop && x >= t.x && x < t.x + t.w
        }
    }

    /// The grab offset into the thumb for a press at `pos` (the position
    /// along the bar's axis): where it was hit, or the thumb's middle for a
    /// press on the track (which then jumps there).
    pub fn grab(&self, offset: f32, pos: f32) -> f32 {
        let th = self.thumb(offset);
        let start = if self.vertical { th.y } else { th.x };
        if (start..start + self.thumb_len).contains(&pos) {
            pos - start
        } else {
            self.thumb_len / 2.0
        }
    }

    /// The scroll offset that puts the thumb, grabbed `grab` into it, at
    /// `pos` along the bar's axis.
    pub fn offset_for(&self, pos: f32, grab: f32) -> f32 {
        let free = (self.track_len() - self.thumb_len).max(1.0);
        ((pos - grab - self.track_start()) / free).clamp(0.0, 1.0) * self.max
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fade_holds_then_fades_then_stops() {
        let t0 = Instant::now();
        let mut f = Fade::default();
        assert_eq!(f.alpha(t0), 0);
        assert_eq!(f.tick(t0), (false, None));
        f.touch(t0);
        assert_eq!(f.alpha(t0), ALPHA);
        assert_eq!(f.tick(t0), (false, Some(t0 + HOLD)));
        let mid = t0 + HOLD + FADE / 2;
        let a = f.alpha(mid);
        assert!(a > 0 && a < ALPHA, "{a}");
        assert_eq!(f.tick(mid), (true, Some(mid + FADE_STEP)));
        let end = t0 + HOLD + FADE;
        assert_eq!(f.tick(end), (true, None));
        assert_eq!(f.alpha(end), 0);
        assert_eq!(f.tick(end), (false, None));
    }

    #[test]
    fn a_drag_holds_the_bars_and_they_fade_after_it() {
        let t0 = Instant::now();
        let mut f = Fade::default();
        f.hold(true, t0);
        let later = t0 + HOLD * 5;
        assert_eq!(f.alpha(later), ALPHA);
        assert_eq!(f.tick(later), (false, None));
        f.hold(false, later);
        assert_eq!(f.alpha(later + HOLD), ALPHA);
        assert_eq!(f.alpha(later + HOLD + FADE), 0);
    }

    #[test]
    fn bars_only_when_the_content_does_not_fit() {
        let view = Rect::new(10.0, 20.0, 100.0, 200.0);
        assert!(Bar::new(true, view, 200.0, 0.0, 1.0).is_none());
        assert!(Bar::new(false, view, 90.0, 0.0, 1.0).is_none());
        let v = Bar::new(true, view, 400.0, 0.0, 1.0).unwrap();
        assert_eq!(v.track, Rect::new(101.0, 20.0, 7.0, 200.0));
        assert_eq!(v.thumb_len, 100.0);
        assert_eq!(v.max, 200.0);
        assert_eq!(v.thumb(0.0).y, 20.0);
        assert_eq!(v.thumb(200.0).y, 120.0);
        let h = Bar::new(false, view, 400.0, 9.0, 1.0).unwrap();
        assert_eq!(h.track, Rect::new(10.0, 211.0, 91.0, 7.0));
        assert_eq!(h.thumb(300.0).x + h.thumb_len, 101.0);
    }

    #[test]
    fn dragging_the_thumb_maps_back_to_the_offset() {
        let view = Rect::new(0.0, 0.0, 100.0, 200.0);
        let v = Bar::new(true, view, 400.0, 0.0, 1.0).unwrap();
        assert!(v.hit(97.0, 50.0) && v.hit(90.0, 50.0) && !v.hit(80.0, 50.0));
        // On the thumb: the grab point stays under the pointer.
        let g = v.grab(0.0, 30.0);
        assert_eq!(g, 30.0);
        assert_eq!(v.offset_for(30.0, g), 0.0);
        assert_eq!(v.offset_for(80.0, g), 100.0);
        // On the track: the thumb's middle jumps there.
        assert_eq!(v.grab(0.0, 150.0), 50.0);
        assert_eq!(v.offset_for(150.0, 50.0), 200.0);
    }
}
