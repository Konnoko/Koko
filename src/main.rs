#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod accent;
mod audio;
mod catalog;
mod config;
mod icon_pipeline;
mod live_wallpaper;
mod media;
mod steam;
mod ui;
mod windows_api;
mod xinput_pad;

use config::{AppPaths, LauncherConfig};
use eframe::egui;
use ui::KokoApp;

fn main() -> eframe::Result<()> {
    if !windows_api::acquire_single_instance() {
        return Ok(());
    }

    let paths = AppPaths::resolve();
    let crash_log = paths.config_file.with_file_name("koko_crash.log");
    std::panic::set_hook(Box::new(move |info| {
        windows_api::stop_tray();
        windows_api::restore_desktop_icons_on_exit();
        let msg = format!("{info}\n");
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&crash_log)
            .and_then(|mut f| std::io::Write::write_all(&mut f, msg.as_bytes()));
    }));

    let config = LauncherConfig::load(&paths.config_file);

    // Direct boot straight to the desktop overlay with minimal GPU buffer overhead.
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Koko")
        .with_icon(std::sync::Arc::new(build_koko_k_icon()))
        .with_decorations(false)
        .with_transparent(true)
        .with_resizable(false)
        .with_window_level(egui::WindowLevel::AlwaysOnBottom)
        .with_taskbar(false);
    if let Some(([mx, my], [mw, mh])) = windows_api::primary_monitor_overlay_bounds() {
        viewport = viewport
            .with_position(egui::Pos2::new(mx, my))
            .with_inner_size(egui::Vec2::new(mw, mh));
    } else {
        viewport = viewport.with_maximized(true);
    }
    let options = eframe::NativeOptions {
        multisampling: 0,
        depth_buffer: 0,
        stencil_buffer: 0,
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "Koko",
        options,
        Box::new(|cc| Ok(Box::new(KokoApp::new(cc, paths, config)))),
    )
}

pub(crate) fn build_koko_k_icon() -> egui::IconData {
    const SZ: usize = 64;
    const SS: usize = 4;

    fn sd_rbox(px: f32, py: f32, hx: f32, hy: f32, r: f32) -> f32 {
        let qx = px.abs() - hx + r;
        let qy = py.abs() - hy + r;
        qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
    }

    fn sd_cap(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32, r: f32) -> f32 {
        let pax = px - ax;
        let pay = py - ay;
        let bax = bx - ax;
        let bay = by - ay;
        let denom = (bax * bax + bay * bay).max(1e-6);
        let h = ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0);
        (pax - bax * h).hypot(pay - bay * h) - r
    }

    let mut rgba = Vec::with_capacity(SZ * SZ * 4);
    for py_i in 0..SZ {
        for px_i in 0..SZ {
            let mut sum = [0.0_f32; 4];
            for sy in 0..SS {
                let y = ((py_i as f32 + (sy as f32 + 0.5) / SS as f32) / SZ as f32) * 2.0 - 1.0;
                for sx in 0..SS {
                    let x = ((px_i as f32 + (sx as f32 + 0.5) / SS as f32) / SZ as f32) * 2.0 - 1.0;
                    let d_bg = sd_rbox(x, y, 0.88, 0.88, 0.36);
                    let bg_cov = ((-d_bg / 0.032) + 0.5).clamp(0.0, 1.0);
                    let grad = ((y + 1.0) * 0.5).clamp(0.0, 1.0);
                    let rim = (-d_bg).clamp(0.0, 0.065) / 0.065;
                    let rim_boost = (1.0 - rim) * 0.10;
                    let shade = (0.5 - grad) * 0.06;
                    // Fern Green (#4F7942) background with subtle depth and crisp white "K"
                    let bg_r = (0.3098 + shade * 0.70 + rim_boost * 0.85).clamp(0.0, 1.0);
                    let bg_g = (0.4745 + shade * 0.90 + rim_boost * 1.05).clamp(0.0, 1.0);
                    let bg_b = (0.2588 + shade * 0.60 + rim_boost * 0.75).clamp(0.0, 1.0);

                    let mut pr = bg_r * bg_cov;
                    let mut pg = bg_g * bg_cov;
                    let mut pb = bg_b * bg_cov;
                    let mut pa = bg_cov;

                    // Crisp geometric white "K"
                    let d_stem = sd_cap(x, y, -0.30, -0.44, -0.30, 0.44, 0.105);
                    let d_arm = sd_cap(x, y, -0.18, 0.02, 0.32, -0.44, 0.10);
                    let d_leg = sd_cap(x, y, -0.05, -0.08, 0.34, 0.44, 0.10);
                    let d_k = d_stem.min(d_arm).min(d_leg);
                    let k_cov = ((-d_k / 0.032) + 0.5).clamp(0.0, 1.0);
                    if k_cov > 0.001 {
                        let inv = 1.0 - k_cov;
                        pr = k_cov + pr * inv;
                        pg = k_cov + pg * inv;
                        pb = k_cov + pb * inv;
                        pa = k_cov + pa * inv;
                    }

                    sum[0] += pr;
                    sum[1] += pg;
                    sum[2] += pb;
                    sum[3] += pa;
                }
            }
            let inv_n = 1.0 / ((SS * SS) as f32);
            let avg_a = sum[3] * inv_n;
            let a_u8 = (avg_a.clamp(0.0, 1.0) * 255.0).round() as u8;
            if avg_a > 0.002 {
                let r = (((sum[0] * inv_n) / avg_a).clamp(0.0, 1.0) * 255.0).round() as u8;
                let g = (((sum[1] * inv_n) / avg_a).clamp(0.0, 1.0) * 255.0).round() as u8;
                let b = (((sum[2] * inv_n) / avg_a).clamp(0.0, 1.0) * 255.0).round() as u8;
                rgba.extend_from_slice(&[r, g, b, a_u8]);
            } else {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
            }
        }
    }

    egui::IconData {
        rgba,
        width: SZ as u32,
        height: SZ as u32,
    }
}
