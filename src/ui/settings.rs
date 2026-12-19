use crate::accent::{accent_contrast_ink, adapt_accent_for_theme};
use crate::config::{
    copy_asset_to_dir, AppPaths, IconColorStyle, LauncherConfig, SettingsTheme, TileItem, WallpaperFit,
};
use crate::live_wallpaper::{
    fit_dims_1080p, import_to_live_wallpapers_dir, is_above_1080p, next_live_wallpaper_path,
    probe_video_dimensions, start_1080p30_transcode, LiveStatus, LiveTranscodeHandle,
};
use crate::steam::{fetch_steam_cover, import_new_steam_games};
use crate::ui::onboarding::{CatalogPickerModal, PickerOutcome};
use crate::windows_api::{
    discover_browsers, extract_video_thumbnail_rgba, is_start_with_windows_enabled,
    open_folder_in_explorer, persist_shortcut_in_koko, set_start_with_windows,
};
use eframe::egui::{
    self, Color32, ColorImage, Pos2, Rect, RichText, Rounding, Stroke, TextureHandle,
    TextureOptions, Vec2,
};
use std::path::{Path, PathBuf};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    General,
    Appearance,
    LiveWallpaper,
    HubCenter,
    Applications,
    Games,
    Music,
    Controller,
    Hidden,
}

impl SettingsTab {
    const ALL: [Self; 9] = [
        Self::General,
        Self::Appearance,
        Self::LiveWallpaper,
        Self::HubCenter,
        Self::Applications,
        Self::Games,
        Self::Music,
        Self::Controller,
        Self::Hidden,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Appearance => "Appearance",
            Self::LiveWallpaper => "Live Wallpaper",
            Self::HubCenter => "Hub Center",
            Self::Applications => "Applications",
            Self::Games => "Games",
            Self::Music => "Music",
            Self::Controller => "Controller",
            Self::Hidden => "Hidden items",
        }
    }
}

pub enum BackgroundJobResult {
    SteamScan {
        detected_count: usize,
        added: Vec<TileItem>,
    },
    CoversUpdated {
        updated: Vec<(usize, String)>,
        missed: usize,
    },
    SingleCoverFound(Option<String>),
}

pub struct EditTileModal {
    pub is_game: bool,
    pub edit_index: Option<usize>,
    pub name: String,
    pub path: String,
    pub icon: String,
    pub status: String,
    pub searching_cover: bool,
}

impl EditTileModal {
    pub fn new_game(existing: Option<(usize, &TileItem)>) -> Self {
        match existing {
            Some((idx, item)) => Self {
                is_game: true,
                edit_index: Some(idx),
                name: item.name.clone(),
                path: item.path.clone(),
                icon: item.icon.clone(),
                status: String::new(),
                searching_cover: false,
            },
            None => Self {
                is_game: true,
                edit_index: None,
                name: String::new(),
                path: String::new(),
                icon: String::new(),
                status: String::new(),
                searching_cover: false,
            },
        }
    }

    pub fn new_app(existing: Option<(usize, &TileItem)>) -> Self {
        match existing {
            Some((idx, item)) => Self {
                is_game: false,
                edit_index: Some(idx),
                name: item.name.clone(),
                path: item.path.clone(),
                icon: item.icon.clone(),
                status: String::new(),
                searching_cover: false,
            },
            None => Self {
                is_game: false,
                edit_index: None,
                name: String::new(),
                path: String::new(),
                icon: String::new(),
                status: String::new(),
                searching_cover: false,
            },
        }
    }
}

pub struct OpaqueSettingsState {
    pub open: bool,
    pub tab: SettingsTab,
    pub start_with_windows: bool,
    pub status_banner: String,
    pub job_rx: Option<Receiver<BackgroundJobResult>>,
    pub edit_modal: Option<EditTileModal>,
    pub picker_modal: Option<CatalogPickerModal>,
    pub add_choice_open: bool,
    pub preview_controller_requested: bool,
    pub quit_requested: bool,
    pub live_probe_path: String,
    pub live_probe_size: Option<[u32; 2]>,
    pub live_next_dest_preview: Option<PathBuf>,
    pub live_probe_rx: Option<Receiver<(String, Option<[u32; 2]>, PathBuf)>>,
    pub live_auto_converted_path: String,
    pub live_transcode: Option<LiveTranscodeHandle>,
    pub live_gallery_thumbnails: HashMap<String, (TextureHandle, [u32; 2])>,
    pub live_gallery_thumb_rx: Option<Receiver<(String, Option<ColorImage>)>>,
    pub live_gallery_loading: HashSet<String>,
}

impl Default for OpaqueSettingsState {
    fn default() -> Self {
        Self {
            open: false,
            tab: SettingsTab::General,
            start_with_windows: is_start_with_windows_enabled(),
            status_banner: String::new(),
            job_rx: None,
            edit_modal: None,
            picker_modal: None,
            add_choice_open: false,
            preview_controller_requested: false,
            quit_requested: false,
            live_probe_path: String::new(),
            live_probe_size: None,
            live_next_dest_preview: None,
            live_probe_rx: None,
            live_auto_converted_path: String::new(),
            live_transcode: None,
            live_gallery_thumbnails: HashMap::new(),
            live_gallery_thumb_rx: None,
            live_gallery_loading: HashSet::new(),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ThemePalette {
    pub(crate) dark: bool,
    pub(crate) accent: Color32,
    pub(crate) accent_ink: Color32,
    pub(crate) window_fill: Color32,
    pub(crate) window_border: Color32,
    pub(crate) sidebar_fill: Color32,
    pub(crate) sidebar_border: Color32,
    pub(crate) card_fill: Color32,
    pub(crate) card_border: Color32,
    pub(crate) ink: Color32,
    pub(crate) muted_ink: Color32,
    pub(crate) chip_idle_fill: Color32,
    pub(crate) chip_idle_border: Color32,
    pub(crate) banner_fill: Color32,
    pub(crate) banner_border: Color32,
    pub(crate) banner_ink: Color32,
}

impl ThemePalette {
    pub(crate) fn build(dark: bool, accent: Color32) -> Self {
        let accent_ink = accent_contrast_ink(accent);
        if dark {
            // Google AI Studio neutral obsidian / charcoal dark theme (zero blue cast)
            Self {
                dark: true,
                accent,
                accent_ink,
                window_fill: Color32::from_rgb(19, 19, 20),
                window_border: Color32::from_rgb(46, 47, 50),
                sidebar_fill: Color32::from_rgb(24, 25, 27),
                sidebar_border: Color32::from_rgb(41, 42, 45),
                card_fill: Color32::from_rgb(30, 31, 33),
                card_border: Color32::from_rgb(48, 49, 53),
                ink: Color32::from_rgb(227, 227, 227),
                muted_ink: Color32::from_rgb(154, 160, 166),
                chip_idle_fill: Color32::from_rgb(40, 41, 44),
                chip_idle_border: Color32::from_rgb(60, 62, 66),
                banner_fill: Color32::from_rgb(33, 35, 39),
                banner_border: accent,
                banner_ink: Color32::from_rgb(232, 234, 237),
            }
        } else {
            Self {
                dark: false,
                accent,
                accent_ink,
                window_fill: Color32::from_rgb(242, 243, 247),
                window_border: Color32::from_rgb(200, 205, 216),
                sidebar_fill: Color32::from_rgb(230, 233, 241),
                sidebar_border: Color32::from_rgb(208, 213, 224),
                card_fill: Color32::WHITE,
                card_border: Color32::from_rgb(218, 222, 232),
                ink: Color32::from_rgb(24, 24, 28),
                muted_ink: Color32::from_rgb(107, 114, 128),
                chip_idle_fill: Color32::from_rgb(235, 238, 245),
                chip_idle_border: Color32::from_rgb(205, 211, 224),
                banner_fill: Color32::from_rgb(219, 234, 254),
                banner_border: Color32::from_rgb(147, 197, 253),
                banner_ink: Color32::from_rgb(30, 58, 138),
            }
        }
    }
}

pub(crate) fn settings_visuals(pal: ThemePalette) -> egui::Visuals {
    let mut visuals = if pal.dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };

    visuals.dark_mode = pal.dark;
    visuals.override_text_color = Some(pal.ink);
    visuals.window_fill = pal.window_fill;
    visuals.panel_fill = pal.window_fill;
    visuals.extreme_bg_color = if pal.dark {
        Color32::from_rgb(14, 14, 15)
    } else {
        Color32::WHITE
    };
    visuals.faint_bg_color = if pal.dark {
        Color32::from_rgb(34, 35, 37)
    } else {
        Color32::from_rgb(232, 235, 242)
    };
    visuals.window_stroke = Stroke::new(1.0_f32, pal.window_border);

    visuals.selection.bg_fill = pal.accent;
    visuals.selection.stroke = Stroke::new(1.0_f32, pal.accent_ink);

    if pal.dark {
        visuals.widgets.noninteractive.bg_fill = pal.window_fill;
        visuals.widgets.noninteractive.weak_bg_fill = Color32::from_rgb(26, 27, 29);
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, pal.card_border);
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, pal.ink);

        visuals.widgets.inactive.bg_fill = Color32::from_rgb(42, 43, 46);
        visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(38, 39, 42);
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(64, 66, 70));
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.2_f32, pal.ink);

        visuals.widgets.hovered.bg_fill = Color32::from_rgb(54, 56, 60);
        visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(50, 52, 56);
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, pal.accent);
        visuals.widgets.hovered.fg_stroke = Stroke::new(1.4_f32, Color32::WHITE);

        visuals.widgets.active.bg_fill = Color32::from_rgb(66, 68, 73);
        visuals.widgets.active.weak_bg_fill = Color32::from_rgb(60, 62, 67);
        visuals.widgets.active.bg_stroke = Stroke::new(1.2_f32, pal.accent);
        visuals.widgets.active.fg_stroke = Stroke::new(1.5_f32, Color32::WHITE);
    } else {
        visuals.widgets.noninteractive.bg_fill = pal.window_fill;
        visuals.widgets.noninteractive.weak_bg_fill = Color32::from_rgb(236, 239, 245);
        visuals.widgets.noninteractive.bg_stroke =
            Stroke::new(1.0_f32, Color32::from_rgb(214, 219, 228));
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, pal.ink);

        visuals.widgets.inactive.bg_fill = Color32::from_rgb(220, 225, 235);
        visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(226, 230, 239);
        visuals.widgets.inactive.bg_stroke =
            Stroke::new(1.0_f32, Color32::from_rgb(185, 192, 206));
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.2_f32, pal.ink);

        visuals.widgets.hovered.bg_fill = Color32::from_rgb(202, 210, 226);
        visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(210, 218, 232);
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, pal.accent);
        visuals.widgets.hovered.fg_stroke = Stroke::new(1.4_f32, Color32::from_rgb(12, 12, 16));

        visuals.widgets.active.bg_fill = Color32::from_rgb(184, 196, 220);
        visuals.widgets.active.weak_bg_fill = Color32::from_rgb(192, 204, 226);
        visuals.widgets.active.bg_stroke = Stroke::new(1.2_f32, pal.accent);
        visuals.widgets.active.fg_stroke = Stroke::new(1.5_f32, Color32::from_rgb(10, 10, 14));
    }

    visuals
}

