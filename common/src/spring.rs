//! Analytical closed-form damped-harmonic spring solver.
//!
//! Unlike Euler or semi-implicit integrators, closed-form evaluation produces the exact same physical
//! trajectory at 60, 144, 180, 240, 360, 540+ Hz (or arbitrary variable `DwmFlush` cadence) and is
//! unconditionally stable under frame hitches while snapping cleanly to rest so VSync pacers park.

/// Tuning parameters for a damped harmonic spring.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct SpringParams {
    pub stiffness: f32,
    pub damping: f32,
    pub rest_eps: f32,
    pub vel_eps: f32,
}

impl SpringParams {
    /// Crisp ~175 ms response for panels, flyouts, active pills, and selection highlights.
    pub const SNAPPY: Self = Self { stiffness: 420.0, damping: 34.0, rest_eps: 0.001, vel_eps: 0.01 };
    /// Ultra-responsive spring for continuous pointer-driven dock/taskbar magnification.
    pub const DOCK: Self = Self { stiffness: 520.0, damping: 32.0, rest_eps: 0.0008, vel_eps: 0.01 };
    /// Subtle organic overshoot for toggle knobs, pop-ins, and launch impulses.
    pub const BOUNCY: Self = Self { stiffness: 360.0, damping: 22.0, rest_eps: 0.001, vel_eps: 0.01 };
    /// Smooth calm motion for scrolling, panes, and cursor-anchored zoom.
    pub const GENTLE: Self = Self { stiffness: 240.0, damping: 28.0, rest_eps: 0.001, vel_eps: 0.01 };
}

/// One-dimensional spring state.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Spring {
    pub value: f32,
    pub velocity: f32,
    pub target: f32,
}

impl Spring {
    pub const fn new(initial: f32) -> Self {
        Self { value: initial, velocity: 0.0, target: initial }
    }

    pub fn set_target(&mut self, target: f32) {
        self.target = target;
    }

    pub fn snap(&mut self, value: f32) {
        self.value = value;
        self.target = value;
        self.velocity = 0.0;
    }

    pub fn is_settled(&self, p: SpringParams) -> bool {
        (self.value - self.target).abs() <= p.rest_eps && self.velocity.abs() <= p.vel_eps
    }

    /// Advances the spring by `dt_secs` using the exact analytical damped-harmonic solution.
    /// Returns `true` while still moving, or `false` once snapped to exact rest at `target`.
    pub fn step(&mut self, dt_secs: f32, p: SpringParams) -> bool {
        if self.is_settled(p) {
            self.value = self.target;
            self.velocity = 0.0;
            return false;
        }
        let dt = dt_secs.clamp(0.0, 0.05);
        if dt <= 0.0 {
            return true;
        }
        let x0 = self.value - self.target;
        let v0 = self.velocity;
        let omega = p.stiffness.max(1.0).sqrt();
        let zeta = p.damping.max(0.0) / (2.0 * omega);

        let (x, v) = if zeta < 1.0 - 1e-4 {
            let wd = omega * (1.0 - zeta * zeta).sqrt();
            let decay = (-zeta * omega * dt).exp();
            let a = x0;
            let b = (v0 + zeta * omega * x0) / wd;
            let (sin, cos) = (wd * dt).sin_cos();
            let nx = decay * (a * cos + b * sin);
            let nv = decay * ((b * wd - a * zeta * omega) * cos - (a * wd + b * zeta * omega) * sin);
            (nx, nv)
        } else if (zeta - 1.0).abs() <= 1e-4 {
            let decay = (-omega * dt).exp();
            let a = x0;
            let b = v0 + omega * x0;
            let nx = decay * (a + b * dt);
            let nv = decay * (b - omega * nx / decay);
            (nx, nv)
        } else {
            let s = (zeta * zeta - 1.0).sqrt();
            let r1 = -omega * (zeta - s);
            let r2 = -omega * (zeta + s);
            let c2 = (v0 - r1 * x0) / (r2 - r1);
            let c1 = x0 - c2;
            let e1 = (r1 * dt).exp();
            let e2 = (r2 * dt).exp();
            (c1 * e1 + c2 * e2, c1 * r1 * e1 + c2 * r2 * e2)
        };

        self.value = self.target + x;
        self.velocity = v;
        if !self.value.is_finite() || !self.velocity.is_finite() || self.is_settled(p) {
            self.value = self.target;
            self.velocity = 0.0;
            return false;
        }
        true
    }
}

/// Four-edge spring rectangle `[left, top, right, bottom]`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct SpringRect {
    pub l: Spring,
    pub t: Spring,
    pub r: Spring,
    pub b: Spring,
}

impl SpringRect {
    pub const fn new(rect: [f32; 4]) -> Self {
        Self {
            l: Spring::new(rect[0]),
            t: Spring::new(rect[1]),
            r: Spring::new(rect[2]),
            b: Spring::new(rect[3]),
        }
    }

