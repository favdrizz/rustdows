//! Generates the multi-size Aurora/FrameRust icon (`framerust.ico`) in `OUT_DIR` and embeds it into `rs-wallpaper.exe`.
use std::{env, fs, path::PathBuf};

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t.clamp(0.0, 1.0)
}

fn sdf_round_rect(px: f32, py: f32, half: f32, rad: f32) -> f32 {
    let qx = (px.abs() - (half - rad)).max(0.0);
    let qy = (py.abs() - (half - rad)).max(0.0);
    (qx * qx + qy * qy).sqrt() + (px.abs() - (half - rad)).max(py.abs() - (half - rad)).min(0.0) - rad
}

fn render_icon_dib(sz: u32) -> Vec<u8> {
    let stride_and = sz.div_ceil(32) * 4;
    let xor_len = sz * sz * 4;
    let and_len = stride_and * sz;
    let mut out = Vec::with_capacity(40 + (xor_len + and_len) as usize);

    // BITMAPINFOHEADER
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(sz as i32).to_le_bytes());
    out.extend_from_slice(&((sz * 2) as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(xor_len + and_len).to_le_bytes());
    out.extend_from_slice(&[0u8; 16]);

    // Bottom-up 32-bit BGRA pixels
    let s = sz as f32;
    for row in (0..sz).rev() {
        let ny = (row as f32 + 0.5) / s;
        for col in 0..sz {
            let nx = (col as f32 + 0.5) / s;
            let px = (nx - 0.5) * 2.0;
            let py = (ny - 0.5) * 2.0;
            let d = sdf_round_rect(px, py, 0.92, 0.40);
            let aa = (1.0 - (d / (2.2 / s)).clamp(-1.0, 1.0)) * 0.5;
            if aa <= 0.001 {
                out.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            // Deep obsidian base
            let mut r = lerp(9.0, 18.0, 1.0 - ny);
            let mut g = lerp(13.0, 22.0, 1.0 - ny);
            let mut b = lerp(24.0, 44.0, 1.0 - ny);

            // Aurora ribbon 1 (emerald -> cyan)
            let wave1 = 0.56 - 0.14 * ((nx * 5.2 + 0.3).sin()) - 0.12 * nx;
            let glow1 = (-((ny - wave1) / 0.20).powi(2)).exp();
            r += glow1 * lerp(24.0, 56.0, nx) * 0.90;
            g += glow1 * lerp(230.0, 189.0, nx) * 0.92;
            b += glow1 * lerp(165.0, 248.0, nx) * 0.95;

            // Aurora ribbon 2 (violet -> magenta)
            let wave2 = 0.36 + 0.12 * ((nx * 4.4 + 1.8).cos()) + 0.08 * nx;
            let glow2 = (-((ny - wave2) / 0.18).powi(2)).exp();
            r += glow2 * lerp(125.0, 195.0, nx) * 0.80;
            g += glow2 * lerp(72.0, 96.0, nx) * 0.72;
            b += glow2 * lerp(246.0, 232.0, nx) * 0.92;

            // Crisp specular border highlight
            let border = (-(d.abs() / (0.045)).powi(2)).exp() * (0.28 + 0.16 * (1.0 - ny));
            r += border * 190.0;
            g += border * 225.0;
            b += border * 255.0;

            // Minimal white stylized "play/ribbon" horizon chevron
            let in_bar_v = (0.30..0.72).contains(&ny) && (0.31..0.41).contains(&nx);
            let in_bar_t = (0.30..0.40).contains(&ny) && (0.31..0.70).contains(&nx);
            let in_bar_m = (0.48..0.57).contains(&ny) && (0.31..0.59).contains(&nx);
            if in_bar_v || in_bar_t || in_bar_m {
                r = lerp(r, 248.0, 0.92);
                g = lerp(g, 251.0, 0.92);
                b = lerp(b, 255.0, 0.92);
            }

            let a = (aa.clamp(0.0, 1.0) * 255.0).round() as u8;
            out.push(b.clamp(0.0, 255.0) as u8);
            out.push(g.clamp(0.0, 255.0) as u8);
            out.push(r.clamp(0.0, 255.0) as u8);
            out.push(a);
        }
    }
    out.resize(out.len() + and_len as usize, 0);
    out
}

fn build_ico(sizes: &[u32]) -> Vec<u8> {
    let images: Vec<Vec<u8>> = sizes.iter().map(|&sz| render_icon_dib(sz)).collect();
    let mut ico = Vec::new();
    ico.extend_from_slice(&0u16.to_le_bytes()); // reserved
    ico.extend_from_slice(&1u16.to_le_bytes()); // type = icon
    ico.extend_from_slice(&(sizes.len() as u16).to_le_bytes());

    let mut offset = 6u32 + 16u32 * sizes.len() as u32;
    for (&sz, data) in sizes.iter().zip(images.iter()) {
        ico.push(if sz >= 256 { 0 } else { sz as u8 });
        ico.push(if sz >= 256 { 0 } else { sz as u8 });
        ico.push(0); // color count
        ico.push(0); // reserved
        ico.extend_from_slice(&1u16.to_le_bytes()); // planes
        ico.extend_from_slice(&32u16.to_le_bytes()); // bpp
        ico.extend_from_slice(&(data.len() as u32).to_le_bytes());
        ico.extend_from_slice(&offset.to_le_bytes());
        offset += data.len() as u32;
    }
    for data in images {
        ico.extend_from_slice(&data);
    }
    ico
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR missing"));
    let ico_path = out_dir.join("framerust.ico");
    let rc_path = out_dir.join("app.rc");
    fs::write(&ico_path, build_ico(&[64, 32, 16])).expect("write framerust.ico");
    let ico_rc = ico_path.display().to_string().replace('\\', "/");
    fs::write(&rc_path, format!("1 ICON \"{ico_rc}\"\n")).expect("write app.rc");
    embed_resource::compile(&rc_path, embed_resource::NONE).manifest_optional().unwrap();
}
