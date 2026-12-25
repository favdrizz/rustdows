//! Native uncapped-Hz animated canvas renderer for the 6 `frame-rust` MIT Open Catalog wallpapers
//! (`aurora-borealis`, `orbital-constellation`, `bokeh-drift`, `synthwave-horizon`,
//! `minimal-horizon-clock`, `audio-eclipse`). Frames follow the display's hardware VSync through
//! `rustdows_common::vsync` (no 60 Hz timer); runs with zero WebView2 or external DLL bloat.
use std::{cell::Cell, f32::consts::TAU, mem::size_of, path::Path, ptr::null_mut};
use rustdows_common::vsync;
use windows_sys::Win32::{
    Foundation::{HWND, RECT, SYSTEMTIME},
    Graphics::Gdi::*,
    System::SystemInformation::GetLocalTime,
};

const KNOWN_IDS: [&str; 6] = [
    "aurora-borealis",
    "orbital-constellation",
    "bokeh-drift",
    "synthwave-horizon",
    "minimal-horizon-clock",
    "audio-eclipse",
];

/// Resolves `catalog:<id>` or `...\<id>\project.json` (or `...\<id>`) to one of the 6 built-in scene IDs.
pub fn parse_scene_id(video: &str) -> Option<&'static str> {
    let trimmed = video.trim();
    if let Some(rest) = trimmed.strip_prefix("catalog:") {
        let slug = rest.trim();
        return KNOWN_IDS.into_iter().find(|&k| k.eq_ignore_ascii_case(slug));
    }
    let norm = trimmed.replace('/', r"\");
    let p = Path::new(&norm);
    let candidate = if p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("project.json") || n.eq_ignore_ascii_case("index.html")) {
        p.parent()?.file_name()?.to_str()?
    } else {
        p.file_name()?.to_str()?
    };
    KNOWN_IDS.into_iter().find(|&k| k.eq_ignore_ascii_case(candidate))
}

#[derive(Clone, Copy)]
struct Node {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    r: f32,
}

#[derive(Clone, Copy)]
struct Orb {
    x: f32,
    y: f32,
    r: f32,
    vx: f32,
    vy: f32,
    mix: f32,
    p: f32,
}

#[derive(Clone, Copy)]
struct Star {
    x: f32,
    y: f32,
    p: f32,
}

pub struct SceneState {
    pub id: &'static str,
    pub t: f32,
    pub speed: f32,
    pub paused: bool,
    last_us: u64,
    nodes: Vec<Node>,
    orbs: Vec<Orb>,
    stars: Vec<Star>,
    buf_w: i32,
    buf_h: i32,
    pixels: Vec<u32>,
    clock_font: Cell<isize>,
    clock_font_h: Cell<i32>,
}

impl Drop for SceneState {
    fn drop(&mut self) {
        let font = self.clock_font.replace(0);
        if font != 0 {
            unsafe { DeleteObject(font as HGDIOBJ) };
        }
    }
}

fn hash_u32(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7FEB_352D);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846C_A68B);
    x ^ (x >> 16)
}

fn rand01(seed: u32) -> f32 {
    (hash_u32(seed) % 10000) as f32 / 10000.0
}