    pub fn set_target(&mut self, rect: [f32; 4]) {
        self.l.set_target(rect[0]);
        self.t.set_target(rect[1]);
        self.r.set_target(rect[2]);
        self.b.set_target(rect[3]);
    }

    pub fn snap(&mut self, rect: [f32; 4]) {
        self.l.snap(rect[0]);
        self.t.snap(rect[1]);
        self.r.snap(rect[2]);
        self.b.snap(rect[3]);
    }

    pub fn is_settled(&self, p: SpringParams) -> bool {
        self.l.is_settled(p) && self.t.is_settled(p) && self.r.is_settled(p) && self.b.is_settled(p)
    }

    pub fn step(&mut self, dt_secs: f32, p: SpringParams) -> bool {
        let a = self.l.step(dt_secs, p);
        let b = self.t.step(dt_secs, p);
        let c = self.r.step(dt_secs, p);
        let d = self.b.step(dt_secs, p);
        a || b || c || d
    }

    pub fn rect_f32(&self) -> [f32; 4] {
        [self.l.value, self.t.value, self.r.value, self.b.value]
    }

    pub fn rect_i32(&self) -> [i32; 4] {
        [
            self.l.value.round() as i32,
            self.t.value.round() as i32,
            self.r.value.round() as i32,
            self.b.value.round() as i32,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn simulate(hz: u32, secs: f32, p: SpringParams) -> Spring {
        let mut s = Spring::new(0.0);
        s.set_target(1.0);
        let dt = 1.0 / hz as f32;
        let steps = (secs * hz as f32).round() as usize;
        for _ in 0..steps {
            s.step(dt, p);
        }
        s
    }

    #[test]
    fn analytical_solution_matches_across_60_to_540_hz() {
        for p in [SpringParams::SNAPPY, SpringParams::DOCK, SpringParams::BOUNCY, SpringParams::GENTLE] {
            let base = simulate(60, 0.1, p);
            for hz in [144, 180, 240, 360, 540] {
                let dt = 1.0 / hz as f32;
                let steps = (0.1 * hz as f32).round() as usize;
                let s = simulate(hz, 0.1, p);
                // Compare against exact single-period analytical jump for `steps * dt` (avoids 144 Hz rounding `0.0972s != 0.1000s`).
                let total_t = steps as f32 * dt;
                let mut exact = Spring::new(0.0);
                exact.set_target(1.0);
                let mut rem = total_t;
                while rem > 1e-6 {
                    let chunk = rem.min(0.05);
                    exact.step(chunk, p);
                    rem -= chunk;
                }
                assert!((s.value - exact.value).abs() < 0.0005, "preset={p:?} hz={hz} val={} exact={}", s.value, exact.value);
                if (total_t - 0.1).abs() < 1e-5 {
                    let diff = (s.value - base.value).abs();
                    assert!(diff < 0.0005, "preset={p:?} hz={hz} diverged by {diff} (base={}, got={})", base.value, s.value);
                }
            }
        }
    }

    #[test]
    fn spring_settles_cleanly_in_finite_time() {
        for p in [SpringParams::SNAPPY, SpringParams::DOCK, SpringParams::BOUNCY, SpringParams::GENTLE] {
            let s = simulate(180, 0.8, p);
            assert!(s.is_settled(p), "preset={p:?} failed to settle: {s:?}");
            assert_eq!(s.value, 1.0);
            assert_eq!(s.velocity, 0.0);
        }
    }

    #[test]
    fn retarget_preserves_velocity_and_handles_large_dt_spike() {
        let mut s = Spring::new(0.0);
        s.set_target(100.0);
        for _ in 0..10 {
            s.step(1.0 / 240.0, SpringParams::SNAPPY);
        }
        let vel_before = s.velocity;
        assert!(vel_before > 0.0);
        s.set_target(20.0);
        assert_eq!(s.velocity, vel_before);
        // Large hitch spike clamped internally to 50 ms remains finite and bounded.
        s.step(0.5, SpringParams::SNAPPY);
        assert!(s.value.is_finite() && s.velocity.is_finite());
        assert!(s.value > -200.0 && s.value < 200.0);
    }

    #[test]
    fn spring_rect_converges_to_exact_integer_bounds() {
        let mut r = SpringRect::new([0.0, 0.0, 100.0, 80.0]);
        let target = [240.0, 120.0, 960.0, 720.0];
        r.set_target(target);
        let mut moving = true;
        for _ in 0..200 {
            moving = r.step(1.0 / 180.0, SpringParams::SNAPPY);
            if !moving {
                break;
            }
        }
        assert!(!moving);
        assert_eq!(r.rect_i32(), [240, 120, 960, 720]);
    }
}
