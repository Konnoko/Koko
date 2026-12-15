use crate::catalog::{scan_steam_catalog, scan_system_catalog, CatalogItem, CatalogKind};
use crate::config::{AppPaths, LauncherConfig, SettingsTheme, SurfaceStyle, TileItem};
use crate::steam::fetch_steam_cover;
use crate::ui::settings::{
    accent_button, apply_settings_style, choice_chip, opaque_frame, secondary_button,
    section_card, small_secondary_button, ThemePalette,
};
use crate::windows_api::extract_file_icon_rgba;
use eframe::egui::{
    self, Color32, ColorImage, FontId, Pos2, Rect, RichText, Rounding, Sense, Stroke,
    TextureHandle, TextureOptions, Vec2,
};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

pub struct CatalogVisualCache {
    textures: HashMap<String, Option<TextureHandle>>,
    requested: HashSet<String>,
    req_tx: Sender<(String, String, bool)>,
    res_rx: Receiver<(String, Option<ColorImage>)>,
}

impl CatalogVisualCache {
    pub fn new(ctx: &egui::Context) -> Self {
        let (req_tx, req_rx) = mpsc::channel::<(String, String, bool)>();
        let (res_tx, res_rx) = mpsc::channel::<(String, Option<ColorImage>)>();
        let ctx_bg = ctx.clone();

        thread::spawn(move || {
            while let Ok((key, preview_path, is_cover)) = req_rx.recv() {
                let img = decode_catalog_visual(&key, &preview_path, is_cover);
                let _ = res_tx.send((key, img));
                ctx_bg.request_repaint();
            }
        });

        Self {
            textures: HashMap::new(),
            requested: HashSet::new(),
            req_tx,
            res_rx,
        }
    }

    pub fn poll(&mut self, ctx: &egui::Context) {
        while let Ok((key, img_opt)) = self.res_rx.try_recv() {
            let tex = img_opt.map(|img| {
                ctx.load_texture(format!("koko_cat_{key}"), img, TextureOptions::LINEAR)
            });
            self.textures.insert(key, tex);
        }
    }

    pub fn texture_for(&mut self, item: &CatalogItem) -> Option<&TextureHandle> {
        let key = item.path.clone();
        if !self.requested.contains(&key) {
            self.requested.insert(key.clone());
            let is_cover = !item.preview_image.is_empty();
            let _ = self
                .req_tx
                .send((key.clone(), item.preview_image.clone(), is_cover));
        }
        self.textures.get(&key).and_then(|o| o.as_ref())
    }

    pub fn refresh_steam_preview(&mut self, path: &str, preview_image: &str) {
        self.textures.remove(path);
        let _ = self
            .req_tx
            .send((path.to_string(), preview_image.to_string(), true));
    }
}

