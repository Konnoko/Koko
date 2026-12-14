use crate::config::SurfaceStyle;
use crate::xinput_pad::BatteryStatus;
use eframe::egui::{
    self, Color32, ColorImage, FontId, Pos2, Rect, Rounding, Stroke, TextureHandle,
    TextureOptions, Vec2,
};
use std::time::Instant;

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
    expand: f32,  // 1.0 = full toast, 0.0 = compact joystick badge
    opacity: f32,
    gamepad_tex: Option<TextureHandle>,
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

        if self.gamepad_tex.is_none() {
            let img = render_gamepad_icon_sdf();
            self.gamepad_tex = Some(ctx.load_texture(
                "koko_notice_gamepad_sdf",
                img,
                TextureOptions::LINEAR,
            ));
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
            painter.rect_filled(bar, Rounding::same(1.25), premul(accent.r(), accent.g(), accent.b(), a));
        }

        // Sculpted SDF gamepad icon
        let gx = rect.min.x + 11.0 + 2.0 * self.expand + if surface_style == SurfaceStyle::SolidMatte { 2.0 } else { 0.0 };
        let icon_rect = Rect::from_min_size(
            Pos2::new(gx, rect.center().y - 10.0),
            Vec2::splat(20.0),
        );
        if let Some(tex) = &self.gamepad_tex {
            painter.image(
                tex.id(),
                icon_rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                premul(255, 255, 255, (a_f * 242.0) as u8),
            );
        }

        // Active green indicator dot
        let dot_alpha = ((1.0 - self.expand * 0.65).clamp(0.0, 1.0) * self.opacity * 245.0) as u8;
        if dot_alpha > 4 {
            painter.circle_filled(
                Pos2::new(icon_rect.max.x - 1.5, icon_rect.max.y - 2.5),
                2.5,
                premul(74, 222, 128, dot_alpha),
            );
        }

        // Expanded label fading smoothly during morph
        let text_alpha = (((self.expand - 0.22) / 0.78).clamp(0.0, 1.0) * self.opacity * 245.0) as u8;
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

/// High-craft 4x4-supersampled modern ergonomic gamepad icon (shared by Hub Center & Controller Notice).
pub fn render_gamepad_icon_sdf() -> ColorImage {
    const SZ: usize = 96;
    const SS: usize = 4;

    fn smin(a: f32, b: f32, k: f32) -> f32 {
        let h = (k - (a - b).abs()).max(0.0) / k;
        a.min(b) - h * h * k * 0.25
    }

    fn smax(a: f32, b: f32, k: f32) -> f32 {
        -smin(-a, -b, k)
    }

    fn sd_circle(px: f32, py: f32, cx: f32, cy: f32, r: f32) -> f32 {
        (px - cx).hypot(py - cy) - r
    }

    fn sd_capsule(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32, r: f32) -> f32 {
        let pax = px - ax;
        let pay = py - ay;
        let bax = bx - ax;
        let bay = by - ay;
        let denom = (bax * bax + bay * bay).max(1e-6);
        let h = ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0);
        (pax - bax * h).hypot(pay - bay * h) - r
    }

    fn sd_rbox(px: f32, py: f32, cx: f32, cy: f32, hx: f32, hy: f32, r: f32) -> f32 {
        let qx = (px - cx).abs() - hx + r;
        let qy = (py - cy).abs() - hy + r;
        qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
    }

    fn cov(d: f32) -> f32 {
        ((-d / 0.022) + 0.5).clamp(0.0, 1.0)
    }

    let mut rgba = Vec::with_capacity(SZ * SZ * 4);
    for py_i in 0..SZ {
        for px_i in 0..SZ {
            let mut sum = [0.0_f32; 4];
            for sy in 0..SS {
                let y = ((py_i as f32 + (sy as f32 + 0.5) / SS as f32) / SZ as f32) * 2.0 - 1.0;
                for sx in 0..SS {
                    let x = ((px_i as f32 + (sx as f32 + 0.5) / SS as f32) / SZ as f32) * 2.0 - 1.0;

                    let gy = y - 0.03;
                    // Xbox / Steam-style solid sculpted gamepad silhouette
                    let d_shoulders = sd_capsule(x, gy, -0.35, -0.22, 0.35, -0.22, 0.24);
                    let d_bridge = sd_rbox(x, gy, 0.0, -0.06, 0.38, 0.18, 0.12);
                    let d_lgrip = sd_capsule(x, gy, -0.39, -0.14, -0.60, 0.38, 0.185);
                    let d_rgrip = sd_capsule(x, gy, 0.39, -0.14, 0.60, 0.38, 0.185);
                    let d_raw = smin(
                        smin(d_shoulders, d_bridge, 0.09),
                        d_lgrip.min(d_rgrip),
                        0.10,
                    );
                    let d_arch = sd_circle(x, gy, 0.0, 0.52, 0.38);
                    let d_body = smax(d_raw, -d_arch, 0.07);

                    // Generous negative-space cutouts that read cleanly at 20x20px
                    // Left D-pad cross
                    let d_dh = sd_capsule(x, gy, -0.46, -0.08, -0.22, -0.08, 0.042);
                    let d_dv = sd_capsule(x, gy, -0.34, -0.20, -0.34, 0.04, 0.042);
                    let d_dpad = d_dh.min(d_dv);

                    // Right ABXY 4-button diamond (well-separated crisp dots)
                    let cx = 0.35_f32;
                    let cy = -0.08_f32;
                    let sp = 0.125_f32;
                    let br = 0.048_f32;
                    let d_b1 = sd_circle(x, gy, cx, cy - sp, br);
                    let d_b2 = sd_circle(x, gy, cx, cy + sp, br);
                    let d_b3 = sd_circle(x, gy, cx - sp, cy, br);
                    let d_b4 = sd_circle(x, gy, cx + sp, cy, br);
                    let d_btns = d_b1.min(d_b2).min(d_b3).min(d_b4);

                    // Subtle top Xbox/Steam guide dot
                    let d_guide = sd_circle(x, gy, 0.0, -0.22, 0.044);
                    let d_cutouts = d_dpad.min(d_btns).min(d_guide);
                    let d_final = d_body.max(-d_cutouts);
                    let alpha = cov(d_final);
                    sum[0] += alpha;
                    sum[1] += alpha;
                    sum[2] += alpha;
                    sum[3] += alpha;
                }
            }
            let inv_n = 1.0 / ((SS * SS) as f32);
            let avg_a = sum[3] * inv_n;
            let a_u8 = (avg_a.clamp(0.0, 1.0) * 255.0).round() as u8;
            if a_u8 > 0 {
                rgba.extend_from_slice(&[255, 255, 255, a_u8]);
            } else {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
            }
        }
    }

    ColorImage::from_rgba_unmultiplied([SZ, SZ], &rgba)
}
