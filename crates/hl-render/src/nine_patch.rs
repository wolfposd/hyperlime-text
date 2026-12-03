//! Nine-patch slicing for theme textures (`DrawCmd::Texture`).
//!
//! A texture with an `inner_margin` is cut by four lines into a 3x3 grid:
//! the corners are drawn at their own size, the edges are stretched along
//! their length only, and the centre is stretched both ways. Margins that do
//! not fit the destination (or the texture) are scaled down proportionally,
//! so a texture drawn smaller than its corners still covers its rect.

use hl_ui::{Insets, Rect};

/// One slice: the destination rect (physical px) and the texture
/// coordinates `[u0, v0, u1, v1]` in `[0, 1]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slice {
    /// Where the slice is drawn.
    pub dst: Rect,
    /// Normalised texture rect `[u0, v0, u1, v1]`.
    pub uv: [f32; 4],
}

/// Clamps a pair of margins so they sum to at most `len`, scaling both by
/// the same factor; negative or non-finite margins become 0.
fn fit(a: f32, b: f32, len: f32) -> (f32, f32) {
    let a = if a.is_finite() { a.max(0.0) } else { 0.0 };
    let b = if b.is_finite() { b.max(0.0) } else { 0.0 };
    let sum = a + b;
    if sum > len && sum > 0.0 {
        let k = len.max(0.0) / sum;
        (a * k, b * k)
    } else {
        (a, b)
    }
}

/// Slices `rect` for a texture of `tex_w` x `tex_h` pixels whose margins are
/// `src` texture pixels and are drawn `dst` physical px wide. Empty slices
/// are left out; with zero margins the result is one slice covering `rect`.
pub fn slices(rect: Rect, tex_w: f32, tex_h: f32, src: Insets, dst: Insets) -> Vec<Slice> {
    if rect.w <= 0.0 || rect.h <= 0.0 || tex_w <= 0.0 || tex_h <= 0.0 {
        return Vec::new();
    }
    let (sl, sr) = fit(src.left, src.right, tex_w);
    let (st, sb) = fit(src.top, src.bottom, tex_h);
    let (dl, dr) = fit(dst.left, dst.right, rect.w);
    let (dt, db) = fit(dst.top, dst.bottom, rect.h);
    // Column and row boundaries in destination px and texture coordinates.
    let xs = [rect.x, rect.x + dl, rect.right() - dr, rect.right()];
    let ys = [rect.y, rect.y + dt, rect.bottom() - db, rect.bottom()];
    let us = [0.0, sl / tex_w, 1.0 - sr / tex_w, 1.0];
    let vs = [0.0, st / tex_h, 1.0 - sb / tex_h, 1.0];
    let mut out = Vec::with_capacity(9);
    for row in 0..3 {
        for col in 0..3 {
            let w = xs[col + 1] - xs[col];
            let h = ys[row + 1] - ys[row];
            if w <= 0.0 || h <= 0.0 {
                continue;
            }
            out.push(Slice {
                dst: Rect::new(xs[col], ys[row], w, h),
                uv: [us[col], vs[row], us[col + 1], vs[row + 1]],
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_margins_is_one_slice() {
        let s = slices(
            Rect::new(1.0, 2.0, 30.0, 40.0),
            8.0,
            8.0,
            Insets::default(),
            Insets::default(),
        );
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].dst, Rect::new(1.0, 2.0, 30.0, 40.0));
        assert_eq!(s[0].uv, [0.0, 0.0, 1.0, 1.0]);
    }

    #[test]
    fn nine_slices_keep_corners_and_stretch_centre() {
        // 12x12 texture with 4 px margins drawn 8 px wide (scale 2).
        let s = slices(
            Rect::new(0.0, 0.0, 100.0, 50.0),
            12.0,
            12.0,
            Insets::all(4.0),
            Insets::all(8.0),
        );
        assert_eq!(s.len(), 9);
        // Top-left corner.
        assert_eq!(s[0].dst, Rect::new(0.0, 0.0, 8.0, 8.0));
        assert_eq!(s[0].uv, [0.0, 0.0, 4.0 / 12.0, 4.0 / 12.0]);
        // Centre.
        assert_eq!(s[4].dst, Rect::new(8.0, 8.0, 84.0, 34.0));
        for (got, want) in s[4]
            .uv
            .iter()
            .zip([1.0 / 3.0, 1.0 / 3.0, 2.0 / 3.0, 2.0 / 3.0])
        {
            assert!((got - want).abs() < 1e-6);
        }
        // Bottom-right corner.
        assert_eq!(s[8].dst, Rect::new(92.0, 42.0, 8.0, 8.0));
        assert_eq!(s[8].uv[2..], [1.0, 1.0]);
        // The slices tile the rect exactly.
        let area: f32 = s.iter().map(|s| s.dst.w * s.dst.h).sum();
        assert_eq!(area, 100.0 * 50.0);
    }

    #[test]
    fn oversized_margins_shrink_to_fit() {
        // Rect narrower than its left+right margins: no centre column.
        let s = slices(
            Rect::new(0.0, 0.0, 10.0, 40.0),
            8.0,
            8.0,
            Insets::all(4.0),
            Insets::hv(10.0, 4.0),
        );
        assert!(s.iter().all(|s| s.dst.w > 0.0 && s.dst.h > 0.0));
        assert_eq!(s.len(), 6, "two columns by three rows");
        assert_eq!(s[0].dst.w, 5.0);
        let area: f32 = s.iter().map(|s| s.dst.w * s.dst.h).sum();
        assert!((area - 400.0).abs() < 1e-3);
    }

    #[test]
    fn empty_inputs_draw_nothing() {
        let m = Insets::default();
        assert!(slices(Rect::new(0.0, 0.0, 0.0, 5.0), 4.0, 4.0, m, m).is_empty());
        assert!(slices(Rect::new(0.0, 0.0, 5.0, 5.0), 0.0, 4.0, m, m).is_empty());
    }
}
