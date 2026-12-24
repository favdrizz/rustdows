//! Sub-pixel Gaussian wave dock/taskbar icon magnification, gliding active indicator pill,
//! cursor-following specular highlight, and transparent upward pop-out headroom hit-testing.

use rustdows_common::spring::{Spring, SpringParams};

/// User-selectable magnification preset (`Opt::DockZoom` / `topbar-dock-zoom.txt`).
/// File value `0` (unset default) maps to `Medium` so fluid magnification works out of the box.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum MagPreset {
    Medium = 0,
    Off = 1,
    Subtle = 2,
    Mac = 3,
}

impl MagPreset {
    pub(crate) fn from_opt(v: u32) -> Self {
        match v {
            1 => Self::Off,
            2 => Self::Subtle,
            3 => Self::Mac,
            _ => Self::Medium,
        }
    }

    /// `(oxid_scale, fluent_scale, oxid_lift_logical_px, fluent_lift_logical_px)`.
    pub(crate) fn params(self) -> (f32, f32, f32, f32) {
        match self {
            Self::Off => (1.0, 1.0, 0.0, 0.0),
            Self::Subtle => (1.26, 1.18, 8.0, 2.5),
            Self::Medium => (1.45, 1.28, 14.0, 3.5),
            Self::Mac => (1.65, 1.36, 18.0, 4.5),
        }
    }
}

/// Smooth Gaussian magnification curve falling off symmetrically around the pointer.
pub(crate) fn gaussian_scale(dist_cells: f32, max_scale: f32, sigma: f32) -> f32 {
    if max_scale <= 1.001 || sigma <= 0.0 {
        return 1.0;
    }
    let d = dist_cells.abs();
    if d > 2.8 {
        return 1.0;
    }
    let t = d / sigma;
    1.0 + (max_scale - 1.0) * (-(t * t)).exp()
}

/// Computes `(target_scale, target_dx)` for every icon center while pushing neighbors smoothly
/// outward around the cursor without overlapping and keeping the row roughly centered.
pub(crate) fn compute_wave(
    cursor_x: Option<f32>,
    rest_centers: &[f32],
    cell_w: f32,
    max_scale: f32,
    spread_factor: f32,
) -> Vec<(f32, f32)> {
    let n = rest_centers.len();
    if n == 0 {
        return Vec::new();
    }
    let Some(cx) = cursor_x else {
        return vec![(1.0, 0.0); n];
    };
    if cell_w <= 0.0 || max_scale <= 1.001 {
        return vec![(1.0, 0.0); n];
    }
    let scales: Vec<f32> = rest_centers
        .iter()
        .map(|&rx| gaussian_scale((rx - cx) / cell_w, max_scale, 1.35))
        .collect();
    if spread_factor <= 0.0 {
        return scales.into_iter().map(|s| (s, 0.0)).collect();
    }
    // Accumulate extra width from each icon's growth so neighbors part cleanly around the peak.
    let extras: Vec<f32> = scales.iter().map(|&s| (s - 1.0) * cell_w * spread_factor).collect();
    let total_extra: f32 = extras.iter().sum();
    let mut prefix = 0.0f32;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let half = extras[i] * 0.5;
        let dx = prefix + half - total_extra * 0.5;
        prefix += extras[i];
        out.push((scales[i], dx));
    }
    out
}

/// Extra transparent headroom above the Oxid glass pill so magnified icons pop upward smoothly.
pub(crate) fn headroom_px(mac_dock: bool, preset: MagPreset, rest_icon_px: f32, scale: f32) -> i32 {
    if !mac_dock || preset == MagPreset::Off {
        return 0;
    }
    let (oxid_scale, _, oxid_lift, _) = preset.params();
    let raw = rest_icon_px * (oxid_scale - 1.0) + oxid_lift * scale + 4.0 * scale;
    (raw.ceil() as i32).clamp(0, (36.0 * scale).round() as i32)
}

/// Returns `true` when `(x, y)` should receive mouse input: either inside the dock body (`y >= headroom`)
/// or inside one of the magnified icon bounding boxes `(left, top, right, bottom)` extending into headroom.
pub(crate) fn hit_test_headroom(x: i32, y: i32, headroom: i32, icon_boxes: &[(f32, f32, f32, f32)]) -> bool {
    if headroom <= 0 || y >= headroom {
        return true;
    }
    let (fx, fy) = (x as f32, y as f32);
    icon_boxes
        .iter()
        .any(|&(l, t, r, b)| fx >= l && fx < r && fy >= t && fy < b)
}

#[derive(Clone, Debug)]
pub(crate) struct MagLayout {
    pub scales: Vec<f32>,
    pub dxs: Vec<f32>,
    pub lifts: Vec<f32>,
    pub any_active: bool,
}

