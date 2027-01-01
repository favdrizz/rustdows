//! The quick-panel sliders' arithmetic, on its own so the rules can be tested without Windows.

/// The brightness a pointer at `x` picks on a track from `left` spanning `len`, and the level to write when it
/// differs from `last` (the one shown): a drag takes effect as it moves, not only when the button comes up (#558).
pub(crate) fn brightness_at(last: i32, x: i32, left: i32, len: i32) -> (i32, Option<i32>) {
    let f = ((x - left) as f32 / len.max(1) as f32).clamp(0.0, 1.0);
    let v = ((f * 100.0) as i32).max(1); // never 0: a black screen could not be dragged back
    (v, (v != last).then_some(v))
}

/// The volume a pointer at `x` picks on a track from `left` spanning `len`, and the level to write only when it
/// differs from `last` so fast drags avoid redundant audio endpoint COM calls (#1128).
pub(crate) fn volume_at(last: i32, x: i32, left: i32, len: i32) -> (i32, Option<i32>) {
    let f = ((x - left) as f32 / len.max(1) as f32).clamp(0.0, 1.0);
    let v = (f * 100.0).round() as i32;
    (v, (v != last).then_some(v))
}

/// Track origin (`left`) and travel (`len`) for an Oxid glass capsule slider (`capsule_left..capsule_right`)
/// whose round white knob has diameter `knob_d`.
pub(crate) fn glass_track_span(capsule_left: i32, capsule_right: i32, knob_d: i32) -> (i32, i32) {
    let r = knob_d / 2;
    (capsule_left + r, (capsule_right - capsule_left - knob_d).max(1))
}

/// Center X coordinate of the Oxid glass slider's round white knob for `pct` (`0..=100`).
#[cfg(test)]
pub(crate) fn glass_knob_center_x(capsule_left: i32, capsule_right: i32, knob_d: i32, pct: i32) -> f32 {
    let cw = (capsule_right - capsule_left) as f32;
    let kd = knob_d as f32;
    let frac = (pct.clamp(0, 100) as f32 / 100.0).clamp(0.0, 1.0);
    capsule_left as f32 + kd * 0.5 + (cw - kd) * frac
}

/// Track origin (`left`) and travel (`len`) for the classic Quick Settings slider row,
/// matching `fly::draw::track` (`rc.left + inset_px` to `rc.right - inset_px - pct_w_px`).
pub(crate) fn classic_track_span(row_left: i32, row_right: i32, inset_px: i32, pct_w_px: i32) -> (i32, i32) {
    (row_left + inset_px, (row_right - row_left - 2 * inset_px - pct_w_px).max(1))
}

#[cfg(test)]
mod tests {
    use super::{brightness_at, classic_track_span, glass_knob_center_x, glass_track_span, volume_at};

    #[test]
    fn a_brightness_drag_takes_effect_as_it_moves() {
        assert_eq!(brightness_at(-1, 50, 0, 100), (50, Some(50))); // first press: the level under the pointer
        assert_eq!(brightness_at(50, 75, 0, 100), (75, Some(75))); // moved: written at once (#558)
        assert_eq!(brightness_at(75, 75, 0, 100), (75, None)); // same level: nothing to write
        assert_eq!(brightness_at(75, -20, 0, 100), (1, Some(1))); // left of the track: never 0
        assert_eq!(brightness_at(75, 500, 0, 100), (100, Some(100)));
        assert_eq!(brightness_at(-1, 0, 0, 0), (1, Some(1))); // a 0 px track must not divide by zero
    }

    #[test]
    fn a_volume_drag_skips_unchanged_levels() {
        assert_eq!(volume_at(-1, 50, 0, 100), (50, Some(50)));
        assert_eq!(volume_at(50, 50, 0, 100), (50, None));
        assert_eq!(volume_at(50, 75, 0, 200), (38, Some(38))); // rounded to nearest percent
        assert_eq!(volume_at(38, -20, 0, 100), (0, Some(0)));
        assert_eq!(volume_at(0, 500, 0, 100), (100, Some(100)));
        assert_eq!(volume_at(-1, 0, 0, 0), (0, Some(0)));
    }

    #[test]
    fn glass_slider_knob_center_tracks_cursor_without_leading_across_dpi_scales() {
        for s in [1.0f32, 1.25, 1.5, 2.0] {
            let c_left = (52.0 * s) as i32;
            let c_right = (394.0 * s) as i32;
            let kd = (30.0 * s) as i32;
            let (left, len) = glass_track_span(c_left, c_right, kd);
            for x in c_left..=left {
                let (pct, _) = volume_at(-1, x, left, len);
                assert_eq!(pct, 0, "scale={s} x={x}");
                assert!((glass_knob_center_x(c_left, c_right, kd, pct) - left as f32).abs() <= 0.5);
            }
            for x in (left + len)..=c_right {
                let (pct, _) = volume_at(-1, x, left, len);
                assert_eq!(pct, 100, "scale={s} x={x}");
                assert!((glass_knob_center_x(c_left, c_right, kd, pct) - (left + len) as f32).abs() <= 0.5);
            }
            // Integer percent rounding contributes up to 0.5% of travel, and odd knob_d adds 0.5 px center rounding.
            let tol = len as f32 * 0.005 + 0.5;
            for x in left..=(left + len) {
                let (pct, _) = volume_at(-1, x, left, len);
                let knob_x = glass_knob_center_x(c_left, c_right, kd, pct);
                assert!((knob_x - x as f32).abs() <= tol, "scale={s} x={x} pct={pct} knob_x={knob_x} tol={tol}");
            }
        }
    }

    #[test]
    fn classic_slider_track_span_matches_drawn_track_insets() {
        assert_eq!(classic_track_span(64, 296, 10, 46), (74, 166));
    }
}
