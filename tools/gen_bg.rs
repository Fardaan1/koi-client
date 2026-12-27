// One-shot generator for the replaceable Koi Client background placeholder.
// Produces assets/background.png (1920x1080). Replace that file with any image
// you like, or drop background.png into %LOCALAPPDATA%\KoiClient to override it.
use image::{Rgb, RgbImage};

const W: u32 = 1920;
const H: u32 = 1080;

fn clamp(x: f32) -> f32 { x.clamp(0.0, 1.0) }
fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let t = clamp(t);
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}
fn hash2(x: i32, y: i32) -> f32 {
    let n = (x.wrapping_mul(374761393) ^ y.wrapping_mul(668265263)) as u32;
    let n = n ^ (n >> 13);
    let n = n.wrapping_mul(1274126177);
    ((n ^ (n >> 16)) as f32) / u32::MAX as f32
}

// Smooth 1D value noise
fn noise1(x: f32, seed: i32) -> f32 {
    let i = x.floor() as i32;
    let f = x - i as f32;
    let u = f * f * (3.0 - 2.0 * f);
    let a = hash2(i, seed);
    let b = hash2(i + 1, seed);
    a + (b - a) * u
}

// Blocky Minecraft-like ridge height in normalized y (0 = top), quantized to
// a 20px voxel grid so silhouettes feel like terrain rather than smooth curves.
fn ridge(x: f32, base: f32, amp: f32, freq: f32, seed: i32) -> f32 {
    let n = noise1(x * freq, seed) * 0.62
        + noise1(x * freq * 2.13 + 7.0, seed + 19) * 0.26
        + noise1(x * freq * 4.7 + 13.0, seed + 41) * 0.12;
    let raw = base - (n - 0.45) * amp;
    // Quantize to 18px voxel blocks
    let px = (raw * H as f32 / 18.0).floor() * 18.0;
    px / H as f32
}

fn koi(x: f32, y: f32, cx: f32, cy: f32, scale: f32, flip: f32) -> Option<[f32; 3]> {
    // Local coordinates along the fish body
    let dx = (x - cx) / scale;
    let dy = (y - cy) / (scale * 0.42) * flip;
    let body = (dx * dx) / 1.0 + (dy * dy) / 1.0;
    let tail = ((dx + 1.45).powi(2)) / 0.32 + (dy * dy) / 0.9;
    let head = (dx - 0.75).powi(2) / 0.22 + dy * dy / 0.8;
    if body <= 1.0 || tail <= 1.0 || head <= 1.0 {
        // Orange-and-white koi pattern with darker outline
        let stripe = (dx * 1.7 + dy * 0.9).sin() + 0.55 * noise1(dx * 3.0 + 5.0, 9);
        let white = stripe > 0.35;
        let edge = if body > 0.78 || tail > 0.75 { 0.55 } else { 1.0 };
        let col = if white { [0.96, 0.92, 0.85] } else { [1.0, 0.48, 0.14] };
        return Some([col[0] * edge, col[1] * edge, col[2] * edge]);
    }
    None
}