fn decode_catalog_visual(path: &str, preview_image: &str, is_cover: bool) -> Option<ColorImage> {
    if !preview_image.is_empty() && Path::new(preview_image).is_file() {
        if let Ok(img) = image::open(preview_image) {
            let resized = if is_cover {
                let sw = img.width().max(1) as f32;
                let sh = img.height().max(1) as f32;
                let scale = (420.0 / sw).max(200.0 / sh);
                if scale < 0.96 {
                    let nw = ((sw * scale).round() as u32).max(420);
                    let nh = ((sh * scale).round() as u32).max(200);
                    img.resize_exact(nw, nh, image::imageops::FilterType::Lanczos3)
                } else {
                    img
                }
            } else if img.width() > 128 || img.height() > 128 {
                img.resize(128, 128, image::imageops::FilterType::Lanczos3)
            } else {
                img
            };
            let rgba = resized.to_rgba8();
            return Some(ColorImage::from_rgba_unmultiplied(
                [rgba.width() as usize, rgba.height() as usize],
                rgba.as_raw(),
            ));
        }
    }

    let (w, h, pixels) = extract_file_icon_rgba(path)?;
    if w == 0 || h == 0 {
        return None;
    }
    if w > 72 || h > 72 {
        if let Some(buf) = image::RgbaImage::from_raw(w, h, pixels) {
            let resized = image::imageops::resize(&buf, 64, 64, image::imageops::FilterType::Lanczos3);
            return Some(ColorImage::from_rgba_unmultiplied([64, 64], resized.as_raw()));
        }
        return None;
    }
    Some(ColorImage::from_rgba_unmultiplied(
        [w as usize, h as usize],
        &pixels,
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerFilter {
    Games,
    Applications,
    All,
}

pub struct CatalogPickerModal {
    pub for_game: bool,
    pub filter: PickerFilter,
    pub search: String,
    catalog: Vec<CatalogItem>,
    loaded: bool,
    scan_rx: Option<Receiver<Vec<CatalogItem>>>,
    visuals: Option<CatalogVisualCache>,
}

pub enum PickerOutcome {
    None,
    Cancelled,
    Picked {
        name: String,
        path: String,
        preview_image: String,
    },
    RequestBrowseFile,
}

impl CatalogPickerModal {
    pub fn new(for_game: bool) -> Self {
        Self {
            for_game,
            filter: if for_game {
                PickerFilter::Games
            } else {
                PickerFilter::Applications
            },
            search: String::new(),
            catalog: Vec::new(),
            loaded: false,
            scan_rx: None,
            visuals: None,
        }
    }

    fn ensure_started(&mut self, ctx: &egui::Context) {
        if self.visuals.is_none() {
            self.visuals = Some(CatalogVisualCache::new(ctx));
        }
        if !self.loaded && self.scan_rx.is_none() {
            let (tx, rx) = mpsc::channel();
            self.scan_rx = Some(rx);
            let ctx_bg = ctx.clone();
            thread::spawn(move || {
                let mut all = scan_system_catalog();
                all.extend(scan_steam_catalog());
                let _ = tx.send(all);
                ctx_bg.request_repaint();
            });
        }
        if let Some(rx) = &self.scan_rx {
            if let Ok(items) = rx.try_recv() {
                self.catalog = items;
                self.loaded = true;
                self.scan_rx = None;
            }
        }
        if let Some(vc) = &mut self.visuals {
            vc.poll(ctx);
        }
    }

    pub fn show(&mut self, ctx: &egui::Context, pal: ThemePalette) -> PickerOutcome {
        self.ensure_started(ctx);

        let mut outcome = PickerOutcome::None;
        let mut open = true;
        let title = if self.for_game {
            "Pick Installed Game or Shortcut"
        } else {
            "Pick Installed Application or Shortcut"
        };

        egui::Window::new(RichText::new(title).size(15.0).strong().color(pal.ink))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(660.0, 470.0))
            .frame(opaque_frame(pal))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.search)
                            .hint_text("Search programs, games, or shortcuts…")
                            .desired_width(250.0),
                    );
                    if choice_chip(ui, pal, self.filter == PickerFilter::Games, "Games").clicked() {
                        self.filter = PickerFilter::Games;
                    }
                    if choice_chip(
                        ui,
                        pal,
                        self.filter == PickerFilter::Applications,
                        "Programs",
                    )
                    .clicked()
                    {
                        self.filter = PickerFilter::Applications;
                    }
                    if choice_chip(ui, pal, self.filter == PickerFilter::All, "All Shortcuts")
                        .clicked()
                    {
                        self.filter = PickerFilter::All;
                    }
                });
                ui.add_space(8.0);

                if !self.loaded {
                    ui.vertical_centered(|ui| {
                        ui.add_space(130.0);
                        ui.spinner();
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new("Scanning installed apps, games & Start Menu shortcuts…")
                                .color(pal.muted_ink),
                        );
                    });
                } else {
                    let q = self.search.trim().to_ascii_lowercase();
                    let filtered: Vec<CatalogItem> = self
                        .catalog
                        .iter()
                        .filter(|item| {
                            let kind_ok = match self.filter {
                                PickerFilter::Games => {
                                    matches!(
                                        item.kind,
                                        CatalogKind::NonSteamGame | CatalogKind::SteamGame
                                    )
                                }
                                PickerFilter::Applications => {
                                    item.kind == CatalogKind::Application
                                }
                                PickerFilter::All => true,
                            };
                            if !kind_ok {
                                return false;
                            }
                            if q.is_empty() {
                                return true;
                            }
                            item.name.to_ascii_lowercase().contains(&q)
                                || item.source.to_ascii_lowercase().contains(&q)
                        })
                        .cloned()
                        .collect();

                    egui::ScrollArea::vertical()
                        .id_salt("catalog_picker_scroll")
                        .max_height(352.0)
                        .show(ui, |ui| {
                            if filtered.is_empty() {
                                ui.add_space(60.0);
                                ui.vertical_centered(|ui| {
                                    ui.label(
                                        RichText::new(
                                            "No matching items in this filter. Try 'All Shortcuts' or click Browse File… below.",
                                        )
                                        .color(pal.muted_ink),
                                    );
                                });
                            } else {
                                let vc = self.visuals.as_mut();
                                if let Some(vc) = vc {
                                    if let Some(chosen) =
                                        paint_catalog_grid(ui, pal, &filtered, vc, None, 3, false)
                                    {
                                        outcome = PickerOutcome::Picked {
                                            name: chosen.name,
                                            path: chosen.path,
                                            preview_image: chosen.preview_image,
                                        };
                                    }
                                }
                            }
                        });
                }

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if secondary_button(ui, pal, "Not here? Browse file (.exe / .lnk)...").clicked() {
                        outcome = PickerOutcome::RequestBrowseFile;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if secondary_button(ui, pal, "Cancel").clicked() {
                            outcome = PickerOutcome::Cancelled;
                        }
                    });
                });
            });

        if !open && matches!(outcome, PickerOutcome::None) {
            outcome = PickerOutcome::Cancelled;
        }
        outcome
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WizardStep {
    SteamGames,
    NonSteamGames,
    Programs,
    Customize,
}

pub struct OnboardingWizard {
    step: WizardStep,

    steam_asked: bool,
    steam_scanning: bool,
    steam_items: Vec<CatalogItem>,
    selected_steam: HashSet<String>,
    steam_rx: Option<Receiver<Vec<CatalogItem>>>,
    steam_cover_rx: Option<Receiver<(String, String)>>,

    system_scanning: bool,
    system_items: Vec<CatalogItem>,
    selected_non_steam: HashSet<String>,
    selected_apps: HashSet<String>,
    system_rx: Option<Receiver<Vec<CatalogItem>>>,