#[derive(Clone, Copy)]
struct SlotSprings {
    scale: Spring,
    dx: Spring,
    lift: Spring,
}

impl SlotSprings {
    const fn rest() -> Self {
        Self {
            scale: Spring::new(1.0),
            dx: Spring::new(0.0),
            lift: Spring::new(0.0),
        }
    }
}

/// Persistent spring state for one bar's magnification wave, active indicator pill, and cursor spotlight.
pub(crate) struct DockMagState {
    slots: Vec<SlotSprings>,
    pill_x: Spring,
    pill_w: Spring,
    pill_init: bool,
    spot_x: Spring,
    spot_a: Spring,
    spot_init: bool,
    last_us: u64,
}

impl DockMagState {
    pub(crate) const fn new() -> Self {
        Self {
            slots: Vec::new(),
            pill_x: Spring::new(0.0),
            pill_w: Spring::new(0.0),
            pill_init: false,
            spot_x: Spring::new(0.0),
            spot_a: Spring::new(0.0),
            spot_init: false,
            last_us: 0,
        }
    }

    pub(crate) fn take_dt_secs(&mut self, now_us: u64) -> f32 {
        if self.last_us == 0 {
            self.last_us = now_us;
            return 0.005;
        }
        let dt = now_us.saturating_sub(self.last_us).min(50_000) as f32 / 1_000_000.0;
        self.last_us = now_us;
        dt
    }

    pub(crate) fn update(
        &mut self,
        cursor_x: Option<f32>,
        rest_centers: &[f32],
        cell_w: f32,
        dt_secs: f32,
        max_scale: f32,
        spread_factor: f32,
        max_lift: f32,
        animate: bool,
    ) -> MagLayout {
        let n = rest_centers.len();
        if self.slots.len() != n {
            self.slots.resize(n, SlotSprings::rest());
        }
        let targets = compute_wave(cursor_x, rest_centers, cell_w, max_scale, spread_factor);
        let denom = (max_scale - 1.0).max(0.001);
        let mut scales = Vec::with_capacity(n);
        let mut dxs = Vec::with_capacity(n);
        let mut lifts = Vec::with_capacity(n);
        let mut any_active = false;
        let p = SpringParams::DOCK;
        for (i, &(ts, tdx)) in targets.iter().enumerate() {
            let tlift = if max_scale > 1.001 {
                ((ts - 1.0) / denom).clamp(0.0, 1.0) * max_lift
            } else {
                0.0
            };
            let s = &mut self.slots[i];
            if animate {
                s.scale.set_target(ts);
                s.dx.set_target(tdx);
                s.lift.set_target(tlift);
                let m1 = s.scale.step(dt_secs, p);
                let m2 = s.dx.step(dt_secs, p);
                let m3 = s.lift.step(dt_secs, p);
                any_active |= m1 || m2 || m3;
            } else {
                s.scale.snap(ts);
                s.dx.snap(tdx);
                s.lift.snap(tlift);
            }
            scales.push(s.scale.value);
            dxs.push(s.dx.value);
            lifts.push(s.lift.value);
        }
        MagLayout { scales, dxs, lifts, any_active }
    }

    /// Smoothly glides the active-window indicator pill `(center_x, width)` across app buttons.
    /// Returns `Some((cx, w, moving))` when an active target exists.
    pub(crate) fn step_active_pill(
        &mut self,
        target: Option<(f32, f32)>,
        dt_secs: f32,
        animate: bool,
    ) -> Option<(f32, f32, bool)> {
        let Some((tx, tw)) = target else {
            self.pill_init = false;
            return None;
        };
        if !self.pill_init || !animate {
            self.pill_x.snap(tx);
            self.pill_w.snap(tw);
            self.pill_init = true;
            return Some((tx, tw, false));
        }
        // Jump without stretching across huge discontinuities (e.g. layout/monitor resize).
        if (self.pill_x.value - tx).abs() > 1600.0 {
            self.pill_x.snap(tx);
            self.pill_w.snap(tw);
            return Some((tx, tw, false));
        }
        self.pill_x.set_target(tx);
        self.pill_w.set_target(tw);
        let mx = self.pill_x.step(dt_secs, SpringParams::SNAPPY);
        let mw = self.pill_w.step(dt_secs, SpringParams::SNAPPY);
        Some((self.pill_x.value, self.pill_w.value, mx || mw))
    }