fn main() {
    let mut img = RgbImage::new(W, H);
    let sun_x = 0.66;
    let sun_y = 0.47;
    let horizon = 0.62;

    for py in 0..H {
        let y = py as f32 / H as f32;
        for px in 0..W {
            let x = px as f32 / W as f32;
            let sun_dist = ((x - sun_x) * 1.75).hypot(y - sun_y);

            // Sky: deep charcoal-indigo above, amber sunset at horizon
            let sky_t = clamp((y - 0.05) / (horizon - 0.05));
            let mut col = mix([0.045, 0.045, 0.085], [0.58, 0.22, 0.09], sky_t.powf(2.2));
            // Warm volumetric sun glow (smooth continuous falloff)
            let glow = (-sun_dist * 4.2).exp();
            let halo = (-sun_dist * 1.35).exp();
            col = mix(col, [1.0, 0.52, 0.18], clamp(glow * 0.85 + halo * 0.28));
            // Bright sun core with soft edge
            let disc = clamp((0.055 - sun_dist) / 0.016);
            col = mix(col, [1.0, 0.85, 0.55], disc * 0.85);
            // Subtle horizontal cloud/haze bands
            let haze = noise1(x * 4.0 + y * 2.0, 71) * 0.5 + noise1(x * 11.0 - y * 3.0, 13) * 0.5;
            let band = clamp((haze - 0.42) * 1.4) * clamp((y - 0.12) * 2.0) * (1.0 - sky_t * 0.4);
            col = mix(col, [0.95, 0.45, 0.18], band * 0.14);

            // Layered blocky mountain ridges
            let far = ridge(x, 0.52, 0.16, 2.2, 3);
            let mid = ridge(x, 0.57, 0.20, 3.1, 17);
            let near = ridge(x, 0.64, 0.14, 4.8, 29);
            if y > far && y < horizon {
                col = mix([0.19, 0.13, 0.16], [0.44, 0.24, 0.16], clamp(glow * 0.75));
            }
            if y > mid && y < horizon {
                col = mix([0.11, 0.10, 0.14], [0.30, 0.17, 0.13], clamp(glow * 0.65));
            }
            if y > near {
                // Dark foreground shore
                col = [0.055, 0.055, 0.08];
                // Thin orange rim on the top voxel row of the near ridge
                if y - near < 0.018 {
                    col = mix(col, [0.85, 0.42, 0.16], clamp(glow * 0.8 + 0.12));
                }
            }

            // Calm lake below horizon with shader-like reflections
            if y > horizon {
                let depth = clamp((y - horizon) / (1.0 - horizon));
                let ripple = noise1(x * 32.0 + y * 90.0, 53) * 0.5
                    + noise1(x * 8.0 - y * 45.0, 61) * 0.5;
                let reflect_x = sun_x + (ripple - 0.5) * 0.07 * (0.3 + depth);
                let shimmer = (-((x - reflect_x) * 3.6).abs() * (1.0 - depth * 0.35)).exp();
                let stripe = if ((py / 4) % 3) == 0 { 1.0 } else { 0.78 };
                col = mix([0.04, 0.045, 0.075], [0.13, 0.07, 0.075], (1.0 - depth) * 0.8);
                let water_glow = shimmer * (1.0 - depth * 0.55) * stripe;
                col = mix(col, [1.0, 0.48, 0.16], water_glow * 0.62);
                // Subtle water ripples
                col = mix(col, [0.20, 0.14, 0.15], clamp((ripple - 0.62) * 0.5) * 0.25);

                // Koi silhouettes gliding beneath the surface
                let k1 = koi(x, y, 0.36 + (y - horizon) * 0.18, 0.78, 0.045, 0.7);
                let k2 = koi(x, y, 0.72 - (y - horizon) * 0.22, 0.87, 0.032, -0.6);
                if let Some(c) = k1 { col = mix(col, c, 0.55); }
                if let Some(c) = k2 { col = mix(col, c, 0.42); }
            }

            // Blocky pine trees along the foreground shore
            for (tx, th, tw) in [(0.06, 0.15, 0.022), (0.13, 0.11, 0.018), (0.86, 0.17, 0.024), (0.93, 0.12, 0.020)] {
                let base_y = near + 0.015;
                let top_y = base_y - th;
                if y >= top_y && y <= base_y {
                    let t = (y - top_y) / th;
                    let half_w = tw * (0.18 + t * 0.82);
                    // Quantized stepped foliage tiers
                    let tier = ((t * 5.0).floor() / 5.0) * 0.82 + 0.18;
                    if (x - tx).abs() < half_w * tier {
                        let lit = ((x - tx) / half_w) > 0.25;
                        col = if lit { [0.14, 0.10, 0.10] } else { [0.035, 0.038, 0.055] };
                    }
                }
            }

            // Soft firefly motes
            for (fx, fy, r) in [(0.28, 0.44, 0.004), (0.54, 0.34, 0.003), (0.79, 0.41, 0.0035), (0.42, 0.52, 0.003)] {
                let d = ((x - fx) * 1.75).hypot(y - fy);
                if d < r * 4.0 {
                    col = mix(col, [1.0, 0.68, 0.30], (-d / r).exp() * 0.45);
                }
            }

            // Darken toward the bottom and gently vignette edges for UI readability
            let bottom_dim = 1.0 - 0.55 * clamp((y - 0.35) / 0.65).powf(1.4);
            let vx = ((x - 0.5) * 2.0).abs();
            let vy = ((y - 0.48) * 2.0).abs();
            let vignette = 1.0 - 0.32 * clamp((vx * vx + vy * vy) * 0.55);
            let dim = bottom_dim * vignette;
            for c in &mut col { *c *= dim; }

            img.put_pixel(px, py, Rgb([
                (clamp(col[0]) * 255.0) as u8,
                (clamp(col[1]) * 255.0) as u8,
                (clamp(col[2]) * 255.0) as u8,
            ]));
        }
    }
    let out = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/background.png");
    img.save(&out).expect("save background.png");
    println!("Wrote {}", out.display());
}
