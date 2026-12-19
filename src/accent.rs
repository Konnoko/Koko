use eframe::egui::Color32;
use std::path::Path;

pub const DEFAULT_ACCENT: [u8; 3] = [37, 99, 235];

const HUE_BINS: usize = 24;

pub fn extract_accent_from_image_file(path: &Path) -> Option<[u8; 3]> {
    let bytes = std::fs::read(path).ok()?;
    let img = image::load_from_memory(&bytes).ok()?;
    let small = img.resize_exact(64, 64, image::imageops::FilterType::Triangle);
    let rgba = small.to_rgba8();
    let w = rgba.width();
    let h = rgba.height();
    let raw = rgba.as_raw();
    if w == 0 || h == 0 || raw.len() < (w * h * 4) as usize {
        return None;
    }
    extract_accent_grid(w, h, |x, y| {
        let idx = ((y * w + x) * 4) as usize;
        if raw[idx + 3] < 128 {
            None
        } else {
            Some([
                f32::from(raw[idx]) / 255.0,
                f32::from(raw[idx + 1]) / 255.0,
                f32::from(raw[idx + 2]) / 255.0,
            ])
        }
    })
}

pub fn extract_accent_from_color32(pixels: &[Color32], width: u32, height: u32) -> Option<[u8; 3]> {
    if width == 0 || height == 0 || pixels.len() < (width * height) as usize {
        return None;
    }
    extract_accent_grid(width, height, |x, y| {
        let c = pixels[(y * width + x) as usize];
        Some([
            f32::from(c.r()) / 255.0,
            f32::from(c.g()) / 255.0,
            f32::from(c.b()) / 255.0,
        ])
    })
}

fn extract_accent_grid<F>(width: u32, height: u32, sample: F) -> Option<[u8; 3]>
where
    F: Fn(u32, u32) -> Option<[f32; 3]>,
{
    let x0 = (width / 25).min(width.saturating_sub(1));
    let y0 = (height / 25).min(height.saturating_sub(1));
    let x1 = (width - x0).max(x0 + 1);
    let y1 = (height - y0).max(y0 + 1);

    let span_x = x1 - x0;
    let span_y = y1 - y0;
    let step_x = (span_x / 48).max(1);
    let step_y = (span_y / 48).max(1);

    let mut bucket_w = [0.0_f32; HUE_BINS];
    let mut bucket_r = [0.0_f32; HUE_BINS];
    let mut bucket_g = [0.0_f32; HUE_BINS];
    let mut bucket_b = [0.0_f32; HUE_BINS];

    let mut fallback_w = 0.0_f32;
    let mut fallback_r = 0.0_f32;
    let mut fallback_g = 0.0_f32;
    let mut fallback_b = 0.0_f32;

    let mut y = y0;
    while y < y1 {
        let mut x = x0;
        while x < x1 {
            if let Some([r, g, b]) = sample(x, y) {
                let max = r.max(g).max(b);
                let min = r.min(g).min(b);
                let chroma = max - min;
                let (h, s_hsl, l) = rgb_to_hsl(r, g, b);

                let fb_tone = (1.0 - (l - 0.50).abs() * 1.4).max(0.08);
                fallback_r += r * fb_tone;
                fallback_g += g * fb_tone;
                fallback_b += b * fb_tone;
                fallback_w += fb_tone;

                if chroma >= 0.025 && s_hsl >= 0.16 && max >= 0.06 && l <= 0.93 {
                    let tone = if l < 0.10 {
                        0.60 + 0.40 * (l / 0.10)
                    } else if l > 0.85 {
                        0.60 + 0.40 * ((0.94 - l) / 0.09)
                    } else {
                        1.0
                    }
                    .clamp(0.40, 1.0);

                    let weight = s_hsl * s_hsl * tone;
                    let bin = ((h * HUE_BINS as f32).floor() as usize).min(HUE_BINS - 1);
                    bucket_w[bin] += weight;
                    bucket_r[bin] += r * weight;
                    bucket_g[bin] += g * weight;
                    bucket_b[bin] += b * weight;
                }
            }
            x += step_x;
        }
        y += step_y;
    }

    let mut best_bin = 0usize;
    let mut best_score = -1.0_f32;
    for i in 0..HUE_BINS {
        let prev = (i + HUE_BINS - 1) % HUE_BINS;
        let next = (i + 1) % HUE_BINS;
        let score = 0.65 * bucket_w[prev] + bucket_w[i] + 0.65 * bucket_w[next];
        if score > best_score {
            best_score = score;
            best_bin = i;
        }
    }

    let prev = (best_bin + HUE_BINS - 1) % HUE_BINS;
    let next = (best_bin + 1) % HUE_BINS;
    let cluster_w = 0.65 * bucket_w[prev] + bucket_w[best_bin] + 0.65 * bucket_w[next];
    if cluster_w > 0.02 {
        let r = ((0.65 * bucket_r[prev] + bucket_r[best_bin] + 0.65 * bucket_r[next]) / cluster_w
            * 255.0)
            .round()
            .clamp(0.0, 255.0) as u8;
        let g = ((0.65 * bucket_g[prev] + bucket_g[best_bin] + 0.65 * bucket_g[next]) / cluster_w
            * 255.0)
            .round()
            .clamp(0.0, 255.0) as u8;
        let b = ((0.65 * bucket_b[prev] + bucket_b[best_bin] + 0.65 * bucket_b[next]) / cluster_w
            * 255.0)
            .round()
            .clamp(0.0, 255.0) as u8;
        Some([r, g, b])
    } else if fallback_w > 0.01 {
        let r = ((fallback_r / fallback_w) * 255.0).round().clamp(0.0, 255.0) as u8;
        let g = ((fallback_g / fallback_w) * 255.0).round().clamp(0.0, 255.0) as u8;
        let b = ((fallback_b / fallback_w) * 255.0).round().clamp(0.0, 255.0) as u8;
        Some([r, g, b])
    } else {
        None
    }
}

