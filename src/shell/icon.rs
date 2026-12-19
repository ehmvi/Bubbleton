//! The program icon, drawn in code (our own drawing, not the original's pixels).
//!
//! Design: an iridescent soap bubble with a deep neutral interior, thin-film Fresnel sheen along
//! the rim, crisp curved specular highlights, and a single harmonic audio wave suspended inside
//! with subtle chromatic dispersion. Every size is rendered analytically from the same geometry.

use std::f32::consts::{PI, TAU};

/// 32x32 RGBA, row-major.
pub fn rgba32() -> Vec<u8> {
    rgba(32)
}

/// Five-stop pearlescent thin-film palette (ice mint, cyan, iris, rose pearl, pale champagne).
const SPECTRUM: [(f32, [f32; 3]); 6] = [
    (0.00, [152.0 / 255.0, 1.0, 224.0 / 255.0]),
    (0.20, [118.0 / 255.0, 228.0 / 255.0, 1.0]),
    (0.42, [164.0 / 255.0, 174.0 / 255.0, 1.0]),
    (0.64, [246.0 / 255.0, 174.0 / 255.0, 232.0 / 255.0]),
    (0.83, [1.0, 228.0 / 255.0, 166.0 / 255.0]),
    (1.00, [152.0 / 255.0, 1.0, 224.0 / 255.0]),
];

const WAVE_SAMPLES: usize = 96;

#[inline]
fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn soap_spectrum(t: f32) -> [f32; 3] {
    let u = t.rem_euclid(1.0);
    for w in SPECTRUM.windows(2) {
        let (t0, c0) = w[0];
        let (t1, c1) = w[1];
        if u >= t0 && u <= t1 {
            let f = (u - t0) / (t1 - t0);
            let s = f * f * (3.0 - 2.0 * f);
            return [
                c0[0] + (c1[0] - c0[0]) * s,
                c0[1] + (c1[1] - c0[1]) * s,
                c0[2] + (c1[2] - c0[2]) * s,
            ];
        }
    }
    [1.0, 1.0, 1.0]
}

/// Precomputed polyline of the damped harmonic sine wave in normalized bubble coordinates.
fn wave_points() -> [[f32; 2]; WAVE_SAMPLES + 1] {
    let mut pts = [[0.0f32; 2]; WAVE_SAMPLES + 1];
    for (i, p) in pts.iter_mut().enumerate() {
        let u = (i as f32 / WAVE_SAMPLES as f32) * 2.0 - 1.0;
        let env = (0.5 * (1.0 + (PI * u).cos())).powf(1.3);
        let x = u * 0.66;
        let y = -(u * PI * 2.5).sin() * env * 0.30;
        *p = [x, y];
    }
    pts
}

