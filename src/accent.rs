use eframe::egui::Color32;
use std::path::Path;

pub const DEFAULT_ACCENT: [u8; 3] = [37, 99, 235];

pub fn extract_accent_from_image_file(path: &Path) -> Option<[u8; 3]> {
    let img = image::open(path).ok()?;
    let small = img.resize_exact(56, 56, image::imageops::FilterType::Triangle);
    let rgba = small.to_rgba8();
    extract_accent_from_rgba(rgba.as_raw(), rgba.width(), rgba.height())
}

pub fn extract_accent_from_rgba(rgba: &[u8], width: u32, height: u32) -> Option<[u8; 3]> {
    if width == 0 || height == 0 || rgba.len() < (width * height * 4) as usize {
        return None;
    }

    let step_x = (width / 32).max(1);
    let step_y = (height / 32).max(1);

    // 12 hue buckets (30 deg each) + fallback weighted average of vibrant pixels
    let mut bucket_w = [0.0_f32; 12];
    let mut bucket_r = [0.0_f32; 12];
    let mut bucket_g = [0.0_f32; 12];
    let mut bucket_b = [0.0_f32; 12];

    let mut fallback_w = 0.0_f32;
    let mut fallback_r = 0.0_f32;
    let mut fallback_g = 0.0_f32;
    let mut fallback_b = 0.0_f32;

    for y in (0..height).step_by(step_y as usize) {
        for x in (0..width).step_by(step_x as usize) {
            let idx = ((y * width + x) * 4) as usize;
            let a = rgba[idx + 3];
            if a < 128 {
                continue;
            }
            let r = f32::from(rgba[idx]) / 255.0;
            let g = f32::from(rgba[idx + 1]) / 255.0;
            let b = f32::from(rgba[idx + 2]) / 255.0;

            let (h, s, l) = rgb_to_hsl(r, g, b);
            let lum_score = (1.0 - ((l - 0.52).abs() * 1.9)).max(0.05);

            fallback_r += r * lum_score;
            fallback_g += g * lum_score;
            fallback_b += b * lum_score;
            fallback_w += lum_score;

            if s < 0.16 || l < 0.10 || l > 0.90 {
                continue;
            }

            let weight = s.powf(1.4) * lum_score;
            let bin = ((h * 12.0).floor() as usize).min(11);
            bucket_w[bin] += weight;
            bucket_r[bin] += r * weight;
            bucket_g[bin] += g * weight;
            bucket_b[bin] += b * weight;
        }
    }

    if let Some((best_bin, &best_w)) = bucket_w
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| a.total_cmp(b))
    {
        if best_w > 0.05 {
            let r = ((bucket_r[best_bin] / best_w) * 255.0).round().clamp(0.0, 255.0) as u8;
            let g = ((bucket_g[best_bin] / best_w) * 255.0).round().clamp(0.0, 255.0) as u8;
            let b = ((bucket_b[best_bin] / best_w) * 255.0).round().clamp(0.0, 255.0) as u8;
            return Some([r, g, b]);
        }
    }

    if fallback_w > 0.01 {
        let r = ((fallback_r / fallback_w) * 255.0).round().clamp(0.0, 255.0) as u8;
        let g = ((fallback_g / fallback_w) * 255.0).round().clamp(0.0, 255.0) as u8;
        let b = ((fallback_b / fallback_w) * 255.0).round().clamp(0.0, 255.0) as u8;
        return Some([r, g, b]);
    }

    None
}

pub fn extract_accent_from_color32(pixels: &[Color32], width: u32, height: u32) -> Option<[u8; 3]> {
    if width == 0 || height == 0 || pixels.len() < (width * height) as usize {
        return None;
    }

    let step_x = (width / 32).max(1);
    let step_y = (height / 32).max(1);

    let mut bucket_w = [0.0_f32; 12];
    let mut bucket_r = [0.0_f32; 12];
    let mut bucket_g = [0.0_f32; 12];
    let mut bucket_b = [0.0_f32; 12];

    let mut fallback_w = 0.0_f32;
    let mut fallback_r = 0.0_f32;
    let mut fallback_g = 0.0_f32;
    let mut fallback_b = 0.0_f32;

    for y in (0..height).step_by(step_y as usize) {
        for x in (0..width).step_by(step_x as usize) {
            let c = pixels[(y * width + x) as usize];
            let r = f32::from(c.r()) / 255.0;
            let g = f32::from(c.g()) / 255.0;
            let b = f32::from(c.b()) / 255.0;

            let (h, s, l) = rgb_to_hsl(r, g, b);
            let lum_score = (1.0 - ((l - 0.52).abs() * 1.9)).max(0.05);

            fallback_r += r * lum_score;
            fallback_g += g * lum_score;
            fallback_b += b * lum_score;
            fallback_w += lum_score;

            if s < 0.16 || l < 0.10 || l > 0.90 {
                continue;
            }

            let weight = s.powf(1.4) * lum_score;
            let bin = ((h * 12.0).floor() as usize).min(11);
            bucket_w[bin] += weight;
            bucket_r[bin] += r * weight;
            bucket_g[bin] += g * weight;
            bucket_b[bin] += b * weight;
        }
    }

    if let Some((best_bin, &best_w)) = bucket_w
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| a.total_cmp(b))
    {
        if best_w > 0.05 {
            let r = ((bucket_r[best_bin] / best_w) * 255.0).round().clamp(0.0, 255.0) as u8;
            let g = ((bucket_g[best_bin] / best_w) * 255.0).round().clamp(0.0, 255.0) as u8;
            let b = ((bucket_b[best_bin] / best_w) * 255.0).round().clamp(0.0, 255.0) as u8;
            return Some([r, g, b]);
        }
    }

    if fallback_w > 0.01 {
        let r = ((fallback_r / fallback_w) * 255.0).round().clamp(0.0, 255.0) as u8;
        let g = ((fallback_g / fallback_w) * 255.0).round().clamp(0.0, 255.0) as u8;
        let b = ((fallback_b / fallback_w) * 255.0).round().clamp(0.0, 255.0) as u8;
        return Some([r, g, b]);
    }

    None
}

pub fn smooth_lerp_rgb(cur: [u8; 3], target: [u8; 3], t: f32) -> [u8; 3] {
    let k = t.clamp(0.0, 1.0);
    [
        (f32::from(cur[0]) + (f32::from(target[0]) - f32::from(cur[0])) * k).round() as u8,
        (f32::from(cur[1]) + (f32::from(target[1]) - f32::from(cur[1])) * k).round() as u8,
        (f32::from(cur[2]) + (f32::from(target[2]) - f32::from(cur[2])) * k).round() as u8,
    ]
}

pub fn adapt_accent_for_theme(rgb: [u8; 3], dark_mode: bool) -> Color32 {
    let (h, s, l) = rgb_to_hsl(
        f32::from(rgb[0]) / 255.0,
        f32::from(rgb[1]) / 255.0,
        f32::from(rgb[2]) / 255.0,
    );
    let sat = if s < 0.08 { s } else { s.clamp(0.45, 0.88) };
    let lum = if dark_mode {
        l.clamp(0.48, 0.64)
    } else {
        l.clamp(0.38, 0.52)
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