    /// Tracks the cursor X spotlight along the Fluent+ taskbar top specular rim.
    pub(crate) fn step_spotlight(
        &mut self,
        cursor_x: Option<f32>,
        dt_secs: f32,
        animate: bool,
    ) -> (f32, f32, bool) {
        let Some(cx) = cursor_x else {
            if !animate {
                self.spot_a.snap(0.0);
                return (self.spot_x.value, 0.0, false);
            }
            self.spot_a.set_target(0.0);
            let m = self.spot_a.step(dt_secs, SpringParams::SNAPPY);
            return (self.spot_x.value, self.spot_a.value, m);
        };
        if !self.spot_init || !animate {
            self.spot_x.snap(cx);
            self.spot_a.snap(1.0);
            self.spot_init = true;
            return (cx, 1.0, false);
        }
        self.spot_x.set_target(cx);
        self.spot_a.set_target(1.0);
        let mx = self.spot_x.step(dt_secs, SpringParams::DOCK);
        let ma = self.spot_a.step(dt_secs, SpringParams::SNAPPY);
        (self.spot_x.value, self.spot_a.value, mx || ma)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_preset_is_medium_and_off_disables_growth() {
        assert_eq!(MagPreset::from_opt(0), MagPreset::Medium);
        assert_eq!(MagPreset::from_opt(1), MagPreset::Off);
        assert_eq!(MagPreset::from_opt(2), MagPreset::Subtle);
        assert_eq!(MagPreset::from_opt(3), MagPreset::Mac);
        assert_eq!(MagPreset::Off.params(), (1.0, 1.0, 0.0, 0.0));
        assert!(MagPreset::Medium.params().0 > 1.4);
    }

    #[test]
    fn gaussian_wave_is_symmetric_and_bounded() {
        let peak = gaussian_scale(0.0, 1.45, 1.35);
        assert!((peak - 1.45).abs() < 1e-5);
        let l = gaussian_scale(-1.0, 1.45, 1.35);
        let r = gaussian_scale(1.0, 1.45, 1.35);
        assert!((l - r).abs() < 1e-6);
        assert!(l > 1.15 && l < 1.40);
        assert_eq!(gaussian_scale(3.0, 1.45, 1.35), 1.0);
    }

    #[test]
    fn compute_wave_parts_neighbors_without_overlap() {
        let centers = [25.0, 75.0, 125.0, 175.0, 225.0];
        let wave = compute_wave(Some(125.0), &centers, 50.0, 1.45, 0.65);
        assert_eq!(wave.len(), 5);
        assert!((wave[2].0 - 1.45).abs() < 1e-5);
        assert!(wave[2].1.abs() < 1e-4, "center icon stays anchored");
        assert!(wave[1].1 < 0.0 && wave[3].1 > 0.0, "neighbors push outward");
        // Adjacent shifted centers stay at least their unscaled pitch apart.
        for i in 0..4 {
            let gap = (centers[i + 1] + wave[i + 1].1) - (centers[i] + wave[i].1);
            assert!(gap >= 50.0, "gap {i} shrank to {gap}");
        }
    }

    #[test]
    fn rapid_sweep_retargets_and_settles_back_to_rest() {
        let centers = [20.0, 60.0, 100.0, 140.0, 180.0];
        let mut st = DockMagState::new();
        for x in [20.0, 60.0, 100.0, 140.0, 180.0] {
            let _ = st.update(Some(x), &centers, 40.0, 1.0 / 240.0, 1.45, 0.55, 14.0, true);
        }
        let mut active = true;
        for _ in 0..240 {
            let out = st.update(None, &centers, 40.0, 1.0 / 240.0, 1.45, 0.55, 14.0, true);
            active = out.any_active;
            if !active {
                assert!(out.scales.iter().all(|&s| s == 1.0));
                assert!(out.lifts.iter().all(|&l| l == 0.0));
                break;
            }
        }
        assert!(!active, "dock magnification failed to settle cleanly to rest");
    }

    #[test]
    fn headroom_hit_test_passes_through_empty_space_and_hits_popped_icons() {
        let boxes = [(100.0, 2.0, 152.0, 24.0)];
        assert!(hit_test_headroom(10, 25, 20, &boxes), "body always hits");
        assert!(!hit_test_headroom(10, 5, 20, &boxes), "empty headroom passes through");
        assert!(hit_test_headroom(120, 8, 20, &boxes), "popped-out icon hits");
        assert!(hit_test_headroom(10, 5, 0, &boxes), "no headroom always hits");
    }

    #[test]
    fn active_pill_glides_and_settles() {
        let mut st = DockMagState::new();
        assert_eq!(st.step_active_pill(Some((100.0, 16.0)), 1.0 / 180.0, true), Some((100.0, 16.0, false)));
        let mid = st.step_active_pill(Some((200.0, 20.0)), 0.03, true).unwrap();
        assert!(mid.0 > 100.0 && mid.0 < 200.0 && mid.2);
        let mut moving = true;
        for _ in 0..200 {
            let r = st.step_active_pill(Some((200.0, 20.0)), 1.0 / 180.0, true).unwrap();
            moving = r.2;
            if !moving {
                assert_eq!(r.0, 200.0);
                assert_eq!(r.1, 20.0);
                break;
            }
        }
        assert!(!moving);
    }
}