pub fn smooth_lerp_rgb(cur: [u8; 3], target: [u8; 3], t: f32) -> [u8; 3] {
    let k = t.clamp(0.0, 1.0);
    let step = |c: u8, tg: u8| -> u8 {
        if c == tg || k <= 0.0 {
            return c;
        }
        let diff = f32::from(tg) - f32::from(c);
        let delta = diff * k;
        let next = if delta.abs() < 1.0 {
            f32::from(c) + diff.signum()
        } else {
            f32::from(c) + delta
        };
        next.round().clamp(0.0, 255.0) as u8
    };
    [
        step(cur[0], target[0]),
        step(cur[1], target[1]),
        step(cur[2], target[2]),
    ]
}

pub fn adapt_accent_for_theme(rgb: [u8; 3], dark_mode: bool) -> Color32 {
    let (h, s, l) = rgb_to_hsl(
        f32::from(rgb[0]) / 255.0,
        f32::from(rgb[1]) / 255.0,
        f32::from(rgb[2]) / 255.0,
    );
    let sat = if s < 0.08 { s } else { s.clamp(0.36, 0.86) };
    let lum = if dark_mode {
        l.clamp(0.50, 0.66)
    } else {
        l.clamp(0.36, 0.50)
    };
    let (r, g, b) = hsl_to_rgb(h, sat, lum);
    Color32::from_rgb(
        (r * 255.0).round() as u8,
        (g * 255.0).round() as u8,
        (b * 255.0).round() as u8,
    )
}

pub fn accent_contrast_ink(accent: Color32) -> Color32 {
    let lum = 0.2126 * f32::from(accent.r())
        + 0.7152 * f32::from(accent.g())
        + 0.0722 * f32::from(accent.b());
    if lum > 168.0 {
        Color32::from_rgb(17, 24, 39)
    } else {
        Color32::WHITE
    }
}

fn rgb_to_hsl(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) * 0.5;
    let d = max - min;
    if d < 1e-5 {
        return (0.0, 0.0, l);
    }
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let mut h = if (max - r).abs() < 1e-5 {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if (max - g).abs() < 1e-5 {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    h /= 6.0;
    (h.clamp(0.0, 1.0), s.clamp(0.0, 1.0), l.clamp(0.0, 1.0))
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> (f32, f32, f32) {
    if s < 1e-5 {
        return (l, l, l);
    }
    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;
    let hue2rgb = |mut t: f32| -> f32 {
        if t < 0.0 {
            t += 1.0;
        }
        if t > 1.0 {
            t -= 1.0;
        }
        if t < 1.0 / 6.0 {
            return p + (q - p) * 6.0 * t;
        }
        if t < 0.5 {
            return q;
        }
        if t < 2.0 / 3.0 {
            return p + (q - p) * (2.0 / 3.0 - t) * 6.0;
        }
        p
    };
    (
        hue2rgb(h + 1.0 / 3.0).clamp(0.0, 1.0),
        hue2rgb(h).clamp(0.0, 1.0),
        hue2rgb(h - 1.0 / 3.0).clamp(0.0, 1.0),
    )
}