pub(crate) fn apply_settings_style(
    ctx: &egui::Context,
    pal: ThemePalette,
    item_spacing: Vec2,
    button_padding: Vec2,
) -> egui::Style {
    let visuals = settings_visuals(pal);
    let prev_style = (*ctx.style()).clone();
    let mut themed = prev_style.clone();
    themed.visuals = visuals;
    themed.spacing.item_spacing = item_spacing;
    themed.spacing.button_padding = button_padding;
    let mut scroll = egui::style::ScrollStyle::thin();
    scroll.foreground_color = false;
    scroll.floating = false;
    scroll.bar_width = 6.0;
    scroll.bar_inner_margin = 4.0;
    scroll.bar_outer_margin = 2.0;
    scroll.dormant_handle_opacity = 0.72;
    scroll.active_handle_opacity = 0.92;
    scroll.interact_handle_opacity = 1.0;
    scroll.dormant_background_opacity = 0.0;
    scroll.active_background_opacity = 0.25;
    scroll.interact_background_opacity = 0.4;
    themed.spacing.scroll = scroll;
    ctx.set_style(themed);
    prev_style
}

pub(crate) fn opaque_frame(pal: ThemePalette) -> egui::Frame {
    egui::Frame::window(&egui::Style::default())
        .fill(pal.window_fill)
        .stroke(Stroke::new(1.0_f32, pal.window_border))
        .rounding(Rounding::same(12.0))
        .inner_margin(egui::Margin::same(16.0))
}

pub(crate) fn paint_settings_wallpaper_preview(
    painter: &egui::Painter,
    rect: Rect,
    tex: &TextureHandle,
    media_size: Option<[u32; 2]>,
    fit: WallpaperFit,
) {
    let [tw, th] = tex.size();
    let [vw, vh] = media_size.unwrap_or([tw as u32, th as u32]);
    let vw = (vw.max(1)) as f32;
    let vh = (vh.max(1)) as f32;
    let rw = rect.width().max(1.0);
    let rh = rect.height().max(1.0);
    let full_uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    let tint = Color32::WHITE;

    match fit {
        WallpaperFit::Stretch => {
            painter.image(tex.id(), rect, full_uv, tint);
        }
        WallpaperFit::Cover => {
            let v_aspect = vw / vh;
            let r_aspect = rw / rh;
            let uv = if v_aspect > r_aspect {
                let u_span = (r_aspect / v_aspect).clamp(0.01, 1.0);
                let u0 = (1.0 - u_span) * 0.5;
                Rect::from_min_max(Pos2::new(u0, 0.0), Pos2::new(u0 + u_span, 1.0))
            } else {
                let v_span = (v_aspect / r_aspect).clamp(0.01, 1.0);
                let v0 = (1.0 - v_span) * 0.5;
                Rect::from_min_max(Pos2::new(0.0, v0), Pos2::new(1.0, v0 + v_span))
            };
            painter.image(tex.id(), rect, uv, tint);
        }
        WallpaperFit::Contain => {
            let scale = (rw / vw).min(rh / vh);
            let dest = Rect::from_center_size(rect.center(), Vec2::new(vw * scale, vh * scale));
            painter.image(tex.id(), dest, full_uv, tint);
        }
        WallpaperFit::Center => {
            let ref_scale = (rw / 1920.0).min(rh / 1080.0);
            let dest = Rect::from_center_size(
                rect.center(),
                Vec2::new((vw * ref_scale).max(2.0), (vh * ref_scale).max(2.0)),
            );
            painter.image(tex.id(), dest, full_uv, tint);
        }
    }
}

pub(crate) fn section_card(
    ui: &mut egui::Ui,
    pal: ThemePalette,
    title: &str,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    egui::Frame::none()
        .fill(pal.card_fill)
        .stroke(Stroke::new(1.0_f32, pal.card_border))
        .rounding(Rounding::same(10.0))
        .inner_margin(egui::Margin::symmetric(14.0, 12.0))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(
                RichText::new(title)
                    .size(10.5)
                    .strong()
                    .color(pal.muted_ink),
            );
            ui.add_space(6.0);
            add_contents(ui);
        });
    ui.add_space(10.0);
}

pub(crate) fn choice_chip(
    ui: &mut egui::Ui,
    pal: ThemePalette,
    selected: bool,
    label: &str,
) -> egui::Response {
    let bg = if selected { pal.accent } else { pal.chip_idle_fill };
    let fg = if selected { pal.accent_ink } else { pal.ink };
    let border = if selected {
        pal.accent
    } else {
        pal.chip_idle_border
    };
    let btn = egui::Button::new(RichText::new(label).size(12.5).color(fg))
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, border))
        .rounding(Rounding::same(6.0));
    ui.add(btn)
}

pub(crate) fn accent_button(ui: &mut egui::Ui, pal: ThemePalette, label: &str) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(label).color(pal.accent_ink))
            .fill(pal.accent)
            .stroke(Stroke::NONE)
            .rounding(Rounding::same(6.0)),
    )
}

pub(crate) fn secondary_button(ui: &mut egui::Ui, pal: ThemePalette, label: &str) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(label).color(pal.ink))
            .fill(pal.chip_idle_fill)
            .stroke(Stroke::new(1.0_f32, pal.chip_idle_border))
            .rounding(Rounding::same(6.0)),
    )
}

pub(crate) fn small_secondary_button(
    ui: &mut egui::Ui,
    pal: ThemePalette,
    label: &str,
) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(label).size(12.0).color(pal.ink))
            .fill(pal.chip_idle_fill)
            .stroke(Stroke::new(1.0_f32, pal.chip_idle_border))
            .rounding(Rounding::same(6.0)),
    )
}