/// Shortest Euclidean distance from `(px, py)` to the precomputed wave polyline.
#[inline]
fn wave_distance(px: f32, py: f32, pts: &[[f32; 2]; WAVE_SAMPLES + 1]) -> f32 {
    let mut best_sq = f32::MAX;
    for seg in pts.windows(2) {
        let [ax, ay] = seg[0];
        let [bx, by] = seg[1];
        let abx = bx - ax;
        let aby = by - ay;
        let denom = abx * abx + aby * aby;
        let t = if denom > 0.0 {
            (((px - ax) * abx + (py - ay) * aby) / denom).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let cx = ax + abx * t;
        let cy = ay + aby * t;
        let d2 = (px - cx) * (px - cx) + (py - cy) * (py - cy);
        if d2 < best_sq {
            best_sq = d2;
        }
    }
    best_sq.sqrt()
}

/// Shortest distance from `(dx, dy)` to a circular arc of radius `arc_r` spanning `[a0, a1]`.
#[inline]
fn arc_distance(dx: f32, dy: f32, arc_r: f32, a0: f32, a1: f32) -> f32 {
    let mut a = dy.atan2(dx);
    // Bring `a` close to the midpoint of `[a0, a1]`.
    let mid = 0.5 * (a0 + a1);
    while a - mid > PI {
        a -= TAU;
    }
    while a - mid < -PI {
        a += TAU;
    }
    if a >= a0 && a <= a1 {
        (dx.hypot(dy) - arc_r).abs()
    } else {
        let (ax, ay) = (a0.cos() * arc_r, a0.sin() * arc_r);
        let (bx, by) = (a1.cos() * arc_r, a1.sin() * arc_r);
        (dx - ax).hypot(dy - ay).min((dx - bx).hypot(dy - by))
    }
}

/// Alpha-composite `src` (straight RGBA in `[0, 1]`) over `dst` (straight RGBA in `[0, 1]`).
#[inline]
fn over(dst: [f32; 4], src: [f32; 4]) -> [f32; 4] {
    let sa = src[3].clamp(0.0, 1.0);
    if sa <= 0.0 {
        return dst;
    }
    let da = dst[3].clamp(0.0, 1.0);
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 1e-6 {
        return [0.0; 4];
    }
    let inv = 1.0 / out_a;
    [
        (src[0] * sa + dst[0] * da * (1.0 - sa)) * inv,
        (src[1] * sa + dst[1] * da * (1.0 - sa)) * inv,
        (src[2] * sa + dst[2] * da * (1.0 - sa)) * inv,
        out_a,
    ]
}

/// Evaluates the soap-bubble icon at normalized bubble coordinates `(dx, dy)` (bubble radius = 1).
/// `px_step` is one output pixel in normalized bubble coordinates, used for resolution-aware
/// antialiasing and small-size stroke preservation.
fn sample_bubble(dx: f32, dy: f32, px_step: f32, pts: &[[f32; 2]; WAVE_SAMPLES + 1]) -> [f32; 4] {
    let r2 = dx * dx + dy * dy;
    let r = r2.sqrt();
    let edge_aa = 1.0 - smoothstep(1.0 - 1.5 * px_step, 1.0 + 0.75 * px_step, r);
    if edge_aa <= 0.001 {
        return [0.0; 4];
    }

    let z = (1.0 - r2.min(1.0)).max(0.0).sqrt();
    let angle = dy.atan2(dx);
    let fresnel = (1.0 - z).powf(2.15);

    let spec_pos = angle / TAU + 0.22 * z + 0.08 * (angle * 2.0 + 0.9).sin() * r + 0.08;
    let iri = soap_spectrum(spec_pos);

    // Deep neutral obsidian interior so the mark reads crisply on both dark and light surfaces.
    let mut red = 0.045f32;
    let mut grn = 0.047f32;
    let mut blu = 0.055f32;

    let key = 0.55 + 0.45 * (angle + 2.35).cos();
    let bounce = 0.50 + 0.50 * (angle - 0.78).cos();
    let rim_intensity = fresnel * (0.58 + 0.62 * key.max(bounce * 0.9));

    red += iri[0] * rim_intensity * 1.22;
    grn += iri[1] * rim_intensity * 1.22;
    blu += iri[2] * rim_intensity * 1.22;

    // Lower-right internal soap-film sheen.
    let bx = dx - 0.24;
    let by = dy - 0.26;
    let inner_sheen = (-(bx * bx + by * by) * 5.2).exp() * smoothstep(0.32, 0.94, r) * 0.34;
    let bcol = soap_spectrum(spec_pos + 0.22);
    red += bcol[0] * inner_sheen;
    grn += bcol[1] * inner_sheen;
    blu += bcol[2] * inner_sheen;

    // Upper-left pastel film bloom.
    let ux = dx + 0.30;
    let uy = dy + 0.30;
    let upper_bloom = (-(ux * ux + uy * uy) * 6.0).exp() * smoothstep(0.35, 0.96, r) * 0.28;
    let ucol = soap_spectrum(spec_pos - 0.15);
    red += ucol[0] * upper_bloom;
    grn += ucol[1] * upper_bloom;
    blu += ucol[2] * upper_bloom;

    // Crisp outer rim edge.
    let outer_rim = smoothstep(0.935 - 0.6 * px_step, 0.988, r) * (1.0 - smoothstep(0.988, 1.005, r));
    let rim_edge = outer_rim * (0.62 + 0.38 * key.max(bounce));
    red += (0.45 + 0.55 * iri[0]) * rim_edge;
    grn += (0.45 + 0.55 * iri[1]) * rim_edge;
    blu += (0.45 + 0.55 * iri[2]) * rim_edge;

    let tone = |c: f32| (1.0 - (-c * 1.25).exp()).clamp(0.0, 1.0);
    let bubble_alpha = (0.92 + 0.08 * r).clamp(0.0, 1.0) * edge_aa;
    let mut col = [tone(red), tone(grn), tone(blu), bubble_alpha];

    // Specular highlights (clipped inside the bubble).
    let aa = 0.85 * px_step;
    let spec_hw = 0.0235f32.max(0.70 * px_step);
    let d_arc1 = arc_distance(dx, dy, 0.805, -0.85 * PI, -0.60 * PI);
    let a_arc1 = (1.0 - smoothstep(spec_hw - aa, spec_hw + aa, d_arc1)) * 0.92 * edge_aa;
    col = over(col, [1.0, 1.0, 1.0, a_arc1]);

    let dot_a = -0.51 * PI;
    let dot_r = 0.0245f32.max(0.75 * px_step);
    let d_dot = (dx - dot_a.cos() * 0.805).hypot(dy - dot_a.sin() * 0.805);
    let a_dot = (1.0 - smoothstep(dot_r - aa, dot_r + aa, d_dot)) * 0.86 * edge_aa;
    col = over(col, [1.0, 1.0, 1.0, a_dot]);

    let d_arc2 = arc_distance(dx, dy, 0.84, 0.14 * PI, 0.34 * PI);
    let hw2 = 0.0115f32.max(0.45 * px_step);
    let a_arc2 = (1.0 - smoothstep(hw2 - aa, hw2 + aa, d_arc2)) * 0.28 * edge_aa;
    col = over(col, [1.0, 1.0, 1.0, a_arc2]);

    // Suspended harmonic audio wave with subtle cyan/rose chromatic dispersion.
    if dx.abs() <= 0.80 && dy.abs() <= 0.44 {
        let wave_hw = 0.0245f32.max(1.05 * px_step);
        let disp_x = 0.0125f32.max(0.65 * px_step);
        let disp_y = 0.0055f32.max(0.30 * px_step);
        let halo_w = wave_hw * 1.45;
        let halo_blur = 0.042f32.max(1.5 * px_step);

        let d_cyan = wave_distance(dx + disp_x, dy + disp_y, pts);
        let a_cyan = (-((d_cyan - halo_w * 0.45).max(0.0) / halo_blur).powi(2)).exp() * 0.42 * edge_aa;
        col = over(col, [120.0 / 255.0, 245.0 / 255.0, 225.0 / 255.0, a_cyan]);

        let d_rose = wave_distance(dx - disp_x, dy - disp_y, pts);
        let a_rose = (-((d_rose - halo_w * 0.45).max(0.0) / halo_blur).powi(2)).exp() * 0.38 * edge_aa;
        col = over(col, [246.0 / 255.0, 168.0 / 255.0, 232.0 / 255.0, a_rose]);

        let d_main = wave_distance(dx, dy, pts);
        let a_main = (1.0 - smoothstep(wave_hw - aa, wave_hw + aa, d_main)) * edge_aa;
        if a_main > 0.001 {
            // Subtle pearlescent tint at the tails, pure white through the center.
            let t = ((dx / 0.66) * 0.5 + 0.5).clamp(0.0, 1.0);
            let tail = (1.0 - smoothstep(0.0, 0.30, t)) + smoothstep(0.70, 1.0, t);
            let tint = if t < 0.5 {
                [155.0 / 255.0, 1.0, 225.0 / 255.0]
            } else {
                [1.0, 228.0 / 255.0, 166.0 / 255.0]
            };
            let w_r = 1.0 + (tint[0] - 1.0) * tail * 0.85;
            let w_g = 1.0 + (tint[1] - 1.0) * tail * 0.85;
            let w_b = 1.0 + (tint[2] - 1.0) * tail * 0.85;
            col = over(col, [w_r, w_g, w_b, a_main]);
        }
    }

    col
}

/// The standalone soap-bubble icon at `size` x `size` pixels, RGBA, row-major, with antialiased
/// edges (straight, not premultiplied, alpha).
pub fn rgba(size: u32) -> Vec<u8> {
    render(size, 0.465, false)
}

/// Renders either the standalone bubble (`tile == false`) or the bubble framed inside a dark
/// rounded squircle app tile (`tile == true`, for macOS `.icns` bundles).
fn render(size: u32, bubble_radius: f32, tile: bool) -> Vec<u8> {
    let n = size as usize;
    let mut out = vec![0u8; n * n * 4];
    if size == 0 {
        return out;
    }
    let ss: u32 = if size <= 64 { 4 } else { 2 };
    let pts = wave_points();
    let step = 1.0 / (size * ss) as f32;
    let px_step = 1.0 / (size as f32 * bubble_radius);

    for py in 0..size {
        for px in 0..size {
            let (mut pr, mut pg, mut pb, mut pa) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
            for sy in 0..ss {
                for sx in 0..ss {
                    let x = ((px * ss + sx) as f32 + 0.5) * step;
                    let y = ((py * ss + sy) as f32 + 0.5) * step;

                    let mut c = if tile {
                        sample_tile(x, y, 1.0 / size as f32)
                    } else {
                        [0.0; 4]
                    };

                    let dx = (x - 0.5) / bubble_radius;
                    let dy = (y - 0.5) / bubble_radius;
                    let b = sample_bubble(dx, dy, px_step, &pts);
                    c = over(c, b);

                    pr += c[0] * c[3];
                    pg += c[1] * c[3];
                    pb += c[2] * c[3];
                    pa += c[3];
                }
            }
            let inv_n = 1.0 / (ss * ss) as f32;
            let alpha = (pa * inv_n).clamp(0.0, 1.0);
            let i = (py as usize * n + px as usize) * 4;
            if alpha > 1e-6 {
                let inv_a = 1.0 / pa;
                out[i] = ((pr * inv_a).clamp(0.0, 1.0) * 255.0).round() as u8;
                out[i + 1] = ((pg * inv_a).clamp(0.0, 1.0) * 255.0).round() as u8;
                out[i + 2] = ((pb * inv_a).clamp(0.0, 1.0) * 255.0).round() as u8;
                out[i + 3] = (alpha * 255.0).round() as u8;
            }
        }
    }
    out
}

/// Signed distance to a rounded square centered at `(0.5, 0.5)` with half-size `h` and radius `r`.
#[inline]
fn sd_round_box(x: f32, y: f32, h: f32, r: f32) -> f32 {
    let qx = (x - 0.5).abs() - (h - r);
    let qy = (y - 0.5).abs() - (h - r);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

/// Dark neutral squircle tile matching macOS icon proportions (10% outer margin, subtle top rim).
fn sample_tile(x: f32, y: f32, px: f32) -> [f32; 4] {
    let half = 0.402;
    let rad = half * 2.0 * 0.2237;

    // Soft drop shadow underneath the tile (continuous across the bottom edge).
    let sd_sh = sd_round_box(x, y - 0.014, half, rad);
    let mut dst = if sd_sh < 0.08 {
        let d = sd_sh.max(0.0);
        let s = (-(d / 0.028).powi(2)).exp() * 0.34;
        [0.0, 0.0, 0.0, s]
    } else {
        [0.0; 4]
    };

    let sd = sd_round_box(x, y, half, rad);
    let aa = 0.75 * px;
    let fill_a = 1.0 - smoothstep(-aa, aa, sd);
    if fill_a > 0.001 {
        let t = ((y - (0.5 - half)) / (2.0 * half)).clamp(0.0, 1.0);
        let mut r = 0.098 + (0.043 - 0.098) * t;
        let mut g = 0.100 + (0.044 - 0.100) * t;
        let mut b = 0.114 + (0.052 - 0.114) * t;

        // Subtle inner rim highlight (stronger along the top edge).
        let rim = smoothstep(-0.009 - px, -0.002, sd) * (1.0 - smoothstep(-0.001, aa, sd));
        let top_bias = (1.0 - t).powf(1.5) * 0.11 + 0.035;
        r = (r + rim * top_bias).min(1.0);
        g = (g + rim * top_bias).min(1.0);
        b = (b + rim * top_bias).min(1.0);

        dst = over(dst, [r, g, b, fill_a]);
    }
    dst
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(rgba32().len(), 32 * 32 * 4);
        assert_eq!(rgba(256).len(), 256 * 256 * 4);
        assert_eq!(rgba(16).len(), 16 * 16 * 4);
    }

    #[test]
    fn not_transparent_and_has_bubble_structure() {
        let px = rgba32();
        let opaque = px.chunks(4).filter(|p| p[3] >= 220).count();
        assert!(opaque > 32 * 32 / 2, "only {opaque} opaque pixels");
        // Corners outside the circle are transparent.
        assert_eq!(px[3], 0);
        // Center holds the bright white audio wave.
        let center_bright = px.chunks(4).enumerate().any(|(idx, p)| {
            let (x, y) = (idx % 32, idx / 32);
            x > 10 && x < 22 && y > 10 && y < 22 && p[0] > 200 && p[1] > 200 && p[2] > 200
        });
        assert!(center_bright, "missing bright waveform in bubble center");
        // Rim carries iridescent colour (channel spread).
        let has_iridescence = px.chunks(4).any(|p| {
            let hi = p[0].max(p[1]).max(p[2]);
            let lo = p[0].min(p[1]).min(p[2]);
            p[3] > 200 && hi - lo > 45
        });
        assert!(has_iridescence, "missing iridescent rim tint");
    }

    /// Writes `packaging/bubbleton.png` (256x256) and `packaging/Bubbleton.icns` (macOS squircle).
    /// Run with `--ignored` after changing the design.
    #[test]
    #[ignore]
    fn write_packaging_png() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/packaging");
        let png_path = format!("{dir}/bubbleton.png");
        image::save_buffer(&png_path, &rgba(256), 256, 256, image::ExtendedColorType::Rgba8)
            .expect("write packaging/bubbleton.png");

        // Assemble multi-resolution macOS .icns with PNG payloads.
        let entries: &[(&[u8; 4], u32)] = &[
            (b"icp4", 16),
            (b"icp5", 32),
            (b"ic11", 32),
            (b"ic12", 64),
            (b"ic07", 128),
            (b"ic13", 256),
            (b"ic08", 256),
            (b"ic14", 512),
            (b"ic09", 512),
            (b"ic10", 1024),
        ];
        let mut cache: std::collections::HashMap<u32, Vec<u8>> = std::collections::HashMap::new();
        let mut chunks = Vec::new();
        for &(tag, sz) in entries {
            let png = cache.entry(sz).or_insert_with(|| {
                let raw = render(sz, 0.332, true);
                let mut buf = std::io::Cursor::new(Vec::new());
                image::write_buffer_with_format(
                    &mut buf,
                    &raw,
                    sz,
                    sz,
                    image::ExtendedColorType::Rgba8,
                    image::ImageFormat::Png,
                )
                .expect("encode icns png");
                buf.into_inner()
            });
            chunks.extend_from_slice(tag);
            chunks.extend_from_slice(&((png.len() + 8) as u32).to_be_bytes());
            chunks.extend_from_slice(png);
        }
        let mut icns = Vec::with_capacity(chunks.len() + 8);
        icns.extend_from_slice(b"icns");
        icns.extend_from_slice(&((chunks.len() + 8) as u32).to_be_bytes());
        icns.extend_from_slice(&chunks);
        std::fs::write(format!("{dir}/Bubbleton.icns"), &icns).expect("write Bubbleton.icns");
    }
}