    show_all_for_games: bool,
    search_games: String,
    search_apps: String,
    visuals: Option<CatalogVisualCache>,
}

pub enum OnboardingAction {
    Running,
    Completed { fetch_missing_covers_for_steam: bool },
}

impl OnboardingWizard {
    pub fn new(_config: &LauncherConfig) -> Self {
        Self {
            step: WizardStep::SteamGames,
            steam_asked: false,
            steam_scanning: false,
            steam_items: Vec::new(),
            selected_steam: HashSet::new(),
            steam_rx: None,
            steam_cover_rx: None,
            system_scanning: false,
            system_items: Vec::new(),
            selected_non_steam: HashSet::new(),
            selected_apps: HashSet::new(),
            system_rx: None,
            show_all_for_games: false,
            search_games: String::new(),
            search_apps: String::new(),
            visuals: None,
        }
    }

    fn start_steam_scan(&mut self, ctx: &egui::Context, covers_dir: &Path) {
        self.steam_asked = true;
        self.steam_scanning = true;
        let (tx, rx) = mpsc::channel();
        self.steam_rx = Some(rx);
        let ctx_bg = ctx.clone();
        let covers_dir = covers_dir.to_path_buf();
        let (cov_tx, cov_rx) = mpsc::channel::<(String, String)>();
        self.steam_cover_rx = Some(cov_rx);

        thread::spawn(move || {
            let mut items = scan_steam_catalog();
            let mut jobs: Vec<(String, String, String, String)> = Vec::with_capacity(items.len());
            for item in &mut items {
                let local_fb = std::mem::take(&mut item.preview_image);
                let safe = crate::steam::sanitize_filename(if item.name.is_empty() {
                    "cover"
                } else {
                    &item.name
                });
                let cached_cover = covers_dir.join(format!("{safe}.jpg"));
                if cached_cover.is_file() {
                    item.preview_image = cached_cover.to_string_lossy().into_owned();
                } else {
                    jobs.push((
                        item.name.clone(),
                        item.path.clone(),
                        item.path.clone(),
                        local_fb,
                    ));
                }
            }
            let _ = tx.send(items);
            ctx_bg.request_repaint();

            // Download official Steam Store capsules (capsule_616x353.jpg) matching Python launcher
            let worker_count = 4usize.min(jobs.len().max(1));
            let shared_jobs = std::sync::Arc::new(std::sync::Mutex::new(jobs.into_iter()));
            let mut handles = Vec::with_capacity(worker_count);
            for _ in 0..worker_count {
                let q = std::sync::Arc::clone(&shared_jobs);
                let cdir = covers_dir.clone();
                let tx_c = cov_tx.clone();
                let ctx_w = ctx_bg.clone();
                handles.push(thread::spawn(move || loop {
                    let next = {
                        let Ok(mut guard) = q.lock() else {
                            break;
                        };
                        guard.next()
                    };
                    let Some((name, path, key, local_fb)) = next else {
                        break;
                    };
                    if let Some(cover) = fetch_steam_cover(&name, &path, &cdir, false) {
                        let _ = tx_c.send((key, cover));
                        ctx_w.request_repaint();
                    } else if !local_fb.is_empty() {
                        let _ = tx_c.send((key, local_fb));
                        ctx_w.request_repaint();
                    }
                }));
            }
            for h in handles {
                let _ = h.join();
            }
        });
    }