impl OpaqueSettingsState {
    pub fn poll_jobs(&mut self, config: &mut LauncherConfig, paths: &AppPaths) -> bool {
        let mut changed = false;

        if let Some(rx) = &self.live_probe_rx {
            match rx.try_recv() {
                Ok((probed_path, dims, next_dest)) => {
                    self.live_probe_path = probed_path;
                    self.live_probe_size = dims;
                    self.live_next_dest_preview = Some(next_dest);
                    self.live_probe_rx = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.live_probe_rx = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }

        if let Some(tx_job) = &self.live_transcode {
            match tx_job.rx.try_recv() {
                Ok(Ok(dest_path)) => {
                    let final_str = dest_path.to_string_lossy().into_owned();
                    let fname = dest_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("1080p MP4")
                        .to_string();
                    config.settings.live_wallpaper_path = final_str.clone();
                    config.settings.live_wallpaper_enabled = true;
                    self.live_probe_path.clear();
                    self.live_probe_size = None;
                    self.live_next_dest_preview = None;
                    self.live_auto_converted_path = final_str;
                    self.live_gallery_thumbnails.clear();
                    self.live_gallery_loading.clear();
                    self.live_transcode = None;
                    self.status_banner = format!("Converted 1080p 30fps copy saved as {fname}.");
                    let _ = config.save(&paths.config_file);
                    changed = true;
                }
                Ok(Err(err_msg)) => {
                    self.live_transcode = None;
                    self.status_banner = err_msg;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.live_transcode = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }

        if let Some(rx) = &self.job_rx {
            if let Ok(result) = rx.try_recv() {
                self.job_rx = None;
                match result {
                BackgroundJobResult::SteamScan {
                    detected_count,
                    added,
                } => {
                    let count = added.len();
                    let covered = added.iter().filter(|g| !g.icon.is_empty()).count();
                    config.steam_games.extend(added);
                    let _ = config.save(&paths.config_file);
                    self.status_banner = if count > 0 {
                        format!(
                            "Found {detected_count} Steam game(s). Added {count} new ({covered} cover(s) downloaded)."
                        )
                    } else if detected_count > 0 {
                        format!("Found {detected_count} Steam game(s); all are already in your library.")
                    } else {
                        "No installed Steam games found.".to_string()
                    };
                    changed = true;
                }
                BackgroundJobResult::CoversUpdated { updated, missed } => {
                    let total_updated = updated.len();
                    for (idx, cover_path) in updated {
                        if let Some(g) = config.steam_games.get_mut(idx) {
                            g.icon = cover_path;
                        }
                    }
                    let _ = config.save(&paths.config_file);
                    self.status_banner = format!(
                        "Updated {total_updated} Steam cover(s). {missed} game(s) skipped (not found on Steam)."
                    );
                    changed = true;
                }
                BackgroundJobResult::SingleCoverFound(found) => {
                    if let Some(modal) = &mut self.edit_modal {
                        modal.searching_cover = false;
                        if let Some(path) = found {
                            modal.icon = path;
                            modal.status = "Steam cover found. Click Save to apply.".to_string();
                        } else {
                            modal.status =
                                "No Steam cover found. Check exact title spelling or click Choose… for a manual cover."
                                    .to_string();
                        }
                    }
                }
            }
            }
        }
        changed
    }

    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        config: &mut LauncherConfig,
        paths: &AppPaths,
        dark_mode: bool,
        windows_dark: bool,
        accent: Color32,
        wallpaper_accent: Option<[u8; 3]>,
        live_status: &LiveStatus,
    ) -> bool {
        let mut changed = self.poll_jobs(config, paths);

        let pal = ThemePalette::build(dark_mode, accent);
        let visuals = settings_visuals(pal);
        let prev_style = apply_settings_style(
            ctx,
            pal,
            Vec2::new(8.0, 7.0),
            Vec2::new(10.0, 5.0),
        );

        if self.open {
            let mut open_flag = self.open;
            let default_top_left = ctx.screen_rect().center() - Vec2::new(360.0, 260.0);
            egui::Window::new(
                RichText::new("Koko Settings")
                    .size(15.0)
                    .strong()
                    .color(pal.ink),
            )
            .open(&mut open_flag)
            .collapsible(false)
            .resizable(false)
            .default_pos(default_top_left)
            .fixed_size(Vec2::new(720.0, 520.0))
            .frame(opaque_frame(pal))
            .show(ctx, |ui| {
                changed |= self.render_settings_contents(
                    ui,
                    pal,
                    config,
                    paths,
                    windows_dark,
                    wallpaper_accent,
                    live_status,
                );
            });
            self.open = open_flag;
        }

        if self.add_choice_open {
            let mut open = self.add_choice_open;
            egui::Window::new(
                RichText::new("Add to Koko")
                    .size(15.0)
                    .strong()
                    .color(pal.ink),
            )
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(370.0, 154.0))
            .frame(opaque_frame(pal))
            .show(ctx, |ui| {
                self.render_add_choice_contents(ui, pal);
            });
            if !open {
                self.add_choice_open = false;
            }
        }

        if self.edit_modal.is_some() {
            changed |= self.render_edit_modal(ctx, config, paths, &visuals, pal);
        }

        if self.picker_modal.is_some() {
            self.render_picker_modal(ctx, pal, false);
        }

        ctx.set_style(prev_style);

        if changed {
            let _ = config.save(&paths.config_file);
        }
        changed
    }

    #[allow(clippy::too_many_arguments)]
    pub fn show_in_viewport(
        &mut self,
        ctx: &egui::Context,
        config: &mut LauncherConfig,
        paths: &AppPaths,
        dark_mode: bool,
        windows_dark: bool,
        accent: Color32,
        wallpaper_accent: Option<[u8; 3]>,
        live_status: &LiveStatus,
    ) -> bool {
        let mut changed = self.poll_jobs(config, paths);

        let pal = ThemePalette::build(dark_mode, accent);
        let visuals = settings_visuals(pal);
        let prev_style = apply_settings_style(
            ctx,
            pal,
            Vec2::new(8.0, 7.0),
            Vec2::new(10.0, 5.0),
        );

        if self.open {
            let mut close_clicked = false;
            render_viewport_shell(ctx, pal, "Koko Settings", &mut close_clicked, |ui| {
                changed |= self.render_settings_contents(
                    ui,
                    pal,
                    config,
                    paths,
                    windows_dark,
                    wallpaper_accent,
                    live_status,
                );
            });
            if close_clicked {
                self.open = false;
            }

            if self.add_choice_open {
                let mut open = self.add_choice_open;
                egui::Window::new(
                    RichText::new("Add to Koko")
                        .size(15.0)
                        .strong()
                        .color(pal.ink),
                )
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .fixed_size(Vec2::new(370.0, 154.0))
                .frame(opaque_frame(pal))
                .show(ctx, |ui| {
                    self.render_add_choice_contents(ui, pal);
                });
                if !open {
                    self.add_choice_open = false;
                }
            }

            if self.edit_modal.is_some() {
                changed |= self.render_edit_modal(ctx, config, paths, &visuals, pal);
            }

            if self.picker_modal.is_some() {
                self.render_picker_modal(ctx, pal, false);
            }
        } else if self.picker_modal.is_some() {
            self.render_picker_modal(ctx, pal, true);
        } else if self.edit_modal.is_some() {
            changed |= self.render_edit_modal_viewport(ctx, config, paths, &visuals, pal);
        } else if self.add_choice_open {
            let mut close_clicked = false;
            render_viewport_shell(ctx, pal, "Add to Koko", &mut close_clicked, |ui| {
                self.render_add_choice_contents(ui, pal);
            });
            if close_clicked {
                self.add_choice_open = false;
            }
        }

        ctx.set_style(prev_style);

        if changed {
            let _ = config.save(&paths.config_file);
        }
        changed
    }

    #[allow(clippy::too_many_arguments)]
    fn render_settings_contents(
        &mut self,
        ui: &mut egui::Ui,
        pal: ThemePalette,
        config: &mut LauncherConfig,
        paths: &AppPaths,
        windows_dark: bool,
        wallpaper_accent: Option<[u8; 3]>,
        live_status: &LiveStatus,
    ) -> bool {
        let mut changed = false;
        if !self.status_banner.is_empty() {
            egui::Frame::none()
                .fill(pal.banner_fill)
                .stroke(Stroke::new(1.0_f32, pal.banner_border))
                .rounding(Rounding::same(7.0))
                .inner_margin(egui::Margin::symmetric(12.0, 7.0))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(&self.status_banner)
                                .size(12.0)
                                .color(pal.banner_ink),
                        );
                        ui.with_layout(
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                if ui.small_button("Dismiss").clicked() {
                                    self.status_banner.clear();
                                }
                            },
                        );
                    });
                });
            ui.add_space(8.0);
        }

        let pane_h = ui.available_height().clamp(240.0, 462.0);
        let side_h = (pane_h - 16.0).clamp(220.0, 446.0);
        ui.horizontal_top(|ui| {
            egui::Frame::none()
                .fill(pal.sidebar_fill)
                .stroke(Stroke::new(1.0_f32, pal.sidebar_border))
                .rounding(Rounding::same(10.0))
                .inner_margin(egui::Margin::same(8.0))
                .show(ui, |ui| {
                    ui.set_width(158.0);
                    ui.set_min_height(side_h);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 5.0;
                        for tab in SettingsTab::ALL {
                            let selected = self.tab == tab;
                            let fill = if selected {
                                pal.accent
                            } else {
                                Color32::TRANSPARENT
                            };
                            let fg = if selected { pal.accent_ink } else { pal.ink };
                            let btn = egui::Button::new(
                                RichText::new(tab.label()).size(13.0).color(fg),
                            )
                            .fill(fill)
                            .stroke(Stroke::NONE)
                            .rounding(Rounding::same(7.0))
                            .min_size(Vec2::new(158.0, 31.0));
                            if ui.add(btn).clicked() {
                                self.tab = tab;
                            }
                        }
                    });
                });

            ui.add_space(10.0);

            egui::ScrollArea::vertical()
                .id_salt("settings_pane_scroll")
                .max_height(pane_h)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(500.0);
                        changed |= self.render_tab_body(
                            ui,
                            pal,
                            config,
                            paths,
                                    windows_dark,
                            wallpaper_accent,
                            live_status,
                        );
                    });
                });
        });
        changed
    }

    fn render_add_choice_contents(&mut self, ui: &mut egui::Ui, pal: ThemePalette) {
        ui.vertical(|ui| {
            ui.label(
                RichText::new("What would you like to add?")
                    .strong()
                    .color(pal.ink),
            );
            ui.add_space(10.0);
            if ui
                .add_sized(
                    Vec2::new(334.0, 36.0),
                    egui::Button::new("Application or Browser (.exe / .lnk)"),
                )
                .clicked()
            {
                self.edit_modal = Some(EditTileModal::new_app(None));
                self.add_choice_open = false;
            }
            ui.add_space(6.0);
            if ui
                .add_sized(
                    Vec2::new(334.0, 36.0),
                    egui::Button::new("Non-Steam Game (Riot, Epic, Emulator, .exe)"),
                )
                .clicked()
            {
                self.edit_modal = Some(EditTileModal::new_game(None));
                self.add_choice_open = false;
            }
        });
    }

    fn render_picker_modal(&mut self, ctx: &egui::Context, pal: ThemePalette, in_viewport: bool) {
        let Some(picker) = &mut self.picker_modal else {
            return;
        };
        let outcome = if in_viewport {
            let mut out = PickerOutcome::None;
            let mut close_clicked = false;
            let title = picker.title();
            render_viewport_shell(ctx, pal, title, &mut close_clicked, |ui| {
                out = picker.show_contents(ui, ctx, pal);
            });
            if close_clicked && matches!(out, PickerOutcome::None) {
                out = PickerOutcome::Cancelled;
            }
            out
        } else {
            picker.show(ctx, pal)
        };
        match outcome {
            PickerOutcome::None => {}
            PickerOutcome::Cancelled => {
                self.picker_modal = None;
            }
            PickerOutcome::Picked {
                name,
                path,
                preview_image,
            } => {
                if let Some(modal) = &mut self.edit_modal {
                    modal.name = name;
                    modal.path = path;
                    if modal.is_game && !preview_image.is_empty() {
                        modal.icon = preview_image;
                        modal.status =
                            "Selected with cover artwork — click Save to apply.".to_string();
                    }
                }
                self.picker_modal = None;
            }
            PickerOutcome::RequestBrowseFile => {
                self.picker_modal = None;
                if let Some(picked) = rfd::FileDialog::new()
                    .add_filter("Executables & Shortcuts", &["exe", "lnk", "bat", "url"])
                    .pick_file()
                {
                    if let Some(modal) = &mut self.edit_modal {
                        if modal.name.trim().is_empty() {
                            if let Some(stem) = picked.file_stem().and_then(|s| s.to_str()) {
                                modal.name = stem.to_string();
                            }
                        }
                        modal.path = picked.to_string_lossy().into_owned();
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_tab_body(
        &mut self,
        ui: &mut egui::Ui,
        pal: ThemePalette,
        config: &mut LauncherConfig,
        paths: &AppPaths,
        windows_dark: bool,
        wallpaper_accent: Option<[u8; 3]>,
        live_status: &LiveStatus,
    ) -> bool {
        let mut changed = false;
        let s = &mut config.settings;

        match self.tab {
            SettingsTab::General => {
                section_card(ui, pal, "STARTUP & SYSTEM", |ui| {
                    if ui
                        .checkbox(&mut self.start_with_windows, "Start Koko with Windows")
                        .changed()
                    {
                        let _ = set_start_with_windows(self.start_with_windows);
                    }
                    changed |= ui
                        .checkbox(
                            &mut s.startup_animation_enabled,
                            "Smooth staggered entrance animation on startup",
                        )
                        .changed();
                    changed |= ui
                        .checkbox(
                            &mut s.eco_sleep_enabled,
                            "Pause launcher during fullscreen apps & games",
                        )
                        .changed();
                    changed |= ui
                        .checkbox(
                            &mut s.fill_autohide_taskbar,
                            "Fill auto-hidden taskbar space",
                        )
                        .changed();
                });

                section_card(ui, pal, "LAUNCHER", |ui| {
                    ui.horizontal(|ui| {
                        let (btn_bg, btn_border, btn_fg) = if pal.dark {
                            (
                                Color32::from_rgb(76, 29, 36),
                                Color32::from_rgb(153, 52, 64),
                                Color32::from_rgb(254, 202, 202),
                            )
                        } else {
                            (
                                Color32::from_rgb(254, 226, 226),
                                Color32::from_rgb(252, 165, 165),
                                Color32::from_rgb(185, 28, 28),
                            )
                        };
                        if ui
                            .add(
                                egui::Button::new(RichText::new("Close Koko Launcher").color(btn_fg))
                                    .fill(btn_bg)
                                    .stroke(Stroke::new(1.0_f32, btn_border)),
                            )
                            .clicked()
                        {
                            self.quit_requested = true;
                        }

                    });
                });
            }
            SettingsTab::Appearance => {
                section_card(ui, pal, "THEME & ACCENT COLORS", |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Settings theme:");
                        for (mode, label) in [
                            (SettingsTheme::Auto, "Auto (Windows)"),
                            (SettingsTheme::Light, "Light"),
                            (SettingsTheme::Dark, "Dark"),
                        ] {
                            if choice_chip(ui, pal, s.settings_theme == mode, label).clicked() {
                                s.settings_theme = mode;
                                changed = true;
                            }
                        }
                    });
                    ui.label(
                        RichText::new(format!(
                            "Windows system mode: {}",
                            if windows_dark { "Dark" } else { "Light" }
                        ))
                        .size(11.5)
                        .color(pal.muted_ink),
                    );
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Accent color:");
                        if choice_chip(ui, pal, s.sync_accent_with_wallpaper, "Sync with wallpaper")
                            .clicked()
                        {
                            s.sync_accent_with_wallpaper = true;
                            changed = true;
                        }
                        if choice_chip(ui, pal, !s.sync_accent_with_wallpaper, "Custom color")
                            .clicked()
                        {
                            s.sync_accent_with_wallpaper = false;
                            changed = true;
                        }
                    });

                    if s.sync_accent_with_wallpaper {
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            let (swatch_rect, _) =
                                ui.allocate_exact_size(Vec2::splat(16.0), egui::Sense::hover());
                            ui.painter().rect(
                                swatch_rect,
                                Rounding::same(4.0),
                                pal.accent,
                                Stroke::new(1.0_f32, pal.card_border),
                            );
                            ui.label(
                                RichText::new("Automatically follows your wallpaper / live wallpaper palette.")
                                    .size(11.5)
                                    .color(pal.muted_ink),
                            );
                        });
                    } else {
                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Pick color:");
                            let presets: [[u8; 3]; 8] = [
                                [37, 99, 235],
                                [99, 102, 241],
                                [139, 92, 246],
                                [236, 72, 153],
                                [244, 63, 94],
                                [245, 158, 11],
                                [16, 185, 129],
                                [6, 182, 212],
                            ];
                            for rgb in presets {
                                let c = Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
                                let selected = s.custom_accent_rgb == rgb;
                                let (rect, resp) =
                                    ui.allocate_exact_size(Vec2::splat(20.0), egui::Sense::click());
                                ui.painter().rect(
                                    rect,
                                    Rounding::same(5.0),
                                    c,
                                    Stroke::new(
                                        if selected { 2.0_f32 } else { 1.0_f32 },
                                        if selected { pal.ink } else { pal.card_border },
                                    ),
                                );
                                if resp.clicked() {
                                    s.custom_accent_rgb = rgb;
                                    changed = true;
                                }
                            }
                            if ui.color_edit_button_srgb(&mut s.custom_accent_rgb).changed() {
                                changed = true;
                            }
                            ui.label(
                                RichText::new(format!(
                                    "#{:02X}{:02X}{:02X}",
                                    s.custom_accent_rgb[0],
                                    s.custom_accent_rgb[1],
                                    s.custom_accent_rgb[2]
                                ))
                                .size(11.5)
                                .color(pal.muted_ink),
                            );
                        });
                    }
                });

                section_card(ui, pal, "DESKTOP OVERLAY & LAYOUT", |ui| {
                    changed |= ui
                        .add(
                            egui::Slider::new(&mut s.bg_brightness, -85..=50)
                                .text("Background brightness"),
                        )
                        .changed();
                    changed |= ui
                        .add(
                            egui::Slider::new(&mut s.ui_clarity, 0..=100)
                                .text("Interface scrim clarity (%)"),
                        )
                        .changed();
                    changed |= ui
                        .add(
                            egui::Slider::new(&mut s.surface_opacity, 0..=100)
                                .text("Surface opacity (%)"),
                        )
                        .changed();
                    ui.label(
                        RichText::new(
                            "Adjusts background opacity for the Hub Center, the '+' button, and Solid Matte app cards without changing the icons.",
                        )
                        .size(11.0)
                        .color(pal.muted_ink),
                    );
                    changed |= ui
                        .add(
                            egui::Slider::new(&mut s.taskbar_distance, 0..=300)
                                .text("Distance from taskbar (px)"),
                        )
                        .changed();
                    changed |= ui
                        .add(
                            egui::Slider::new(&mut s.icon_roundness, 0..=100)
                                .text("Icon corner curvature (%)"),
                        )
                        .changed();
                    ui.add_space(4.0);
                    let mut show_sep = !s.hide_separator;
                    if ui
                        .checkbox(
                            &mut show_sep,
                            "Show divider line between Applications and Games",
                        )
                        .changed()
                    {
                        s.hide_separator = !show_sep;
                        changed = true;
                    }
                });
            }
                        SettingsTab::LiveWallpaper => {
                if let Some(rx) = &self.live_gallery_thumb_rx {
                    match rx.try_recv() {
                        Ok((p, img_opt)) => {
                            self.live_gallery_loading.remove(&p);
                            if let Some(img) = img_opt {
                                let sz = [img.size[0] as u32, img.size[1] as u32];
                                let tex = ui.ctx().load_texture(
                                    format!("koko_gallery_thumb_{}", p),
                                    img,
                                    TextureOptions::LINEAR,
                                );
                                self.live_gallery_thumbnails.insert(p, (tex, sz));
                            }
                            self.live_gallery_thumb_rx = None;
                        }
                        Err(mpsc::TryRecvError::Disconnected) => {
                            self.live_gallery_thumb_rx = None;
                        }
                        Err(mpsc::TryRecvError::Empty) => {}
                    }
                }

                let mut gallery_files = Vec::new();
                if let Ok(entries) = std::fs::read_dir(&paths.live_wallpapers_dir) {
                    for entry in entries.flatten() {
                        let p = entry.path();
                        if p.is_file() {
                            if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
                                let low = ext.to_ascii_lowercase();
                                if matches!(
                                    low.as_str(),
                                    "mp4" | "webm" | "mkv" | "mov" | "avi" | "wmv" | "m4v"
                                ) {
                                    gallery_files.push(p);
                                }
                            }
                        }
                    }
                }
                gallery_files.sort();

                let mut picked_new_video = false;
                let mut manual_convert_requested = false;
                let mut cancel_transcode_requested = false;

                section_card(ui, pal, "LIVE WALLPAPER LIBRARY (STATIC THUMBNAILS)", |ui| {
                    if gallery_files.is_empty() {
                        ui.label(
                            RichText::new(
                                "No video wallpapers found in Koko's folder yet. Browse or save a video below.",
                            )
                            .size(11.5)
                            .color(pal.muted_ink),
                        );
                    } else {
                        ui.label(
                            RichText::new(
                                "Select any saved live wallpaper below to activate it instantly:",
                            )
                            .size(11.5)
                            .color(pal.muted_ink),
                        );
                        ui.add_space(6.0);

                        ui.horizontal_wrapped(|ui| {
                            let card_w = 148.0_f32;
                            let card_h = 132.0_f32;
                            for file_path in gallery_files {
                                let path_str = file_path.to_string_lossy().into_owned();
                                let file_name = file_path
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("Wallpaper")
                                    .to_string();
                                let is_active = s.live_wallpaper_path.trim() == path_str.trim();

                                if !self.live_gallery_thumbnails.contains_key(&path_str)
                                    && !self.live_gallery_loading.contains(&path_str)
                                    && self.live_gallery_thumb_rx.is_none()
                                {
                                    self.live_gallery_loading.insert(path_str.clone());
                                    let target_p = path_str.clone();
                                    let (tx, rx) = mpsc::channel();
                                    self.live_gallery_thumb_rx = Some(rx);
                                    let ctx_g = ui.ctx().clone();
                                    thread::spawn(move || {
                                        let ci = extract_video_thumbnail_rgba(&target_p, 256).map(
                                            |(w, h, rgba)| {
                                                ColorImage::from_rgba_unmultiplied(
                                                    [w as usize, h as usize],
                                                    &rgba,
                                                )
                                            },
                                        );
                                        let _ = tx.send((target_p, ci));
                                        ctx_g.request_repaint();
                                    });
                                }

                                let (card_rect, card_resp) = ui.allocate_exact_size(
                                    Vec2::new(card_w, card_h),
                                    egui::Sense::click(),
                                );
                                let card_fill = if is_active {
                                    pal.sidebar_fill
                                } else {
                                    pal.window_fill
                                };
                                let card_stroke = if is_active {
                                    Stroke::new(1.5_f32, pal.accent)
                                } else {
                                    Stroke::new(1.0_f32, pal.card_border)
                                };
                                let draw_rect = card_rect.shrink(1.0);
                                let painter = ui.painter();
                                painter.rect_filled(draw_rect, Rounding::same(8.0), card_fill);
                                painter.rect_stroke(draw_rect, Rounding::same(8.0), card_stroke);

                                let thumb_rect = Rect::from_min_max(
                                    card_rect.min + Vec2::new(8.0, 8.0),
                                    card_rect.min + Vec2::new(card_w - 8.0, 78.0),
                                );
                                painter.rect_filled(
                                    thumb_rect,
                                    Rounding::same(5.0),
                                    Color32::from_rgb(11, 15, 23),
                                );

                                if let Some((tex, _)) = self.live_gallery_thumbnails.get(&path_str) {
                                    painter.image(
                                        tex.id(),
                                        thumb_rect,
                                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                        Color32::WHITE,
                                    );
                                } else {
                                    painter.text(
                                        thumb_rect.center(),
                                        egui::Align2::CENTER_CENTER,
                                        "Loading…",
                                        egui::FontId::proportional(11.0),
                                        pal.muted_ink,
                                    );
                                }

                                let text_y = card_rect.min.y + 84.0;
                                painter.text(
                                    Pos2::new(card_rect.min.x + 8.0, text_y),
                                    egui::Align2::LEFT_TOP,
                                    file_name,
                                    egui::FontId::proportional(11.5),
                                    pal.ink,
                                );
                                let btn_y = text_y + 18.0;

                                let btn_label = if is_active { "Active" } else { "Select" };
                                let btn_rect = Rect::from_min_size(
                                    Pos2::new(card_rect.min.x + 8.0, btn_y),
                                    Vec2::new(card_w - 16.0, 22.0),
                                );
                                let btn_hovered = card_resp.hovered()
                                    && btn_rect.contains(
                                        ui.input(|i| i.pointer.hover_pos().unwrap_or_default()),
                                    );
                                let btn_clicked = card_resp.clicked()
                                    || (btn_hovered && ui.input(|i| i.pointer.primary_clicked()));

                                if btn_clicked {
                                    s.live_wallpaper_path = path_str.clone();
                                    s.live_wallpaper_enabled = true;
                                    changed = true;
                                }

                                let fill_b = if is_active {
                                    pal.accent
                                } else {
                                    pal.chip_idle_fill
                                };
                                let ink_b = if is_active {
                                    pal.accent_ink
                                } else {
                                    pal.ink
                                };
                                painter.rect_filled(btn_rect, Rounding::same(4.0), fill_b);
                                painter.text(
                                    btn_rect.center(),
                                    egui::Align2::CENTER_CENTER,
                                    btn_label,
                                    egui::FontId::proportional(11.0),
                                    ink_b,
                                );
                            }
                        });
                    }
                });

                section_card(ui, pal, "VIDEO WALLPAPER", |ui| {
                    changed |= ui
                        .checkbox(&mut s.live_wallpaper_enabled, "Enable video live wallpaper")
                        .changed();
                    ui.horizontal(|ui| {
                        ui.label("Video:");
                        if ui
                            .add(
                                egui::TextEdit::singleline(&mut s.live_wallpaper_path)
                                    .hint_text("Select .mp4 / .webm / .mkv")
                                    .desired_width(250.0),
                            )
                            .changed()
                        {
                            changed = true;
                        }
                        if ui.button("Browse…").clicked() {
                            if let Some(picked) = rfd::FileDialog::new()
                                .add_filter(
                                    "Video Wallpapers",
                                    &["mp4", "webm", "mkv", "mov", "avi", "wmv", "m4v"],
                                )
                                .pick_file()
                            {
                                s.live_wallpaper_path = picked.to_string_lossy().into_owned();
                                s.live_wallpaper_enabled = true;
                                self.live_auto_converted_path.clear();
                                picked_new_video = true;
                                changed = true;
                            }
                        }
                        if !s.live_wallpaper_path.is_empty() && ui.button("Clear").clicked() {
                            s.live_wallpaper_path.clear();
                            s.live_wallpaper_enabled = false;
                            self.live_probe_path.clear();
                            self.live_probe_size = None;
                            self.live_next_dest_preview = None;
                            self.live_auto_converted_path.clear();
                            changed = true;
                        }
                    });

                    ui.add_space(4.0);
                    let trimmed_path = s.live_wallpaper_path.trim().to_string();
                    let file_exists = !trimmed_path.is_empty() && Path::new(&trimmed_path).is_file();

                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "Koko folder: {}",
                                paths.live_wallpapers_dir.display()
                            ))
                            .size(11.0)
                            .color(pal.muted_ink),
                        );
                        if small_secondary_button(ui, pal, "Open folder").clicked() {
                            open_folder_in_explorer(&paths.live_wallpapers_dir);
                        }
                        if file_exists {
                            let src_p = Path::new(&trimmed_path);
                            let in_koko_numbered = src_p
                                .parent()
                                .is_some_and(|p| p == paths.live_wallpapers_dir)
                                && src_p
                                    .file_stem()
                                    .and_then(|st| st.to_str())
                                    .and_then(crate::live_wallpaper::parse_correlative_wallpaper_index)
                                    .is_some();
                            if !in_koko_numbered
                                && small_secondary_button(ui, pal, "Save copy to Koko").clicked()
                            {
                                match import_to_live_wallpapers_dir(
                                    &paths.live_wallpapers_dir,
                                    src_p,
                                ) {
                                    Ok(dest) => {
                                        let dest_str = dest.to_string_lossy().into_owned();
                                        let fname = dest
                                            .file_name()
                                            .and_then(|n| n.to_str())
                                            .unwrap_or("Live Wallpaper")
                                            .to_string();
                                        s.live_wallpaper_path = dest_str;
                                        self.live_probe_path.clear();
                                        self.live_next_dest_preview = None;
                                        self.status_banner =
                                            format!("Saved to Koko folder as {fname}.");
                                        changed = true;
                                    }
                                    Err(err) => {
                                        self.status_banner = err;
                                    }
                                }
                            }
                        }
                    });

                    ui.add_space(4.0);
                    if ui
                        .checkbox(
                            &mut s.live_wallpaper_convert_1080p30,
                            "Convert 4K to 1080p 30fps",
                        )
                        .changed()
                    {
                        if s.live_wallpaper_convert_1080p30 {
                            s.live_wallpaper_fps = 30;
                        }
                        changed = true;
                    }
                    ui.label(
                        RichText::new(
                            "Automatically creates a numbered 1080p 30fps copy in Koko's Live Wallpapers folder when a >1080p video is selected (built-in Windows transcoder, no external tools).",
                        )
                        .size(11.0)
                        .color(pal.muted_ink),
                    );

                    if file_exists {
                        if picked_new_video
                            || (trimmed_path != self.live_probe_path && self.live_probe_rx.is_none())
                        {
                            let probe_target = trimmed_path.clone();
                            let out_dir = paths.live_wallpapers_dir.clone();
                            let (tx, rx) = mpsc::channel();
                            self.live_probe_rx = Some(rx);
                            let ctx_p = ui.ctx().clone();
                            thread::spawn(move || {
                                let dims = probe_video_dimensions(Path::new(&probe_target));
                                let next_dest = next_live_wallpaper_path(&out_dir, "mp4");
                                let _ = tx.send((probe_target, dims, next_dest));
                                ctx_p.request_repaint();
                            });
                        }
                    }

                    let known_size = if self.live_probe_path == trimmed_path {
                        self.live_probe_size.or(live_status.video_size)
                    } else {
                        live_status.video_size
                    };

                    if let Some([w, h]) = known_size {
                        if is_above_1080p(w, h) {
                            let (tw, th) = fit_dims_1080p(w, h);
                            if s.live_wallpaper_convert_1080p30
                                && self.live_transcode.is_none()
                                && file_exists
                                && self.live_auto_converted_path != trimmed_path
                            {
                                self.live_auto_converted_path = trimmed_path.clone();
                                manual_convert_requested = true;
                            }

                            ui.add_space(6.0);
                            let dest_hint = self
                                .live_next_dest_preview
                                .as_ref()
                                .map(|p| p.display().to_string())
                                .unwrap_or_else(|| {
                                    paths
                                        .live_wallpapers_dir
                                        .join("Live Wallpaper 1.mp4")
                                        .display()
                                        .to_string()
                                });
                            egui::Frame::none()
                                .fill(pal.banner_fill)
                                .stroke(Stroke::new(1.0_f32, pal.banner_border))
                                .rounding(Rounding::same(7.0))
                                .inner_margin(egui::Margin::symmetric(10.0, 8.0))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "High resolution detected ({w}x{h} > 1080p). Video exceeds 1080p."
                                        ))
                                        .size(11.5)
                                        .strong()
                                        .color(pal.banner_ink),
                                    );
                                    ui.label(
                                        RichText::new(if s.live_wallpaper_convert_1080p30 {
                                            format!(
                                                "Koko converts it in the background to {tw}x{th} @ 30fps and saves it to: {dest_hint}"
                                            )
                                        } else {
                                            format!(
                                                "Enable 'Convert 4K to 1080p 30fps' to create a {tw}x{th} @ 30fps copy at: {dest_hint}"
                                            )
                                        })
                                        .size(11.0)
                                        .color(pal.muted_ink),
                                    );
                                    if self.live_transcode.is_none() && file_exists {
                                        ui.add_space(4.0);
                                        if small_secondary_button(
                                            ui,
                                            pal,
                                            "Convert to 1080p 30fps now",
                                        )
                                        .clicked()
                                        {
                                            manual_convert_requested = true;
                                        }
                                    }
                                });
                        }
                    }

                    if manual_convert_requested && self.live_transcode.is_none() && file_exists {
                        self.live_auto_converted_path = trimmed_path.clone();
                        let handle = start_1080p30_transcode(
                            PathBuf::from(&trimmed_path),
                            paths.live_wallpapers_dir.clone(),
                            ui.ctx().clone(),
                        );
                        self.live_transcode = Some(handle);
                    }

                    if let Some(tx_job) = &self.live_transcode {
                        ui.add_space(6.0);
                        let frac = tx_job.fraction();
                        let pct_txt = (frac * 100.0).round() as u32;
                        let dest_name = tx_job
                            .dest_path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("Live Wallpaper.mp4");
                        let bar_accent = wallpaper_accent
                            .map(|rgb| adapt_accent_for_theme(rgb, pal.dark))
                            .unwrap_or(pal.accent);

                        egui::Frame::none()
                            .fill(pal.chip_idle_fill)
                            .stroke(Stroke::new(1.0_f32, pal.card_border))
                            .rounding(Rounding::same(7.0))
                            .inner_margin(egui::Margin::symmetric(10.0, 8.0))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "Converting to 1080p 30fps ({pct_txt}%) → {dest_name}"
                                        ))
                                        .size(11.5)
                                        .strong()
                                        .color(pal.ink),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui.small_button("Cancel").clicked() {
                                                cancel_transcode_requested = true;
                                            }
                                        },
                                    );
                                });
                                ui.add_space(5.0);
                                let track_w = ui.available_width().max(80.0);
                                let (track_rect, _) = ui.allocate_exact_size(
                                    Vec2::new(track_w, 8.0),
                                    egui::Sense::hover(),
                                );
                                let p = ui.painter();
                                p.rect(
                                    track_rect,
                                    Rounding::same(4.0),
                                    pal.window_fill,
                                    Stroke::new(1.0_f32, pal.chip_idle_border),
                                );
                                let fill_w =
                                    (track_rect.width() * frac.max(0.02)).min(track_rect.width());
                                let fill_rect = Rect::from_min_size(
                                    track_rect.min,
                                    Vec2::new(fill_w, track_rect.height()),
                                );
                                p.rect_filled(fill_rect, Rounding::same(4.0), bar_accent);
                            });
                        ui.ctx().request_repaint_after(Duration::from_millis(120));
                    }

                    if cancel_transcode_requested {
                        if let Some(tx_job) = &self.live_transcode {
                            tx_job.request_cancel();
                        }
                    }

                    if s.live_wallpaper_enabled {
                        ui.add_space(4.0);
                        if let Some(err) = &live_status.error {
                            ui.label(
                                RichText::new(format!("Status: {err}"))
                                    .size(11.5)
                                    .color(Color32::from_rgb(239, 68, 68)),
                            );
                        } else if let Some([w, h]) = live_status.video_size {
                            ui.label(
                                RichText::new(format!(
                                    "Active · {w}x{h} · {} fps limit",
                                    if s.live_wallpaper_convert_1080p30 {
                                        30
                                    } else {
                                        s.live_wallpaper_fps.clamp(30, 60)
                                    }
                                ))
                                .size(11.5)
                                .color(pal.muted_ink),
                            );
                        } else if !s.live_wallpaper_path.trim().is_empty() {
                            ui.label(
                                RichText::new("Loading video stream…")
                                    .size(11.5)
                                    .color(pal.muted_ink),
                            );
                        }
                    }
                });

                section_card(ui, pal, "PLAYBACK & PERFORMANCE", |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Fit:");
                        for (fit, lbl) in [
                            (WallpaperFit::Cover, "Cover"),
                            (WallpaperFit::Contain, "Contain"),
                            (WallpaperFit::Stretch, "Stretch"),
                            (WallpaperFit::Center, "Center"),
                        ] {
                            if choice_chip(ui, pal, s.live_wallpaper_fit == fit, lbl).clicked() {
                                s.live_wallpaper_fit = fit;
                                changed = true;
                            }
                        }
                    });

                    let fps_locked = s.live_wallpaper_convert_1080p30;
                    if !fps_locked {
                        let snapped = if s.live_wallpaper_fps < 38 {
                            30
                        } else if s.live_wallpaper_fps < 53 {
                            45
                        } else {
                            60
                        };
                        if s.live_wallpaper_fps != snapped {
                            s.live_wallpaper_fps = snapped;
                        }
                    }
                    let displayed_fps = if fps_locked { 30 } else { s.live_wallpaper_fps };
                    ui.add_enabled_ui(!fps_locked, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label("FPS limit:");
                            for fps in [30u8, 45, 60] {
                                let label = format!("{fps}");
                                if choice_chip(ui, pal, displayed_fps == fps, &label).clicked() {
                                    s.live_wallpaper_fps = fps;
                                    changed = true;
                                }
                            }
                        });
                    });

                    ui.horizontal(|ui| {
                        let mute_lbl = if s.live_wallpaper_muted {
                            "Unmute"
                        } else {
                            "Mute"
                        };
                        if choice_chip(ui, pal, s.live_wallpaper_muted, mute_lbl).clicked() {
                            s.live_wallpaper_muted = !s.live_wallpaper_muted;
                            changed = true;
                        }
                        changed |= ui
                            .add(
                                egui::Slider::new(&mut s.live_wallpaper_volume, 0..=100)
                                    .text("Volume (%)"),
                            )
                            .changed();
                    });

                    changed |= ui
                        .checkbox(
                            &mut s.live_wallpaper_pause_hidden,
                            "Auto-pause video & sound when desktop is covered",
                        )
                        .changed();
                });
            }
            SettingsTab::HubCenter => {
                section_card(ui, pal, "HUB CENTER", |ui| {
                    ui.add_space(2.0);
                    changed |= ui
                        .add(
                            egui::Slider::new(&mut s.hub_icon_scale, 80..=150)
                                .suffix("%")
                                .text("Inner icons size"),
                        )
                        .changed();
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "Hub Center is the top-center floating navigation bar grouping Desktop peek, expandable Music controls, and Settings.",
                            )
                            .size(11.5)
                            .color(pal.muted_ink),
                        )
                        .wrap(),
                    );
                });

                section_card(ui, pal, "HUB MODULES", |ui| {
                    changed |= ui
                        .checkbox(
                            &mut s.show_music_player,
                            "Show expandable Music icon while playing",
                        )
                        .changed();
                });
            }
            SettingsTab::Applications => {
                section_card(ui, pal, "APPLICATIONS BAR", |ui| {
                    let mut show_apps = !s.hide_applications;
                    if ui.checkbox(&mut show_apps, "Show Applications bar").changed() {
                        s.hide_applications = !show_apps;
                        changed = true;
                    }
                    let mut show_names = !s.hide_applications_label;
                    if ui
                        .checkbox(&mut show_names, "Show application names")
                        .changed()
                    {
                        s.hide_applications_label = !show_names;
                        changed = true;
                    }
                    changed |= ui
                        .add(
                            egui::Slider::new(&mut s.app_icon_size, 16..=80).text("Icon size (px)"),
                        )
                        .changed();
                    changed |= ui
                        .checkbox(
                            &mut s.app_two_rows,
                            "Dual application rows",
                        )
                        .changed();
                    changed |= ui
                        .checkbox(
                            &mut s.app_dock_centered,
                            "Center applications dock",
                        )
                        .changed();
                });

                section_card(ui, pal, "ICON STYLE & BACKDROP", |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Icon colors:");
                        if choice_chip(
                            ui,
                            pal,
                            s.app_icon_style == IconColorStyle::Color,
                            "Original",
                        )
                        .clicked()
                        {
                            s.app_icon_style = IconColorStyle::Color;
                            changed = true;
                        }
                        if choice_chip(
                            ui,
                            pal,
                            s.app_icon_style == IconColorStyle::Monochrome,
                            "Monochrome",
                        )
                        .clicked()
                        {
                            s.app_icon_style = IconColorStyle::Monochrome;
                            changed = true;
                        }
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label("Card background:");
                        if choice_chip(ui, pal, !s.app_icon_glass_bg, "Matched color").clicked() {
                            s.app_icon_glass_bg = false;
                            changed = true;
                        }
                        if choice_chip(ui, pal, s.app_icon_glass_bg, "Solid Matte").clicked()
                        {
                            s.app_icon_glass_bg = true;
                            changed = true;
                        }
                    });
                    if s.app_icon_glass_bg {
                        ui.add_space(2.0);
                        ui.add(
                            egui::Label::new(
                                RichText::new(
                                    "Uses a neutral Solid Matte card matching the Hub and '+' button, following your Surface opacity setting.",
                                )
                                .size(11.5)
                                .color(pal.muted_ink),
                            )
                            .wrap(),
                        );
                    } else {
                        ui.add_space(4.0);
                        changed |= ui
                            .checkbox(
                                &mut s.matched_color_transparent,
                                "Transparent Matched color tiles",
                            )
                            .changed();
                        ui.add_space(2.0);
                        ui.add(
                            egui::Label::new(
                                RichText::new(
                                    "Off by default so Matched color tiles stay solid opaque. Enable to apply Surface opacity (%) to Matched color tiles as well.",
                                )
                                .size(11.0)
                                .color(pal.muted_ink),
                            )
                            .wrap(),
                        );
                    }
                    ui.add_space(6.0);
                    changed |= ui
                        .checkbox(
                            &mut s.auto_stylize_icons,
                            "Auto-stylize app icons (experimental)",
                        )
                        .changed();
                    ui.add_space(2.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "Stylizes app icons into crisp white glyphs (preserving internal seams & cutouts) without flood-fill or hardcoded app lists. In Solid Matte mode cards stay neutral matte matching the Hub & '+'; in Matched color mode each card uses the app's solid color (or transparent if enabled above).",
                            )
                            .size(11.0)
                            .color(pal.muted_ink),
                        )
                        .wrap(),
                    );
                    ui.add_space(8.0);
                    if ui.button("Add Application…").clicked() {
                        self.edit_modal = Some(EditTileModal::new_app(None));
                    }
                });
            }
            SettingsTab::Games => {
                section_card(ui, pal, "GAMES LAYOUT", |ui| {
                    let mut show_games = !s.hide_games;
                    if ui.checkbox(&mut show_games, "Show Games dock").changed() {
                        s.hide_games = !show_games;
                        changed = true;
                    }
                    changed |= ui
                        .add(
                            egui::Slider::new(&mut s.game_cover_width, 150..=340)
                                .text("Cover width (px)"),
                        )
                        .changed();
                    changed |= ui
                        .add(
                            egui::Slider::new(&mut s.game_hover_zoom, 0..=30)
                                .text("Hover zoom (%)"),
                        )
                        .changed();
                    changed |= ui
                        .add(
                            egui::Slider::new(&mut s.game_visible_limit, 0..=30)
                                .text("Max games shown (0 = All)"),
                        )
                        .changed();
                });

                section_card(ui, pal, "STEAM & NON-STEAM LIBRARY", |ui| {
                    let busy = self.job_rx.is_some();
                    ui.add_enabled_ui(!busy, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            if ui.button("Detect installed Steam games").clicked() {
                                let existing = config.steam_games.clone();
                                let covers_dir = paths.covers_dir.clone();
                                let (tx, rx) = mpsc::channel();
                                self.job_rx = Some(rx);
                                self.status_banner =
                                    "Scanning local Steam library folders…".to_string();
                                thread::spawn(move || {
                                    let res = import_new_steam_games(&existing, &covers_dir);
                                    let _ = tx.send(BackgroundJobResult::SteamScan {
                                        detected_count: res.detected_count,
                                        added: res.added_items,
                                    });
                                });
                            }

                            if ui.button("Find covers for Steam games").clicked() {
                                let games: Vec<(usize, String, String)> = config
                                    .steam_games
                                    .iter()
                                    .enumerate()
                                    .filter(|(_, g)| g.path.to_ascii_lowercase().starts_with("steam://"))
                                    .map(|(i, g)| (i, g.name.clone(), g.path.clone()))
                                    .collect();
                                let total_non_steam =
                                    config.steam_games.len().saturating_sub(games.len());
                                let covers_dir = paths.covers_dir.clone();
                                let (tx, rx) = mpsc::channel();
                                self.job_rx = Some(rx);
                                self.status_banner = "Downloading Steam covers…".to_string();
                                thread::spawn(move || {
                                    let mut updated = Vec::new();
                                    let mut missed = total_non_steam;
                                    for (idx, name, path) in games {
                                        if let Some(cover) =
                                            fetch_steam_cover(&name, &path, &covers_dir, true)
                                        {
                                            updated.push((idx, cover));
                                        } else {
                                            missed += 1;
                                        }
                                    }
                                    let _ = tx.send(BackgroundJobResult::CoversUpdated {
                                        updated,
                                        missed,
                                    });
                                });
                            }

                            if ui.button("Add Non-Steam Game…").clicked() {
                                self.edit_modal = Some(EditTileModal::new_game(None));
                            }
                        });
                    });
                });
            }
            SettingsTab::Music => {
                section_card(ui, pal, "NOW PLAYING WIDGET", |ui| {
                    changed |= ui
                        .checkbox(&mut s.show_music_player, "Show Now Playing widget")
                        .changed();
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "Docked in Hub Center — appears smoothly while music is playing and expands the full widget on hover.",
                            )
                            .size(11.5)
                            .color(pal.muted_ink),
                        )
                        .wrap(),
                    );
                });
            }
            SettingsTab::Controller => {
                section_card(ui, pal, "GAMEPAD NAVIGATION & AUDIO", |ui| {
                    changed |= ui
                        .checkbox(
                            &mut s.controller_enabled,
                            "Desktop XInput controller navigation",
                        )
                        .changed();
                    changed |= ui
                        .checkbox(
                            &mut s.controller_sound_enabled,
                            "Play controller connection & focus sounds",
                        )
                        .changed();
                    ui.add_enabled_ui(s.controller_enabled, |ui| {
                        changed |= ui
                            .checkbox(
                                &mut s.controller_reorder_enabled,
                                "Hold 'A' button to reorder games in the Games bar",
                            )
                            .changed();
                    });
                });

                section_card(ui, pal, "STATUS & INDICATORS", |ui| {
                    if ui.button("Preview connect icon & sound").clicked() {
                        self.preview_controller_requested = true;
                    }
                });
            }
            SettingsTab::Hidden => {
                section_card(ui, pal, "HIDDEN APPLICATIONS & GAMES", |ui| {
                    let mut restore_app: Option<usize> = None;
                    let mut delete_app: Option<usize> = None;
                    let mut any_hidden = false;
                    for (i, item) in config.apps.iter().enumerate().filter(|(_, x)| x.hidden) {
                        any_hidden = true;
                        ui.horizontal(|ui| {
                            ui.label(format!("{} (App)", item.name));
                            if ui.small_button("Show").clicked() {
                                restore_app = Some(i);
                            }
                            if ui.small_button("Delete").clicked() {
                                delete_app = Some(i);
                            }
                        });
                    }
                    if let Some(i) = restore_app {
                        config.apps[i].hidden = false;
                        changed = true;
                    }
                    if let Some(i) = delete_app {
                        config.apps.remove(i);
                        changed = true;
                    }

                    let mut restore_game: Option<usize> = None;
                    let mut delete_game: Option<usize> = None;
                    for (i, item) in config
                        .steam_games
                        .iter()
                        .enumerate()
                        .filter(|(_, x)| x.hidden)
                    {
                        any_hidden = true;
                        ui.horizontal(|ui| {
                            ui.label(format!("{} (Game)", item.name));
                            if ui.small_button("Show").clicked() {
                                restore_game = Some(i);
                            }
                            if ui.small_button("Delete").clicked() {
                                delete_game = Some(i);
                            }
                        });
                    }
                    if let Some(i) = restore_game {
                        config.steam_games[i].hidden = false;
                        changed = true;
                    }
                    if let Some(i) = delete_game {
                        config.steam_games.remove(i);
                        changed = true;
                    }

                    if !any_hidden {
                        ui.label(
                            RichText::new("No hidden items right now.")
                                .size(12.0)
                                .color(pal.muted_ink),
                        );
                    }
                });
            }
        }
        changed
    }

    fn render_edit_modal(
        &mut self,
        ctx: &egui::Context,
        config: &mut LauncherConfig,
        paths: &AppPaths,
        visuals: &egui::Visuals,
        pal: ThemePalette,
    ) -> bool {
        self.render_edit_modal_inner(ctx, config, paths, visuals, pal, false)
    }

    fn render_edit_modal_viewport(
        &mut self,
        ctx: &egui::Context,
        config: &mut LauncherConfig,
        paths: &AppPaths,
        visuals: &egui::Visuals,
        pal: ThemePalette,
    ) -> bool {
        self.render_edit_modal_inner(ctx, config, paths, visuals, pal, true)
    }

    fn render_edit_modal_inner(
        &mut self,
        ctx: &egui::Context,
        config: &mut LauncherConfig,
        paths: &AppPaths,
        visuals: &egui::Visuals,
        pal: ThemePalette,
        in_viewport: bool,
    ) -> bool {
        let mut changed = false;
        let mut close_modal = false;
        let mut save_modal = false;

        let Some(modal) = &mut self.edit_modal else {
            return false;
        };

        let mut open_picker = false;
        let is_game = modal.is_game;
        let title = if is_game {
            "Configure Game"
        } else {
            "Configure Application"
        };
        let draw_body = |ui: &mut egui::Ui| {
            ui.set_style(egui::Style {
                visuals: visuals.clone(),
                ..Default::default()
            });

                ui.horizontal(|ui| {
                    ui.label("Path:");
                    ui.add(egui::TextEdit::singleline(&mut modal.path).desired_width(215.0));
                    if ui.button("Pick Installed…").clicked() {
                        open_picker = true;
                    }
                    if ui.button("Browse…").clicked() {
                        if let Some(picked) = rfd::FileDialog::new()
                            .add_filter("Executables & Shortcuts", &["exe", "lnk", "bat", "url"])
                            .pick_file()
                        {
                            if modal.name.trim().is_empty() {
                                if let Some(stem) = picked.file_stem().and_then(|s| s.to_str()) {
                                    modal.name = stem.to_string();
                                }
                            }
                            modal.path = picked.to_string_lossy().into_owned();
                        }
                    }
                    if !modal.is_game {
                        ui.menu_button("Browsers", |ui| {
                            for (bname, bpath) in discover_browsers() {
                                if ui.button(&bname).clicked() {
                                    modal.name = bname;
                                    modal.path = bpath;
                                    ui.close_menu();
                                }
                            }
                        });
                    }
                });

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.label("Name:");
                    ui.text_edit_singleline(&mut modal.name);
                    if modal.is_game {
                        if modal.searching_cover {
                            ui.spinner();
                        }
                        if ui
                            .add_enabled(
                                !modal.searching_cover,
                                egui::Button::new(RichText::new("Find cover *").color(pal.ink))
                                    .fill(pal.chip_idle_fill)
                                    .stroke(Stroke::new(1.0_f32, pal.chip_idle_border))
                                    .rounding(Rounding::same(6.0)),
                            )
                            .clicked()
                        {
                            let name = modal.name.trim().to_string();
                            if name.is_empty() {
                                modal.status = "Enter the exact game name first.".to_string();
                            } else {
                                modal.searching_cover = true;
                                modal.status = format!("Searching Steam catalog for {name}…");
                                let covers_dir = paths.covers_dir.clone();
                                let (tx, rx) = mpsc::channel();
                                self.job_rx = Some(rx);
                                let ctx_bg = ctx.clone();
                                thread::spawn(move || {
                                    let found = fetch_steam_cover(&name, "", &covers_dir, true);
                                    let _ = tx.send(BackgroundJobResult::SingleCoverFound(found));
                                    ctx_bg.request_repaint();
                                });
                            }
                        }
                    }
                });

                if modal.is_game {
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "* Searches Steam's catalog by name — works for games from Epic, GOG, or any launcher as long as the exact title exists on Steam.",
                            )
                            .size(11.5)
                            .color(pal.muted_ink),
                        )
                        .wrap(),
                    );
                }

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.label(if modal.is_game {
                        "Manual cover:"
                    } else {
                        "Icon:"
                    });
                    ui.text_edit_singleline(&mut modal.icon);
                    if ui.button("Choose…").clicked() {
                        if let Some(picked) = rfd::FileDialog::new()
                            .add_filter("Images", &["png", "jpg", "jpeg", "webp", "ico", "bmp"])
                            .pick_file()
                        {
                            modal.icon = picked.to_string_lossy().into_owned();
                            if modal.is_game {
                                modal.status =
                                    "Manual cover ready — click Save to keep a copy in Koko."
                                        .to_string();
                            }
                        }
                    }
                });

                if modal.is_game {
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "Koko saves a copy in Documents\\Koko\\custom_covers when you save — you can safely delete your original image file afterwards.",
                            )
                            .size(11.5)
                            .color(pal.muted_ink),
                        )
                        .wrap(),
                    );
                }

                if !modal.status.is_empty() {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(&modal.status)
                            .size(11.5)
                            .color(pal.accent),
                    );
                }

                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if accent_button(ui, pal, "Save").clicked() {
                            save_modal = true;
                        }
                        if secondary_button(ui, pal, "Cancel").clicked() {
                            close_modal = true;
                        }
                    });
                });
        };

        if in_viewport {
            let mut close_clicked = false;
            render_viewport_shell(ctx, pal, title, &mut close_clicked, draw_body);
            if close_clicked {
                close_modal = true;
            }
        } else {
            egui::Window::new(RichText::new(title).size(15.0).strong().color(pal.ink))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .fixed_size(Vec2::new(560.0, if is_game { 336.0 } else { 252.0 }))
                .frame(opaque_frame(pal))
                .show(ctx, draw_body);
        }

        if open_picker {
            self.picker_modal = Some(CatalogPickerModal::new(is_game));
        }

        if save_modal {
            if let Some(modal) = self.edit_modal.take() {
                let name = if modal.name.trim().is_empty() {
                    "Untitled".to_string()
                } else {
                    modal.name.trim().to_string()
                };
                let stored_path =
                    persist_shortcut_in_koko(modal.path.trim(), &name, &paths.shortcuts_dir);
                let dest_dir = if modal.is_game {
                    &paths.custom_covers_dir
                } else {
                    &paths.icons_dir
                };
                let stored_icon = if modal.icon.trim().is_empty() {
                    String::new()
                } else {
                    copy_asset_to_dir(Path::new(modal.icon.trim()), dest_dir, &name)
                };
                let existing_lp = if modal.is_game {
                    modal
                        .edit_index
                        .and_then(|i| config.steam_games.get(i))
                        .and_then(|g| g.last_played)
                } else {
                    None
                };
                let existing_row = if modal.is_game {
                    0
                } else {
                    modal
                        .edit_index
                        .and_then(|i| config.apps.get(i))
                        .map(|a| a.row)
                        .unwrap_or(0)
                };
                let item = TileItem {
                    name,
                    path: stored_path,
                    icon: stored_icon,
                    hidden: false,
                    last_played: existing_lp,
                    row: existing_row,
                };
                if modal.is_game {
                    if let Some(idx) = modal.edit_index {
                        if let Some(existing) = config.steam_games.get_mut(idx) {
                            *existing = item;
                        }
                    } else {
                        config.steam_games.push(item);
                    }
                } else if let Some(idx) = modal.edit_index {
                    if let Some(existing) = config.apps.get_mut(idx) {
                        *existing = item;
                    }
                } else {
                    config.apps.push(item);
                }
                changed = true;
            }
        } else if close_modal {
            self.edit_modal = None;
        }
        changed
    }
}

