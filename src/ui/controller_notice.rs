use eframe::egui::ColorImage;

pub const HUB_GAMEPAD_PNG: &[u8] = include_bytes!("../../assets/hub_icons/hub_gamepad.png");

#[inline]
fn srgb_u8_to_linear(v: u8) -> f32 {
    let s = f32::from(v) / 255.0;
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn linear_to_srgb_01(v: f32) -> f32 {
    let c = v.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

#[inline]
fn lanczos3(x: f32) -> f32 {
    let ax = x.abs();
    if ax < 1e-6 {
        1.0
    } else if ax >= 3.0 {
        0.0
    } else {
        let px = std::f32::consts::PI * x;
        (3.0 * px.sin() * (px / 3.0).sin()) / (px * px)
    }
}

/// Decodes an embedded RGBA PNG and resamples it in premultiplied linear-light space using
/// Lanczos3 directly to the exact physical pixel size (`1:1`), eliminating OpenGL minification aliasing.
pub fn load_embedded_png_icon_for_px(bytes: &[u8], target_px: u32) -> ColorImage {
    let img = image::load_from_memory(bytes).expect("valid embedded hub icon PNG");
    let src = img.to_rgba8();
    let sw = src.width() as usize;
    let sh = src.height() as usize;
    let dst_sz = target_px.clamp(12, 128) as usize;
    if sw == dst_sz && sh == dst_sz {
        return ColorImage::from_rgba_unmultiplied([sw, sh], src.as_raw());
    }

    let raw = src.as_raw();
    let mut lin = vec![[0.0_f32; 4]; sw * sh];
    for (i, px) in raw.chunks_exact(4).enumerate() {
        let a = f32::from(px[3]) / 255.0;
        if a > 0.0 {
            lin[i] = [
                srgb_u8_to_linear(px[0]) * a,
                srgb_u8_to_linear(px[1]) * a,
                srgb_u8_to_linear(px[2]) * a,
                a,
            ];
        }
    }

    let scale_x = sw as f32 / dst_sz as f32;
    let scale_y = sh as f32 / dst_sz as f32;
    let sup_x = 3.0 * scale_x.max(1.0);
    let sup_y = 3.0 * scale_y.max(1.0);
    let inv_kx = 1.0 / scale_x.max(1.0);
    let inv_ky = 1.0 / scale_y.max(1.0);

    let mut tmp = vec![[0.0_f32; 4]; dst_sz * sh];
    for y in 0..sh {
        let row = y * sw;
        let out_row = y * dst_sz;
        for dx in 0..dst_sz {
            let cx = (dx as f32 + 0.5) * scale_x - 0.5;
            let x0 = (cx - sup_x).floor().max(0.0) as usize;
            let x1 = ((cx + sup_x).ceil() as isize).min(sw as isize - 1).max(0) as usize;
            let mut acc = [0.0_f32; 4];
            let mut wsum = 0.0_f32;
            for sx in x0..=x1 {
                let w = lanczos3((sx as f32 - cx) * inv_kx);
                if w != 0.0 {
                    let p = lin[row + sx];
                    acc[0] += p[0] * w;
                    acc[1] += p[1] * w;
                    acc[2] += p[2] * w;
                    acc[3] += p[3] * w;
                    wsum += w;
                }
            }
            if wsum > 1e-6 {
                let inv = 1.0 / wsum;
                tmp[out_row + dx] = [acc[0] * inv, acc[1] * inv, acc[2] * inv, acc[3] * inv];
            }
        }
    }

    let mut pixels = Vec::with_capacity(dst_sz * dst_sz);
    for dy in 0..dst_sz {
        let cy = (dy as f32 + 0.5) * scale_y - 0.5;
        let y0 = (cy - sup_y).floor().max(0.0) as usize;
        let y1 = ((cy + sup_y).ceil() as isize).min(sh as isize - 1).max(0) as usize;
        for dx in 0..dst_sz {
            let mut acc = [0.0_f32; 4];
            let mut wsum = 0.0_f32;
            for sy in y0..=y1 {
                let w = lanczos3((sy as f32 - cy) * inv_ky);
                if w != 0.0 {
                    let p = tmp[sy * dst_sz + dx];
                    acc[0] += p[0] * w;
                    acc[1] += p[1] * w;
                    acc[2] += p[2] * w;
                    acc[3] += p[3] * w;
                    wsum += w;
                }
            }
            if wsum > 1e-6 {
                let inv = 1.0 / wsum;
                let lr = (acc[0] * inv).clamp(0.0, 1.0);
                let lg = (acc[1] * inv).clamp(0.0, 1.0);
                let lb = (acc[2] * inv).clamp(0.0, 1.0);
                let a = (acc[3] * inv).clamp(0.0, 1.0);
                let a_u8 = (a * 255.0).round().clamp(0.0, 255.0) as u8;
                if a_u8 == 0 || a < 1e-4 {
                    pixels.push(eframe::egui::Color32::TRANSPARENT);
                } else {
                    let sr = linear_to_srgb_01(lr / a) * a;
                    let sg = linear_to_srgb_01(lg / a) * a;
                    let sb = linear_to_srgb_01(lb / a) * a;
                    let r_u8 = (sr * 255.0).round().clamp(0.0, f32::from(a_u8)) as u8;
                    let g_u8 = (sg * 255.0).round().clamp(0.0, f32::from(a_u8)) as u8;
                    let b_u8 = (sb * 255.0).round().clamp(0.0, f32::from(a_u8)) as u8;
                    pixels.push(eframe::egui::Color32::from_rgba_premultiplied(
                        r_u8, g_u8, b_u8, a_u8,
                    ));
                }
            } else {
                pixels.push(eframe::egui::Color32::TRANSPARENT);
            }
        }
    }
    ColorImage {
        size: [dst_sz, dst_sz],
        pixels,
    }
}