    fn ensure_system_scan(&mut self, ctx: &egui::Context) {
        if !self.system_items.is_empty() || self.system_scanning {
            return;
        }
        self.system_scanning = true;
        let (tx, rx) = mpsc::channel();
        self.system_rx = Some(rx);
        let ctx_bg = ctx.clone();
        thread::spawn(move || {
            let items = scan_system_catalog();
            let _ = tx.send(items);
            ctx_bg.request_repaint();
        });
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if self.visuals.is_none() {
            self.visuals = Some(CatalogVisualCache::new(ctx));
        }
        if let Some(rx) = &self.steam_rx {
            if let Ok(items) = rx.try_recv() {
                self.selected_steam = items.iter().map(|i| i.path.clone()).collect();
                self.steam_items = items;
                self.steam_scanning = false;
                self.steam_rx = None;
            }
        }
        if let Some(rx) = &self.steam_cover_rx {
            while let Ok((path, cover)) = rx.try_recv() {
                if let Some(item) = self.steam_items.iter_mut().find(|i| i.path == path) {
                    item.preview_image = cover.clone();
                }
                if let Some(vc) = &mut self.visuals {
                    vc.refresh_steam_preview(&path, &cover);
                }
            }
        }
        if let Some(rx) = &self.system_rx {
            if let Ok(items) = rx.try_recv() {
                // Pre-select installed browsers + popular apps cleanly
                for item in &items {
                    if item.kind == CatalogKind::Application
                        && matches!(
                            item.source.as_str(),
                            "Browser" | "Installed"
                        )
                    {
                        self.selected_apps.insert(item.path.clone());
                    }
                }
                self.system_items = items;
                self.system_scanning = false;
                self.system_rx = None;
            }
        }
        if let Some(vc) = &mut self.visuals {
            vc.poll(ctx);
        }
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        config: &mut LauncherConfig,
        paths: &AppPaths,
        dark_mode: bool,
        accent: Color32,
    ) -> OnboardingAction {
        self.poll(ctx);

        // Apply live preview choices during onboarding
        let eff_dark = match config.settings.settings_theme {
            SettingsTheme::Auto => dark_mode,
            SettingsTheme::Light => false,
            SettingsTheme::Dark => true,
        };
        let pal = ThemePalette::build(eff_dark, accent);
        let prev_style = apply_settings_style(
            ctx,
            pal,
            Vec2::new(8.0, 8.0),
            Vec2::new(12.0, 6.0),
        );

        let mut finish = false;
        let step_idx = match self.step {
            WizardStep::SteamGames => 1,
            WizardStep::NonSteamGames => 2,
            WizardStep::Programs => 3,
            WizardStep::Customize => 4,
        };

        egui::Window::new(
            RichText::new("Koko Setup Guide")
                .size(16.0)
                .strong()
                .color(pal.ink),
        )
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
        .fixed_size(Vec2::new(720.0, 520.0))
        .frame(opaque_frame(pal))
        .show(ctx, |ui| {
            // Step indicator bar
            ui.horizontal(|ui| {
                for (n, label) in [
                    (1, "1. Steam Games"),
                    (2, "2. Non-Steam Games"),
                    (3, "3. Applications"),
                    (4, "4. Customize"),
                ] {
                    let active = step_idx == n;
                    let done = step_idx > n;
                    let col = if active {
                        pal.accent
                    } else if done {
                        pal.ink
                    } else {
                        pal.muted_ink
                    };
                    ui.label(RichText::new(label).size(12.0).strong().color(col));
                    if n < 4 {
                        ui.label(RichText::new("·").color(pal.muted_ink));
                    }
                }
            });
            ui.add_space(10.0);

            match self.step {
                WizardStep::SteamGames => {
                    ui.label(
                        RichText::new("Auto-detect Steam games?")
                            .size(18.0)
                            .strong()
                            .color(pal.ink),
                    );
                    ui.label(
                        RichText::new("Koko can scan your local Steam libraries and load game artwork automatically.")
                            .size(12.5)
                            .color(pal.muted_ink),
                    );
                    ui.add_space(10.0);

                    if !self.steam_asked {
                        ui.add_space(36.0);
                        ui.horizontal(|ui| {
                            if accent_button(ui, pal, "Auto-detect Steam games").clicked() {
                                self.start_steam_scan(ctx, &paths.covers_dir);
                            }
                            if secondary_button(ui, pal, "No, skip Steam").clicked() {
                                self.ensure_system_scan(ctx);
                                self.step = WizardStep::NonSteamGames;
                            }
                        });
                    } else if self.steam_scanning {
                        ui.vertical_centered(|ui| {
                            ui.add_space(120.0);
                            ui.spinner();
                            ui.add_space(8.0);
                            ui.label(RichText::new("Scanning Steam libraries…").color(pal.muted_ink));
                        });
                    } else {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!(
                                    "{} detected · {} selected",
                                    self.steam_items.len(),
                                    self.selected_steam.len()
                                ))
                                .size(12.5)
                                .color(pal.muted_ink),
                            );
                            if !self.steam_items.is_empty() {
                                if small_secondary_button(ui, pal, "Select all").clicked() {
                                    self.selected_steam =
                                        self.steam_items.iter().map(|i| i.path.clone()).collect();
                                }
                                if small_secondary_button(ui, pal, "Clear").clicked() {
                                    self.selected_steam.clear();
                                }
                            }
                        });
                        ui.add_space(6.0);

                        egui::ScrollArea::vertical()
                            .id_salt("onb_steam_scroll")
                            .max_height(312.0)
                            .show(ui, |ui| {
                                if self.steam_items.is_empty() {
                                    ui.add_space(70.0);
                                    ui.vertical_centered(|ui| {
                                        ui.label(
                                            RichText::new("No installed Steam games were found on this PC.")
                                                .color(pal.muted_ink),
                                        );
                                    });
                                } else if let Some(vc) = &mut self.visuals {
                                    if let Some(toggled) = paint_catalog_grid(
                                        ui,
                                        pal,
                                        &self.steam_items,
                                        vc,
                                        Some(&self.selected_steam),
                                        3,
                                        true,
                                    ) {
                                        if !self.selected_steam.remove(&toggled.path) {
                                            self.selected_steam.insert(toggled.path);
                                        }
                                    }
                                }
                            });
                    }

                    if self.steam_asked && !self.steam_scanning {
                        ui.add_space(10.0);
                    } else {
                        let foot_pad = (ui.available_height() - 36.0).max(10.0);
                        ui.add_space(foot_pad);
                    }
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if accent_button(ui, pal, "Continue").clicked() {
                                self.ensure_system_scan(ctx);
                                self.step = WizardStep::NonSteamGames;
                            }
                        });
                    });
                }

                WizardStep::NonSteamGames => {
                    self.ensure_system_scan(ctx);
                    ui.label(
                        RichText::new("Add Non-Steam Games")
                            .size(18.0)
                            .strong()
                            .color(pal.ink),
                    );
                    ui.label(
                        RichText::new("Pick Epic, Riot, GOG, or desktop game shortcuts — or browse manually if a game isn't listed.")
                            .size(12.5)
                            .color(pal.muted_ink),
                    );
                    ui.add_space(8.0);

                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.search_games)
                                .hint_text("Filter games or shortcuts…")
                                .desired_width(220.0),
                        );
                        if choice_chip(ui, pal, !self.show_all_for_games, "Detected Games").clicked()
                        {
                            self.show_all_for_games = false;
                        }
                        if choice_chip(ui, pal, self.show_all_for_games, "All Shortcuts").clicked()
                        {
                            self.show_all_for_games = true;
                        }
                        if secondary_button(ui, pal, "Browse file...").clicked() {
                            if let Some(picked) = rfd::FileDialog::new()
                                .add_filter("Games & Shortcuts", &["exe", "lnk", "url", "bat"])
                                .pick_file()
                            {
                                let path_str = picked.to_string_lossy().into_owned();
                                let name = picked
                                    .file_stem()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or("Game")
                                    .to_string();
                                if !self.system_items.iter().any(|i| i.path == path_str) {
                                    self.system_items.insert(
                                        0,
                                        CatalogItem {
                                            name,
                                            path: path_str.clone(),
                                            preview_image: String::new(),
                                            kind: CatalogKind::NonSteamGame,
                                            source: "Selected".to_string(),
                                        },
                                    );
                                }
                                self.selected_non_steam.insert(path_str);
                            }
                        }
                    });
                    ui.add_space(8.0);

                    if self.system_scanning {
                        ui.vertical_centered(|ui| {
                            ui.add_space(110.0);
                            ui.spinner();
                            ui.add_space(8.0);
                            ui.label(RichText::new("Scanning installed games & shortcuts…").color(pal.muted_ink));
                        });
                    } else {
                        let q = self.search_games.trim().to_ascii_lowercase();
                        let list: Vec<CatalogItem> = self
                            .system_items
                            .iter()
                            .filter(|i| {
                                let kind_ok = self.show_all_for_games
                                    || i.kind == CatalogKind::NonSteamGame
                                    || self.selected_non_steam.contains(&i.path);
                                kind_ok
                                    && (q.is_empty() || i.name.to_ascii_lowercase().contains(&q))
                            })
                            .cloned()
                            .collect();

                        egui::ScrollArea::vertical()
                            .id_salt("onb_nonsteam_scroll")
                            .max_height(308.0)
                            .show(ui, |ui| {
                                if list.is_empty() {
                                    ui.add_space(65.0);
                                    ui.vertical_centered(|ui| {
                                        ui.label(
                                            RichText::new(
                                                "No extra game shortcuts auto-detected. Switch to 'All Shortcuts' or click 'Browse file…'.",
                                            )
                                            .color(pal.muted_ink),
                                        );
                                    });
                                } else if let Some(vc) = &mut self.visuals {
                                    if let Some(toggled) = paint_catalog_grid(
                                        ui,
                                        pal,
                                        &list,
                                        vc,
                                        Some(&self.selected_non_steam),
                                        3,
                                        false,
                                    ) {
                                        if !self.selected_non_steam.remove(&toggled.path) {
                                            self.selected_non_steam.insert(toggled.path);
                                        }
                                    }
                                }
                            });
                    }

                    let foot_pad = (ui.available_height() - 36.0).max(10.0);
                    ui.add_space(foot_pad);
                    ui.horizontal(|ui| {
                        if secondary_button(ui, pal, "Back").clicked() {
                            self.step = WizardStep::SteamGames;
                        }
                        ui.label(
                            RichText::new(format!(
                                "{} non-Steam · {} Steam selected",
                                self.selected_non_steam.len(),
                                self.selected_steam.len()
                            ))
                            .size(12.0)
                            .color(pal.muted_ink),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if accent_button(ui, pal, "Continue").clicked() {
                                self.step = WizardStep::Programs;
                            }
                        });
                    });
                }

                WizardStep::Programs => {
                    self.ensure_system_scan(ctx);
                    ui.label(
                        RichText::new("Select Applications & Shortcuts")
                            .size(18.0)
                            .strong()
                            .color(pal.ink),
                    );
                    ui.label(
                        RichText::new("Choose the browsers, apps, and Start Menu or Desktop shortcuts you want on your dock.")
                            .size(12.5)
                            .color(pal.muted_ink),
                    );
                    ui.add_space(8.0);

                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.search_apps)
                                .hint_text("Search applications & shortcuts…")
                                .desired_width(260.0),
                        );
                        if small_secondary_button(ui, pal, "Clear").clicked() {
                            self.selected_apps.clear();
                        }
                        if secondary_button(ui, pal, "Browse file...").clicked() {
                            if let Some(picked) = rfd::FileDialog::new()
                                .add_filter("Applications & Shortcuts", &["exe", "lnk", "url", "bat"])
                                .pick_file()
                            {
                                let path_str = picked.to_string_lossy().into_owned();
                                let name = picked
                                    .file_stem()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or("App")
                                    .to_string();
                                if !self.system_items.iter().any(|i| i.path == path_str) {
                                    self.system_items.insert(
                                        0,
                                        CatalogItem {
                                            name,
                                            path: path_str.clone(),
                                            preview_image: String::new(),
                                            kind: CatalogKind::Application,
                                            source: "Selected".to_string(),
                                        },
                                    );
                                }
                                self.selected_apps.insert(path_str);
                            }
                        }
                    });
                    ui.add_space(8.0);

                    if self.system_scanning {
                        ui.vertical_centered(|ui| {
                            ui.add_space(110.0);
                            ui.spinner();
                            ui.add_space(8.0);
                            ui.label(RichText::new("Scanning installed programs…").color(pal.muted_ink));
                        });
                    } else {
                        let q = self.search_apps.trim().to_ascii_lowercase();
                        let list: Vec<CatalogItem> = self
                            .system_items
                            .iter()
                            .filter(|i| {
                                !self.selected_non_steam.contains(&i.path)
                                    && (i.kind == CatalogKind::Application
                                        || self.selected_apps.contains(&i.path))
                                    && (q.is_empty() || i.name.to_ascii_lowercase().contains(&q))
                            })
                            .cloned()
                            .collect();

                        egui::ScrollArea::vertical()
                            .id_salt("onb_apps_scroll")
                            .max_height(308.0)
                            .show(ui, |ui| {
                                if let Some(vc) = &mut self.visuals {
                                    if let Some(toggled) = paint_catalog_grid(
                                        ui,
                                        pal,
                                        &list,
                                        vc,
                                        Some(&self.selected_apps),
                                        3,
                                        false,
                                    ) {
                                        if !self.selected_apps.remove(&toggled.path) {
                                            self.selected_apps.insert(toggled.path);
                                        }
                                    }
                                }
                            });
                    }

                    let foot_pad = (ui.available_height() - 36.0).max(10.0);
                    ui.add_space(foot_pad);
                    ui.horizontal(|ui| {
                        if secondary_button(ui, pal, "Back").clicked() {
                            self.step = WizardStep::NonSteamGames;
                        }
                        ui.label(
                            RichText::new(format!(
                                "{} apps · {} games selected",
                                self.selected_apps.len(),
                                self.selected_steam.len() + self.selected_non_steam.len()
                            ))
                            .size(12.0)
                            .color(pal.muted_ink),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if accent_button(ui, pal, "Continue").clicked() {
                                self.step = WizardStep::Customize;
                            }
                        });
                    });
                }

                WizardStep::Customize => {
                    ui.label(
                        RichText::new("Customize Koko's Look & Feel")
                            .size(18.0)
                            .strong()
                            .color(pal.ink),
                    );
                    ui.label(
                        RichText::new("Adjust your colors, surface style, and desktop layout. Everything previews live and can be changed anytime in Settings.")
                            .size(12.5)
                            .color(pal.muted_ink),
                    );
                    ui.add_space(8.0);

                    egui::ScrollArea::vertical()
                        .id_salt("onb_customize_scroll")
                        .max_height(352.0)
                        .show(ui, |ui| {
                            let s = &mut config.settings;

                            section_card(ui, pal, "THEME & ACCENT COLORS", |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label("Settings theme:");
                                    for (t, lbl) in [
                                        (SettingsTheme::Auto, "Auto (Windows)"),
                                        (SettingsTheme::Light, "Light"),
                                        (SettingsTheme::Dark, "Dark"),
                                    ] {
                                        if choice_chip(ui, pal, s.settings_theme == t, lbl).clicked() {
                                            s.settings_theme = t;
                                        }
                                    }
                                });
                                ui.add_space(6.0);
                                ui.horizontal_wrapped(|ui| {
                                    ui.label("Accent color:");
                                    if choice_chip(ui, pal, s.sync_accent_with_wallpaper, "Sync with wallpaper")
                                        .clicked()
                                    {
                                        s.sync_accent_with_wallpaper = true;
                                    }
                                    if choice_chip(ui, pal, !s.sync_accent_with_wallpaper, "Custom color")
                                        .clicked()
                                    {
                                        s.sync_accent_with_wallpaper = false;
                                    }
                                });
                                if !s.sync_accent_with_wallpaper {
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
                                                ui.allocate_exact_size(Vec2::splat(20.0), Sense::click());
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
                                            }
                                        }
                                        ui.color_edit_button_srgb(&mut s.custom_accent_rgb);
                                    });
                                }
                            });

                            section_card(ui, pal, "SURFACE STYLE & HUB", |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label("Visual style:");
                                    for (style, label) in [
                                        (SurfaceStyle::FrostedAcrylic, "Frosted Acrylic"),
                                        (SurfaceStyle::SolidMatte, "Solid Matte"),
                                    ] {
                                        if choice_chip(ui, pal, s.surface_style == style, label).clicked() {
                                            s.surface_style = style;
                                        }
                                    }
                                });
                                ui.add_space(4.0);
                                ui.checkbox(&mut s.top_hub_enabled, "Enable Top Center Hub bar");
                                ui.checkbox(
                                    &mut s.app_icon_glass_bg,
                                    "Apply glass card backdrop behind application icons",
                                );
                            });

                            section_card(ui, pal, "DESKTOP OVERLAY & LIVE WALLPAPER", |ui| {
                                ui.add(
                                    egui::Slider::new(&mut s.bg_brightness, -85..=50)
                                        .text("Background brightness"),
                                );
                                ui.add(
                                    egui::Slider::new(&mut s.ui_clarity, 0..=100)
                                        .text("Interface scrim clarity (%)"),
                                );
                                ui.add(
                                    egui::Slider::new(&mut s.taskbar_distance, 0..=300)
                                        .text("Distance from taskbar (px)"),
                                );
                                ui.add(
                                    egui::Slider::new(&mut s.icon_roundness, 0..=100)
                                        .text("Icon corner curvature (%)"),
                                );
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
                                }
                                ui.add_space(6.0);
                                ui.horizontal_wrapped(|ui| {
                                    ui.label("Live Wallpaper:");
                                    if secondary_button(ui, pal, "Choose video…").clicked() {
                                        if let Some(picked) = rfd::FileDialog::new()
                                            .add_filter("Videos", &["mp4", "webm", "mkv", "mov", "avi", "wmv"])
                                            .pick_file()
                                        {
                                            s.live_wallpaper_path =
                                                picked.to_string_lossy().into_owned();
                                            s.live_wallpaper_enabled = true;
                                        }
                                    }
                                    if !s.live_wallpaper_path.is_empty() {
                                        if small_secondary_button(ui, pal, "Disable").clicked() {
                                            s.live_wallpaper_enabled = false;
                                            s.live_wallpaper_path.clear();
                                        }
                                        let file_label = Path::new(&s.live_wallpaper_path)
                                            .file_name()
                                            .and_then(|n| n.to_str())
                                            .unwrap_or(&s.live_wallpaper_path);
                                        ui.label(
                                            RichText::new(file_label)
                                                .size(11.5)
                                                .color(pal.muted_ink),
                                        );
                                    }
                                });
                            });
                        });

                    let foot_pad = (ui.available_height() - 36.0).max(10.0);
                    ui.add_space(foot_pad);
                    ui.horizontal(|ui| {
                        if secondary_button(ui, pal, "Back").clicked() {
                            self.step = WizardStep::Programs;
                        }
                        ui.label(
                            RichText::new(format!(
                                "{} apps · {} games ready",
                                self.selected_apps.len(),
                                self.selected_steam.len() + self.selected_non_steam.len()
                            ))
                            .size(12.0)
                            .color(pal.muted_ink),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if accent_button(ui, pal, "Finish & Open Koko").clicked() {
                                finish = true;
                            }
                        });
                    });
                }
            }
        });

        ctx.set_style(prev_style);

        if finish {
            config.settings.onboarding_completed = true;

            let mut existing_game_paths: HashSet<String> = config
                .steam_games
                .iter()
                .map(|g| g.path.to_ascii_lowercase())
                .collect();
            let mut needs_cover_fetch = false;

            for item in &self.steam_items {
                if self.selected_steam.contains(&item.path)
                    && existing_game_paths.insert(item.path.to_ascii_lowercase())
                {
                    let is_downloaded_cover = !item.preview_image.is_empty()
                        && Path::new(&item.preview_image).starts_with(&paths.covers_dir);
                    let icon = if is_downloaded_cover {
                        item.preview_image.clone()
                    } else {
                        needs_cover_fetch = true;
                        String::new()
                    };
                    config.steam_games.push(TileItem {
                        name: item.name.clone(),
                        path: item.path.clone(),
                        icon,
                        hidden: false,
                        last_played: None,
                    });
                }
            }

            for item in &self.system_items {
                if self.selected_non_steam.contains(&item.path)
                    && existing_game_paths.insert(item.path.to_ascii_lowercase())
                {
                    config.steam_games.push(TileItem {
                        name: item.name.clone(),
                        path: item.path.clone(),
                        icon: String::new(),
                        hidden: false,
                        last_played: None,
                    });
                }
            }

            let mut existing_app_paths: HashSet<String> = config
                .apps
                .iter()
                .map(|a| a.path.to_ascii_lowercase())
                .collect();
            for item in &self.system_items {
                if self.selected_apps.contains(&item.path)
                    && existing_app_paths.insert(item.path.to_ascii_lowercase())
                {
                    config.apps.push(TileItem {
                        name: item.name.clone(),
                        path: item.path.clone(),
                        icon: String::new(),
                        hidden: false,
                        last_played: None,
                    });
                }
            }

            let _ = config.save(&paths.config_file);
            return OnboardingAction::Completed {
                fetch_missing_covers_for_steam: needs_cover_fetch,
            };
        }

        OnboardingAction::Running
    }
}