fn render_viewport_shell(
    ctx: &egui::Context,
    pal: ThemePalette,
    title: &str,
    close_clicked: &mut bool,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    egui::CentralPanel::default()
        .frame(egui::Frame::none().fill(Color32::TRANSPARENT))
        .show(ctx, |ui| {
            let full_rect = ui.max_rect();
            let round = Rounding::same(12.0);
            ui.painter().rect_filled(full_rect, round, pal.window_fill);
            ui.painter().rect_stroke(
                full_rect.shrink(0.5),
                round,
                Stroke::new(1.0_f32, pal.window_border),
            );
            let inner_rect = full_rect.shrink(16.0);
            let mut body_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(inner_rect)
                    .layout(egui::Layout::top_down(egui::Align::Min)),
            );
            let header_h = 26.0;
            let (header_rect, _) = body_ui.allocate_exact_size(
                Vec2::new(inner_rect.width(), header_h),
                egui::Sense::hover(),
            );
            let close_rect = Rect::from_center_size(
                egui::Pos2::new(header_rect.max.x - 12.0, header_rect.center().y),
                Vec2::splat(22.0),
            );
            let drag_rect = Rect::from_min_max(
                header_rect.min,
                egui::Pos2::new((close_rect.min.x - 6.0).max(header_rect.min.x + 1.0), header_rect.max.y),
            );
            let drag_resp = body_ui.interact(
                drag_rect,
                egui::Id::new(("koko_vp_drag", title)),
                egui::Sense::click_and_drag(),
            );
            if drag_resp.drag_started() {
                ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
            body_ui.painter().text(
                header_rect.center(),
                egui::Align2::CENTER_CENTER,
                title,
                egui::FontId::proportional(15.0),
                pal.ink,
            );
            let close_resp = body_ui.interact(
                close_rect,
                egui::Id::new(("koko_vp_close", title)),
                egui::Sense::click(),
            );
            if close_resp.hovered() {
                body_ui.painter().rect_filled(
                    close_rect,
                    Rounding::same(5.0),
                    pal.chip_idle_fill,
                );
            }
            let x_col = if close_resp.hovered() { pal.ink } else { pal.muted_ink };
            let c = close_rect.center();
            let d = 4.5_f32;
            body_ui.painter().line_segment(
                [egui::Pos2::new(c.x - d, c.y - d), egui::Pos2::new(c.x + d, c.y + d)],
                Stroke::new(1.5_f32, x_col),
            );
            body_ui.painter().line_segment(
                [egui::Pos2::new(c.x - d, c.y + d), egui::Pos2::new(c.x + d, c.y - d)],
                Stroke::new(1.5_f32, x_col),
            );
            if close_resp.clicked() {
                *close_clicked = true;
            }
            body_ui.painter().line_segment(
                [
                    egui::Pos2::new(header_rect.min.x, header_rect.max.y + 3.0),
                    egui::Pos2::new(header_rect.max.x, header_rect.max.y + 3.0),
                ],
                Stroke::new(1.0_f32, pal.card_border),
            );
            body_ui.add_space(8.0);
            add_contents(&mut body_ui);
        });
}
