use crate::config::SurfaceStyle;
use crate::xinput_pad::BatteryStatus;
use eframe::egui::{self, Color32, ColorImage, FontId, Pos2, Rect, Rounding, Stroke, TextureHandle, TextureOptions, Vec2};
use std::time::Instant;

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
                    pixels.push(Color32::TRANSPARENT);
                } else {
                    let sr = linear_to_srgb_01(lr / a) * a;
                    let sg = linear_to_srgb_01(lg / a) * a;
                    let sb = linear_to_srgb_01(lb / a) * a;
                    let r_u8 = (sr * 255.0).round().clamp(0.0, f32::from(a_u8)) as u8;
                    let g_u8 = (sg * 255.0).round().clamp(0.0, f32::from(a_u8)) as u8;
                    let b_u8 = (sb * 255.0).round().clamp(0.0, f32::from(a_u8)) as u8;
                    pixels.push(Color32::from_rgba_premultiplied(r_u8, g_u8, b_u8, a_u8));
                }
            } else {
                pixels.push(Color32::TRANSPARENT);
            }
        }
    }
    ColorImage {
        size: [dst_sz, dst_sz],
        pixels,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoticePhase {
    Hidden,
    Expanded,
    Compact,
}

pub struct ControllerNotice {
    phase: NoticePhase,
    text: String,
    battery: Option<BatteryStatus>,
    started_at: Instant,
    morph_started_at: Instant,
    expand: f32, // 1.0 = full toast, 0.0 = compact joystick badge
    opacity: f32,
    gamepad_tex: Option<(u32, TextureHandle)>,
}

impl Default for ControllerNotice {
    fn default() -> Self {
        Self {
            phase: NoticePhase::Hidden,
            text: "Controller connected".to_string(),
            battery: None,
            started_at: Instant::now(),
            morph_started_at: Instant::now(),
            expand: 1.0,
            opacity: 0.0,
            gamepad_tex: None,
        }
    }
}

impl ControllerNotice {
    pub fn trigger_connect(&mut self, battery: Option<BatteryStatus>) {
        self.phase = NoticePhase::Expanded;
        self.battery = battery;
        self.started_at = Instant::now();
        self.expand = 1.0;
        self.opacity = 0.0;
    }

    pub fn hide(&mut self) {
        self.phase = NoticePhase::Hidden;
        self.opacity = 0.0;
    }

    pub fn update_battery(&mut self, battery: Option<BatteryStatus>) {
        self.battery = battery;
    }

    pub fn paint(
        &mut self,
        ctx: &egui::Context,
        top_left: Pos2,
        compact_idle: bool,
        show_battery: bool,
        show_usb: bool,
        surface_style: SurfaceStyle,
        clarity: f32,
        accent: Color32,
    ) {
        if self.phase == NoticePhase::Hidden {
            return;
        }
        let elapsed = self.started_at.elapsed().as_secs_f32();
        match self.phase {
            NoticePhase::Expanded => {
                self.opacity = (elapsed / 0.26).clamp(0.0, 1.0);
                let hold = if compact_idle { 2.6 } else { 3.2 };
                if elapsed >= hold {
                    if compact_idle {
                        self.phase = NoticePhase::Compact;
                        self.morph_started_at = Instant::now();
                    } else {
                        self.hide();
                        return;
                    }
                }
                ctx.request_repaint();
            }
            NoticePhase::Compact => {
                self.opacity = 1.0;
                if self.expand > 0.0 {
                    let t = (self.morph_started_at.elapsed().as_secs_f32() / 0.48).clamp(0.0, 1.0);
                    let eased = if t < 0.5 {
                        4.0 * t * t * t
                    } else {
                        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
                    };
                    self.expand = 1.0 - eased;
                    ctx.request_repaint();
                }
            }
            NoticePhase::Hidden => return,
        }

        let target_px = (20.0 * ctx.pixels_per_point().max(1.0)).round().clamp(12.0, 128.0) as u32;
        if self.gamepad_tex.as_ref().is_none_or(|(px, _)| *px != target_px) {
            let img = load_embedded_png_icon_for_px(HUB_GAMEPAD_PNG, target_px);
            let tex = ctx.load_texture(
                format!("koko_notice_gamepad_{target_px}"),
                img,
                TextureOptions::LINEAR,
            );
            self.gamepad_tex = Some((target_px, tex));
        }

        let batt_label = self.effective_battery_label(show_battery, show_usb);
        let compact_w = if batt_label.is_some() { 82.0 } else { 44.0 };
        let expanded_w = if batt_label.is_some() { 248.0 } else { 196.0 };
        let width = compact_w + (expanded_w - compact_w) * self.expand;
        let rect = Rect::from_min_size(top_left, Vec2::new(width, 36.0));
        self.draw_notice_box(ctx, rect, batt_label, surface_style, clarity, accent);
    }

    fn draw_notice_box(
        &self,
        ctx: &egui::Context,
        rect: Rect,
        batt_label: Option<(String, Color32)>,
        surface_style: SurfaceStyle,
        clarity: f32,
        accent: Color32,
    ) {
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("koko_controller_notice"),
        ));
        let a_f = self.opacity.clamp(0.0, 1.0);
        let premul = |r: u8, g: u8, b: u8, alpha: u8| -> Color32 {
            let s = f32::from(alpha) / 255.0;
            Color32::from_rgba_premultiplied(
                (f32::from(r) * s) as u8,
                (f32::from(g) * s) as u8,
                (f32::from(b) * s) as u8,
                alpha,
            )
        };
        let a = (a_f * 255.0) as u8;
        let (fill_col, border_col, rounding) = match surface_style {
            SurfaceStyle::FrostedAcrylic => (
                premul(14, 17, 24, ((140.0 + 70.0 * clarity) * a_f) as u8),
                premul(255, 255, 255, (74.0 * a_f) as u8),
                Rounding::same(12.0),
            ),
            SurfaceStyle::SolidMatte => (
                premul(26, 28, 33, (236.0 * a_f) as u8),
                premul(64, 68, 76, (220.0 * a_f) as u8),
                Rounding::same(8.0),
            ),
        };
        painter.rect(rect, rounding, fill_col, Stroke::new(1.0_f32, border_col));
        if surface_style == SurfaceStyle::SolidMatte {
            let bar = Rect::from_min_size(
                Pos2::new(rect.min.x + 2.0, rect.min.y + 7.0),
                Vec2::new(2.5, rect.height() - 14.0),
            );
            painter.rect_filled(
                bar,
                Rounding::same(1.25),
                premul(accent.r(), accent.g(), accent.b(), a),
            );
        }

        // Minimalist gamepad icon
        let gx = rect.min.x
            + 11.0
            + 2.0 * self.expand
            + if surface_style == SurfaceStyle::SolidMatte {
                2.0
            } else {
                0.0
            };
        let ppp = ctx.pixels_per_point().max(1.0);
        let side_px = (20.0 * ppp).round().clamp(12.0, 128.0) / ppp;
        let icon_rect = Rect::from_min_size(
            Pos2::new(
                (gx * ppp).round() / ppp,
                ((rect.center().y - side_px * 0.5) * ppp).round() / ppp,
            ),
            Vec2::splat(side_px),
        );
        if let Some((_, tex)) = &self.gamepad_tex {
            painter.image(
                tex.id(),
                icon_rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                premul(255, 255, 255, (a_f * 242.0) as u8),
            );
        }

        // Active green indicator dot
        let dot_alpha =
            ((1.0 - self.expand * 0.65).clamp(0.0, 1.0) * self.opacity * 245.0) as u8;
        if dot_alpha > 4 {
            painter.circle_filled(
                Pos2::new(icon_rect.max.x - 1.5, icon_rect.max.y - 2.5),
                2.5,
                premul(74, 222, 128, dot_alpha),
            );
        }

        // Expanded label fading smoothly during morph
        let text_alpha =
            (((self.expand - 0.22) / 0.78).clamp(0.0, 1.0) * self.opacity * 245.0) as u8;
        if text_alpha > 4 {
            painter.text(
                Pos2::new(rect.min.x + 40.0, rect.center().y),
                egui::Align2::LEFT_CENTER,
                &self.text,
                FontId::proportional(13.0),
                premul(255, 255, 255, text_alpha),
            );
        }

        // Battery % or USB label gliding into compact position
        if let Some((label, color)) = batt_label {
            let bx = rect.min.x + 38.0 + (140.0 * self.expand);
            painter.text(
                Pos2::new(bx, rect.center().y),
                egui::Align2::LEFT_CENTER,
                label,
                FontId::proportional(11.5),
                premul(color.r(), color.g(), color.b(), a),
            );
        }
    }

    pub fn effective_battery_label(
        &self,
        show_battery: bool,
        show_usb: bool,
    ) -> Option<(String, Color32)> {
        let batt = self.battery.as_ref()?;
        if batt.wired {
            if show_usb {
                return Some(("USB".to_string(), Color32::from_rgb(125, 211, 252)));
            }
            return None;
        }
        if !show_battery {
            return None;
        }
        let pct = batt.percent?;
        let col = if pct <= 15 {
            Color32::from_rgb(248, 113, 113)
        } else if pct <= 35 {
            Color32::from_rgb(251, 191, 36)
        } else {
            Color32::from_rgb(74, 222, 128)
        };
        Some((format!("{pct}%"), col))
    }
}