#[inline]
fn pack_bgra(r: u8, g: u8, b: u8) -> u32 {
    0xFF00_0000 | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

#[inline]
fn add_pixel(px: &mut u32, r: i32, g: i32, b: i32) {
    let cur = *px;
    let cr = (((cur >> 16) & 0xFF) as i32 + r).clamp(0, 255) as u8;
    let cg = (((cur >> 8) & 0xFF) as i32 + g).clamp(0, 255) as u8;
    let cb = ((cur & 0xFF) as i32 + b).clamp(0, 255) as u8;
    *px = pack_bgra(cr, cg, cb);
}

impl SceneState {
    pub fn new(id: &'static str, screen_w: i32, screen_h: i32) -> Self {
        let buf_w = (screen_w / 3).clamp(320, 640);
        let buf_h = (screen_h / 3).clamp(180, 360);
        let nodes = (0..48u32)
            .map(|i| Node {
                x: rand01(i * 17 + 3),
                y: rand01(i * 31 + 11),
                vx: (rand01(i * 43 + 5) - 0.5) * 0.055,
                vy: (rand01(i * 59 + 9) - 0.5) * 0.095,
                r: 1.4 + rand01(i * 71 + 13) * 1.8,
            })
            .collect();
        let orbs = (0..34u32)
            .map(|i| {
                let z = 0.25 + rand01(i * 19 + 7) * 0.75;
                Orb {
                    x: rand01(i * 23 + 1),
                    y: rand01(i * 37 + 3),
                    r: (14.0 + rand01(i * 47 + 11) * 42.0) * z,
                    vx: (-0.012 - rand01(i * 53 + 17) * 0.018) * z,
                    vy: (rand01(i * 61 + 19) - 0.5) * 0.009,
                    mix: rand01(i * 67 + 23),
                    p: rand01(i * 73 + 29) * TAU,
                }
            })
            .collect();
        let stars = (0..96u32)
            .map(|i| Star {
                x: rand01(i * 13 + 1),
                y: rand01(i * 29 + 7) * 0.72,
                p: rand01(i * 41 + 17) * TAU,
            })
            .collect();
        let mut s = Self {
            id,
            t: 0.0,
            speed: 1.0,
            paused: false,
            last_us: vsync::now_us(),
            nodes,
            orbs,
            stars,
            buf_w,
            buf_h,
            pixels: vec![0xFF08_0C15; (buf_w * buf_h) as usize],
            clock_font: Cell::new(0),
            clock_font_h: Cell::new(0),
        };
        s.step_dt(0.016);
        s
    }

    pub fn set_speed_pct(&mut self, pct: u32) {
        self.speed = (pct.clamp(25, 200) as f32) / 100.0;
    }

    pub fn set_paused(&mut self, on: bool) {
        if self.paused != on {
            self.paused = on;
            self.last_us = vsync::now_us();
        }
    }

    /// Advances the scene by the real time since the last VSync tick and paints it on the next frame.
    pub fn tick(&mut self, hwnd: HWND) {
        if self.paused {
            return;
        }
        let now = vsync::now_us();
        let dt = now.saturating_sub(self.last_us) as f32 / 1_000_000.0;
        self.last_us = now;
        self.step_dt(dt.min(0.05));
        if !hwnd.is_null() {
            unsafe { InvalidateRect(hwnd, null_mut(), 0) };
        }
    }

    /// Pure deterministic animation & raster step (callable in headless unit tests).
    pub fn step_dt(&mut self, dt: f32) {
        let scaled = dt * self.speed;
        self.t += scaled;
        match self.id {
            "aurora-borealis" => self.render_aurora(),
            "orbital-constellation" => self.render_constellation(scaled),
            "bokeh-drift" => self.render_bokeh(scaled),
            "synthwave-horizon" => self.render_synthwave(),
            "minimal-horizon-clock" => self.render_clock_backdrop(),
            _ => self.render_eclipse(),
        }
    }

    fn draw_soft_disc(&mut self, cx: f32, cy: f32, r: f32, col: (i32, i32, i32), alpha: f32) {
        let (w, h) = (self.buf_w, self.buf_h);
        let x0 = ((cx - r).floor() as i32).max(0);
        let y0 = ((cy - r).floor() as i32).max(0);
        let x1 = ((cx + r).ceil() as i32).min(w - 1);
        let y1 = ((cy + r).ceil() as i32).min(h - 1);
        let inv_r2 = 1.0 / (r * r).max(1.0);
        for y in y0..=y1 {
            let dy = y as f32 - cy;
            let row = (y * w) as usize;
            for x in x0..=x1 {
                let dx = x as f32 - cx;
                let d2 = (dx * dx + dy * dy) * inv_r2;
                if d2 >= 1.0 {
                    continue;
                }
                let f = (1.0 - d2) * (1.0 - d2) * alpha;
                add_pixel(&mut self.pixels[row + x as usize], (col.0 as f32 * f) as i32, (col.1 as f32 * f) as i32, (col.2 as f32 * f) as i32);
            }
        }
    }

    fn draw_line_additive(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, col: (i32, i32, i32), alpha: f32) {
        let (w, h) = (self.buf_w, self.buf_h);
        let steps = ((x1 - x0).abs().max((y1 - y0).abs()) as i32).max(1);
        let (cr, cg, cb) = ((col.0 as f32 * alpha) as i32, (col.1 as f32 * alpha) as i32, (col.2 as f32 * alpha) as i32);
        for s in 0..=steps {
            let f = s as f32 / steps as f32;
            let px = (x0 + (x1 - x0) * f) as i32;
            let py = (y0 + (y1 - y0) * f) as i32;
            if px >= 0 && px < w && py >= 0 && py < h {
                add_pixel(&mut self.pixels[(py * w + px) as usize], cr, cg, cb);
            }
        }
    }

    fn render_aurora(&mut self) {
        let (w, h) = (self.buf_w, self.buf_h);
        let inv_w = 1.0 / w.max(1) as f32;
        let inv_h = 1.0 / h.max(1) as f32;
        let t = self.t;

        // Bands and mountain ridge depend only on x: compute them once per frame, not once per pixel.
        let mut curves = [[0.0f32; 4]; 641];
        let mut ridge = [0.0f32; 641];
        let cw = (w as usize).min(640);
        for x in 0..cw {
            let nx = x as f32 * inv_w;
            ridge[x] = 0.83 - (nx * 10.5).sin().abs() * 0.06 - (nx * 4.2 + 0.5).cos().abs() * 0.04;
            for b in 0..4 {
                let phase = t * 0.42 + b as f32 * 1.4;
                let base = 0.24 + b as f32 * 0.09;
                curves[x][b] = base + (nx * 5.2 + phase).sin() * 0.07 + (nx * 9.1 - phase * 1.3).cos() * 0.035;
            }
        }

        for y in 0..h {
            let ny = y as f32 * inv_h;
            let br = (4.0 + ny * 9.0) as i32;
            let bg = (9.0 + ny * 22.0) as i32;
            let bb = (20.0 + ny * 38.0) as i32;
            let row = (y * w) as usize;
            for x in 0..w {
                let xi = (x as usize).min(cw - 1);
                if ny >= ridge[xi] {
                    self.pixels[row + x as usize] = pack_bgra(3, 7, 16);
                    continue;
                }
                let (mut r, mut g, mut b_col) = (br, bg, bb);
                let cv = &curves[xi];
                for (band, col) in [(0, (26, 242, 166)), (1, (56, 189, 248)), (2, (133, 82, 245)), (3, (26, 232, 175))] {
                    let dy = (ny - cv[band]).abs();
                    if dy < 0.17 {
                        let k = 1.0 - dy / 0.17;
                        let f = k * k * 0.34;
                        r += (col.0 as f32 * f) as i32;
                        g += (col.1 as f32 * f) as i32;
                        b_col += (col.2 as f32 * f) as i32;
                    }
                }
                self.pixels[row + x as usize] = pack_bgra(r.min(255) as u8, g.min(255) as u8, b_col.min(255) as u8);
            }
        }

        for si in 0..self.stars.len() {
            let s = self.stars[si];
            let sx = (s.x * w as f32) as i32;
            let sy = (s.y * h as f32) as i32;
            if sx >= 0 && sx < w && sy >= 0 && sy < h {
                let tw = 0.35 + 0.65 * (0.5 + 0.5 * (t * 1.7 + s.p).sin());
                let v = (235.0 * tw) as i32;
                add_pixel(&mut self.pixels[(sy * w + sx) as usize], v, v, (255.0 * tw) as i32);
            }
        }
    }

    fn render_constellation(&mut self, dt: f32) {
        let (w, h) = (self.buf_w, self.buf_h);
        for y in 0..h {
            let ny = y as f32 / h.max(1) as f32;
            let c = pack_bgra((8.0 + ny * 6.0) as u8, (12.0 + ny * 10.0) as u8, (21.0 + ny * 16.0) as u8);
            let row = (y * w) as usize;
            self.pixels[row..row + w as usize].fill(c);
        }
        for n in &mut self.nodes {
            n.x += n.vx * dt;
            n.y += n.vy * dt;
            if n.x < 0.0 || n.x > 1.0 {
                n.vx = -n.vx;
                n.x = n.x.clamp(0.0, 1.0);
            }
            if n.y < 0.0 || n.y > 1.0 {
                n.vy = -n.vy;
                n.y = n.y.clamp(0.0, 1.0);
            }
        }
        let (wf, hf) = (w as f32, h as f32);
        let max_d = w.min(h) as f32 * 0.25;
        let count = self.nodes.len();
        for i in 0..count {
            let a = self.nodes[i];
            let (ax, ay) = (a.x * wf, a.y * hf);
            for j in (i + 1)..count {
                let b = self.nodes[j];
                let (bx, by) = (b.x * wf, b.y * hf);
                let (dx, dy) = (bx - ax, by - ay);
                let d = (dx * dx + dy * dy).sqrt();
                if d < max_d {
                    let alpha = (1.0 - d / max_d) * 0.42;
                    self.draw_line_additive(ax, ay, bx, by, (56, 189, 248), alpha);
                }
            }
        }
        for i in 0..count {
            let n = self.nodes[i];
            let (px, py, r) = (n.x * wf, n.y * hf, n.r);
            self.draw_soft_disc(px, py, r * 2.2, (56, 189, 248), 0.45);
            self.draw_soft_disc(px, py, r, (224, 242, 254), 0.95);
        }
    }

    fn render_bokeh(&mut self, dt: f32) {
        let (w, h) = (self.buf_w, self.buf_h);
        for y in 0..h {
            let ny = y as f32 / h.max(1) as f32;
            let c = pack_bgra((10.0 + ny * 10.0) as u8, (6.0 + ny * 6.0) as u8, (7.0 + ny * 4.0) as u8);
            let row = (y * w) as usize;
            self.pixels[row..row + w as usize].fill(c);
        }
        for o in &mut self.orbs {
            o.x += o.vx * dt;
            o.y += o.vy * dt;
            o.p += dt * 0.95;
            if o.x < -0.15 {
                o.x = 1.15;
            }
            if o.y < -0.15 {
                o.y = 1.15;
            } else if o.y > 1.15 {
                o.y = -0.15;
            }
        }
        for oi in 0..self.orbs.len() {
            let o = self.orbs[oi];
            let px = o.x * w as f32;
            let py = o.y * h as f32;
            let r = o.r * (0.92 + 0.08 * o.p.sin());
            let cr = (245.0 + (252.0 - 245.0) * o.mix) as i32;
            let cg = (148.0 + (217.0 - 148.0) * o.mix) as i32;
            let cb = (20.0 + (82.0 - 20.0) * o.mix) as i32;
            let a = 0.16 + 0.24 * (0.5 + 0.5 * (o.p * 0.7).sin());
            self.draw_soft_disc(px, py, r, (cr, cg, cb), a);
        }
    }

    fn render_synthwave(&mut self) {
        let (w, h) = (self.buf_w, self.buf_h);
        let hor = (h as f32 * 0.58) as i32;
        let sun_cx = w as f32 * 0.5;
        let sun_cy = hor as f32 - h as f32 * 0.06;
        let sun_r = h.min(w) as f32 * 0.18;

        // Sky gradient: one fill per row instead of a per-pixel branch across the whole sky.
        for y in 0..hor {
            let t = y as f32 / hor.max(1) as f32;
            let (sr, sg, sb) = if t < 0.55 {
                let k = t / 0.55;
                ((13.0 + k * 31.0) as i32, (3.0 + k * 8.0) as i32, (29.0 + k * 42.0) as i32)
            } else {
                let k = (t - 0.55) / 0.45;
                ((44.0 + k * 95.0) as i32, (11.0 + k * 19.0) as i32, (71.0 + k * 38.0) as i32)
            };
            let row = (y * w) as usize;
            self.pixels[row..row + w as usize].fill(pack_bgra(sr as u8, sg as u8, sb as u8));
        }
        // Sun: only inside its bounding box; its scanline cuts show the sky gradient painted above.
        let sy0 = ((sun_cy - sun_r).floor() as i32).max(0);
        let sy1 = ((sun_cy + sun_r).ceil() as i32).min(hor - 1);
        let sx0 = ((sun_cx - sun_r).floor() as i32).max(0);
        let sx1 = ((sun_cx + sun_r).ceil() as i32).min(w - 1);
        for y in sy0..=sy1 {
            let dy = y as f32 - sun_cy;
            let cut = y as f32 > sun_cy - sun_r * 0.15 && ((y as f32 - sun_cy + self.t * 3.0) * 0.42).sin() > 0.38;
            if cut {
                continue;
            }
            let row = (y * w) as usize;
            for x in sx0..=sx1 {
                let dx = x as f32 - sun_cx;
                if dx * dx + dy * dy < sun_r * sun_r {
                    let st = ((dy + sun_r) / (2.0 * sun_r)).clamp(0.0, 1.0);
                    let r = (255.0 - st * 10.0) as u8;
                    let g = (199.0 - st * 138.0) as u8;
                    let b = (71.0 + st * 87.0) as u8;
                    self.pixels[row + x as usize] = pack_bgra(r, g, b);
                }
            }
        }

        for y in hor..h {
            let f = (y - hor) as f32 / (h - hor).max(1) as f32;
            let glow = ((1.0 - f * 8.0).max(0.0) * 75.0) as i32;
            let c = pack_bgra((12 + glow).min(255) as u8, (3 + glow / 4).min(255) as u8, (24 + glow / 2).min(255) as u8);
            let row = (y * w) as usize;
            self.pixels[row..row + w as usize].fill(c);
        }

        let cols = 14;
        for i in -cols..=cols {
            let x_top = sun_cx + i as f32 * (w as f32 * 0.042);
            let x_bot = sun_cx + i as f32 * (w as f32 * 0.25);
            self.draw_line_additive(x_top, hor as f32, x_bot, (h - 1) as f32, (245, 61, 158), 0.72);
        }
        let rows = 12;
        let off = (self.t * 0.85).fract();
        for i in 0..rows {
            let f = (i as f32 + off) / rows as f32;
            let y = hor as f32 + f.powf(2.3) * (h - hor - 1) as f32;
            self.draw_line_additive(0.0, y, (w - 1) as f32, y, (245, 61, 158), 0.75);
        }
    }

    fn render_clock_backdrop(&mut self) {
        let (w, h) = (self.buf_w, self.buf_h);
        let cx = w as f32 * 0.5;
        let cy = h as f32 * 0.46;
        let pulse = 0.88 + 0.12 * (self.t * 0.9).sin();
        let inv_s = 1.0 / (w.min(h) as f32 * 0.65);
        let inv_s2 = inv_s * inv_s;
        for y in 0..h {
            let row = (y * w) as usize;
            self.pixels[row..row + w as usize].fill(pack_bgra(8, 12, 21));
            let dy = y as f32 - cy;
            let dy2 = dy * dy * inv_s2;
            if dy2 >= 1.0 {
                continue;
            }
            // Only the glow's bounding span is shaded; the rest of the row keeps the base colour.
            let span = ((1.0 - dy2).sqrt() / inv_s) as i32 + 1;
            let xa = (cx as i32 - span).max(0);
            let xb = (cx as i32 + span).min(w - 1);
            for x in xa..=xb {
                let dx = x as f32 - cx;
                let g = (1.0 - (dx * dx * inv_s2 + dy2).sqrt()).max(0.0) * pulse;
                let r = (8.0 + g * 20.0) as u8;
                let gr = (12.0 + g * 35.0) as u8;
                let b = (21.0 + g * 68.0) as u8;
                self.pixels[row + x as usize] = pack_bgra(r, gr, b);
            }
        }
    }

    fn render_eclipse(&mut self) {
        let (w, h) = (self.buf_w, self.buf_h);
        self.pixels.fill(pack_bgra(7, 10, 18));
        let cx = w as f32 * 0.5;
        let cy = h as f32 * 0.5;
        let base_r = w.min(h) as f32 * (0.19 + 0.012 * (self.t * 1.8).sin());
        self.draw_soft_disc(cx, cy, base_r * 2.1, (168, 85, 247), 0.22);

        let rot = self.t * 0.22;
        for i in 0..64 {
            let ang = (i as f32 / 64.0) * TAU + rot;
            let wave = 0.45 + 0.55 * ((self.t * 3.1 + i as f32 * 0.42).sin() * 0.5 + 0.5) * ((self.t * 1.7 - i as f32 * 0.21).cos() * 0.5 + 0.5);
            let bar_len = 4.0 + wave * w.min(h) as f32 * 0.14;
            let (cs, sn) = (ang.cos(), ang.sin());
            let col = (
                (56.0 + (168.0 - 56.0) * wave) as i32,
                (189.0 + (85.0 - 189.0) * wave) as i32,
                (248.0 + (247.0 - 248.0) * wave) as i32,
            );
            self.draw_line_additive(cx + cs * base_r, cy + sn * base_r, cx + cs * (base_r + bar_len), cy + sn * (base_r + bar_len), col, 0.92);
        }

        let x0 = ((cx - base_r - 2.0).floor() as i32).max(0);
        let y0 = ((cy - base_r - 2.0).floor() as i32).max(0);
        let x1 = ((cx + base_r + 2.0).ceil() as i32).min(w - 1);
        let y1 = ((cy + base_r + 2.0).ceil() as i32).min(h - 1);
        for y in y0..=y1 {
            let dy = y as f32 - cy;
            let row = (y * w) as usize;
            for x in x0..=x1 {
                let dx = x as f32 - cx;
                let d = (dx * dx + dy * dy).sqrt();
                if d < base_r - 1.5 {
                    self.pixels[row + x as usize] = pack_bgra(7, 10, 18);
                } else if d <= base_r + 0.8 {
                    self.pixels[row + x as usize] = pack_bgra(48, 165, 225);
                }
            }
        }
    }

    /// Blits the animated frame buffer to `hdc` (`dst_w x dst_h`) and overlays crisp ClearType clock text
    /// when `self.id == "minimal-horizon-clock"`.
    pub unsafe fn paint(&self, hdc: HDC, dst_w: i32, dst_h: i32) {
        let mut bmi: BITMAPINFO = unsafe { std::mem::zeroed() };
        bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = self.buf_w;
        bmi.bmiHeader.biHeight = -self.buf_h; // top-down
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;
        unsafe {
            SetStretchBltMode(hdc, HALFTONE);
            SetBrushOrgEx(hdc, 0, 0, null_mut());
            StretchDIBits(
                hdc,
                0,
                0,
                dst_w,
                dst_h,
                0,
                0,
                self.buf_w,
                self.buf_h,
                self.pixels.as_ptr().cast(),
                &bmi,
                DIB_RGB_COLORS,
                SRCCOPY,
            );

            if self.id == "minimal-horizon-clock" {
                let mut st: SYSTEMTIME = std::mem::zeroed();
                GetLocalTime(&mut st);
                let time_str = format!("{:02}:{:02}", st.wHour, st.wMinute);
                let font_h = (dst_h.min(dst_w) / 7).max(48);
                let mut font = self.clock_font.get();
                if font == 0 || self.clock_font_h.get() != font_h {
                    if font != 0 {
                        DeleteObject(font as HGDIOBJ);
                    }
                    let face: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
                    font = CreateFontW(-font_h, 0, 0, 0, 300, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr()) as isize;
                    self.clock_font.set(font);
                    self.clock_font_h.set(font_h);
                }
                let old = SelectObject(hdc, font as HGDIOBJ);
                SetBkMode(hdc, TRANSPARENT as i32);
                SetTextColor(hdc, 0x00FC_FAF8);
                let mut rc = RECT { left: 0, top: dst_h / 2 - font_h, right: dst_w, bottom: dst_h / 2 + font_h };
                let wide_t: Vec<u16> = time_str.encode_utf16().chain([0]).collect();
                DrawTextW(hdc, wide_t.as_ptr(), -1, &mut rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                SelectObject(hdc, old);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_catalog_slugs_and_project_paths() {
        assert_eq!(parse_scene_id("catalog:aurora-borealis"), Some("aurora-borealis"));
        assert_eq!(parse_scene_id("catalog:SYNTHWAVE-HORIZON"), Some("synthwave-horizon"));
        assert_eq!(
            parse_scene_id(r"C:\ProgramData\Rustdows\Wallpapers\catalog\orbital-constellation\project.json"),
            Some("orbital-constellation"),
        );
        assert_eq!(
            parse_scene_id("C:/Users/u/AppData/Local/frame-rust/catalog/minimal-horizon-clock"),
            Some("minimal-horizon-clock"),
        );
        assert_eq!(parse_scene_id(r"C:\Videos\Rain.mp4"), None);
    }

    #[test]
    fn steps_every_builtin_scene_without_panicking() {
        for id in KNOWN_IDS {
            let mut st = SceneState::new(id, 960, 540);
            st.set_speed_pct(150);
            st.step_dt(0.032);
            assert!(st.pixels.iter().any(|&p| (p & 0x00FF_FFFF) != 0), "{id}");
        }
    }
}
