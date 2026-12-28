//! Minimal region-growth geometry kept in `topbar` for `clip.rs` video region handoff.

pub(crate) type Rt = (i32, i32, i32, i32); // left, top, right, bottom
pub(crate) const MIN_SIDE: i32 = 160;

/// `r` at least `MIN_SIDE` a side (grown around its middle) and inside `bounds`.
pub(crate) fn grow(r: Rt, bounds: Rt) -> Rt {
    let side = |a: i32, b: i32, lo: i32, hi: i32| {
        let len = (b - a).max(MIN_SIDE).min(hi - lo);
        let from = (a + (b - a - len) / 2).clamp(lo, hi - len);
        (from, from + len)
    };
    let (l, rr) = side(r.0, r.2, bounds.0, bounds.2);
    let (t, b) = side(r.1, r.3, bounds.1, bounds.3);
    (l, t, rr, b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_small_region_grows_inside_the_screen() {
        let mon = (0, 0, 1920, 1080);
        assert_eq!(grow((100, 100, 500, 400), mon), (100, 100, 500, 400));
        assert_eq!(grow((100, 100, 120, 400), mon), (30, 100, 190, 400));
        assert_eq!(grow((0, 1070, 20, 1080), mon), (0, 920, 160, 1080));
        assert_eq!(grow((-1900, 10, -1890, 20), (-1920, 0, 0, 1080)), (-1920, 0, -1760, 160));
    }
}