fn paint_catalog_grid(
    ui: &mut egui::Ui,
    pal: ThemePalette,
    items: &[CatalogItem],
    vc: &mut CatalogVisualCache,
    selected: Option<&HashSet<String>>,
    cols: usize,
    wide_cover: bool,
) -> Option<CatalogItem> {
    let mut clicked_item: Option<CatalogItem> = None;
    let gap = 8.0_f32;
    let avail = ui.available_width().max(240.0);
    let card_w = ((avail - gap * (cols as f32 - 1.0)) / cols as f32).floor();
    let card_h = if wide_cover { 108.0 } else { 62.0 };

    for row in items.chunks(cols) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for item in row {
                let is_sel = selected.is_some_and(|s| s.contains(&item.path));
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(card_w, card_h), Sense::click());
                let hov = resp.hovered();

                let fill = if is_sel {
                    if pal.dark {
                        Color32::from_rgb(40, 42, 46)
                    } else {
                        Color32::from_rgb(232, 240, 254)
                    }
                } else if hov {
                    pal.chip_idle_fill
                } else {
                    pal.card_fill
                };
                let stroke = if is_sel {
                    Stroke::new(1.8_f32, pal.accent)
                } else if hov {
                    Stroke::new(1.2_f32, pal.accent)
                } else {
                    Stroke::new(1.0_f32, pal.card_border)
                };
                ui.painter().rect(rect, Rounding::same(9.0), fill, stroke);

                if ui.is_rect_visible(rect.expand(240.0)) {
                    let tex = vc.texture_for(item).cloned();
                    if wide_cover {
                        let thumb = Rect::from_min_size(
                            Pos2::new(rect.min.x + 8.0, rect.min.y + 8.0),
                            Vec2::new(rect.width() - 16.0, 68.0),
                        );
                        if let Some(t) = tex {
                            egui::Image::new(egui::load::SizedTexture::new(t.id(), thumb.size()))
                                .uv(super::cover_crop_uv(t.size(), thumb.size()))
                                .rounding(Rounding::same(6.0))
                                .paint_at(ui, thumb);
                        } else {
                            ui.painter().rect_filled(
                                thumb,
                                Rounding::same(6.0),
                                pal.chip_idle_fill,
                            );
                            let initial = item.name.chars().next().unwrap_or('G').to_string();
                            ui.painter().text(
                                thumb.center(),
                                egui::Align2::CENTER_CENTER,
                                initial,
                                FontId::proportional(20.0),
                                pal.muted_ink,
                            );
                        }
                        let name_rect = Rect::from_min_max(
                            Pos2::new(rect.min.x + 8.0, thumb.max.y + 4.0),
                            Pos2::new(rect.max.x - 28.0, rect.max.y - 4.0),
                        );
                        ui.painter().with_clip_rect(name_rect).text(
                            Pos2::new(name_rect.min.x, name_rect.center().y),
                            egui::Align2::LEFT_CENTER,
                            &item.name,
                            FontId::proportional(12.0),
                            pal.ink,
                        );
                    } else {
                        let icon_rect = Rect::from_min_size(
                            Pos2::new(rect.min.x + 10.0, rect.center().y - 18.0),
                            Vec2::splat(36.0),
                        );
                        if let Some(t) = tex {
                            egui::Image::new(egui::load::SizedTexture::new(t.id(), icon_rect.size()))
                                .rounding(Rounding::same(7.0))
                                .paint_at(ui, icon_rect);
                        } else {
                            ui.painter().rect_filled(
                                icon_rect,
                                Rounding::same(7.0),
                                pal.chip_idle_fill,
                            );
                            let initial = item.name.chars().next().unwrap_or('A').to_string();
                            ui.painter().text(
                                icon_rect.center(),
                                egui::Align2::CENTER_CENTER,
                                initial,
                                FontId::proportional(15.0),
                                pal.muted_ink,
                            );
                        }
                        let text_left = icon_rect.max.x + 9.0;
                        let text_right = if selected.is_some() {
                            rect.max.x - 28.0
                        } else {
                            rect.max.x - 8.0
                        };
                        let clip = Rect::from_min_max(
                            Pos2::new(text_left, rect.min.y + 8.0),
                            Pos2::new(text_right.max(text_left + 10.0), rect.max.y - 8.0),
                        );
                        let tp = ui.painter().with_clip_rect(clip);
                        tp.text(
                            Pos2::new(text_left, rect.center().y - 7.0),
                            egui::Align2::LEFT_CENTER,
                            &item.name,
                            FontId::proportional(12.5),
                            pal.ink,
                        );
                        tp.text(
                            Pos2::new(text_left, rect.center().y + 9.0),
                            egui::Align2::LEFT_CENTER,
                            &item.source,
                            FontId::proportional(10.5),
                            pal.muted_ink,
                        );
                    }

                    if selected.is_some() {
                        let badge_c = if wide_cover {
                            Pos2::new(rect.max.x - 16.0, rect.max.y - 15.0)
                        } else {
                            Pos2::new(rect.max.x - 16.0, rect.center().y)
                        };
                        if is_sel {
                            ui.painter().circle_filled(badge_c, 7.5, pal.accent);
                            let check_stroke = Stroke::new(1.8_f32, pal.accent_ink);
                            ui.painter().line_segment(
                                [
                                    badge_c + Vec2::new(-3.2, 0.2),
                                    badge_c + Vec2::new(-0.7, 2.7),
                                ],
                                check_stroke,
                            );
                            ui.painter().line_segment(
                                [
                                    badge_c + Vec2::new(-0.7, 2.7),
                                    badge_c + Vec2::new(3.5, -2.5),
                                ],
                                check_stroke,
                            );
                        } else {
                            ui.painter().circle_stroke(
                                badge_c,
                                7.0,
                                Stroke::new(1.2_f32, pal.card_border),
                            );
                        }
                    }
                }

                if resp.clicked() {
                    clicked_item = Some(item.clone());
                }
            }
        });
        ui.add_space(gap);
    }
    clicked_item
}
