pub mod controller_notice;
pub mod onboarding;
pub mod settings;

use crate::accent::{
    adapt_accent_for_theme, extract_accent_from_image_file, smooth_lerp_rgb, DEFAULT_ACCENT,
};
use crate::audio::{play_sound, SoundKind};
use crate::config::{
    AppPaths, IconColorStyle, LauncherConfig, MusicPosition, SettingsTheme, SurfaceStyle,
    TileItem, WallpaperFit,
};
use crate::live_wallpaper::LiveWallpaperEngine;
use crate::media::{read_system_media, send_media_command, MediaCommand, MediaInfo};
use crate::steam::fetch_steam_cover;
use crate::weather::{fetch_weather, WeatherData, WeatherIconKind};
use crate::windows_api::{
    apply_rounded_corners_by_title, current_windows_wallpaper_path, desktop_in_front,
    extract_file_icon_rgba, is_fullscreen_busy, is_taskbar_autohide, is_windows_dark_theme,
    launch_target, pin_overlay_to_bottom_now, restore_desktop_icons_on_exit,
    set_desktop_icons_visible, set_overlay_pill_region, set_taskbar_visible,
    sync_overlay_bottom_pin, taskbar_work_insets_px, trim_working_set,
};
use crate::xinput_pad::{
    XboxPad, PAD_A, PAD_B, PAD_DIRECTIONS, PAD_DOWN, PAD_LEFT, PAD_RIGHT, PAD_UP,
};
use controller_notice::{load_embedded_png_icon_for_px, HUB_GAMEPAD_PNG};

const HUB_HOME_DESKTOP_PNG: &[u8] = include_bytes!("../../assets/hub_icons/hub_home_desktop.png");
const HUB_HOME_KOKO_PNG: &[u8] = include_bytes!("../../assets/hub_icons/hub_home_koko.png");
const HUB_SETTINGS_PNG: &[u8] = include_bytes!("../../assets/hub_icons/hub_settings.png");
const HUB_MUSIC_PNG: &[u8] = include_bytes!("../../assets/hub_icons/hub_music.png");
const HUB_WX_CLEAR_PNG: &[u8] = include_bytes!("../../assets/hub_icons/hub_wx_clear.png");
const HUB_WX_PARTLY_PNG: &[u8] = include_bytes!("../../assets/hub_icons/hub_wx_partly.png");
const HUB_WX_CLOUDY_PNG: &[u8] = include_bytes!("../../assets/hub_icons/hub_wx_cloudy.png");
const HUB_WX_RAIN_PNG: &[u8] = include_bytes!("../../assets/hub_icons/hub_wx_rain.png");
const HUB_WX_SNOW_PNG: &[u8] = include_bytes!("../../assets/hub_icons/hub_wx_snow.png");
const HUB_WX_STORM_PNG: &[u8] = include_bytes!("../../assets/hub_icons/hub_wx_storm.png");
const HUB_WX_FOG_PNG: &[u8] = include_bytes!("../../assets/hub_icons/hub_wx_fog.png");
use eframe::egui::{
    self, Color32, ColorImage, FontId, Pos2, Rect, Rounding, Sense, Stroke, TextureHandle,
    TextureOptions, Vec2,
};
use onboarding::{OnboardingAction, OnboardingWizard};
use settings::{BackgroundJobResult, EditTileModal, OpaqueSettingsState};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::{self, Thread};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FocusSection {
    Apps,
    Games,
}

#[derive(Clone)]
struct AppIconEntry {
    rest_tex: TextureHandle,
    tex: TextureHandle,
    rest_px: u32,
    bg: Color32,
    full_bleed: bool,
}

#[derive(Clone)]
struct DragReorderState {
    section: FocusSection,
    src_row: u8,
    src_idx: usize,
    name: String,
    path: String,
    icon: String,
    ghost_app: Option<AppIconEntry>,
    grab_offset: Vec2,
    card_size: Vec2,
    hover_target_row: u8,
    hover_target_idx: Option<usize>,
}

struct DeferredGameTilePaint {
    idx: usize,
    name: String,
    icon: String,
    draw_rect: Rect,
    round: f32,
    game_alpha: f32,
    hov_t: f32,
    focused: bool,
    pad_grabbed: bool,
    is_dragged_src: bool,
    near_view: bool,
    zoom_ratio: f32,
}

#[derive(Clone, Copy)]
struct HorizontalFade {
    clip_min_x: f32,
    clip_max_x: f32,
    left_end: f32,
    right_start: f32,
    left_strength: f32,
    right_strength: f32,
}

impl HorizontalFade {
    fn from_strip(strip_rect: Rect, scroll_x: f32, max_scroll: f32, fade_w: f32) -> Self {
        let w = fade_w.min(strip_rect.width() * 0.25).max(1.0);
        let ramp = 52.0_f32;
        let left_strength = if max_scroll > 1.0 {
            (scroll_x / ramp).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let right_strength = if max_scroll > 1.0 {
            ((max_scroll - scroll_x) / ramp).clamp(0.0, 1.0)
        } else {
            0.0
        };
        Self {
            clip_min_x: strip_rect.min.x,
            clip_max_x: strip_rect.max.x,
            left_end: strip_rect.min.x + w,
            right_start: strip_rect.max.x - w,
            left_strength,
            right_strength,
        }
    }

    fn alpha_at(&self, x: f32) -> f32 {
        if x <= self.clip_min_x || x >= self.clip_max_x {
            return 0.0;
        }
        let mut a = 1.0_f32;
        if self.left_strength > 0.001 && x < self.left_end {
            let t = ((x - self.clip_min_x) / (self.left_end - self.clip_min_x).max(1.0))
                .clamp(0.0, 1.0);
            let edge_a = t * t * (3.0 - 2.0 * t);
            a = a.min(1.0 - self.left_strength * (1.0 - edge_a));
        }
        if self.right_strength > 0.001 && x > self.right_start {
            let t = ((self.clip_max_x - x) / (self.clip_max_x - self.right_start).max(1.0))
                .clamp(0.0, 1.0);
            let edge_a = t * t * (3.0 - 2.0 * t);
            a = a.min(1.0 - self.right_strength * (1.0 - edge_a));
        }
        a
    }

    fn is_clear(&self, min_x: f32, max_x: f32) -> bool {
        (self.left_strength <= 0.001 || min_x >= self.left_end)
            && (self.right_strength <= 0.001 || max_x <= self.right_start)
    }
}

struct PadSnapshot {
    connected: bool,
    buttons: u16,
    pressed_edges: u16,
}

enum MediaWorkerCmd {
    Command(MediaCommand, f64),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StartupHintStep {
    Desktop,
    Settings,
    None,
}

pub struct KokoApp {
    paths: AppPaths,
    config: LauncherConfig,
    settings_ui: OpaqueSettingsState,

    // On-demand texture caches (LRU-bounded, decoded off-UI thread)
    textures: HashMap<String, Option<TextureHandle>>,
    texture_last_used: HashMap<String, u64>,
    texture_decoded_w: HashMap<String, u32>,
    cover_pending: HashSet<String>,
    cover_decode_tx: Sender<(String, u32)>,
    cover_decode_rx: Receiver<(String, u32, Option<ColorImage>)>,
    frame_counter: u64,
    app_icons: HashMap<String, Option<AppIconEntry>>,
    last_icon_style_key: String,

    // Drag-to-reorder, reveal animations & kinetic scroll tracking
    drag_state: Option<DragReorderState>,
    prev_app_slots: Vec<(usize, u8, usize, Rect)>,
    prev_game_slots: Vec<(usize, Rect)>,
    cur_app_slots: Vec<(usize, u8, usize, Rect)>,
    cur_game_slots: Vec<(usize, Rect)>,
    app_row_rects: [Rect; 2],
    app_row_origins: [Pos2; 2],
    app_slot_step_x: f32,
    app_visual_offsets: HashMap<String, Vec2>,
    pending_app_from_pos: HashMap<String, Pos2>,
    prev_two_app_rows: bool,
    game_visual_offsets: HashMap<String, Vec2>,
    prev_visible_game_keys: HashSet<String>,
    game_reveal_anims: HashMap<String, (Instant, f32)>,
    games_reveal_seeded: bool,
    apps_scroll_x: [f32; 2],
    apps_scroll_target: [f32; 2],
    apps_scroll_max: [f32; 2],
    apps_scroll_animating: [bool; 2],
    apps_scroll_apply: [bool; 2],
    games_scroll_pos: f32,
    games_scroll_target: f32,
    games_scroll_max: f32,
    games_scroll_animating: bool,
    games_scroll_apply: bool,

    // Weather
    weather: Option<WeatherData>,
    weather_rx: Option<Receiver<Option<WeatherData>>>,
    last_weather_fetch: Instant,

    // Media (persistent off-UI SMTC watcher; avoids COM thread churn)
    media: Option<MediaInfo>,
    media_rx: Receiver<Option<MediaInfo>>,
    media_cmd_tx: Sender<MediaWorkerCmd>,
    media_enabled_flag: Arc<AtomicBool>,
    sleeping_flag: Arc<AtomicBool>,
    media_synced_at: Instant,
    media_track_hold_until: Option<Instant>,
    media_empty_streak: u8,
    music_playing_since_stop: Option<Instant>,
    music_has_been_active: bool,
    classic_music_pos: Option<Pos2>,
    classic_music_moving: bool,

    // Theme & wallpaper accent sync
    windows_dark: bool,
    last_theme_check: Instant,
    desktop_accent: Option<[u8; 3]>,
    desktop_accent_rx: Option<Receiver<Option<[u8; 3]>>>,
    last_desktop_accent_check: Instant,
    live_accent: Option<[u8; 3]>,
    current_accent_rgb: [u8; 3],

    // Live Wallpaper
    live_engine: LiveWallpaperEngine,
    live_tex: Option<TextureHandle>,
    live_seq: u64,
    live_video_size: Option<[u32; 2]>,
    last_live_wallpaper_path: String,

    // Controller (polled off-UI thread; repaints UI only on activity)
    pad_rx: Receiver<PadSnapshot>,
    pad_enabled_flag: Arc<AtomicBool>,
    pad_connected: bool,
    pad_buttons: u16,
    pad_pending_edges: VecDeque<u16>,
    pad_focus: Option<(FocusSection, usize)>,
    pad_reordering: bool,
    pad_a_hold_start: Option<Instant>,
    pad_a_consumed: bool,
    pad_scroll_pending: bool,
    pad_preview_until: Option<Instant>,
    last_pad_repeat: Instant,
    last_pad_step: Instant,
    started_at: Instant,
    first_paint_at: Option<Instant>,
    startup_done: bool,
    hub_music_hover_until: Option<Instant>,
    hub_icon_cache: HashMap<(&'static str, u32), TextureHandle>,
    startup_trim_done: bool,
    last_working_set_trim: Instant,
    cached_autohide_taskbar: bool,
    last_autohide_check: Instant,
    sleep_wake_thread: Thread,
    sleeping: bool,
    modal_on_top: bool,
    settings_vp_open: bool,
    settings_vp_size: Vec2,
    settings_vp_title: &'static str,
    settings_vp_dwm_applied: bool,
    onboarding: Option<OnboardingWizard>,
    desktop_peek: bool,
    desktop_peek_t: f32,
    desktop_toggle_rect: Option<Rect>,
    hub_settings_rect: Option<Rect>,
    startup_hint_step: StartupHintStep,
}

impl Drop for KokoApp {
    fn drop(&mut self) {
        restore_desktop_icons_on_exit();
    }
}

impl KokoApp {
    pub fn new(cc: &eframe::CreationContext<'_>, paths: AppPaths, config: LauncherConfig) -> Self {
        let style_key = icon_style_cache_key(&config);
        let pad_enabled_flag = Arc::new(AtomicBool::new(config.settings.controller_enabled));
        let pad_rx = spawn_pad_watcher(cc.egui_ctx.clone(), Arc::clone(&pad_enabled_flag));
        let media_enabled_flag = Arc::new(AtomicBool::new(config.settings.show_music_player));
        let sleeping_flag = Arc::new(AtomicBool::new(false));
        let (media_cmd_tx, media_rx) = spawn_media_watcher(
            cc.egui_ctx.clone(),
            Arc::clone(&media_enabled_flag),
            Arc::clone(&sleeping_flag),
        );
        let sleep_wake_thread =
            spawn_sleep_watcher(cc.egui_ctx.clone(), Arc::clone(&sleeping_flag));
        let (cover_decode_tx, cover_decode_rx) = spawn_cover_loader(cc.egui_ctx.clone());
        let live_engine = LiveWallpaperEngine::new(cc.egui_ctx.clone());
        let init_live_path = config.settings.live_wallpaper_path.trim().to_owned();
        let init_two_app_rows = config.settings.app_two_rows;
        let windows_dark = is_windows_dark_theme();
        let onboarding = if !config.settings.onboarding_completed {
            Some(OnboardingWizard::new(&config))
        } else {
            None
        };
        let startup_hint_step = if !config.settings.hide_desktop_hint {
            StartupHintStep::Desktop
        } else if !config.settings.hide_settings_hint {
            StartupHintStep::Settings
        } else {
            StartupHintStep::None
        };
        let mut app = Self {
            paths,
            config,
            settings_ui: OpaqueSettingsState::default(),
            textures: HashMap::new(),
            texture_last_used: HashMap::new(),
            texture_decoded_w: HashMap::new(),
            cover_pending: HashSet::new(),
            cover_decode_tx,
            cover_decode_rx,
            frame_counter: 0,
            app_icons: HashMap::new(),
            last_icon_style_key: style_key,
            drag_state: None,
            prev_app_slots: Vec::new(),
            prev_game_slots: Vec::new(),
            cur_app_slots: Vec::new(),
            cur_game_slots: Vec::new(),
            app_row_rects: [Rect::NOTHING, Rect::NOTHING],
            app_row_origins: [Pos2::ZERO, Pos2::ZERO],
            app_slot_step_x: 90.0,
            app_visual_offsets: HashMap::new(),
            pending_app_from_pos: HashMap::new(),
            prev_two_app_rows: init_two_app_rows,
            game_visual_offsets: HashMap::new(),
            prev_visible_game_keys: HashSet::new(),
            game_reveal_anims: HashMap::new(),
            games_reveal_seeded: false,
            apps_scroll_x: [0.0, 0.0],
            apps_scroll_target: [0.0, 0.0],
            apps_scroll_max: [0.0, 0.0],
            apps_scroll_animating: [false, false],
            apps_scroll_apply: [false, false],
            games_scroll_pos: 0.0,
            games_scroll_target: 0.0,
            games_scroll_max: 0.0,
            games_scroll_animating: false,
            games_scroll_apply: false,
            weather: None,
            weather_rx: None,
            last_weather_fetch: Instant::now() - Duration::from_secs(3600),
            media: None,
            media_rx,
            media_cmd_tx,
            media_enabled_flag,
            sleeping_flag,
            media_synced_at: Instant::now(),
            media_track_hold_until: None,
            media_empty_streak: 0,
            music_playing_since_stop: None,
            music_has_been_active: false,
            classic_music_pos: None,
            classic_music_moving: false,
            windows_dark,
            last_theme_check: Instant::now(),
            desktop_accent: None,
            desktop_accent_rx: None,
            last_desktop_accent_check: Instant::now() - Duration::from_secs(60),
            live_accent: None,
            current_accent_rgb: DEFAULT_ACCENT,
            live_engine,
            live_tex: None,
            live_seq: 0,
            live_video_size: None,
            last_live_wallpaper_path: init_live_path,
            pad_rx,
            pad_enabled_flag,
            pad_connected: false,
            pad_buttons: 0,
            pad_pending_edges: VecDeque::new(),
            pad_focus: None,
            pad_reordering: false,
            pad_a_hold_start: None,
            pad_a_consumed: false,
            pad_scroll_pending: false,
            pad_preview_until: None,
            last_pad_repeat: Instant::now(),
            last_pad_step: Instant::now() - Duration::from_secs(1),
            started_at: Instant::now(),
            first_paint_at: None,
            startup_done: false,
            hub_music_hover_until: None,
            hub_icon_cache: HashMap::new(),
            startup_trim_done: false,
            last_working_set_trim: Instant::now(),
            cached_autohide_taskbar: is_taskbar_autohide(),
            last_autohide_check: Instant::now(),
            sleep_wake_thread,
            sleeping: false,
            modal_on_top: false,
            settings_vp_open: false,
            settings_vp_size: Vec2::ZERO,
            settings_vp_title: "",
            settings_vp_dwm_applied: false,
            startup_hint_step,
            onboarding,
            desktop_peek: false,
            desktop_peek_t: 0.0,
            desktop_toggle_rect: None,
            hub_settings_rect: None,
        };
        if app.onboarding.is_none() {
            set_desktop_icons_visible(false);
        }
        app.trigger_weather_fetch();
        app.trigger_desktop_accent_scan();
        app
    }

    fn trigger_desktop_accent_scan(&mut self) {
        if !self.config.settings.sync_accent_with_wallpaper || self.desktop_accent_rx.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.desktop_accent_rx = Some(rx);
        self.last_desktop_accent_check = Instant::now();
        thread::spawn(move || {
            let accent =
                current_windows_wallpaper_path().and_then(|p| extract_accent_from_image_file(&p));
            let _ = tx.send(accent);
        });
    }

    fn settings_dark_mode(&self) -> bool {
        match self.config.settings.settings_theme {
            SettingsTheme::Auto => self.windows_dark,
            SettingsTheme::Light => false,
            SettingsTheme::Dark => true,
        }
    }

    fn effective_accent(&self, dark_mode: bool) -> Color32 {
        let base = if self.config.settings.sync_accent_with_wallpaper {
            self.current_accent_rgb
        } else {
            self.config.settings.custom_accent_rgb
        };
        adapt_accent_for_theme(base, dark_mode)
    }

    fn trigger_weather_fetch(&mut self) {
        if !self.config.settings.show_weather || self.weather_rx.is_some() {
            return;
        }
        let city = self.config.settings.weather_city.clone();
        let provider = self.config.settings.weather_provider.clone();
        let (tx, rx) = mpsc::channel();
        self.weather_rx = Some(rx);
        self.last_weather_fetch = Instant::now();
        thread::spawn(move || {
            let _ = tx.send(fetch_weather(&city, &provider));
        });
    }

    fn load_game_texture(&mut self, path: &str, target_w: u32) -> Option<TextureHandle> {
        if path.is_empty() {
            return None;
        }
        self.texture_last_used
            .insert(path.to_string(), self.frame_counter);
        let existing = self.textures.get(path).and_then(|e| e.clone());
        let decoded_w = self.texture_decoded_w.get(path).copied().unwrap_or(0);
        let needs_decode = !self.textures.contains_key(path)
            || (existing.is_some() && decoded_w.abs_diff(target_w) >= 32);
        if needs_decode && !self.cover_pending.contains(path) {
            self.cover_pending.insert(path.to_string());
            let _ = self.cover_decode_tx.send((path.to_string(), target_w));
        }
        existing
    }

    fn load_app_icon(&mut self, ctx: &egui::Context, item: &TileItem) -> Option<AppIconEntry> {
        let style_key = icon_style_cache_key(&self.config);
        if style_key != self.last_icon_style_key {
            self.app_icons.clear();
            self.last_icon_style_key = style_key;
        }

        let card_side = f32::from(self.config.settings.app_icon_size) + 28.0;
        let hover_side = card_side + f32::from(self.config.settings.app_hover_zoom);
        let glass_mode = self.config.settings.app_icon_glass_bg;
        let ppp = ctx.pixels_per_point().max(1.0);
        let rest_card_px = (card_side * ppp).round().clamp(32.0, 256.0) as u32;
        let hover_card_px = (hover_side * ppp).round().clamp(32.0, 256.0) as u32;
        let cache_key = format!(
            "{}|{}|{}|{}|{}",
            item.icon, item.path, rest_card_px, hover_card_px, glass_mode as u8
        );
        if let Some(cached) = self.app_icons.get(&cache_key) {
            return cached.clone();
        }

        let raw_rgba: Option<(u32, u32, Vec<u8>)> = if !item.icon.is_empty() {
            image::open(&item.icon)
                .ok()
                .map(|img| {
                    let resized = if img.width() > 256 || img.height() > 256 {
                        img.resize(256, 256, image::imageops::FilterType::Lanczos3)
                    } else {
                        img
                    };
                    let rgba = resized.to_rgba8();
                    (rgba.width(), rgba.height(), rgba.into_raw())
                })
                .or_else(|| extract_file_icon_rgba(&item.path))
        } else {
            extract_file_icon_rgba(&item.path)
        };

        let entry = raw_rgba.map(|(w, h, mut pixels)| {
            apply_icon_style(&mut pixels, &self.config.settings.app_icon_style);
            let full_bleed = is_full_bleed_icon(&pixels, w, h);
            let bg = dominant_card_color(&pixels);

            let inner_ratio = if glass_mode {
                if full_bleed { 0.78 } else { 0.82 }
            } else if full_bleed {
                1.0
            } else {
                0.84
            };
            let rest_px = ((card_side * inner_ratio) * ppp)
                .round()
                .clamp(24.0, 256.0) as u32;
            let hover_px = ((hover_side * inner_ratio) * ppp)
                .round()
                .clamp(rest_px as f32, 256.0) as u32;

            let make_resized = |target_px: u32, src_w: u32, src_h: u32, src: &[u8]| {
                if src_w > 0 && src_h > 0 && (src_w > target_px || src_h > target_px) {
                    if let Some(src_img) = image::RgbaImage::from_raw(src_w, src_h, src.to_vec()) {
                        let down = image::imageops::resize(
                            &src_img,
                            target_px,
                            target_px,
                            image::imageops::FilterType::Lanczos3,
                        );
                        return (down.width(), down.height(), down.into_raw());
                    }
                }
                (src_w, src_h, src.to_vec())
            };

            let (rw, rh, rest_pixels) = make_resized(rest_px, w, h, &pixels);
            let rest_ci = ColorImage::from_rgba_unmultiplied([rw as usize, rh as usize], &rest_pixels);
            let rest_tex = ctx.load_texture(
                format!("app_icon_rest::{cache_key}"),
                rest_ci,
                TextureOptions::LINEAR,
            );

            let tex = if hover_px == rest_px {
                rest_tex.clone()
            } else {
                let (hw, hh, hover_pixels) = make_resized(hover_px, w, h, &pixels);
                let hover_ci =
                    ColorImage::from_rgba_unmultiplied([hw as usize, hh as usize], &hover_pixels);
                ctx.load_texture(
                    format!("app_icon_hover::{cache_key}"),
                    hover_ci,
                    TextureOptions::LINEAR,
                )
            };

            AppIconEntry {
                rest_tex,
                tex,
                rest_px,
                bg,
                full_bleed,
            }
        });

        self.app_icons.insert(cache_key, entry.clone());
        entry
    }

    fn mark_game_launched(&mut self, name: &str, path: &str) {
        let now_ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);

        let vis = self.visible_games();
        let old_idx = vis.iter().position(|g| g.name == name && g.path == path);

        if let Some(g) = self
            .config
            .steam_games
            .iter_mut()
            .find(|g| g.name == name && g.path == path)
        {
            g.last_played = Some(now_ts);
        }
        self.config.steam_games.sort_by(|a, b| {
            b.last_played
                .unwrap_or(0.0)
                .total_cmp(&a.last_played.unwrap_or(0.0))
        });
        let _ = self.config.save(&self.paths.config_file);

        if let Some(old_pos) = old_idx {
            if old_pos > 0 {
                let cover_w = f32::from(self.config.settings.game_cover_width);
                let gap = 24.0_f32;
                let calc_pos = |idx: usize| -> Vec2 { Vec2::new(idx as f32 * (cover_w + gap), 0.0) };

                let from_pos = calc_pos(old_pos);
                let to_pos = calc_pos(0);
                self.game_visual_offsets
                    .insert(format!("{name}|{path}"), from_pos - to_pos);

                for (i, item) in vis.iter().enumerate().take(old_pos) {
                    let prev_slot = calc_pos(i);
                    let new_slot = calc_pos(i + 1);
                    self.game_visual_offsets
                        .insert(format!("{}|{}", item.name, item.path), prev_slot - new_slot);
                }

                // Smoothly glide camera/scroll to the hero slot without snapping
                self.games_scroll_target = 0.0;
                self.games_scroll_animating = true;
                self.games_scroll_apply = true;
            }
        }
    }

    fn reorder_visible_item(
        &mut self,
        section: FocusSection,
        src_name: &str,
        src_path: &str,
        target_vis_idx: usize,
    ) {
        let list = match section {
            FocusSection::Apps => &mut self.config.apps,
            FocusSection::Games => &mut self.config.steam_games,
        };
        let Some(src_real) = list
            .iter()
            .position(|x| !x.hidden && x.name == src_name && x.path == src_path)
        else {
            return;
        };
        let vis_real: Vec<usize> = list
            .iter()
            .enumerate()
            .filter(|(_, x)| !x.hidden)
            .map(|(i, _)| i)
            .collect();
        let Some(&dst_real) = vis_real.get(target_vis_idx) else {
            return;
        };
        if src_real != dst_real {
            let item = list.remove(src_real);
            let insert_at = dst_real.min(list.len());
            list.insert(insert_at, item);
            let _ = self.config.save(&self.paths.config_file);
        }
    }

    fn reorder_app_item(
        &mut self,
        src_name: &str,
        src_path: &str,
        target_row: u8,
        target_row_idx: usize,
    ) {
        let two_rows = self.config.settings.app_two_rows;
        let row_norm = target_row.min(1);
        let Some(src_real) = self
            .config
            .apps
            .iter()
            .position(|x| !x.hidden && x.name == src_name && x.path == src_path)
        else {
            return;
        };

        let mut item = self.config.apps.remove(src_real);
        if two_rows {
            item.row = row_norm;
        }
        let matching_indices: Vec<usize> = self
            .config
            .apps
            .iter()
            .enumerate()
            .filter(|(_, x)| !x.hidden && (!two_rows || x.row.min(1) == row_norm))
            .map(|(i, _)| i)
            .collect();

        let insert_at = if matching_indices.is_empty() {
            self.config.apps.len()
        } else if target_row_idx < matching_indices.len() {
            matching_indices[target_row_idx]
        } else {
            (matching_indices[matching_indices.len() - 1] + 1).min(self.config.apps.len())
        };
        self.config.apps.insert(insert_at, item);
        let _ = self.config.save(&self.paths.config_file);
    }

    fn apps_for_row_indexed(&self, row: u8) -> Vec<(usize, TileItem)> {
        let two_rows = self.config.settings.app_two_rows;
        let row_norm = row.min(1);
        self.config
            .apps
            .iter()
            .filter(|a| !a.hidden)
            .enumerate()
            .filter(|(_, a)| {
                if !two_rows {
                    row_norm == 0
                } else {
                    a.row.min(1) == row_norm
                }
            })
            .map(|(gi, a)| (gi, a.clone()))
            .collect()
    }

    fn apps_for_row_raw(&self, row: u8) -> Vec<(usize, TileItem)> {
        let row_norm = row.min(1);
        self.config
            .apps
            .iter()
            .filter(|a| !a.hidden)
            .enumerate()
            .filter(|(_, a)| a.row.min(1) == row_norm)
            .map(|(gi, a)| (gi, a.clone()))
            .collect()
    }

    fn collapse_second_app_row_to_first(&mut self) -> bool {
        let had_row2 = self.config.apps.iter().any(|a| a.row != 0);
        if !had_row2 {
            return false;
        }
        let mut row0_items = Vec::with_capacity(self.config.apps.len());
        let mut row1_items = Vec::new();
        for mut item in self.config.apps.drain(..) {
            if item.row.min(1) == 0 {
                item.row = 0;
                row0_items.push(item);
            } else {
                item.row = 0;
                row1_items.push(item);
            }
        }
        row0_items.extend(row1_items);
        self.config.apps = row0_items;
        let _ = self.config.save(&self.paths.config_file);
        true
    }

    fn poll_background_services(&mut self, ctx: &egui::Context) {
        let modal_open = self.onboarding.is_some()
            || self.settings_ui.open
            || self.settings_ui.edit_modal.is_some()
            || self.settings_ui.add_choice_open;

        let should_sleep = self.config.settings.eco_sleep_enabled && !modal_open && is_fullscreen_busy();
        if should_sleep && !self.sleeping {
            self.sleeping = true;
            self.drag_state = None;
            trim_working_set();
            self.sleeping_flag.store(true, Ordering::Relaxed);
            self.sleep_wake_thread.unpark();
        } else if !should_sleep && self.sleeping {
            self.sleeping = false;
            self.sleeping_flag.store(false, Ordering::Relaxed);
        }
        self.media_enabled_flag
            .store(self.config.settings.show_music_player && !self.sleeping, Ordering::Relaxed);

        let live_path_trimmed = self.config.settings.live_wallpaper_path.trim().to_owned();
        if live_path_trimmed != self.last_live_wallpaper_path {
            self.last_live_wallpaper_path = live_path_trimmed.clone();
            self.live_accent = None;
        }
        let live_on =
            self.config.settings.live_wallpaper_enabled && !live_path_trimmed.is_empty();
        let pause_live = self.sleeping
            || (self.config.settings.live_wallpaper_pause_hidden
                && !desktop_in_front()
                && !modal_open);
        self.live_engine.sync(
            live_on,
            self.config.settings.live_wallpaper_path.trim(),
            self.config.settings.live_wallpaper_fps,
            self.config.settings.live_wallpaper_volume,
            self.config.settings.live_wallpaper_muted,
            pause_live,
        );
        if !live_on {
            self.live_tex = None;
            self.live_seq = 0;
            self.live_video_size = None;
            self.live_accent = None;
        } else if let Some(pkt) = self.live_engine.take_latest_frame(self.live_seq) {
            self.live_seq = pkt.seq;
            self.live_video_size = Some(pkt.video_size);
            if let Some(rgb) = pkt.accent {
                self.live_accent = Some(rgb);
            }
            if let Some(tex) = &mut self.live_tex {
                tex.set(pkt.image, TextureOptions::LINEAR);
            } else {
                self.live_tex = Some(ctx.load_texture(
                    "koko_live_wallpaper",
                    pkt.image,
                    TextureOptions::LINEAR,
                ));
            }
        }

        if self.sleeping {
            return;
        }

        if self.last_theme_check.elapsed() >= Duration::from_secs(3) {
            self.last_theme_check = Instant::now();
            self.windows_dark = is_windows_dark_theme();
        }

        if let Some(rx) = &self.desktop_accent_rx {
            if let Ok(res) = rx.try_recv() {
                self.desktop_accent = res;
                self.desktop_accent_rx = None;
            }
        }
        if self.config.settings.sync_accent_with_wallpaper
            && !live_on
            && (self.desktop_accent.is_none()
                || self.last_desktop_accent_check.elapsed() >= Duration::from_secs(15))
        {
            self.trigger_desktop_accent_scan();
        }

        let target_accent = if !self.config.settings.sync_accent_with_wallpaper {
            DEFAULT_ACCENT
        } else if live_on {
            self.live_accent
                .or(self.desktop_accent)
                .unwrap_or(DEFAULT_ACCENT)
        } else {
            self.desktop_accent.unwrap_or(DEFAULT_ACCENT)
        };
        if self.current_accent_rgb != target_accent {
            self.current_accent_rgb = smooth_lerp_rgb(self.current_accent_rgb, target_accent, 0.14);
        }

        if let Some(rx) = &self.weather_rx {
            if let Ok(res) = rx.try_recv() {
                self.weather = res;
                self.weather_rx = None;
            }
        }
        let interval =
            Duration::from_secs(u64::from(self.config.settings.weather_interval_min.max(15)) * 60);
        if self.last_weather_fetch.elapsed() >= interval {
            self.trigger_weather_fetch();
        }

        while let Ok((path, decoded_w, ci_opt)) = self.cover_decode_rx.try_recv() {
            self.cover_pending.remove(&path);
            while self.textures.len() >= 48 {
                if let Some(oldest_key) = self
                    .textures
                    .keys()
                    .min_by_key(|k| self.texture_last_used.get(*k).copied().unwrap_or(0))
                    .cloned()
                {
                    self.textures.remove(&oldest_key);
                    self.texture_last_used.remove(&oldest_key);
                    self.texture_decoded_w.remove(&oldest_key);
                } else {
                    break;
                }
            }
            self.texture_decoded_w.insert(path.clone(), decoded_w);
            let tex = ci_opt.map(|ci| ctx.load_texture(&path, ci, TextureOptions::LINEAR));
            self.textures.insert(path, tex);
        }

        while let Ok(res) = self.media_rx.try_recv() {
            match res {
                Some(info) => {
                    let switching = self
                        .media_track_hold_until
                        .is_some_and(|until| Instant::now() < until);
                    if switching {
                        let title_changed = self
                            .media
                            .as_ref()
                            .is_some_and(|prev| prev.title != info.title);
                        let was_playing = self.media.as_ref().is_some_and(|prev| prev.playing);
                        if title_changed {
                            self.media_track_hold_until = None;
                            self.media = Some(info);
                        } else {
                            let mut merged = info;
                            if was_playing && !merged.playing {
                                merged.playing = true;
                            }
                            self.media = Some(merged);
                        }
                    } else {
                        self.media = Some(info);
                    }
                    self.media_synced_at = Instant::now();
                    self.media_empty_streak = 0;
                }
                None => {
                    let switching = self
                        .media_track_hold_until
                        .is_some_and(|until| Instant::now() < until);
                    if !switching {
                        self.media_empty_streak = self.media_empty_streak.saturating_add(1);
                        if self.media_empty_streak >= 3 {
                            self.media = None;
                            self.media_synced_at = Instant::now();
                        }
                    }
                }
            }
        }

        if !self.startup_trim_done && self.started_at.elapsed() >= Duration::from_secs(4) {
            self.startup_trim_done = true;
            self.last_working_set_trim = Instant::now();
            trim_working_set();
        } else if self.last_working_set_trim.elapsed() >= Duration::from_secs(45) {
            self.last_working_set_trim = Instant::now();
            trim_working_set();
        }

        self.poll_controller(ctx);
    }

    fn poll_controller(&mut self, ctx: &egui::Context) {
        self.pad_enabled_flag
            .store(self.config.settings.controller_enabled, Ordering::Relaxed);
        if !self.config.settings.controller_enabled {
            self.pad_connected = false;
            self.pad_buttons = 0;
            self.pad_pending_edges.clear();
            self.pad_focus = None;
            self.pad_reordering = false;
            self.pad_a_hold_start = None;
            self.pad_a_consumed = false;
            return;
        }

        while let Ok(snap) = self.pad_rx.try_recv() {
            if !snap.connected {
                if self.pad_connected {
                    self.pad_connected = false;
                    self.pad_buttons = 0;
                    self.pad_pending_edges.clear();
                    self.pad_focus = None;
                    self.pad_reordering = false;
                    self.pad_a_hold_start = None;
                    self.pad_a_consumed = false;
                    self.pad_scroll_pending = false;
                }
                continue;
            }
            if !self.pad_connected {
                self.pad_connected = true;
                if self.config.settings.controller_sound_enabled {
                    play_sound(SoundKind::Connect);
                }
            }
            self.pad_buttons = snap.buttons;
            if snap.pressed_edges != 0 && self.pad_pending_edges.len() < 8 {
                self.pad_pending_edges.push_back(snap.pressed_edges);
            }
        }

        if !self.pad_connected {
            return;
        }

        if !desktop_in_front()
            || self.onboarding.is_some()
            || self.settings_ui.open
            || self.settings_ui.edit_modal.is_some()
            || self.settings_ui.picker_modal.is_some()
            || self.settings_ui.add_choice_open
        {
            self.pad_pending_edges.clear();
            self.pad_reordering = false;
            self.pad_a_hold_start = None;
            self.pad_a_consumed = false;
            return;
        }

        let pressed = self.pad_pending_edges.pop_front().unwrap_or(0);
        let buttons = self.pad_buttons;
        let a_down = (buttons & PAD_A) != 0;
        let now = Instant::now();

        let dir_edge = single_pad_dir(pressed & PAD_DIRECTIONS);
        let dir_held = single_pad_dir(buttons & PAD_DIRECTIONS);
        let dir = if dir_edge != 0 {
            self.last_pad_repeat = now + Duration::from_millis(380);
            self.last_pad_step = now;
            dir_edge
        } else if dir_held != 0
            && now >= self.last_pad_repeat
            && self.last_pad_step.elapsed() >= Duration::from_millis(145)
        {
            self.last_pad_repeat = now + Duration::from_millis(145);
            self.last_pad_step = now;
            dir_held
        } else {
            0
        };

        if (pressed & PAD_B) != 0 {
            if self.pad_reordering {
                self.pad_reordering = false;
                self.pad_a_hold_start = None;
                self.pad_a_consumed = true;
            } else {
                self.pad_focus = None;
                self.pad_a_hold_start = None;
                self.pad_a_consumed = false;
            }
            ctx.request_repaint();
            return;
        }

        if (pressed & PAD_A) != 0 {
            if self.pad_focus.is_none() {
                self.move_pad_focus(PAD_RIGHT);
                self.pad_a_consumed = true;
                self.pad_a_hold_start = None;
                ctx.request_repaint();
            } else if matches!(self.pad_focus, Some((FocusSection::Games, _)))
                && self.config.settings.controller_reorder_enabled
            {
                self.pad_a_hold_start = Some(now);
                self.pad_a_consumed = false;
            } else if let Some((FocusSection::Games, idx)) = self.pad_focus {
                if let Some(tile) = self.visible_games().get(idx).cloned() {
                    let _ = launch_target(&tile.path);
                    self.mark_game_launched(&tile.name, &tile.path);
                    self.pad_focus = Some((FocusSection::Games, 0));
                    self.pad_scroll_pending = true;
                    ctx.request_repaint();
                }
                self.pad_a_consumed = true;
                self.pad_a_hold_start = None;
            }
        }

        if a_down {
            if !self.pad_reordering
                && !self.pad_a_consumed
                && self.config.settings.controller_reorder_enabled
                && matches!(self.pad_focus, Some((FocusSection::Games, _)))
                && self
                    .pad_a_hold_start
                    .is_some_and(|t0| t0.elapsed() >= Duration::from_millis(280))
            {
                self.pad_reordering = true;
                self.pad_a_consumed = true;
                self.pad_scroll_pending = true;
                if self.config.settings.controller_sound_enabled {
                    play_sound(SoundKind::GameMove);
                }
                ctx.request_repaint();
            }
        } else {
            if self.pad_reordering {
                self.pad_reordering = false;
                self.pad_a_hold_start = None;
                self.pad_a_consumed = false;
                let _ = self.config.save(&self.paths.config_file);
                ctx.request_repaint();
            } else if self.pad_a_hold_start.take().is_some() {
                if !self.pad_a_consumed {
                    if let Some((FocusSection::Games, idx)) = self.pad_focus {
                        if let Some(tile) = self.visible_games().get(idx).cloned() {
                            let _ = launch_target(&tile.path);
                            self.mark_game_launched(&tile.name, &tile.path);
                            self.pad_focus = Some((FocusSection::Games, 0));
                            self.pad_scroll_pending = true;
                            ctx.request_repaint();
                        }
                    }
                }
                self.pad_a_consumed = false;
            } else {
                self.pad_a_consumed = false;
            }
        }

        if dir != 0 {
            if self.pad_reordering {
                self.move_pad_reordered_game(dir);
            } else {
                self.move_pad_focus(dir);
            }
            ctx.request_repaint();
        }
        if !self.pad_pending_edges.is_empty() {
            ctx.request_repaint();
        }
    }

    fn move_pad_reordered_game(&mut self, dir: u16) {
        let Some((FocusSection::Games, idx)) = self.pad_focus else {
            return;
        };
        let vis = self.visible_games();
        let game_count = vis.len();
        if idx >= game_count || game_count <= 1 {
            return;
        }
        let target_idx = if (dir & PAD_LEFT) != 0 && idx > 0 {
            idx - 1
        } else if (dir & PAD_RIGHT) != 0 && idx + 1 < game_count {
            idx + 1
        } else {
            idx
        };

        if target_idx == idx {
            return;
        }

        let moved = &vis[idx];
        let prev_slots = self.prev_game_slots.clone();
        let old_offsets = self.game_visual_offsets.clone();
        self.reorder_visible_item(FocusSection::Games, &moved.name, &moved.path, target_idx);
        let new_list = self.visible_games();
        for (new_idx, item) in new_list.iter().enumerate() {
            let Some((_, new_slot)) = prev_slots.iter().find(|(i, _)| *i == new_idx) else {
                continue;
            };
            if let Some(old_idx) = vis
                .iter()
                .position(|x| x.name == item.name && x.path == item.path)
            {
                if let Some((_, old_slot)) = prev_slots.iter().find(|(i, _)| *i == old_idx) {
                    let key = format!("{}|{}", item.name, item.path);
                    let cur_off = old_offsets.get(&key).copied().unwrap_or(Vec2::ZERO);
                    self.game_visual_offsets
                        .insert(key, (old_slot.min + cur_off) - new_slot.min);
                }
            }
        }
        self.pad_focus = Some((FocusSection::Games, target_idx));
        self.games_scroll_animating = false;
        self.games_scroll_apply = false;
        self.pad_scroll_pending = true;
        if self.config.settings.controller_sound_enabled {
            play_sound(SoundKind::GameMove);
        }
    }

    fn move_pad_focus(&mut self, dir: u16) {
        let game_count = self.visible_games().len();
        if game_count == 0 {
            self.pad_focus = None;
            return;
        }

        if !matches!(self.pad_focus, Some((FocusSection::Games, _))) {
            self.pad_focus = Some((FocusSection::Games, 0));
            self.pad_scroll_pending = true;
            if self.config.settings.controller_sound_enabled {
                play_sound(SoundKind::GameMove);
            }
            self.games_scroll_animating = false;
            self.games_scroll_apply = false;
            return;
        }

        let Some((FocusSection::Games, idx)) = self.pad_focus else {
            return;
        };
        let clamped_idx = idx.min(game_count - 1);
        let prev = self.pad_focus;
        if (dir & PAD_LEFT) != 0 && clamped_idx > 0 {
            self.pad_focus = Some((FocusSection::Games, clamped_idx - 1));
        } else if (dir & PAD_RIGHT) != 0 && clamped_idx + 1 < game_count {
            self.pad_focus = Some((FocusSection::Games, clamped_idx + 1));
        } else if clamped_idx != idx {
            self.pad_focus = Some((FocusSection::Games, clamped_idx));
        }

        if self.pad_focus != prev {
            self.games_scroll_animating = false;
            self.games_scroll_apply = false;
            self.pad_scroll_pending = true;
            if self.config.settings.controller_sound_enabled {
                play_sound(SoundKind::GameMove);
            }
        }
    }

    fn visible_games(&self) -> Vec<TileItem> {
        let limit = self.config.settings.game_visible_limit as usize;
        let iter = self.config.steam_games.iter().filter(|g| !g.hidden).cloned();
        if limit > 0 {
            iter.take(limit).collect()
        } else {
            iter.collect()
        }
    }
}

impl eframe::App for KokoApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.settings_ui.quit_requested {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }

        self.frame_counter = self.frame_counter.wrapping_add(1);
        self.prev_app_slots = std::mem::take(&mut self.cur_app_slots);
        self.prev_game_slots = std::mem::take(&mut self.cur_game_slots);

        self.poll_background_services(ctx);

        if self.settings_ui.preview_controller_requested {
            self.settings_ui.preview_controller_requested = false;
            if self.config.settings.controller_sound_enabled {
                play_sound(SoundKind::Connect);
            }
            self.pad_preview_until = Some(Instant::now() + Duration::from_secs(4));
        }
        if self.settings_ui.weather_refresh_requested {
            self.settings_ui.weather_refresh_requested = false;
            self.weather_rx = None;
            self.trigger_weather_fetch();
        }

        let screen = ctx.screen_rect();
        if screen.width() < 10.0 || screen.height() < 10.0 {
            ctx.request_repaint_after(Duration::from_millis(500));
            return;
        }

        if self.first_paint_at.is_none() {
            self.first_paint_at = Some(Instant::now());
        }
        if !self.config.settings.startup_animation_enabled {
            self.startup_done = true;
        } else if !self.startup_done {
            if self
                .first_paint_at
                .is_some_and(|t| t.elapsed().as_secs_f32() >= 1.25)
            {
                self.startup_done = true;
            } else {
                ctx.request_repaint();
            }
        }

        let peek_raw = ctx.animate_bool_with_time(
            egui::Id::new("koko_desktop_peek_t"),
            self.desktop_peek,
            0.28,
        );
        let peek_eased = if self.desktop_peek {
            ease_out_cubic(peek_raw)
        } else {
            1.0 - ease_out_cubic(1.0 - peek_raw)
        };
        self.desktop_peek_t = peek_eased;
        let peek_animating = peek_raw > 0.001 && peek_raw < 0.999;
        if peek_animating {
            ctx.request_repaint();
        }

        // Update active drag target & handle smooth drag release
        let mut drag_just_finished = false;
        if let Some(drag) = &mut self.drag_state {
            ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
            if let Some(pointer) = ctx.input(|i| i.pointer.latest_pos().or(i.pointer.interact_pos()))
            {
                match drag.section {
                    FocusSection::Games => {
                        drag.hover_target_row = 0;
                        drag.hover_target_idx = self
                            .prev_game_slots
                            .iter()
                            .min_by(|(_, a), (_, b)| {
                                a.center()
                                    .distance_sq(pointer)
                                    .total_cmp(&b.center().distance_sq(pointer))
                            })
                            .map(|(idx, _)| *idx);
                    }
                    FocusSection::Apps => {
                        let target_row = if !self.config.settings.app_two_rows {
                            0u8
                        } else if self.app_row_rects[0] != Rect::NOTHING
                            && self.app_row_rects[0].contains(pointer)
                        {
                            0u8
                        } else if self.app_row_rects[1] != Rect::NOTHING
                            && self.app_row_rects[1].contains(pointer)
                        {
                            1u8
                        } else if self.app_row_rects[0] != Rect::NOTHING
                            && self.app_row_rects[1] != Rect::NOTHING
                        {
                            let d0 = (pointer.y - self.app_row_rects[0].center().y).abs();
                            let d1 = (pointer.y - self.app_row_rects[1].center().y).abs();
                            if d1 < d0 { 1u8 } else { 0u8 }
                        } else {
                            drag.src_row
                        };
                        drag.hover_target_row = target_row;
                        let row_slots: Vec<(usize, Rect)> = self
                            .prev_app_slots
                            .iter()
                            .filter(|(_, r, _, _)| *r == target_row)
                            .map(|(_, _, local_i, rect)| (*local_i, *rect))
                            .collect();
                        if target_row == drag.src_row {
                            drag.hover_target_idx = row_slots
                                .iter()
                                .min_by(|(_, a), (_, b)| {
                                    (a.center().x - pointer.x)
                                        .abs()
                                        .total_cmp(&(b.center().x - pointer.x).abs())
                                })
                                .map(|(idx, _)| *idx);
                        } else {
                            let insert_idx =
                                row_slots.iter().filter(|(_, r)| r.center().x < pointer.x).count();
                            drag.hover_target_idx = Some(insert_idx);
                        }
                    }
                }
            }
            if ctx.input(|i| !i.pointer.primary_down()) {
                drag_just_finished = true;
                let finished = self.drag_state.take();
                let pointer = ctx.input(|i| i.pointer.latest_pos().or(i.pointer.interact_pos()));
                if let Some(d) = finished {
                    if let Some(target_idx) = d.hover_target_idx {
                        let ghost_min = pointer.map(|p| p - d.grab_offset);
                        match d.section {
                            FocusSection::Games => {
                                let old_list = self.visible_games();
                                let prev_slots = self.prev_game_slots.clone();
                                let old_offsets = self.game_visual_offsets.clone();
                                self.reorder_visible_item(
                                    FocusSection::Games,
                                    &d.name,
                                    &d.path,
                                    target_idx,
                                );
                                let new_list = self.visible_games();
                                for (new_idx, item) in new_list.iter().enumerate() {
                                    let Some((_, new_slot)) =
                                        prev_slots.iter().find(|(i, _)| *i == new_idx)
                                    else {
                                        continue;
                                    };
                                    let key = format!("{}|{}", item.name, item.path);
                                    if item.name == d.name && item.path == d.path {
                                        if let Some(gm) = ghost_min {
                                            self.game_visual_offsets.insert(key, gm - new_slot.min);
                                        }
                                    } else if let Some(old_idx) = old_list
                                        .iter()
                                        .position(|x| x.name == item.name && x.path == item.path)
                                    {
                                        if let Some((_, old_slot)) =
                                            prev_slots.iter().find(|(i, _)| *i == old_idx)
                                        {
                                            let cur_off = old_offsets
                                                .get(&key)
                                                .copied()
                                                .unwrap_or(Vec2::ZERO);
                                            self.game_visual_offsets
                                                .insert(key, (old_slot.min + cur_off) - new_slot.min);
                                        }
                                    }
                                }
                            }
                            FocusSection::Apps => {
                                let old_rows = [
                                    self.apps_for_row_indexed(0),
                                    self.apps_for_row_indexed(1),
                                ];
                                let prev_slots = self.prev_app_slots.clone();
                                let old_offsets = self.app_visual_offsets.clone();
                                let origins = self.app_row_origins;
                                let step_x = self.app_slot_step_x;

                                self.reorder_app_item(
                                    &d.name,
                                    &d.path,
                                    d.hover_target_row,
                                    target_idx,
                                );

                                let row_limit =
                                    if self.config.settings.app_two_rows { 2u8 } else { 1u8 };
                                for r in 0..row_limit {
                                    let new_row = self.apps_for_row_indexed(r);
                                    for (new_local, (_, item)) in new_row.iter().enumerate() {
                                        let new_min = prev_slots
                                            .iter()
                                            .find(|(_, pr, li, _)| *pr == r && *li == new_local)
                                            .map(|(_, _, _, rect)| rect.min)
                                            .unwrap_or_else(|| {
                                                origins[r as usize]
                                                    + Vec2::new((new_local as f32) * step_x, 0.0)
                                            });
                                        let key = format!("{}|{}", item.name, item.path);
                                        if item.name == d.name && item.path == d.path {
                                            if let Some(gm) = ghost_min {
                                                self.app_visual_offsets.insert(key, gm - new_min);
                                            }
                                        } else {
                                            let old_found = (0..row_limit).find_map(|or| {
                                                old_rows[or as usize]
                                                    .iter()
                                                    .position(|(_, x)| {
                                                        x.name == item.name && x.path == item.path
                                                    })
                                                    .map(|ol| (or, ol))
                                            });
                                            if let Some((old_r, old_local)) = old_found {
                                                if let Some((_, _, _, old_slot)) = prev_slots
                                                    .iter()
                                                    .find(|(_, pr, li, _)| {
                                                        *pr == old_r && *li == old_local
                                                    })
                                                {
                                                    let cur_off = old_offsets
                                                        .get(&key)
                                                        .copied()
                                                        .unwrap_or(Vec2::ZERO);
                                                    self.app_visual_offsets.insert(
                                                        key,
                                                        (old_slot.min + cur_off) - new_min,
                                                    );
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // Keep desktop overlay permanently pinned to bottom (even while Settings is open)
        // so Alt+Tab never raises the fullscreen launcher over other windows; only Onboarding uses the root window.
        let wants_modal_level = self.onboarding.is_some();
        if wants_modal_level != self.modal_on_top {
            self.modal_on_top = wants_modal_level;
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(if wants_modal_level {
                egui::WindowLevel::Normal
            } else {
                egui::WindowLevel::AlwaysOnBottom
            }));
            set_taskbar_visible(wants_modal_level);
            if !wants_modal_level {
                trim_working_set();
            }
        }
        sync_overlay_bottom_pin(!wants_modal_level);
        if !wants_modal_level
            && (self.drag_state.is_some()
                || drag_just_finished
                || (self.settings_vp_open && ctx.input(|i| i.pointer.any_pressed())))
        {
            pin_overlay_to_bottom_now();
        }
        if drag_just_finished && self.settings_vp_open {
            ctx.send_viewport_cmd_to(
                egui::ViewportId::from_hash_of("koko_settings_viewport"),
                egui::ViewportCommand::Focus,
            );
        }

        let ppp = ctx.pixels_per_point().max(1.0);
        let (tb_l_px, tb_t_px, tb_r_px, tb_b_px) = taskbar_work_insets_px();
        let tb_left = tb_l_px as f32 / ppp;
        let tb_top = tb_t_px as f32 / ppp;
        let tb_right = tb_r_px as f32 / ppp;
        let tb_bottom = tb_b_px as f32 / ppp;

        if let Some(mut wizard) = self.onboarding.take() {
            self.paint_background_layers(ctx, screen, 1.0, tb_bottom);
            ctx.layer_painter(egui::LayerId::new(
                egui::Order::Background,
                egui::Id::new("koko_onboarding_dim"),
            ))
            .rect_filled(
                screen,
                Rounding::ZERO,
                Color32::from_rgba_premultiplied(0, 0, 0, 125),
            );
            let dark_mode = self.settings_dark_mode();
            let accent = self.effective_accent(dark_mode);
            match wizard.show(ctx, &mut self.config, &self.paths, dark_mode, accent) {
                OnboardingAction::Running => {
                    self.onboarding = Some(wizard);
                }
                OnboardingAction::Completed {
                    fetch_missing_covers_for_steam,
                } => {
                    self.startup_hint_step = if !self.config.settings.hide_desktop_hint {
                        StartupHintStep::Desktop
                    } else if !self.config.settings.hide_settings_hint {
                        StartupHintStep::Settings
                    } else {
                        StartupHintStep::None
                    };
                    set_desktop_icons_visible(false);
                    self.first_paint_at = Some(Instant::now());
                    self.startup_done = false;
                    self.started_at = Instant::now();
                    if fetch_missing_covers_for_steam && self.settings_ui.job_rx.is_none() {
                        let missing: Vec<(usize, String, String)> = self
                            .config
                            .steam_games
                            .iter()
                            .enumerate()
                            .filter(|(_, g)| {
                                g.icon.is_empty()
                                    && g.path.to_ascii_lowercase().starts_with("steam://")
                            })
                            .map(|(i, g)| (i, g.name.clone(), g.path.clone()))
                            .collect();
                        if !missing.is_empty() {
                            let covers_dir = self.paths.covers_dir.clone();
                            let (tx, rx) = mpsc::channel();
                            self.settings_ui.job_rx = Some(rx);
                            let ctx_bg = ctx.clone();
                            thread::spawn(move || {
                                let mut updated = Vec::new();
                                let mut missed = 0;
                                for (idx, name, path) in missing {
                                    if let Some(cover) =
                                        fetch_steam_cover(&name, &path, &covers_dir, true)
                                    {
                                        updated.push((idx, cover));
                                    } else {
                                        missed += 1;
                                    }
                                }
                                let _ = tx.send(BackgroundJobResult::CoversUpdated { updated, missed });
                                ctx_bg.request_repaint();
                            });
                        }
                    }
                }
            }
            ctx.request_repaint_after(Duration::from_millis(33));
            return;
        }

        let dt = ctx.input(|i| i.unstable_dt).clamp(0.001, 0.05);

        let mut any_tile_animating = false;
        let cur_two_app_rows = self.config.settings.app_two_rows;
        let has_row2_apps = self.config.apps.iter().any(|a| a.row != 0);
        if !cur_two_app_rows && (self.prev_two_app_rows || has_row2_apps) {
            if self
                .drag_state
                .as_ref()
                .is_some_and(|d| d.section == FocusSection::Apps)
            {
                self.drag_state = None;
            }
            self.pending_app_from_pos.clear();
            if has_row2_apps {
                for r in 0..2u8 {
                    for (local_i, (_, item)) in self.apps_for_row_raw(r).iter().enumerate() {
                        if let Some((_, _, _, old_slot)) = self
                            .prev_app_slots
                            .iter()
                            .find(|(_, pr, li, _)| *pr == r && *li == local_i)
                        {
                            let key = format!("{}|{}", item.name, item.path);
                            let cur_off = self
                                .app_visual_offsets
                                .get(&key)
                                .copied()
                                .unwrap_or(Vec2::ZERO);
                            self.pending_app_from_pos.insert(key, old_slot.min + cur_off);
                        }
                    }
                }
                self.collapse_second_app_row_to_first();
                any_tile_animating = true;
            }
            self.apps_scroll_x[1] = 0.0;
            self.apps_scroll_target[1] = 0.0;
            self.apps_scroll_max[1] = 0.0;
            self.apps_scroll_animating[1] = false;
            self.apps_scroll_apply[1] = false;
        }
        self.prev_two_app_rows = cur_two_app_rows;

        let vis_games = self.visible_games();
        let app_rows_items = [
            self.apps_for_row_indexed(0),
            self.apps_for_row_indexed(1),
        ];

        // Animate newly revealed games (e.g. when raising "Max games shown")
        let cur_game_keys: HashSet<String> = vis_games
            .iter()
            .map(|g| format!("{}|{}", g.name, g.path))
            .collect();
        if !self.games_reveal_seeded {
            self.prev_visible_game_keys = cur_game_keys;
            self.games_reveal_seeded = true;
        } else {
            let now_anim = Instant::now();
            let mut new_stagger = 0usize;
            for g in &vis_games {
                let key = format!("{}|{}", g.name, g.path);
                if !self.prev_visible_game_keys.contains(&key) {
                    let delay = (new_stagger.min(8) as f32) * 0.032;
                    self.game_reveal_anims.insert(key, (now_anim, delay));
                    new_stagger += 1;
                }
            }
            self.game_reveal_anims
                .retain(|k, (t, d)| cur_game_keys.contains(k) && t.elapsed().as_secs_f32() < *d + 0.30);
            self.prev_visible_game_keys = cur_game_keys;
            if !self.game_reveal_anims.is_empty() {
                any_tile_animating = true;
            }
        }

        // Live neighbor-sliding targets while dragging Apps (supports 1 or 2 independent rows)
        if let Some(d) = self.drag_state.as_ref().filter(|d| d.section == FocusSection::Apps) {
            let src_row = d.src_row;
            let src_local = d.src_idx;
            let dst_row = d.hover_target_row;
            let dst_local = d.hover_target_idx.unwrap_or(src_local);
            let ease = 1.0 - (-20.0 * dt).exp();
            let row_limit = if self.config.settings.app_two_rows { 2u8 } else { 1u8 };
            for r in 0..row_limit {
                for (local_idx, (_, item)) in app_rows_items[r as usize].iter().enumerate() {
                    if r == src_row && local_idx == src_local {
                        continue;
                    }
                    let target = if src_row == dst_row {
                        if r != src_row {
                            Vec2::ZERO
                        } else {
                            let shifted = if src_local < dst_local
                                && local_idx > src_local
                                && local_idx <= dst_local
                            {
                                local_idx - 1
                            } else if src_local > dst_local
                                && local_idx >= dst_local
                                && local_idx < src_local
                            {
                                local_idx + 1
                            } else {
                                local_idx
                            };
                            match (
                                self.prev_app_slots
                                    .iter()
                                    .find(|(_, pr, li, _)| *pr == r && *li == local_idx),
                                self.prev_app_slots
                                    .iter()
                                    .find(|(_, pr, li, _)| *pr == r && *li == shifted),
                            ) {
                                (Some((_, _, _, orig_r)), Some((_, _, _, new_r))) => {
                                    new_r.min - orig_r.min
                                }
                                _ => Vec2::ZERO,
                            }
                        }
                    } else if r == src_row {
                        if local_idx > src_local {
                            match (
                                self.prev_app_slots
                                    .iter()
                                    .find(|(_, pr, li, _)| *pr == r && *li == local_idx),
                                self.prev_app_slots
                                    .iter()
                                    .find(|(_, pr, li, _)| *pr == r && *li == local_idx - 1),
                            ) {
                                (Some((_, _, _, orig_r)), Some((_, _, _, new_r))) => {
                                    new_r.min - orig_r.min
                                }
                                _ => Vec2::ZERO,
                            }
                        } else {
                            Vec2::ZERO
                        }
                    } else if r == dst_row {
                        if local_idx >= dst_local {
                            Vec2::new(self.app_slot_step_x, 0.0)
                        } else {
                            Vec2::ZERO
                        }
                    } else {
                        Vec2::ZERO
                    };
                    let key = format!("{}|{}", item.name, item.path);
                    let cur = self.app_visual_offsets.entry(key).or_insert(Vec2::ZERO);
                    let diff = target - *cur;
                    if diff.length_sq() > 0.25 {
                        *cur += diff * ease;
                        any_tile_animating = true;
                    } else {
                        *cur = target;
                    }
                }
            }
        } else {
            let ease = 1.0 - (-15.0 * dt).exp();
            for offset in self.app_visual_offsets.values_mut() {
                if offset.length_sq() > 0.25 {
                    *offset += (Vec2::ZERO - *offset) * ease;
                    any_tile_animating = true;
                } else {
                    *offset = Vec2::ZERO;
                }
            }
            self.app_visual_offsets.retain(|_, v| v.length_sq() > 0.1);
        }

        // Live neighbor-sliding targets while dragging Games
        if let Some((src, dst)) = self
            .drag_state
            .as_ref()
            .filter(|d| d.section == FocusSection::Games)
            .map(|d| (d.src_idx, d.hover_target_idx.unwrap_or(d.src_idx)))
        {
            let ease = 1.0 - (-20.0 * dt).exp();
            for (idx, item) in vis_games.iter().enumerate() {
                if idx == src {
                    continue;
                }
                let shifted_idx = if src < dst && idx > src && idx <= dst {
                    idx - 1
                } else if src > dst && idx >= dst && idx < src {
                    idx + 1
                } else {
                    idx
                };
                let target = match (
                    self.prev_game_slots.iter().find(|(i, _)| *i == idx),
                    self.prev_game_slots.iter().find(|(i, _)| *i == shifted_idx),
                ) {
                    (Some((_, orig_r)), Some((_, new_r))) => new_r.min - orig_r.min,
                    _ => Vec2::ZERO,
                };
                let key = format!("{}|{}", item.name, item.path);
                let cur = self.game_visual_offsets.entry(key).or_insert(Vec2::ZERO);
                let diff = target - *cur;
                if diff.length_sq() > 0.25 {
                    *cur += diff * ease;
                    any_tile_animating = true;
                } else {
                    *cur = target;
                }
            }
        } else {
            let ease = 1.0 - (-15.0 * dt).exp();
            for offset in self.game_visual_offsets.values_mut() {
                if offset.length_sq() > 0.25 {
                    *offset += (Vec2::ZERO - *offset) * ease;
                    any_tile_animating = true;
                } else {
                    *offset = Vec2::ZERO;
                }
            }
            self.game_visual_offsets.retain(|_, v| v.length_sq() > 0.1);
        }

        if any_tile_animating {
            ctx.request_repaint();
        }

        let margin_x = 45.0_f32 + tb_left.max(tb_right);
        let top_y = 18.0_f32 + tb_top;

        // Staggered startup entrance curves + smooth desktop peek transition
        let bg_alpha = self.startup_segment(0.0, 0.44).0;
        let (top_alpha, top_dy) = self.startup_segment_raw(0.04, 0.42);
        let sep_alpha = self.startup_segment(0.16, 0.40).0;
        let hub_other_vis = (1.0 - self.desktop_peek_t * 1.25).clamp(0.0, 1.0);

        // Live Wallpaper + Background brightness + smooth GPU gradient scrims
        let clarity = (self.config.settings.ui_clarity as f32 / 100.0).clamp(0.0, 1.0);
        self.paint_background_layers(ctx, screen, bg_alpha, tb_bottom);

        let overlay_accent = if self.config.settings.sync_accent_with_wallpaper {
            adapt_accent_for_theme(self.current_accent_rgb, true)
        } else {
            adapt_accent_for_theme(self.config.settings.custom_accent_rgb, true)
        };

        // Music active/grace state (used both by Top Center Hub and Classic Music Card)
        let is_playing_now = self.media.as_ref().is_some_and(|m| m.playing);
        let in_music_preview =
            self.settings_ui.open && self.settings_ui.tab == settings::SettingsTab::Music;
        if is_playing_now {
            self.music_has_been_active = true;
            self.music_playing_since_stop = None;
        } else if self.music_has_been_active && self.music_playing_since_stop.is_none() {
            self.music_playing_since_stop = Some(Instant::now());
        }
        let in_grace = self.music_has_been_active
            && self
                .music_playing_since_stop
                .is_some_and(|t| t.elapsed() < Duration::from_millis(5500));

        let top_y_eff = top_y + top_dy * 0.5;

        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(Color32::TRANSPARENT))
            .show(ctx, |ui| {
                // Top-left Weather when Top Center Hub is off
                let mut left_bottom = top_y_eff;
                let classic_alpha = top_alpha * hub_other_vis;
                if !self.config.settings.top_hub_enabled
                    && self.config.settings.show_weather
                    && classic_alpha > 0.01
                {
                    let fg = ui.painter();
                    let wx_text = match &self.weather {
                        Some(w) => w.format_line(
                            &self.config.settings.weather_unit,
                            self.config.settings.weather_show_city,
                        ),
                        None => "Right now it's 24°C · Partly Cloudy".to_string(),
                    };
                    draw_shadowed_text(
                        fg,
                        Pos2::new(margin_x, left_bottom),
                        egui::Align2::LEFT_TOP,
                        &wx_text,
                        FontId::proportional(self.config.settings.weather_font_size as f32),
                        mul_alpha(premul_white(230), classic_alpha),
                    );
                    left_bottom += self.config.settings.weather_font_size as f32 + 12.0;
                }

                self.classic_music_moving = false;
                if self.config.settings.top_hub_enabled {
                    self.classic_music_pos = None;
                    if top_alpha > 0.01 {
                        self.paint_top_center_hub(
                            ui,
                            ctx,
                            screen,
                            margin_x,
                            top_y_eff,
                            top_alpha,
                            clarity,
                            overlay_accent,
                            is_playing_now,
                            in_grace,
                            in_music_preview,
                        );
                    }
                } else {
                    // Classic compact joystick icon (no banner toast, no green dot, no battery/USB) + top-right Settings + animated Top Left / Top Right Music widget
                    let preview_active = self
                        .pad_preview_until
                        .is_some_and(|until| Instant::now() < until);
                    if !preview_active {
                        self.pad_preview_until = None;
                    }
                    let classic_ctrl_wanted = self.config.settings.controller_enabled
                        && self.config.settings.controller_compact_idle
                        && (self.pad_connected || preview_active);
                    let classic_ctrl_vis = ctx.animate_bool_with_time(
                        egui::Id::new("classic_ctrl_icon_vis"),
                        classic_ctrl_wanted,
                        0.24,
                    );
                    if classic_ctrl_vis > 0.01 && classic_alpha > 0.01 {
                        let badge_rect = Rect::from_min_size(
                            Pos2::new(margin_x, left_bottom),
                            Vec2::splat(36.0),
                        );
                        let idle_fill_a = ((0.22 + 0.36 * clarity) * 255.0).round() as u8;
                        let idle_border_a = ((0.12 + 0.18 * clarity) * 255.0).round() as u8;
                        let eff_a = classic_alpha * classic_ctrl_vis;
                        paint_hub_surface_capsule(
                            ui.painter(),
                            badge_rect,
                            self.config.settings.surface_style,
                            0.0,
                            false,
                            overlay_accent,
                            idle_fill_a,
                            idle_border_a,
                            eff_a,
                        );
                        let pad_tex = self.hub_icon_tex(ctx, HubIconShape::Gamepad, 20.0);
                        let pad_snap = (20.0 * ppp).round().clamp(12.0, 128.0) / ppp;
                        let icon_rect = Rect::from_min_size(
                            Pos2::new(
                                ((badge_rect.center().x - pad_snap * 0.5) * ppp).round() / ppp,
                                ((badge_rect.center().y - pad_snap * 0.5) * ppp).round() / ppp,
                            ),
                            Vec2::splat(pad_snap),
                        );
                        egui::Image::new(egui::load::SizedTexture::new(
                            pad_tex.id(),
                            icon_rect.size(),
                        ))
                        .tint(mul_alpha(premul_white(238), eff_a))
                        .paint_at(ui, icon_rect);
                    }

                    if top_alpha > 0.01 {
                        let classic_toggle_x = (screen.max.x - 102.0 - tb_right)
                            * (1.0 - self.desktop_peek_t)
                            + (screen.center().x - 18.0) * self.desktop_peek_t;
                        let classic_toggle_rect = Rect::from_min_size(
                            Pos2::new(
                                (classic_toggle_x * ppp).round() / ppp,
                                (top_y_eff * ppp).round() / ppp,
                            ),
                            Vec2::splat(36.0),
                        );
                        self.desktop_toggle_rect = Some(classic_toggle_rect);
                        let ct_resp = ui.allocate_rect(classic_toggle_rect, Sense::click());
                        let ct_hov = ctx.animate_bool_with_time(
                            egui::Id::new("classic_desktop_toggle_hov"),
                            ct_resp.hovered(),
                            0.15,
                        );
                        paint_hub_surface_capsule(
                            ui.painter(),
                            classic_toggle_rect,
                            self.config.settings.surface_style,
                            ct_hov,
                            false,
                            overlay_accent,
                            ((0.22 + 0.36 * clarity) * 255.0).round() as u8,
                            ((0.12 + 0.18 * clarity) * 255.0).round() as u8,
                            top_alpha,
                        );
                        let inner_scale =
                            f32::from(self.config.settings.hub_icon_scale).clamp(80.0, 150.0)
                                / 100.0;
                        let home_shape = if self.desktop_peek_t >= 0.5 {
                            HubIconShape::HomeKoko
                        } else {
                            HubIconShape::HomeDesktop
                        };
                        let home_side = (19.0 * inner_scale).clamp(12.0, 29.0);
                        let home_tex = self.hub_icon_tex(ctx, home_shape, home_side);
                        let home_snap = (home_side * ppp).round().clamp(12.0, 128.0) / ppp;
                        let icon_rect = Rect::from_min_size(
                            Pos2::new(
                                ((classic_toggle_rect.center().x - home_snap * 0.5) * ppp).round()
                                    / ppp,
                                ((classic_toggle_rect.center().y - home_snap * 0.5) * ppp).round()
                                    / ppp,
                            ),
                            Vec2::splat(home_snap),
                        );
                        egui::Image::new(egui::load::SizedTexture::new(
                            home_tex.id(),
                            icon_rect.size(),
                        ))
                        .tint(mul_alpha(
                            premul_white(if ct_hov > 0.1 { 255 } else { 238 }),
                            top_alpha,
                        ))
                        .paint_at(ui, icon_rect);
                        if ct_resp.clicked() {
                            self.toggle_desktop_peek(ctx);
                        }
                    }

                    if classic_alpha > 0.01 {
                        let settings_rect = Rect::from_min_size(
                            Pos2::new(
                                ((screen.max.x - 56.0 - tb_right) * ppp).round() / ppp,
                                (top_y_eff * ppp).round() / ppp,
                            ),
                            Vec2::splat(36.0),
                        );
                        self.hub_settings_rect = Some(settings_rect);
                        let settings_resp = ui.allocate_rect(settings_rect, Sense::click());
                        let settings_hov = ctx.animate_bool_with_time(
                            egui::Id::new("classic_settings_hov"),
                            settings_resp.hovered() || self.settings_ui.open,
                            0.15,
                        );
                        let settings_hint_active = self.startup_hint_step == StartupHintStep::Settings
                            && hub_other_vis > 0.75
                            && !self.desktop_peek
                            && !self.settings_ui.open;
                        let idle_fill_a = ((0.22 + 0.36 * clarity) * 255.0).round() as u8;
                        let idle_border_a = ((0.12 + 0.18 * clarity) * 255.0).round() as u8;
                        paint_hub_surface_capsule(
                            ui.painter(),
                            settings_rect,
                            self.config.settings.surface_style,
                            settings_hov,
                            self.settings_ui.open || settings_hint_active,
                            overlay_accent,
                            idle_fill_a,
                            idle_border_a,
                            classic_alpha,
                        );
                        if hub_other_vis > 0.35 {
                            let inner_scale =
                                f32::from(self.config.settings.hub_icon_scale).clamp(80.0, 150.0)
                                    / 100.0;
                            let gear_side = (19.0 * inner_scale).clamp(12.0, 29.0);
                            let gear_tex = self.hub_icon_tex(ctx, HubIconShape::Gear, gear_side);
                            let gear_snap = (gear_side * ppp).round().clamp(12.0, 128.0) / ppp;
                            let icon_rect = Rect::from_min_size(
                                Pos2::new(
                                    ((settings_rect.center().x - gear_snap * 0.5) * ppp).round()
                                        / ppp,
                                    ((settings_rect.center().y - gear_snap * 0.5) * ppp).round()
                                        / ppp,
                                ),
                                Vec2::splat(gear_snap),
                            );
                            let gear_col = mul_alpha(
                                premul_white(if settings_hov > 0.1 { 255 } else { 234 }),
                                classic_alpha,
                            );
                            egui::Image::new(egui::load::SizedTexture::new(
                                gear_tex.id(),
                                icon_rect.size(),
                            ))
                            .tint(gear_col)
                            .paint_at(ui, icon_rect);
                        }
                        if settings_resp.clicked() && hub_other_vis > 0.5 {
                            self.startup_hint_step = StartupHintStep::None;
                            self.settings_ui.open = !self.settings_ui.open;
                            if self.settings_ui.open {
                                self.settings_ui.tab = settings::SettingsTab::General;
                                ctx.send_viewport_cmd_to(
                                    egui::ViewportId::from_hash_of("koko_settings_viewport"),
                                    egui::ViewportCommand::Focus,
                                );
                            }
                        }
                    }

                    let ctrl_icon_space = classic_ctrl_vis * 44.0;
                    let pos_right = Pos2::new(screen.max.x - 380.0 - tb_right, top_y_eff + 50.0);
                    let pos_left = Pos2::new(margin_x, left_bottom + ctrl_icon_space);
                    let target_pos = match self.config.settings.music_position {
                        MusicPosition::TopRight => pos_right,
                        MusicPosition::TopLeft => pos_left,
                    };

                    let show_music_now = self.config.settings.show_music_player
                        && (in_music_preview || is_playing_now || (in_grace && self.media.is_some()));
                    let music_vis_t = ctx.animate_bool_with_time(
                        egui::Id::new("music_card_vis"),
                        show_music_now,
                        0.35,
                    );
                    let card_pos_base = if music_vis_t <= 0.01 {
                        self.classic_music_pos = Some(target_pos);
                        target_pos
                    } else {
                        let cur = self.classic_music_pos.get_or_insert(target_pos);
                        let diff = target_pos - *cur;
                        if diff.length_sq() > 0.25 {
                            let ease = 1.0 - (-13.5 * dt).exp();
                            *cur += diff * ease;
                            self.classic_music_moving = true;
                            ctx.request_repaint();
                        } else {
                            *cur = target_pos;
                        }
                        *cur
                    };

                    if music_vis_t > 0.01 && classic_alpha > 0.01 {
                        let mut card_pos = card_pos_base;
                        card_pos.y += (1.0 - music_vis_t) * 12.0;
                        let card_order = if self.settings_ui.open {
                            egui::Order::Middle
                        } else {
                            egui::Order::Foreground
                        };
                        egui::Area::new(egui::Id::new("koko_classic_music_card"))
                            .order(card_order)
                            .constrain(false)
                            .fixed_pos(card_pos)
                            .show(ctx, |card_ui| {
                                card_ui.set_clip_rect(screen);
                                self.draw_music_card(
                                    card_ui,
                                    ctx,
                                    card_pos,
                                    music_vis_t * classic_alpha,
                                    clarity,
                                    overlay_accent,
                                );
                            });
                    }
                }

                // Bottom-anchored Applications (1 or 2 independent rows) + Games (1 row) bars
                let games = vis_games;
                let icon_card_side = f32::from(self.config.settings.app_icon_size) + 28.0;
                let cover_w = f32::from(self.config.settings.game_cover_width);
                let cover_h = cover_w * 0.5;
                if self.drag_state.is_none()
                    && self.last_autohide_check.elapsed() >= Duration::from_millis(2500)
                {
                    self.last_autohide_check = Instant::now();
                    self.cached_autohide_taskbar = is_taskbar_autohide();
                }
                let mut bottom_pad = self.config.settings.taskbar_distance as f32;
                if tb_bottom > 0.5 {
                    bottom_pad += tb_bottom;
                } else if !self.config.settings.fill_autohide_taskbar && self.cached_autohide_taskbar {
                    bottom_pad += 48.0;
                }

                let avail_w = (screen.width() - margin_x * 2.0).max(200.0);
                let game_gap = 24.0_f32;
                let game_zoom_ratio = f32::from(self.config.settings.game_hover_zoom) / 100.0;
                let game_zoom_half_h = cover_h * game_zoom_ratio * 0.5;
                let games_block_h = cover_h + 36.0 + game_zoom_half_h * 0.65;
                let games_y = screen.max.y - bottom_pad - games_block_h - 6.0;

                let app_zoom_grow = f32::from(self.config.settings.app_hover_zoom) * 0.5;
                let app_top_pad = app_zoom_grow * 1.45 + 6.0;
                let app_bottom_pad = app_zoom_grow * 0.55 + 26.0;
                let app_side_pad = (app_zoom_grow + 6.0).clamp(10.0, (margin_x - 2.0).max(10.0));
                let two_app_rows = self.config.settings.app_two_rows;
                let two_rows_raw = ctx.animate_bool_with_time(
                    egui::Id::new("app_two_rows_anim"),
                    two_app_rows,
                    0.28,
                );
                let two_rows_t = ease_out_cubic(two_rows_raw);
                let app_row_count = if two_app_rows || two_rows_t > 0.01 { 2usize } else { 1usize };
                let app_row_step = (icon_card_side + app_top_pad + app_bottom_pad + 4.0)
                    .max(icon_card_side + 46.0);
                let slot_w = icon_card_side + 12.0;
                self.app_slot_step_x = slot_w + 18.0;
                self.app_row_rects = [Rect::NOTHING, Rect::NOTHING];

                let apps_base_y = games_y - game_zoom_half_h * 1.55 - icon_card_side - 44.0;

                if !self.config.settings.hide_applications {
                    for row_idx in 0..app_row_count {
                        let row_u8 = row_idx as u8;
                        let row_alpha_mult = if row_idx == 1 { two_rows_t } else { 1.0 };
                        let row_slide_dy = if row_idx == 1 { (1.0 - two_rows_t) * 14.0 } else { 0.0 };
                        let rows_from_bottom = if row_idx == 0 { two_rows_t } else { 0.0 };
                        let row_y = apps_base_y - rows_from_bottom * app_row_step + row_slide_dy;
                        let app_strip_rect = Rect::from_min_size(
                            Pos2::new(margin_x - app_side_pad, row_y - app_top_pad),
                            Vec2::new(
                                avail_w + app_side_pad * 2.0,
                                icon_card_side + app_top_pad + app_bottom_pad,
                            ),
                        );
                        self.app_row_rects[row_idx] = app_strip_rect;

                        let row_apps = &app_rows_items[row_idx];
                        let has_plus = row_idx == 0;
                        let max_apps_scroll = self.apps_scroll_max[row_idx];

                        if self.apps_scroll_target[row_idx] > max_apps_scroll {
                            self.apps_scroll_target[row_idx] = max_apps_scroll;
                            self.apps_scroll_x[row_idx] =
                                self.apps_scroll_x[row_idx].min(max_apps_scroll);
                        }

                        if !wants_modal_level
                            && max_apps_scroll > 0.5
                            && ctx
                                .input(|i| i.pointer.hover_pos())
                                .is_some_and(|p| app_strip_rect.contains(p))
                        {
                            let raw_d = ctx.input(|i| i.raw_scroll_delta);
                            if raw_d.y.abs() > 0.01 || raw_d.x.abs() > 0.01 {
                                self.pad_scroll_pending = false;
                                self.apps_scroll_target[row_idx] = (self.apps_scroll_target[row_idx]
                                    - raw_d.y * 3.2
                                    - raw_d.x * 2.2)
                                    .clamp(0.0, max_apps_scroll);
                                self.apps_scroll_animating[row_idx] = true;
                                self.apps_scroll_apply[row_idx] = true;
                            }
                        }
                        if max_apps_scroll > 0.5
                            && self.drag_state.as_ref().is_some_and(|d| {
                                d.section == FocusSection::Apps && d.hover_target_row == row_u8
                            })
                        {
                            if let Some(ptr) =
                                ctx.input(|i| i.pointer.latest_pos().or(i.pointer.interact_pos()))
                            {
                                let zone = 110.0_f32.min(app_strip_rect.width() * 0.25);
                                if ptr.x < app_strip_rect.min.x + zone {
                                    let factor = ((app_strip_rect.min.x + zone - ptr.x) / zone)
                                        .clamp(0.0, 1.0);
                                    let vel = 1250.0 * factor.powf(0.85);
                                    self.apps_scroll_target[row_idx] =
                                        (self.apps_scroll_target[row_idx] - vel * dt)
                                            .clamp(0.0, max_apps_scroll);
                                    self.apps_scroll_animating[row_idx] = true;
                                    self.apps_scroll_apply[row_idx] = true;
                                    ctx.request_repaint();
                                } else if ptr.x > app_strip_rect.max.x - zone {
                                    let factor = ((ptr.x - (app_strip_rect.max.x - zone)) / zone)
                                        .clamp(0.0, 1.0);
                                    let vel = 1250.0 * factor.powf(0.85);
                                    self.apps_scroll_target[row_idx] =
                                        (self.apps_scroll_target[row_idx] + vel * dt)
                                            .clamp(0.0, max_apps_scroll);
                                    self.apps_scroll_animating[row_idx] = true;
                                    self.apps_scroll_apply[row_idx] = true;
                                    ctx.request_repaint();
                                }
                            }
                        }
                        let mut apply_app_offset = self.apps_scroll_apply[row_idx];
                        if self.apps_scroll_animating[row_idx] {
                            apply_app_offset = true;
                            let diff = self.apps_scroll_target[row_idx] - self.apps_scroll_x[row_idx];
                            if diff.abs() < 0.35 {
                                self.apps_scroll_x[row_idx] = self.apps_scroll_target[row_idx];
                                self.apps_scroll_animating[row_idx] = false;
                                            self.apps_scroll_apply[row_idx] = false;
                                self.apps_scroll_apply[row_idx] = false;
                            } else {
                                let alpha = 1.0 - (-18.0 * dt).exp();
                                self.apps_scroll_x[row_idx] += diff * alpha;
                                ctx.request_repaint();
                            }
                        }

                        let fade = HorizontalFade::from_strip(
                            app_strip_rect,
                            self.apps_scroll_x[row_idx],
                            max_apps_scroll,
                            56.0 + app_side_pad,
                        );

                        let mut strip_ui =
                            ui.new_child(egui::UiBuilder::new().max_rect(app_strip_rect));
                        let mut app_sa = egui::ScrollArea::horizontal()
                            .id_salt(("apps_bar_scroll", row_idx))
                            .scroll_bar_visibility(
                                egui::scroll_area::ScrollBarVisibility::AlwaysHidden,
                            );
                        if apply_app_offset {
                            app_sa = app_sa.horizontal_scroll_offset(self.apps_scroll_x[row_idx]);
                        }
                        let app_sa_out = app_sa.show(&mut strip_ui, |ui| {
                            ui.vertical(|ui| {
                                ui.add_space(app_top_pad);
                                ui.horizontal(|ui| {
                                    ui.add_space(app_side_pad);
                                    ui.spacing_mut().item_spacing.x = 18.0;
                                    let row_origin = ui.cursor().min;
                                    self.app_row_origins[row_idx] = row_origin;

                                    if let Some(drag) = self
                                        .drag_state
                                        .as_ref()
                                        .filter(|d| {
                                            d.section == FocusSection::Apps
                                                && d.hover_target_row == row_u8
                                        })
                                    {
                                        let max_dst = if drag.src_row == row_u8 {
                                            row_apps.len().saturating_sub(1)
                                        } else {
                                            row_apps.len()
                                        };
                                        let dst = drag
                                            .hover_target_idx
                                            .unwrap_or(if drag.src_row == row_u8 {
                                                drag.src_idx
                                            } else {
                                                row_apps.len()
                                            })
                                            .min(max_dst);
                                        let ph_slot_x = row_origin.x + (dst as f32) * (slot_w + 18.0);
                                        let ph_rect = Rect::from_center_size(
                                            Pos2::new(
                                                ph_slot_x + slot_w * 0.5,
                                                row_origin.y + icon_card_side * 0.5,
                                            ),
                                            Vec2::splat(icon_card_side),
                                        );
                                        let ph_round = (self.config.settings.icon_roundness as f32
                                            / 100.0)
                                            * (ph_rect.width() * 0.5);
                                        paint_rounded_rect_faded(
                                            ui.painter(),
                                            ph_rect,
                                            ph_round,
                                            Color32::from_rgba_premultiplied(44, 48, 58, 92),
                                            fade,
                                        );
                                        paint_rounded_stroke_faded(
                                            ui.painter(),
                                            ph_rect,
                                            ph_round,
                                            Stroke::new(1.3_f32, premul_white(95)),
                                            fade,
                                        );
                                    }

                                    if two_app_rows && row_idx == 1 && row_apps.is_empty() && !self.drag_state.as_ref().is_some_and(|d| d.section == FocusSection::Apps && d.hover_target_row == 1)
                                    {
                                        let hint_w = (slot_w * 1.85).max(136.0);
                                        let hint_h = icon_card_side + 26.0;
                                        let (hint_slot, _) = ui.allocate_exact_size(
                                            Vec2::new(hint_w, hint_h),
                                            Sense::hover(),
                                        );
                                        let hint_rect = Rect::from_min_size(
                                            hint_slot.min,
                                            Vec2::new(hint_w, icon_card_side),
                                        );
                                        let hint_round = (self.config.settings.icon_roundness as f32
                                            / 100.0)
                                            * (icon_card_side * 0.5);
                                        ui.painter().rect(
                                            hint_rect,
                                            Rounding::same(hint_round),
                                            mul_alpha(
                                                Color32::from_rgba_premultiplied(16, 20, 28, 72),
                                                row_alpha_mult,
                                            ),
                                            Stroke::new(
                                                1.0_f32,
                                                mul_alpha(premul_white(46), row_alpha_mult),
                                            ),
                                        );
                                        ui.painter().text(
                                            hint_rect.center(),
                                            egui::Align2::CENTER_CENTER,
                                            "Drop apps here",
                                            FontId::proportional(11.5),
                                            mul_alpha(premul_white(175), row_alpha_mult),
                                        );
                                    }

                                    for (local_idx, (global_idx, item)) in
                                        row_apps.iter().enumerate()
                                    {
                                        let slot_h = icon_card_side + 26.0;
                                        let (slot_rect, resp) = ui.allocate_exact_size(
                                            Vec2::new(slot_w, slot_h),
                                            Sense::click_and_drag(),
                                        );
                                        let base_rect = Rect::from_center_size(
                                            Pos2::new(
                                                slot_rect.center().x,
                                                slot_rect.min.y + icon_card_side * 0.5,
                                            ),
                                            Vec2::splat(icon_card_side),
                                        );
                                        self.cur_app_slots.push((
                                            *global_idx,
                                            row_u8,
                                            local_idx,
                                            base_rect,
                                        ));

                                        let is_dragged_src =
                                            self.drag_state.as_ref().is_some_and(|d| {
                                                d.section == FocusSection::Apps
                                                    && d.name == item.name
                                                    && d.path == item.path
                                            });

                                        let icon_entry = self.load_app_icon(ctx, item);

                                        if resp.drag_started_by(egui::PointerButton::Primary)
                                            && self.drag_state.is_none()
                                        {
                                            let grab_offset = ctx
                                                .input(|i| {
                                                    i.pointer
                                                        .latest_pos()
                                                        .or(i.pointer.interact_pos())
                                                })
                                                .map(|p| p - base_rect.min)
                                                .unwrap_or(base_rect.size() * 0.5);
                                            self.drag_state = Some(DragReorderState {
                                                section: FocusSection::Apps,
                                                src_row: row_u8,
                                                src_idx: local_idx,
                                                name: item.name.clone(),
                                                path: item.path.clone(),
                                                icon: item.icon.clone(),
                                                ghost_app: icon_entry.clone(),
                                                grab_offset,
                                                card_size: base_rect.size(),
                                                hover_target_row: row_u8,
                                                hover_target_idx: Some(local_idx),
                                            });
                                            self.apps_scroll_animating[row_idx] = false;
                                        }

                                        let hov_t = ctx.animate_bool(
                                            egui::Id::new((
                                                "app_hov",
                                                row_idx,
                                                &item.path,
                                                &item.name,
                                            )),
                                            resp.hovered() && self.drag_state.is_none(),
                                        );

                                        let app_key = format!("{}|{}", item.name, item.path);
                                        if let Some(from_pos) =
                                            self.pending_app_from_pos.remove(&app_key)
                                        {
                                            let delta = from_pos - base_rect.min;
                                            if delta.length_sq() > 0.25 {
                                                self.app_visual_offsets
                                                    .insert(app_key.clone(), delta);
                                                ctx.request_repaint();
                                            }
                                        }
                                        let anim_offset = self
                                            .app_visual_offsets
                                            .get(&app_key)
                                            .copied()
                                            .unwrap_or(Vec2::ZERO);

                                        let (app_alpha_base, app_dy) = self.startup_segment(
                                            0.12 + (local_idx.min(10) as f32) * 0.025,
                                            0.38,
                                        );
                                        let app_alpha = app_alpha_base * row_alpha_mult;
                                        let grow = hov_t * app_zoom_grow;
                                        let app_lift = hov_t * (app_zoom_grow * 0.45);
                                        let mut card_rect = base_rect
                                            .translate(
                                                anim_offset + Vec2::new(0.0, app_dy - app_lift),
                                            )
                                            .expand(grow);
                                        let at_rest = hov_t < 0.01
                                            && anim_offset.length_sq() < 0.01
                                            && app_dy.abs() < 0.01;
                                        if at_rest {
                                            let ppp = ctx.pixels_per_point().max(1.0);
                                            let snap_px = |v: f32| -> f32 { (v * ppp).round() / ppp };
                                            let side_px = snap_px(card_rect.width());
                                            card_rect = Rect::from_min_size(
                                                Pos2::new(
                                                    snap_px(card_rect.min.x),
                                                    snap_px(card_rect.min.y),
                                                ),
                                                Vec2::splat(side_px),
                                            );
                                        }
                                        let round = (self.config.settings.icon_roundness as f32
                                            / 100.0)
                                            * (card_rect.width() * 0.5);

                                        if app_alpha > 0.01 {
                                            let expand_v_clip = anim_offset.y.abs() > 0.5;
                                            let saved_clip = ui.clip_rect();
                                            if expand_v_clip {
                                                ui.set_clip_rect(Rect::from_min_max(
                                                    Pos2::new(saved_clip.min.x, screen.min.y),
                                                    Pos2::new(saved_clip.max.x, screen.max.y),
                                                ));
                                            }
                                            if !is_dragged_src {
                                                let glass_mode =
                                                    self.config.settings.app_icon_glass_bg;
                                                let (surface_bg, surface_border) =
                                                    app_surface_card_style(
                                                        self.config.settings.surface_style,
                                                        clarity,
                                                        hov_t,
                                                    );
                                                let card_bg = if glass_mode {
                                                    mul_alpha(surface_bg, app_alpha)
                                                } else {
                                                    mul_alpha(
                                                        icon_entry
                                                            .as_ref()
                                                            .map(|e| e.bg)
                                                            .unwrap_or_else(|| {
                                                                Color32::from_rgba_premultiplied(
                                                                    36, 40, 50, 215,
                                                                )
                                                            }),
                                                        app_alpha,
                                                    )
                                                };

                                                let border = if hov_t > 0.02 {
                                                    let hov_border_col = premul_white(
                                                        (hov_t * 240.0).round() as u8,
                                                    );
                                                    Stroke::new(
                                                        2.0_f32,
                                                        mul_alpha(hov_border_col, app_alpha),
                                                    )
                                                } else if glass_mode {
                                                    Stroke::new(
                                                        surface_border.width,
                                                        mul_alpha(surface_border.color, app_alpha),
                                                    )
                                                } else {
                                                    Stroke::NONE
                                                };

                                                paint_rounded_rect_faded(
                                                    ui.painter(),
                                                    card_rect,
                                                    round,
                                                    card_bg,
                                                    fade,
                                                );
                                                paint_rounded_stroke_faded(
                                                    ui.painter(),
                                                    card_rect,
                                                    round,
                                                    border,
                                                    fade,
                                                );

                                                if let Some(entry) = icon_entry {
                                                    let (tex_id, inner) = if at_rest {
                                                        let ppp =
                                                            ctx.pixels_per_point().max(1.0);
                                                        let snap_px =
                                                            |v: f32| -> f32 { (v * ppp).round() / ppp };
                                                        let exact_side =
                                                            entry.rest_px as f32 / ppp;
                                                        let min_x = snap_px(
                                                            card_rect.center().x - exact_side * 0.5,
                                                        );
                                                        let min_y = snap_px(
                                                            card_rect.center().y - exact_side * 0.5,
                                                        );
                                                        (
                                                            entry.rest_tex.id(),
                                                            Rect::from_min_size(
                                                                Pos2::new(min_x, min_y),
                                                                Vec2::splat(exact_side),
                                                            ),
                                                        )
                                                    } else {
                                                        let pad = if glass_mode {
                                                            card_rect.width()
                                                                * if entry.full_bleed {
                                                                    0.11
                                                                } else {
                                                                    0.09
                                                                }
                                                        } else if entry.full_bleed {
                                                            0.0
                                                        } else {
                                                            card_rect.width() * 0.08
                                                        };
                                                        (entry.tex.id(), card_rect.shrink(pad))
                                                    };
                                                    let inner_round = if glass_mode {
                                                        (round * 0.62).max(5.0)
                                                    } else if entry.full_bleed {
                                                        round
                                                    } else {
                                                        (round * 0.55).max(4.0)
                                                    };
                                                    let full_uv = Rect::from_min_max(
                                                        Pos2::new(0.0, 0.0),
                                                        Pos2::new(1.0, 1.0),
                                                    );
                                                    paint_rounded_image_faded(
                                                        ui,
                                                        tex_id,
                                                        inner,
                                                        full_uv,
                                                        inner_round,
                                                        premul_white(
                                                            (app_alpha * 255.0).round() as u8,
                                                        ),
                                                        fade,
                                                    );
                                                } else {
                                                    let ch = item
                                                        .name
                                                        .chars()
                                                        .next()
                                                        .unwrap_or('A')
                                                        .to_uppercase()
                                                        .to_string();
                                                    draw_shadowed_text_faded(
                                                        ui.painter(),
                                                        card_rect.center(),
                                                        egui::Align2::CENTER_CENTER,
                                                        &ch,
                                                        FontId::proportional(20.0),
                                                        mul_alpha(Color32::WHITE, app_alpha),
                                                        fade,
                                                    );
                                                }
                                            }

                                            if !self.config.settings.hide_applications_label
                                                && !is_dragged_src
                                            {
                                                draw_shadowed_text_faded(
                                                    ui.painter(),
                                                    Pos2::new(
                                                        card_rect.center().x,
                                                        card_rect.max.y + 6.0,
                                                    ),
                                                    egui::Align2::CENTER_TOP,
                                                    &item.name,
                                                    FontId::proportional(11.5),
                                                    mul_alpha(premul_white(245), app_alpha),
                                                    fade,
                                                );
                                            }
                                            if expand_v_clip {
                                                ui.set_clip_rect(saved_clip);
                                            }
                                        }

                                        resp.context_menu(|ui| {
                                            if two_app_rows {
                                                let move_label = if row_u8 == 0 {
                                                    "Move to Row 2"
                                                } else {
                                                    "Move to Row 1"
                                                };
                                                if ui.button(move_label).clicked() {
                                                    let target_r = if row_u8 == 0 { 1 } else { 0 };
                                                    let target_len =
                                                        app_rows_items[target_r as usize].len();
                                                    self.reorder_app_item(
                                                        &item.name,
                                                        &item.path,
                                                        target_r,
                                                        target_len,
                                                    );
                                                    ui.close_menu();
                                                }
                                            }
                                            if ui.button("Hide application").clicked() {
                                                if let Some(real) = self
                                                    .config
                                                    .apps
                                                    .iter_mut()
                                                    .find(|a| {
                                                        a.name == item.name && a.path == item.path
                                                    })
                                                {
                                                    real.hidden = true;
                                                    let _ =
                                                        self.config.save(&self.paths.config_file);
                                                }
                                                ui.close_menu();
                                            }
                                        });

                                        if resp.clicked() && self.drag_state.is_none() {
                                            let _ = launch_target(&item.path);
                                        }
                                    }

                                    if has_plus {
                                        let add_slot_h = icon_card_side + 26.0;
                                        let (add_slot, add_resp) = ui.allocate_exact_size(
                                            Vec2::new(slot_w, add_slot_h),
                                            Sense::click(),
                                        );
                                        let add_hov = ctx.animate_bool(
                                            egui::Id::new("app_add_hover"),
                                            add_resp.hovered(),
                                        );
                                        let (add_alpha, add_dy) = self.startup_segment(
                                            0.12 + (row_apps.len().min(10) as f32) * 0.025,
                                            0.38,
                                        );
                                        if add_alpha > 0.01 {
                                            let add_rect = Rect::from_center_size(
                                                Pos2::new(
                                                    add_slot.center().x,
                                                    add_slot.min.y + icon_card_side * 0.5 + add_dy,
                                                ),
                                                Vec2::splat(icon_card_side),
                                            )
                                            .expand(add_hov * 3.0);
                                            let round = (self.config.settings.icon_roundness as f32
                                                / 100.0)
                                                * (add_rect.width() * 0.5);
                                            let add_bg = mul_alpha(
                                                Color32::from_rgba_premultiplied(
                                                    (14.0 + add_hov * 14.0) as u8,
                                                    (18.0 + add_hov * 16.0) as u8,
                                                    (24.0 + add_hov * 20.0) as u8,
                                                    (26.0 + 145.0 * clarity + add_hov * 55.0)
                                                        .min(235.0)
                                                        as u8,
                                                ),
                                                add_alpha,
                                            );
                                            let add_stroke = Stroke::new(
                                                1.1_f32,
                                                mul_alpha(
                                                    premul_white(
                                                        (36.0 + 35.0 * clarity + add_hov * 145.0)
                                                            .min(235.0)
                                                            as u8,
                                                    ),
                                                    add_alpha,
                                                ),
                                            );
                                            paint_rounded_rect_faded(
                                                ui.painter(),
                                                add_rect,
                                                round,
                                                add_bg,
                                                fade,
                                            );
                                            paint_rounded_stroke_faded(
                                                ui.painter(),
                                                add_rect,
                                                round,
                                                add_stroke,
                                                fade,
                                            );
                                            let c = add_rect.center();
                                            let arm = 8.5_f32;
                                            let plus_col = mul_alpha(Color32::WHITE, add_alpha);
                                            paint_horizontal_faded_line(
                                                ui.painter(),
                                                Pos2::new(c.x - arm, c.y),
                                                Pos2::new(c.x + arm, c.y),
                                                Stroke::new(2.0_f32, plus_col),
                                                fade,
                                            );
                                            let v_a = fade.alpha_at(c.x);
                                            if v_a > 0.01 {
                                                ui.painter().line_segment(
                                                    [
                                                        Pos2::new(c.x, c.y - arm),
                                                        Pos2::new(c.x, c.y + arm),
                                                    ],
                                                    Stroke::new(2.0_f32, mul_alpha(plus_col, v_a)),
                                                );
                                            }
                                        }
                                        if add_resp.clicked() {
                                            self.settings_ui.add_choice_open = true;
                                        }
                                    }
                                    ui.add_space(app_side_pad);
                                });
                            });
                        });
                        let new_app_max =
                            (app_sa_out.content_size.x - app_sa_out.inner_rect.width()).max(0.0);
                        if (new_app_max - self.apps_scroll_max[row_idx]).abs() > 0.5 {
                            ctx.request_repaint();
                        }
                        self.apps_scroll_max[row_idx] = new_app_max;
                        if !apply_app_offset {
                            self.apps_scroll_x[row_idx] = app_sa_out.state.offset.x;
                            self.apps_scroll_target[row_idx] = app_sa_out.state.offset.x;
                        }
                    }
                }

                if !self.config.settings.hide_separator
                    && !self.config.settings.hide_applications
                    && sep_alpha > 0.01
                {
                    let sep_y = games_y - game_zoom_half_h * 1.45 - 12.0;
                    ui.painter().line_segment(
                        [Pos2::new(margin_x, sep_y), Pos2::new(screen.max.x - margin_x, sep_y)],
                        Stroke::new(1.0_f32, mul_alpha(premul_white(38), sep_alpha)),
                    );
                }

                // Games bar (1 row, horizontal edge fade, animated additions, hovered cover on top)
                let zoom_pad = game_zoom_half_h * 1.45 + 14.0;
                let side_pad = (cover_w * game_zoom_ratio * 0.5 + 4.0).clamp(12.0, margin_x);
                let games_area = Rect::from_min_size(
                    Pos2::new(margin_x - side_pad, games_y - zoom_pad),
                    Vec2::new(avail_w + side_pad * 2.0, games_block_h + zoom_pad * 2.0),
                );

                let mut games_ui = ui.new_child(egui::UiBuilder::new().max_rect(games_area));
                let max_scroll_x = self.games_scroll_max;

                if self.games_scroll_target > max_scroll_x {
                    self.games_scroll_target = max_scroll_x;
                    self.games_scroll_pos = self.games_scroll_pos.min(max_scroll_x);
                }

                if !wants_modal_level
                    && max_scroll_x > 0.5
                    && ctx
                        .input(|i| i.pointer.hover_pos())
                        .is_some_and(|p| games_area.contains(p))
                {
                    let raw_d = ctx.input(|i| i.raw_scroll_delta);
                    if raw_d.y.abs() > 0.01 || raw_d.x.abs() > 0.01 {
                        self.pad_scroll_pending = false;
                        self.games_scroll_target = (self.games_scroll_target
                            - raw_d.y * 4.2
                            - raw_d.x * 2.6)
                            .clamp(0.0, max_scroll_x);
                        self.games_scroll_animating = true;
                        self.games_scroll_apply = true;
                    }
                }

                if max_scroll_x > 0.5
                    && self
                        .drag_state
                        .as_ref()
                        .is_some_and(|d| d.section == FocusSection::Games)
                {
                    if let Some(ptr) =
                        ctx.input(|i| i.pointer.latest_pos().or(i.pointer.interact_pos()))
                    {
                        let zone = 150.0_f32.min(games_area.width() * 0.25);
                        if ptr.x < games_area.min.x + zone {
                            let factor =
                                ((games_area.min.x + zone - ptr.x) / zone).clamp(0.0, 1.0);
                            let vel = 1450.0 * factor.powf(0.85);
                            self.games_scroll_target =
                                (self.games_scroll_target - vel * dt).clamp(0.0, max_scroll_x);
                            self.games_scroll_animating = true;
                            self.games_scroll_apply = true;
                            ctx.request_repaint();
                        } else if ptr.x > games_area.max.x - zone {
                            let factor =
                                ((ptr.x - (games_area.max.x - zone)) / zone).clamp(0.0, 1.0);
                            let vel = 1450.0 * factor.powf(0.85);
                            self.games_scroll_target =
                                (self.games_scroll_target + vel * dt).clamp(0.0, max_scroll_x);
                            self.games_scroll_animating = true;
                            self.games_scroll_apply = true;
                            ctx.request_repaint();
                        }
                    }
                }

                let mut apply_game_offset = self.games_scroll_apply;
                if self.games_scroll_animating {
                    apply_game_offset = true;
                    let diff = self.games_scroll_target - self.games_scroll_pos;
                    if diff.abs() < 0.35 {
                        self.games_scroll_pos = self.games_scroll_target;
                        self.games_scroll_animating = false;
                        self.games_scroll_apply = false;
                    } else {
                        let alpha = 1.0 - (-18.0 * dt).exp();
                        self.games_scroll_pos += diff * alpha;
                        ctx.request_repaint();
                    }
                }

                let games_fade = HorizontalFade::from_strip(
                    games_area,
                    self.games_scroll_pos,
                    max_scroll_x,
                    56.0 + side_pad,
                );

                let mut sa = egui::ScrollArea::horizontal()
                    .id_salt("games_bar_scroll")
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden);
                if apply_game_offset {
                    sa = sa.horizontal_scroll_offset(self.games_scroll_pos);
                }
                let sa_out = sa.show(&mut games_ui, |ui| {
                    ui.vertical(|ui| {
                        ui.add_space(zoom_pad);
                        let mut deferred_paints: Vec<DeferredGameTilePaint> =
                            Vec::with_capacity(games.len());
                        ui.horizontal(|ui| {
                            ui.add_space(side_pad);
                            ui.spacing_mut().item_spacing.x = game_gap;
                            if let Some(drag) = self
                                .drag_state
                                .as_ref()
                                .filter(|d| d.section == FocusSection::Games)
                            {
                                if !games.is_empty() {
                                    let dst = drag
                                        .hover_target_idx
                                        .unwrap_or(drag.src_idx)
                                        .min(games.len() - 1);
                                    let origin = ui.cursor().min;
                                    let ph_rect = Rect::from_min_size(
                                        Pos2::new(
                                            origin.x + (dst as f32) * (cover_w + game_gap),
                                            origin.y,
                                        ),
                                        Vec2::new(cover_w, cover_h),
                                    );
                                    let ph_round =
                                        (self.config.settings.icon_roundness as f32 / 100.0) * 26.0;
                                    paint_rounded_rect_faded(
                                        ui.painter(),
                                        ph_rect,
                                        ph_round,
                                        Color32::from_rgba_premultiplied(44, 48, 58, 92),
                                        games_fade,
                                    );
                                    paint_rounded_stroke_faded(
                                        ui.painter(),
                                        ph_rect,
                                        ph_round,
                                        Stroke::new(1.5_f32, premul_white(95)),
                                        games_fade,
                                    );
                                }
                            }
                            for (idx, game) in games.iter().enumerate() {
                                if let Some(dp) = self.collect_game_tile(
                                    ui,
                                    ctx,
                                    games_area,
                                    idx,
                                    game,
                                    cover_w,
                                    cover_h,
                                ) {
                                    deferred_paints.push(dp);
                                }
                            }
                            ui.add_space(side_pad);
                        });

                        // Paint non-hovered covers first, then elevated/hovered/focused covers on top
                        let mut order: Vec<usize> = (0..deferred_paints.len()).collect();
                        order.sort_by(|&a, &b| {
                            let pa = &deferred_paints[a];
                            let pb = &deferred_paints[b];
                            let ea = pa.hov_t > 0.01 || pa.focused || pa.pad_grabbed;
                            let eb = pb.hov_t > 0.01 || pb.focused || pb.pad_grabbed;
                            ea.cmp(&eb)
                                .then_with(|| pa.pad_grabbed.cmp(&pb.pad_grabbed))
                                .then_with(|| pa.focused.cmp(&pb.focused))
                                .then_with(|| pa.hov_t.total_cmp(&pb.hov_t))
                                .then_with(|| pa.idx.cmp(&pb.idx))
                        });
                        for &oi in &order {
                            let dp = &deferred_paints[oi];
                            self.paint_deferred_game_tile(ui, dp, games_fade);
                        }
                    });
                });
                let new_game_max =
                    (sa_out.content_size.x - sa_out.inner_rect.width()).max(0.0);
                if (new_game_max - self.games_scroll_max).abs() > 0.5 {
                    ctx.request_repaint();
                }
                self.games_scroll_max = new_game_max;
                if !apply_game_offset {
                    self.games_scroll_pos = sa_out.state.offset.x;
                    self.games_scroll_target = sa_out.state.offset.x;
                }
            });

        // Paint crisp lifted ghost tile while dragging to reorder (1:1 cursor tracking + artwork)
        if let Some(drag) = self.drag_state.clone() {
            if let Some(pointer) = ctx.input(|i| i.pointer.latest_pos().or(i.pointer.interact_pos()))
            {
                let base_rect = Rect::from_min_size(pointer - drag.grab_offset, drag.card_size);
                let float_rect = Rect::from_center_size(base_rect.center(), drag.card_size * 1.04);
                let round = match drag.section {
                    FocusSection::Apps => {
                        (self.config.settings.icon_roundness as f32 / 100.0)
                            * (float_rect.width() * 0.5)
                    }
                    FocusSection::Games => (self.config.settings.icon_roundness as f32 / 100.0) * 26.0,
                };
                egui::Area::new(egui::Id::new("koko_drag_ghost_layer"))
                    .order(egui::Order::Foreground)
                    .interactable(false)
                    .constrain(false)
                    .fixed_pos(float_rect.min)
                    .show(ctx, |ui| {
                        ui.set_clip_rect(screen);
                        let shadow_rect =
                            Rect::from_center_size(float_rect.center() + Vec2::new(0.0, 8.0), float_rect.size());
                        ui.painter().rect_filled(
                            shadow_rect,
                            Rounding::same(round),
                            Color32::from_rgba_premultiplied(0, 0, 0, 95),
                        );

                        match drag.section {
                            FocusSection::Games => {
                                if let Some(t) = self.textures.get(&drag.icon).and_then(|e| e.clone()) {
                                    egui::Image::new(egui::load::SizedTexture::new(
                                        t.id(),
                                        float_rect.size(),
                                    ))
                                    .uv(cover_crop_uv(t.size(), float_rect.size()))
                                    .rounding(Rounding::same(round))
                                    .paint_at(ui, float_rect);
                                } else {
                                    ui.painter().rect_filled(
                                        float_rect,
                                        Rounding::same(round),
                                        Color32::from_rgba_premultiplied(28, 32, 42, 235),
                                    );
                                    ui.painter().text(
                                        float_rect.center(),
                                        egui::Align2::CENTER_CENTER,
                                        &drag.name,
                                        FontId::proportional(13.0),
                                        Color32::WHITE,
                                    );
                                }
                            }
                            FocusSection::Apps => {
                                let glass_mode = self.config.settings.app_icon_glass_bg;
                                let (surf_bg, _) = app_surface_card_style(
                                    self.config.settings.surface_style,
                                    clarity,
                                    1.0,
                                );
                                let card_bg = if glass_mode {
                                    surf_bg
                                } else {
                                    drag.ghost_app
                                        .as_ref()
                                        .map(|e| e.bg)
                                        .unwrap_or_else(|| {
                                            Color32::from_rgba_premultiplied(36, 40, 50, 235)
                                        })
                                };
                                ui.painter().rect_filled(
                                    float_rect,
                                    Rounding::same(round),
                                    card_bg,
                                );
                                if let Some(entry) = &drag.ghost_app {
                                    let pad = if glass_mode {
                                        float_rect.width()
                                            * if entry.full_bleed { 0.11 } else { 0.09 }
                                    } else if entry.full_bleed {
                                        0.0
                                    } else {
                                        float_rect.width() * 0.08
                                    };
                                    let inner = float_rect.shrink(pad);
                                    let inner_round = if glass_mode {
                                        (round * 0.62).max(5.0)
                                    } else if entry.full_bleed {
                                        round
                                    } else {
                                        (round * 0.55).max(4.0)
                                    };
                                    egui::Image::new(egui::load::SizedTexture::new(
                                        entry.tex.id(),
                                        inner.size(),
                                    ))
                                    .rounding(Rounding::same(inner_round))
                                    .paint_at(ui, inner);
                                }
                            }
                        }

                        ui.painter().rect_stroke(
                            float_rect,
                            Rounding::same(round),
                            Stroke::new(2.5_f32, overlay_accent),
                        );
                    });
            }
        }

        let dark_mode = self.settings_dark_mode();
        let settings_accent = self.effective_accent(dark_mode);
        let live_status = self.live_engine.status();
        let job_was_active = self.settings_ui.job_rx.is_some();
        let modal_was_open = self.settings_ui.edit_modal.is_some();
        if self.desktop_peek && self.desktop_peek_t >= 0.99 {
            if let Some(r) = self.desktop_toggle_rect {
                let pad = 2.0_f32;
                let l = ((r.min.x - screen.min.x - pad) * ppp).floor() as i32;
                let t = ((r.min.y - screen.min.y - pad) * ppp).floor() as i32;
                let r_px = ((r.max.x - screen.min.x + pad) * ppp).ceil() as i32;
                let b_px = ((r.max.y - screen.min.y + pad) * ppp).ceil() as i32;
                let rad = match self.config.settings.surface_style {
                    SurfaceStyle::FrostedAcrylic => {
                        ((r.height() + pad * 2.0) * ppp).round() as i32
                    }
                    SurfaceStyle::SolidMatte => (10.0 * ppp).round() as i32,
                };
                set_overlay_pill_region(Some([l, t, r_px, b_px]), rad);
            }
        } else {
            set_overlay_pill_region(None, 0);
        }

        let wants_settings_vp = !self.desktop_peek
            && (self.settings_ui.open
                || self.settings_ui.add_choice_open
                || self.settings_ui.edit_modal.is_some()
                || self.settings_ui.picker_modal.is_some());

        let prev_vp_key = (
            self.settings_ui.open,
            self.settings_ui.add_choice_open,
            self.settings_ui.edit_modal.is_some(),
            self.settings_ui.picker_modal.is_some(),
        );
        let mut settings_changed = false;
        if wants_settings_vp {
            let (vp_title, vp_size): (&'static str, Vec2) = if self.settings_ui.open {
                ("Koko Settings", Vec2::new(720.0, 520.0))
            } else if let Some(picker) = &self.settings_ui.picker_modal {
                (picker.title(), Vec2::new(660.0, 490.0))
            } else if let Some(modal) = &self.settings_ui.edit_modal {
                let t = if modal.is_game {
                    "Configure Game"
                } else {
                    "Configure Application"
                };
                (t, Vec2::new(560.0, if modal.is_game { 356.0 } else { 274.0 }))
            } else {
                ("Add to Koko", Vec2::new(370.0, 182.0))
            };

            let just_opened = !self.settings_vp_open;
            let size_changed = self.settings_vp_size != vp_size;
            let title_changed = self.settings_vp_title != vp_title;
            if just_opened || title_changed {
                self.settings_vp_dwm_applied = false;
            }
            let default_pos = screen.center() - vp_size * 0.5;
            let vp_id = egui::ViewportId::from_hash_of("koko_settings_viewport");
            let builder = egui::ViewportBuilder::default()
                .with_title(vp_title)
                .with_icon(std::sync::Arc::new(crate::build_koko_k_icon()))
                .with_decorations(false)
                .with_transparent(false)
                .with_resizable(false)
                .with_taskbar(true)
                .with_window_level(egui::WindowLevel::Normal)
                .with_inner_size(vp_size)
                .with_position(default_pos);

            let weather_snapshot = self.weather.clone();
            ctx.show_viewport_immediate(vp_id, builder, |vp_ctx, class| {
                if vp_ctx.input(|i| i.viewport().close_requested()) {
                    self.settings_ui.open = false;
                    self.settings_ui.add_choice_open = false;
                    self.settings_ui.edit_modal = None;
                    self.settings_ui.picker_modal = None;
                    return;
                }
                if matches!(class, egui::ViewportClass::Embedded) {
                    settings_changed = self.settings_ui.show(
                        vp_ctx,
                        &mut self.config,
                        &self.paths,
                        weather_snapshot.as_ref(),
                        dark_mode,
                        self.windows_dark,
                        settings_accent,
                        &live_status,
                    );
                } else {
                    if just_opened {
                        vp_ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                        vp_ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    }
                    if size_changed && !just_opened {
                        vp_ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(vp_size));
                    }
                    if title_changed && !just_opened {
                        vp_ctx.send_viewport_cmd(egui::ViewportCommand::Title(vp_title.to_string()));
                    }
                    settings_changed = self.settings_ui.show_in_viewport(
                        vp_ctx,
                        &mut self.config,
                        &self.paths,
                        weather_snapshot.as_ref(),
                        dark_mode,
                        self.windows_dark,
                        settings_accent,
                        &live_status,
                    );
                }
            });
            if !self.settings_vp_dwm_applied {
                self.settings_vp_dwm_applied = apply_rounded_corners_by_title(vp_title);
                if !self.settings_vp_dwm_applied {
                    ctx.request_repaint_after(Duration::from_millis(16));
                }
            }
            self.settings_vp_open = true;
            self.settings_vp_size = vp_size;
            self.settings_vp_title = vp_title;
            let next_vp_key = (
                self.settings_ui.open,
                self.settings_ui.add_choice_open,
                self.settings_ui.edit_modal.is_some(),
                self.settings_ui.picker_modal.is_some(),
            );
            if next_vp_key != prev_vp_key {
                ctx.request_repaint();
            }
        } else {
            self.settings_vp_open = false;
            self.settings_vp_size = Vec2::ZERO;
            self.settings_vp_title = "";
            self.settings_vp_dwm_applied = false;
            if self.settings_ui.poll_jobs(&mut self.config, &self.paths) {
                let _ = self.config.save(&self.paths.config_file);
                settings_changed = true;
            }
        }

        if (job_was_active && self.settings_ui.job_rx.is_none())
            || (modal_was_open && self.settings_ui.edit_modal.is_none())
        {
            self.textures.clear();
            self.texture_last_used.clear();
            self.texture_decoded_w.clear();
            self.cover_pending.clear();
        }
        if settings_changed {
            ctx.request_repaint();
        }

        let music_playing = self.media.as_ref().is_some_and(|m| m.playing)
            && self.config.settings.show_music_player;
        let music_grace_active = self.music_has_been_active
            && self
                .music_playing_since_stop
                .is_some_and(|t| t.elapsed() < Duration::from_millis(6200));
        let repaint_ms = if self.sleeping {
            1000
        } else if self.drag_state.is_some()
            || self.pad_reordering
            || self.pad_a_hold_start.is_some()
            || self.games_scroll_animating
            || self.apps_scroll_animating.iter().any(|&a| a)
            || !self.game_visual_offsets.is_empty()
            || !self.app_visual_offsets.is_empty()
            || !self.game_reveal_anims.is_empty()
            || !self.startup_done
            || peek_animating
            || self.classic_music_moving
            || self.hub_music_hover_until.is_some()
            || self.pad_preview_until.is_some()
        {
            16
        } else if self.settings_ui.job_rx.is_some() || self.settings_ui.picker_modal.is_some() {
            60
        } else if music_playing && self.config.settings.top_hub_enabled {
            110
        } else if music_grace_active {
            160
        } else if music_playing {
            300
        } else if self.config.settings.show_music_player {
            1400
        } else {
            2000
        };
        ctx.request_repaint_after(Duration::from_millis(repaint_ms));
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        restore_desktop_icons_on_exit();
    }
}

impl KokoApp {
    #[allow(clippy::too_many_arguments)]
    fn collect_game_tile(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        games_area: Rect,
        idx: usize,
        game: &TileItem,
        cover_w: f32,
        cover_h: f32,
    ) -> Option<DeferredGameTilePaint> {
        let focused = self.pad_focus == Some((FocusSection::Games, idx));
        let (slot_rect, resp) = ui.allocate_exact_size(
            Vec2::new(cover_w, cover_h + 26.0),
            Sense::click_and_drag(),
        );
        let base_rect = Rect::from_min_size(slot_rect.min, Vec2::new(cover_w, cover_h));
        self.cur_game_slots.push((idx, base_rect));

        if focused && self.pad_scroll_pending {
            self.pad_scroll_pending = false;
            ui.scroll_to_rect(slot_rect, Some(egui::Align::Center));
        }

        let is_dragged_src = self.drag_state.as_ref().is_some_and(|d| {
            d.section == FocusSection::Games && d.name == game.name && d.path == game.path
        });

        if resp.drag_started_by(egui::PointerButton::Primary) && self.drag_state.is_none() {
            let grab_offset = ctx
                .input(|i| i.pointer.latest_pos().or(i.pointer.interact_pos()))
                .map(|p| p - base_rect.min)
                .unwrap_or(base_rect.size() * 0.5);
            self.drag_state = Some(DragReorderState {
                section: FocusSection::Games,
                src_row: 0,
                src_idx: idx,
                name: game.name.clone(),
                path: game.path.clone(),
                icon: game.icon.clone(),
                ghost_app: None,
                grab_offset,
                card_size: base_rect.size(),
                hover_target_row: 0,
                hover_target_idx: Some(idx),
            });
            self.games_scroll_animating = false;
            self.games_scroll_apply = false;
        }

        let pad_grabbed = focused && self.pad_reordering;
        let hov_t = ctx.animate_bool(
            egui::Id::new(("game_hov", &game.path, &game.name)),
            (focused || resp.hovered()) && self.drag_state.is_none(),
        );
        let zoom_ratio = f32::from(self.config.settings.game_hover_zoom) / 100.0;

        let anim_key = format!("{}|{}", game.name, game.path);
        let anim_offset = self
            .game_visual_offsets
            .get(&anim_key)
            .copied()
            .unwrap_or(Vec2::ZERO);

        let (mut game_alpha, mut game_dy) =
            self.startup_segment(0.22 + (idx.min(8) as f32) * 0.042, 0.44);
        let mut rev_scale = 1.0_f32;
        if let Some((t0, delay)) = self.game_reveal_anims.get(&anim_key) {
            let raw = ((t0.elapsed().as_secs_f32() - *delay) / 0.28).clamp(0.0, 1.0);
            let e = ease_out_cubic(raw);
            game_alpha *= e;
            game_dy += (1.0 - e) * 16.0;
            rev_scale = 0.88 + 0.12 * e;
        }

        let scale = (1.0 + hov_t * zoom_ratio + if pad_grabbed { 0.035 } else { 0.0 }) * rev_scale;
        let zoom_half_h = cover_h * zoom_ratio * 0.5;
        let lift_y = hov_t * (zoom_half_h * 0.45 + 3.0) + if pad_grabbed { 8.0 } else { 0.0 };
        let draw_rect = Rect::from_center_size(
            base_rect.center() + anim_offset + Vec2::new(0.0, game_dy) - Vec2::new(0.0, lift_y),
            base_rect.size() * scale,
        );
        let round = (self.config.settings.icon_roundness as f32 / 100.0) * 26.0;
        let near_view = games_area.expand(cover_w * 1.4).intersects(slot_rect) || focused;

        resp.context_menu(|ui| {
            if ui.button("Edit game (Name / Find cover)").clicked() {
                if let Some(real_idx) = self
                    .config
                    .steam_games
                    .iter()
                    .position(|g| g.name == game.name && g.path == game.path)
                {
                    let item = self.config.steam_games[real_idx].clone();
                    self.settings_ui.edit_modal =
                        Some(EditTileModal::new_game(Some((real_idx, &item))));
                }
                ui.close_menu();
            }
            if ui.button("Hide").clicked() {
                if let Some(real) = self
                    .config
                    .steam_games
                    .iter_mut()
                    .find(|g| g.name == game.name && g.path == game.path)
                {
                    real.hidden = true;
                    let _ = self.config.save(&self.paths.config_file);
                }
                ui.close_menu();
            }
        });

        if resp.clicked() && self.drag_state.is_none() {
            let _ = launch_target(&game.path);
            self.mark_game_launched(&game.name, &game.path);
        }

        if game_alpha <= 0.01 {
            return None;
        }

        Some(DeferredGameTilePaint {
            idx,
            name: game.name.clone(),
            icon: game.icon.clone(),
            draw_rect,
            round,
            game_alpha,
            hov_t,
            focused,
            pad_grabbed,
            is_dragged_src,
            near_view,
            zoom_ratio,
        })
    }

    fn paint_deferred_game_tile(
        &mut self,
        ui: &mut egui::Ui,
        dp: &DeferredGameTilePaint,
        fade: HorizontalFade,
    ) {
        let cover_w = dp.draw_rect.width() / (1.0 + dp.hov_t * dp.zoom_ratio).max(0.5);
        if dp.pad_grabbed {
            let s_rect = dp.draw_rect.translate(Vec2::new(0.0, 8.0)).expand(3.0);
            paint_rounded_rect_faded(
                ui.painter(),
                s_rect,
                dp.round + 3.0,
                mul_alpha(Color32::from_rgba_premultiplied(0, 0, 0, 125), dp.game_alpha),
                fade,
            );
        }

        if !dp.is_dragged_src {
            let tex = if dp.near_view {
                let raw_px =
                    (cover_w * (1.0 + dp.zoom_ratio) * ui.ctx().pixels_per_point().max(1.0)).round();
                let target_w = ((((raw_px.max(1.0) as u32) + 31) / 32) * 32).clamp(320, 1280);
                self.load_game_texture(&dp.icon, target_w)
            } else {
                self.textures.get(&dp.icon).and_then(|e| e.clone())
            };
            let has_cover = tex.is_some();
            if let Some(t) = tex {
                let uv = cover_crop_uv(t.size(), dp.draw_rect.size());
                paint_rounded_image_faded(
                    ui,
                    t.id(),
                    dp.draw_rect,
                    uv,
                    dp.round,
                    premul_white((dp.game_alpha * 255.0).round() as u8),
                    fade,
                );
            } else {
                paint_rounded_rect_faded(
                    ui.painter(),
                    dp.draw_rect,
                    dp.round,
                    mul_alpha(Color32::from_rgba_premultiplied(28, 32, 42, 220), dp.game_alpha),
                    fade,
                );
                draw_shadowed_text_faded(
                    ui.painter(),
                    dp.draw_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    &dp.name,
                    FontId::proportional(14.0),
                    mul_alpha(Color32::WHITE, dp.game_alpha),
                    fade,
                );
            }

            let sync_accent = self.effective_accent(true);
            if dp.focused && self.drag_state.is_none() {
                paint_rounded_stroke_faded(
                    ui.painter(),
                    dp.draw_rect,
                    dp.round,
                    Stroke::new(
                        if dp.pad_grabbed { 3.5_f32 } else { 3.0_f32 },
                        mul_alpha(sync_accent, dp.game_alpha),
                    ),
                    fade,
                );
            } else if dp.hov_t > 0.02 {
                paint_rounded_stroke_faded(
                    ui.painter(),
                    dp.draw_rect,
                    dp.round,
                    Stroke::new(
                        2.5_f32,
                        mul_alpha(premul_white((dp.hov_t * 255.0).round() as u8), dp.game_alpha),
                    ),
                    fade,
                );
            } else if !has_cover {
                paint_rounded_stroke_faded(
                    ui.painter(),
                    dp.draw_rect,
                    dp.round,
                    Stroke::new(1.0_f32, mul_alpha(premul_white(38), dp.game_alpha)),
                    fade,
                );
            }

            draw_shadowed_text_faded(
                ui.painter(),
                Pos2::new(dp.draw_rect.center().x, dp.draw_rect.max.y + 7.0),
                egui::Align2::CENTER_TOP,
                &dp.name,
                FontId::proportional(12.0),
                mul_alpha(premul_white(248), dp.game_alpha),
                fade,
            );
        }
    }

    fn startup_segment_raw(&self, delay_s: f32, dur_s: f32) -> (f32, f32) {
        if !self.config.settings.startup_animation_enabled || self.startup_done {
            return (1.0, 0.0);
        }
        let elapsed = self
            .first_paint_at
            .map_or(0.0, |t| t.elapsed().as_secs_f32());
        let raw = ((elapsed - delay_s) / dur_s.max(0.05)).clamp(0.0, 1.0);
        let e = ease_out_cubic(raw);
        (e, (1.0 - e) * 16.0)
    }

    fn startup_segment(&self, delay_s: f32, dur_s: f32) -> (f32, f32) {
        let (a, dy) = self.startup_segment_raw(delay_s, dur_s);
        let peek_vis = (1.0 - self.desktop_peek_t).clamp(0.0, 1.0);
        (a * peek_vis, dy + self.desktop_peek_t * 20.0)
    }

    fn toggle_desktop_peek(&mut self, ctx: &egui::Context) {
        self.desktop_peek = !self.desktop_peek;
        set_overlay_pill_region(None, 0);
        if self.desktop_peek {
            self.settings_ui.open = false;
            self.settings_ui.add_choice_open = false;
            self.settings_ui.edit_modal = None;
            self.settings_ui.picker_modal = None;
            self.hub_music_hover_until = None;
            set_desktop_icons_visible(true);
        } else {
            set_desktop_icons_visible(false);
        }
        ctx.request_repaint();
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_top_center_hub(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        screen: Rect,
        margin_x: f32,
        top_y: f32,
        alpha: f32,
        clarity: f32,
        accent: Color32,
        is_playing_now: bool,
        in_grace: bool,
        in_music_preview: bool,
    ) {
        let icon_d = 36.0_f32;
        let gap = 10.0_f32;
        let inner_scale = f32::from(self.config.settings.hub_icon_scale).clamp(80.0, 150.0) / 100.0;

        let preview_active = self
            .pad_preview_until
            .is_some_and(|until| Instant::now() < until);
        if !preview_active {
            self.pad_preview_until = None;
        }
        let ctrl_wanted = self.config.settings.controller_enabled
            && self.config.settings.controller_compact_idle
            && (self.pad_connected || preview_active);
        let ctrl_icon_vis = ctx.animate_bool_with_time(
            egui::Id::new("hub_ctrl_icon_vis"),
            ctrl_wanted,
            0.24,
        );
        let show_ctrl_slot = ctrl_icon_vis > 0.02;
        let show_wx = self.config.settings.show_weather;

        let hover_sticky = self
            .hub_music_hover_until
            .is_some_and(|until| Instant::now() < until);
        let music_wanted = self.config.settings.show_music_player
            && (is_playing_now
                || (in_grace && self.media.is_some())
                || in_music_preview
                || hover_sticky);
        let music_icon_vis = ctx.animate_bool_with_time(
            egui::Id::new("hub_music_icon_vis"),
            music_wanted,
            0.24,
        );
        let show_music_slot = music_icon_vis > 0.02;

        let (wx_short, wx_kind, wx_full) = match &self.weather {
            Some(w) => (
                w.short_temp(&self.config.settings.weather_unit),
                w.icon_kind(),
                w.format_line(
                    &self.config.settings.weather_unit,
                    self.config.settings.weather_show_city,
                ),
            ),
            None => (
                if self.config.settings.weather_unit.eq_ignore_ascii_case("F") {
                    "75°F".to_string()
                } else {
                    "24°C".to_string()
                },
                WeatherIconKind::PartlyCloudy,
                "Updating weather…".to_string(),
            ),
        };
        let wx_font = FontId::proportional(13.0);
        let wx_text_w = if show_wx {
            ui.painter()
                .layout_no_wrap(wx_short.clone(), wx_font.clone(), Color32::WHITE)
                .size()
                .x
        } else {
            0.0
        };
        let ppp = ctx.pixels_per_point().max(1.0);
        let snap_px = |v: f32| -> f32 { (v * ppp).round() / ppp };
        let wx_side = (20.0 * inner_scale).clamp(13.0, 30.0);
        let wx_icon_pad = (wx_side - 20.0).max(0.0);
        let wx_w = if show_wx {
            (34.0 + wx_icon_pad + wx_text_w + 13.0).max(76.0 + wx_icon_pad)
        } else {
            0.0
        };

        let peek_t = self.desktop_peek_t;
        let other_vis = (1.0 - peek_t * 1.25).clamp(0.0, 1.0);
        let eff_gap = gap * other_vis;

        let mut widths: Vec<(u8, f32)> = Vec::with_capacity(5);
        widths.push((4, icon_d));
        if other_vis > 0.02 {
            if show_ctrl_slot {
                widths.push((0, icon_d * ctrl_icon_vis * other_vis));
            }
            if show_wx {
                widths.push((1, wx_w * other_vis));
            }
            if show_music_slot {
                widths.push((2, icon_d * music_icon_vis * other_vis));
            }
            widths.push((3, icon_d * other_vis));
        }

        let total_w: f32 = widths.iter().map(|(_, w)| snap_px(w.max(2.0))).sum::<f32>()
            + (widths.len().saturating_sub(1) as f32) * eff_gap;
        let mut cur_x = snap_px(screen.center().x - total_w * 0.5);
        let top_y = snap_px(top_y);
        let mut music_center_x = screen.center().x;
        let mut music_rect_opt: Option<Rect> = None;
        let mut music_hovered_icon = false;

        let idle_fill_a = ((0.22 + 0.36 * clarity) * 255.0).round() as u8;
        let idle_border_a = ((0.12 + 0.18 * clarity) * 255.0).round() as u8;
        let surface_style = self.config.settings.surface_style;
        let ptr_pos = ctx.input(|i| i.pointer.hover_pos().or(i.pointer.latest_pos()));

        let other_alpha = alpha * other_vis;
        for (kind, w) in widths {
            let w_snap = snap_px(w.max(2.0));
            let rect = Rect::from_min_size(Pos2::new(cur_x, top_y), Vec2::new(w_snap, icon_d));
            cur_x = snap_px(cur_x + w_snap + eff_gap);

            match kind {
                4 => {
                    self.desktop_toggle_rect = Some(rect);
                    let resp = ui.allocate_rect(rect, Sense::click());
                    let hov_t = ctx.animate_bool_with_time(
                        egui::Id::new("hub_desktop_toggle_hov"),
                        resp.hovered(),
                        0.15,
                    );
                    let desktop_hint_active = self.startup_hint_step == StartupHintStep::Desktop
                        && other_vis > 0.75
                        && !self.desktop_peek
                        && !self.settings_ui.open;
                    paint_hub_surface_capsule(
                        ui.painter(),
                        rect,
                        surface_style,
                        hov_t,
                        desktop_hint_active,
                        accent,
                        idle_fill_a,
                        idle_border_a,
                        alpha,
                    );
                    let glyph_col = mul_alpha(
                        premul_white(if hov_t > 0.1 { 255 } else { 238 }),
                        alpha,
                    );
                    let home_shape = if peek_t >= 0.5 {
                        HubIconShape::HomeKoko
                    } else {
                        HubIconShape::HomeDesktop
                    };
                    let home_side = (19.0 * inner_scale).clamp(12.0, 29.0);
                    let home_tex = self.hub_icon_tex(ctx, home_shape, home_side);
                    let home_snap = (home_side * ppp).round().clamp(12.0, 128.0) / ppp;
                    let icon_rect = Rect::from_min_size(
                        Pos2::new(
                            snap_px(rect.center().x - home_snap * 0.5),
                            snap_px(rect.center().y - home_snap * 0.5),
                        ),
                        Vec2::splat(home_snap),
                    );
                    egui::Image::new(egui::load::SizedTexture::new(
                        home_tex.id(),
                        icon_rect.size(),
                    ))
                    .tint(glyph_col)
                    .paint_at(ui, icon_rect);
                    if hov_t > 0.04
                        && !self.desktop_peek
                        && self.startup_hint_step != StartupHintStep::Desktop
                    {
                        paint_hub_tooltip(
                            ctx,
                            Pos2::new(rect.center().x, rect.max.y + 8.0),
                            "Show Desktop",
                            surface_style,
                            clarity,
                            hov_t * alpha,
                        );
                    }
                    if resp.clicked() {
                        if self.startup_hint_step == StartupHintStep::Desktop {
                            self.startup_hint_step = if !self.config.settings.hide_settings_hint {
                                StartupHintStep::Settings
                            } else {
                                StartupHintStep::None
                            };
                        }
                        self.toggle_desktop_peek(ctx);
                    }
                }
                0 => {
                    let resp = ui.allocate_rect(rect, Sense::hover());
                    let hov_t = ctx.animate_bool_with_time(
                        egui::Id::new("hub_ctrl_hov"),
                        resp.hovered(),
                        0.15,
                    );
                    let eff_a = other_alpha * ctrl_icon_vis;
                    paint_hub_surface_capsule(
                        ui.painter(),
                        rect,
                        surface_style,
                        hov_t,
                        false,
                        accent,
                        idle_fill_a,
                        idle_border_a,
                        eff_a,
                    );
                    if ctrl_icon_vis > 0.35 {
                        let pad_side = (20.0 * inner_scale).clamp(12.0, 30.0) * ctrl_icon_vis.clamp(0.5, 1.0);
                        let pad_tex = self.hub_icon_tex(ctx, HubIconShape::Gamepad, pad_side);
                        let pad_snap = (pad_side * ppp).round().clamp(12.0, 128.0) / ppp;
                        let icon_rect = Rect::from_min_size(
                            Pos2::new(
                                snap_px(rect.center().x - pad_snap * 0.5),
                                snap_px(rect.center().y - pad_snap * 0.5),
                            ),
                            Vec2::splat(pad_snap),
                        );
                        let glyph_col = mul_alpha(
                            premul_white(if hov_t > 0.1 { 255 } else { 238 }),
                            eff_a,
                        );
                        egui::Image::new(egui::load::SizedTexture::new(
                            pad_tex.id(),
                            icon_rect.size(),
                        ))
                        .tint(glyph_col)
                        .paint_at(ui, icon_rect);

                        if hov_t > 0.04 {
                            paint_hub_tooltip(
                                ctx,
                                Pos2::new(rect.center().x, rect.max.y + 8.0),
                                "Controller connected",
                                surface_style,
                                clarity,
                                hov_t * eff_a,
                            );
                        }
                    }
                }
                1 => {
                    let resp = ui.allocate_rect(rect, Sense::click());
                    let hov_t = ctx.animate_bool_with_time(
                        egui::Id::new("hub_wx_hov"),
                        resp.hovered(),
                        0.15,
                    );
                    paint_hub_surface_capsule(
                        ui.painter(),
                        rect,
                        surface_style,
                        hov_t,
                        false,
                        accent,
                        idle_fill_a,
                        idle_border_a,
                        other_alpha,
                    );
                    if other_vis > 0.35 {
                        let wx_shape = HubIconShape::Weather(wx_kind);
                        let wx_tex = self.hub_icon_tex(ctx, wx_shape, wx_side);
                        let wx_snap = (wx_side * ppp).round().clamp(12.0, 128.0) / ppp;
                        let wx_cx = rect.min.x + 20.0 + wx_icon_pad * 0.5;
                        let icon_rect = Rect::from_min_size(
                            Pos2::new(
                                snap_px(wx_cx - wx_snap * 0.5),
                                snap_px(rect.center().y - wx_snap * 0.5),
                            ),
                            Vec2::splat(wx_snap),
                        );
                        egui::Image::new(egui::load::SizedTexture::new(
                            wx_tex.id(),
                            icon_rect.size(),
                        ))
                        .tint(premul_white((other_alpha * 255.0).round() as u8))
                        .paint_at(ui, icon_rect);

                        draw_shadowed_text(
                            ui.painter(),
                            Pos2::new(rect.min.x + 34.0 + wx_icon_pad, rect.center().y),
                            egui::Align2::LEFT_CENTER,
                            &wx_short,
                            wx_font.clone(),
                            mul_alpha(premul_white(if hov_t > 0.1 { 255 } else { 242 }), other_alpha),
                        );
                    }
                    if resp.clicked() && other_vis > 0.5 {
                        self.weather_rx = None;
                        self.trigger_weather_fetch();
                    }
                    if hov_t > 0.04 && other_vis > 0.5 {
                        paint_hub_tooltip(
                            ctx,
                            Pos2::new(rect.center().x, rect.max.y + 8.0),
                            &wx_full,
                            surface_style,
                            clarity,
                            hov_t * other_alpha,
                        );
                    }
                }
                2 => {
                    let resp = ui.allocate_rect(rect, Sense::click());
                    let hov_t = ctx.animate_bool_with_time(
                        egui::Id::new("hub_music_hov"),
                        resp.hovered(),
                        0.15,
                    );
                    let eff_a = other_alpha * music_icon_vis;
                    paint_hub_surface_capsule(
                        ui.painter(),
                        rect,
                        surface_style,
                        hov_t,
                        is_playing_now,
                        accent,
                        idle_fill_a,
                        idle_border_a,
                        eff_a,
                    );
                    if music_icon_vis > 0.35 {
                        let icon_col = if is_playing_now {
                            mul_alpha(
                                Color32::from_rgba_premultiplied(
                                    ((f32::from(accent.r()) * 0.35 + 255.0 * 0.65).round()) as u8,
                                    ((f32::from(accent.g()) * 0.35 + 255.0 * 0.65).round()) as u8,
                                    ((f32::from(accent.b()) * 0.35 + 255.0 * 0.65).round()) as u8,
                                    255,
                                ),
                                eff_a,
                            )
                        } else {
                            mul_alpha(premul_white(235), eff_a)
                        };
                        if is_playing_now {
                            paint_music_glyph(
                                ui.painter(),
                                rect.center(),
                                icon_col,
                                inner_scale,
                                ctx.input(|i| i.time),
                            );
                        } else {
                            let music_side = (18.0 * inner_scale).clamp(12.0, 27.0);
                            let music_tex = self.hub_icon_tex(ctx, HubIconShape::Music, music_side);
                            let music_snap = (music_side * ppp).round().clamp(12.0, 128.0) / ppp;
                            let icon_rect = Rect::from_min_size(
                                Pos2::new(
                                    snap_px(rect.center().x - music_snap * 0.5),
                                    snap_px(rect.center().y - music_snap * 0.5),
                                ),
                                Vec2::splat(music_snap),
                            );
                            egui::Image::new(egui::load::SizedTexture::new(
                                music_tex.id(),
                                icon_rect.size(),
                            ))
                            .tint(icon_col)
                            .paint_at(ui, icon_rect);
                        }
                    }
                    if resp.clicked() {
                        let dur = self.media.as_ref().map(|m| m.duration_secs).unwrap_or(180.0);
                        if let Some(m) = &mut self.media {
                            m.playing = !m.playing;
                            self.media_synced_at = Instant::now();
                            if m.playing {
                                self.music_has_been_active = true;
                                self.music_playing_since_stop = None;
                            } else {
                                self.music_playing_since_stop = Some(Instant::now());
                            }
                        }
                        let _ = self
                            .media_cmd_tx
                            .send(MediaWorkerCmd::Command(MediaCommand::TogglePlayPause, dur));
                    }
                    music_center_x = rect.center().x;
                    music_rect_opt = Some(rect);
                    music_hovered_icon = resp.hovered();
                }
                _ => {
                    self.hub_settings_rect = Some(rect);
                    let resp = ui.allocate_rect(rect, Sense::click());
                    let hov_t = ctx.animate_bool_with_time(
                        egui::Id::new("hub_settings_hov"),
                        resp.hovered() || self.settings_ui.open,
                        0.15,
                    );
                    let settings_hint_active = self.startup_hint_step == StartupHintStep::Settings
                        && other_vis > 0.75
                        && !self.desktop_peek
                        && !self.settings_ui.open;
                    paint_hub_surface_capsule(
                        ui.painter(),
                        rect,
                        surface_style,
                        hov_t,
                        self.settings_ui.open || settings_hint_active,
                        accent,
                        idle_fill_a,
                        idle_border_a,
                        other_alpha,
                    );
                    if other_vis > 0.35 {
                        let gear_side = (19.0 * inner_scale).clamp(12.0, 29.0);
                        let gear_tex = self.hub_icon_tex(ctx, HubIconShape::Gear, gear_side);
                        let gear_snap = (gear_side * ppp).round().clamp(12.0, 128.0) / ppp;
                        let icon_rect = Rect::from_min_size(
                            Pos2::new(
                                snap_px(rect.center().x - gear_snap * 0.5),
                                snap_px(rect.center().y - gear_snap * 0.5),
                            ),
                            Vec2::splat(gear_snap),
                        );
                        let gear_col = mul_alpha(
                            premul_white(if hov_t > 0.1 { 255 } else { 234 }),
                            other_alpha,
                        );
                        egui::Image::new(egui::load::SizedTexture::new(
                            gear_tex.id(),
                            icon_rect.size(),
                        ))
                        .tint(gear_col)
                        .paint_at(ui, icon_rect);
                    }
                    if resp.clicked() && other_vis > 0.5 {
                        self.startup_hint_step = StartupHintStep::None;
                        self.settings_ui.open = !self.settings_ui.open;
                        if self.settings_ui.open {
                            self.settings_ui.tab = settings::SettingsTab::General;
                            ctx.send_viewport_cmd_to(
                                egui::ViewportId::from_hash_of("koko_settings_viewport"),
                                egui::ViewportCommand::Focus,
                            );
                        }
                    }
                }
            }
        }

        // Hover-expandable floating Music Player widget directly under the Top Center Hub
        if let Some(m_rect) = music_rect_opt {
            let card_x = (music_center_x - 180.0)
                .clamp(margin_x, (screen.max.x - margin_x - 360.0).max(margin_x));
            let card_y = top_y + icon_d + 10.0;
            let card_rect = Rect::from_min_size(Pos2::new(card_x, card_y), Vec2::new(360.0, 128.0));
            let bridge_rect = Rect::from_min_max(
                Pos2::new(m_rect.min.x - 12.0, m_rect.max.y - 2.0),
                Pos2::new(m_rect.max.x + 12.0, card_y + 8.0),
            );
            let now = Instant::now();
            if self.hub_music_hover_until.is_some_and(|u| now >= u) {
                self.hub_music_hover_until = None;
            }
            let over_popup = ptr_pos
                .is_some_and(|p| card_rect.expand(8.0).contains(p) || bridge_rect.contains(p));
            let active_hover =
                music_hovered_icon || (over_popup && self.hub_music_hover_until.is_some());
            if active_hover {
                self.hub_music_hover_until = Some(now + Duration::from_millis(220));
            }
            let expand_wanted = other_vis > 0.5 && (in_music_preview || active_hover || self.hub_music_hover_until.is_some());
            let expand_t = ctx.animate_bool_with_time(
                egui::Id::new("hub_music_expand"),
                expand_wanted,
                0.20,
            );
            if expand_t > 0.01 && music_icon_vis > 0.05 {
                let popup_pos = Pos2::new(card_x, card_y + (1.0 - expand_t) * 8.0);
                let eff = expand_t * alpha * music_icon_vis;
                let popup_order = if self.settings_ui.open {
                    egui::Order::Middle
                } else {
                    egui::Order::Foreground
                };
                egui::Area::new(egui::Id::new("koko_hub_music_popup"))
                    .order(popup_order)
                    .fixed_pos(popup_pos)
                    .show(ctx, |popup_ui| {
                        self.draw_music_card(
                            popup_ui,
                            ctx,
                            popup_pos,
                            eff,
                            clarity.max(0.55),
                            accent,
                        );
                    });
            }
        } else {
            self.hub_music_hover_until = None;
        }

        if other_vis > 0.75
            && alpha > 0.75
            && !self.desktop_peek
            && !self.settings_ui.open
            && self.startup_hint_step != StartupHintStep::None
        {
            self.paint_startup_hint_popup(ctx, screen, margin_x, surface_style, clarity, accent, alpha);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_startup_hint_popup(
        &mut self,
        ctx: &egui::Context,
        screen: Rect,
        margin_x: f32,
        surface_style: SurfaceStyle,
        clarity: f32,
        accent: Color32,
        alpha: f32,
    ) {
        let anchor_rect = match self.startup_hint_step {
            StartupHintStep::Desktop => self.desktop_toggle_rect,
            StartupHintStep::Settings => self.hub_settings_rect,
            StartupHintStep::None => None,
        };
        let Some(anchor) = anchor_rect else {
            return;
        };

        let popup_w = 356.0_f32;
        let popup_x = (anchor.center().x - popup_w * 0.5)
            .clamp(margin_x, (screen.max.x - margin_x - popup_w).max(margin_x));
        let popup_y = anchor.max.y + 12.0;

        let is_desktop_step = self.startup_hint_step == StartupHintStep::Desktop;
        let (title, body, btn_label) = if is_desktop_step {
            (
                "Show your Windows desktop",
                "Press this button to go back to your Windows desktop, and press it again to return to Koko!",
                if self.config.settings.hide_settings_hint {
                    "Got it!"
                } else {
                    "Next"
                },
            )
        } else {
            (
                "Here are your settings!",
                "In case you want to tweak something or close Koko.",
                "Got it!",
            )
        };

        let (bg_col, border_col, round) = match surface_style {
            SurfaceStyle::FrostedAcrylic => (
                Color32::from_rgba_premultiplied(
                    (13.0 * alpha).round() as u8,
                    (17.0 * alpha).round() as u8,
                    (26.0 * alpha).round() as u8,
                    ((0.82 + 0.14 * clarity) * 255.0 * alpha).round() as u8,
                ),
                mul_alpha(premul_white(74), alpha),
                Rounding::same(16.0),
            ),
            SurfaceStyle::SolidMatte => (
                mul_alpha(Color32::from_rgba_premultiplied(24, 26, 32, 246), alpha),
                mul_alpha(Color32::from_rgba_premultiplied(78, 84, 96, 232), alpha),
                Rounding::same(14.0),
            ),
        };

        let mut advance = false;
        let area_resp = egui::Area::new(egui::Id::new("koko_startup_hint_popup"))
            .order(egui::Order::Foreground)
            .fixed_pos(Pos2::new(popup_x, popup_y))
            .show(ctx, |area_ui| {
                let frame = egui::Frame::none()
                    .fill(bg_col)
                    .stroke(Stroke::new(1.0_f32, border_col))
                    .rounding(round)
                    .inner_margin(egui::Margin::same(18.0));
                frame.show(area_ui, |ui| {
                    ui.set_width(popup_w - 36.0);
                    ui.horizontal(|top_ui| {
                        top_ui.label(
                            egui::RichText::new(title)
                                .size(15.5)
                                .strong()
                                .color(mul_alpha(premul_white(252), alpha)),
                        );
                        top_ui.with_layout(
                            egui::Layout::right_to_left(egui::Align::Center),
                            |r_ui| {
                                if r_ui
                                    .add(
                                        egui::Button::new(
                                            egui::RichText::new("×")
                                                .size(16.0)
                                                .color(mul_alpha(premul_white(195), alpha)),
                                        )
                                        .frame(false),
                                    )
                                    .clicked()
                                {
                                    advance = true;
                                }
                            },
                        );
                    });

                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new(body)
                            .size(13.5)
                            .color(mul_alpha(premul_white(226), alpha)),
                    );

                    ui.add_space(13.0);
                    let mut checked = if is_desktop_step {
                        self.config.settings.hide_desktop_hint
                    } else {
                        self.config.settings.hide_settings_hint
                    };
                    let (row_rect, row_resp) = ui.allocate_exact_size(
                        Vec2::new(ui.available_width(), 28.0),
                        egui::Sense::click(),
                    );
                    if row_resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if row_resp.clicked() {
                        checked = !checked;
                        if is_desktop_step {
                            self.config.settings.hide_desktop_hint = checked;
                        } else {
                            self.config.settings.hide_settings_hint = checked;
                        }
                        let _ = self.config.save(&self.paths.config_file);
                    }

                    let box_size = 18.0_f32;
                    let box_rect = Rect::from_min_size(
                        Pos2::new(row_rect.min.x, row_rect.center().y - box_size * 0.5),
                        Vec2::splat(box_size),
                    );
                    let p = ui.painter();
                    if checked {
                        let chk_fill = mul_alpha(accent, 0.92 * alpha);
                        p.rect_filled(box_rect, Rounding::same(4.5), chk_fill);
                        p.rect_stroke(
                            box_rect,
                            Rounding::same(4.5),
                            Stroke::new(1.5_f32, mul_alpha(premul_white(235), alpha)),
                        );
                        let tick_col = mul_alpha(premul_white(255), alpha);
                        let tick_stroke = Stroke::new(2.0_f32, tick_col);
                        let a = Pos2::new(box_rect.min.x + 4.2, box_rect.min.y + 9.4);
                        let b = Pos2::new(box_rect.min.x + 7.6, box_rect.min.y + 13.0);
                        let c = Pos2::new(box_rect.min.x + 13.8, box_rect.min.y + 5.6);
                        p.line_segment([a, b], tick_stroke);
                        p.line_segment([b, c], tick_stroke);
                        p.circle_filled(a, 1.0, tick_col);
                        p.circle_filled(b, 1.0, tick_col);
                        p.circle_filled(c, 1.0, tick_col);
                    } else {
                        let box_bg = mul_alpha(
                            premul_white(if row_resp.hovered() { 38 } else { 24 }),
                            alpha,
                        );
                        let box_border = mul_alpha(
                            premul_white(if row_resp.hovered() { 225 } else { 180 }),
                            alpha,
                        );
                        p.rect_filled(box_rect, Rounding::same(4.5), box_bg);
                        p.rect_stroke(
                            box_rect,
                            Rounding::same(4.5),
                            Stroke::new(1.5_f32, box_border),
                        );
                    }
                    p.text(
                        Pos2::new(box_rect.max.x + 10.0, row_rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        "Don't show this message again.",
                        FontId::proportional(13.0),
                        mul_alpha(
                            premul_white(if row_resp.hovered() { 248 } else { 230 }),
                            alpha,
                        ),
                    );

                    ui.add_space(12.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |btn_ui| {
                        let btn_fill = Color32::from_rgba_premultiplied(
                            (f32::from(accent.r()) * 0.30).round() as u8,
                            (f32::from(accent.g()) * 0.30).round() as u8,
                            (f32::from(accent.b()) * 0.30).round() as u8,
                            (195.0 * alpha).round() as u8,
                        );
                        let btn_stroke = Stroke::new(1.0_f32, mul_alpha(accent, 0.65 * alpha));
                        if btn_ui
                            .add_sized(
                                Vec2::new(84.0, 30.0),
                                egui::Button::new(
                                    egui::RichText::new(btn_label)
                                        .size(13.0)
                                        .strong()
                                        .color(mul_alpha(premul_white(250), alpha)),
                                )
                                .fill(btn_fill)
                                .stroke(btn_stroke)
                                .rounding(Rounding::same(9.0)),
                            )
                            .clicked()
                        {
                            advance = true;
                        }
                    });
                });
            });

        // Paint a crisp upward pointer caret directly beneath the target Hub icon
        let caret_x = anchor
            .center()
            .x
            .clamp(area_resp.response.rect.min.x + 18.0, area_resp.response.rect.max.x - 18.0);
        let caret_y = area_resp.response.rect.min.y;
        let lp = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("koko_startup_hint_caret"),
        ));
        lp.add(egui::Shape::convex_polygon(
            vec![
                Pos2::new(caret_x - 6.0, caret_y + 0.5),
                Pos2::new(caret_x, caret_y - 5.5),
                Pos2::new(caret_x + 6.0, caret_y + 0.5),
            ],
            bg_col,
            Stroke::NONE,
        ));
        lp.line_segment(
            [Pos2::new(caret_x - 6.0, caret_y), Pos2::new(caret_x, caret_y - 5.5)],
            Stroke::new(1.0_f32, border_col),
        );
        lp.line_segment(
            [Pos2::new(caret_x, caret_y - 5.5), Pos2::new(caret_x + 6.0, caret_y)],
            Stroke::new(1.0_f32, border_col),
        );

        if advance {
            if is_desktop_step {
                self.startup_hint_step = if !self.config.settings.hide_settings_hint {
                    StartupHintStep::Settings
                } else {
                    StartupHintStep::None
                };
            } else {
                self.startup_hint_step = StartupHintStep::None;
            }
            ctx.request_repaint();
        }
    }

    fn hub_icon_tex(
        &mut self,
        ctx: &egui::Context,
        shape: HubIconShape,
        logical_side: f32,
    ) -> TextureHandle {
        let ppp = ctx.pixels_per_point().max(1.0);
        let target_px = (logical_side * ppp).round().clamp(12.0, 128.0) as u32;
        let key = (shape.cache_key(), target_px);
        if let Some(tex) = self.hub_icon_cache.get(&key) {
            return tex.clone();
        }
        let img = load_embedded_png_icon_for_px(shape.png_bytes(), target_px);
        let tex = ctx.load_texture(
            format!("{}_{}", key.0, target_px),
            img,
            TextureOptions::LINEAR,
        );
        self.hub_icon_cache.insert(key, tex.clone());
        tex
    }

    fn paint_background_layers(
        &self,
        ctx: &egui::Context,
        screen: Rect,
        bg_alpha: f32,
        tb_bottom: f32,
    ) {
        let a = bg_alpha.clamp(0.0, 1.0);
        if a <= 0.01 {
            return;
        }
        let clarity = (self.config.settings.ui_clarity as f32 / 100.0).clamp(0.0, 1.0);
        let eff_brightness = self.config.settings.bg_brightness as f32;
        let live_visible = self.config.settings.live_wallpaper_enabled && self.live_tex.is_some();
        if !live_visible && clarity <= 0.01 && eff_brightness.abs() < 0.25 {
            return;
        }
        let bg_painter = ctx.layer_painter(egui::LayerId::background());
        if let Some(tex) = &self.live_tex {
            if self.config.settings.live_wallpaper_enabled {
                paint_live_wallpaper(
                    &bg_painter,
                    screen,
                    tex,
                    self.live_video_size,
                    self.config.settings.live_wallpaper_fit,
                    a,
                );
            }
        }
        if eff_brightness.abs() >= 0.25 {
            let alpha = (eff_brightness.abs() * 2.55 * a).min(230.0).round() as u8;
            let fill = if eff_brightness > 0.0 {
                premul_white(alpha)
            } else {
                Color32::from_rgba_premultiplied(0, 0, 0, alpha)
            };
            bg_painter.rect_filled(screen, Rounding::ZERO, fill);
        }
        if clarity > 0.01 {
            let top_max = (125.0 * clarity.powf(0.9) * a).round() as u8;
            let top_mid = (54.0 * clarity.powf(0.9) * a).round() as u8;
            paint_vertical_scrim(
                &bg_painter,
                Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(screen.max.x, 150.0)),
                &[(0.0, top_max), (0.52, top_mid), (1.0, 0)],
            );

            let bottom_h = 360.0_f32 + tb_bottom;
            let base_y = (screen.max.y - bottom_h).max(0.0);
            let bot_max = (190.0 * clarity.powf(0.85) * a).round() as u8;
            let bot_mid = (108.0 * clarity.powf(0.85) * a).round() as u8;
            let bot_low = (36.0 * clarity.powf(0.85) * a).round() as u8;
            let stops: Vec<(f32, u8)> = if tb_bottom > 2.0 {
                let total_h = (screen.max.y - base_y).max(1.0);
                let t_tb = ((screen.max.y - tb_bottom - base_y) / total_h).clamp(0.55, 0.96);
                let behind_tb = (f32::from(bot_max) * 0.12).round() as u8;
                vec![
                    (0.0, 0),
                    (t_tb * 0.38, bot_low),
                    (t_tb * 0.74, bot_mid),
                    (t_tb, bot_max),
                    (1.0, behind_tb),
                ]
            } else {
                vec![(0.0, 0), (0.35, bot_low), (0.70, bot_mid), (1.0, bot_max)]
            };
            paint_vertical_scrim(
                &bg_painter,
                Rect::from_min_max(Pos2::new(0.0, base_y), Pos2::new(screen.max.x, screen.max.y)),
                &stops,
            );
        }
    }

    fn draw_music_card(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        pos: Pos2,
        vis_t: f32,
        clarity: f32,
        accent: Color32,
    ) {
        let card = Rect::from_min_size(pos, Vec2::new(360.0, 128.0));
        let has_media = self.media.is_some();
        let playing = self.media.as_ref().is_some_and(|m| m.playing);
        let title = self
            .media
            .as_ref()
            .map(|m| m.title.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Preview — Music Player".to_string());
        let dur = self.media.as_ref().map(|m| m.duration_secs).unwrap_or(180.0);
        let base_pos = self.media.as_ref().map(|m| m.position_secs).unwrap_or(104.0);
        let pos_s = if playing && has_media {
            let live = base_pos + self.media_synced_at.elapsed().as_secs_f64();
            if dur > 0.0 {
                live.clamp(0.0, dur)
            } else {
                live.max(0.0)
            }
        } else {
            base_pos
        };
        let ratio = if dur > 0.0 { (pos_s / dur) as f32 } else { 0.58 };
        let left_s = (dur - pos_s).max(0.0) as u32;
        let time_str = if dur > 0.0 {
            format!("-{}:{:02}", left_s / 60, left_s % 60)
        } else {
            "--:--".to_string()
        };

        let bar_y = card.min.y + 68.0;
        let bar_left = card.min.x + 14.0;
        let bar_right = card.max.x - 14.0;
        let head = bar_left + (bar_right - bar_left) * ratio.clamp(0.0, 1.0);
        let op = vis_t.clamp(0.0, 1.0);
        let scale_a = |a: f32| -> u8 { (a * op).round().clamp(0.0, 255.0) as u8 };

        let surface_style = self.config.settings.surface_style;
        {
            let p = ui.painter();
            let (card_fill, card_border, card_round) = match surface_style {
                SurfaceStyle::FrostedAcrylic => (
                    Color32::from_rgba_premultiplied(
                        scale_a(10.0 * clarity),
                        scale_a(12.0 * clarity),
                        scale_a(18.0 * clarity),
                        scale_a(18.0 + 195.0 * clarity.powf(0.85)),
                    ),
                    premul_white(scale_a(32.0 + 48.0 * clarity)),
                    Rounding::same(12.0),
                ),
                SurfaceStyle::SolidMatte => (
                    Color32::from_rgba_premultiplied(
                        scale_a(26.0),
                        scale_a(28.0),
                        scale_a(33.0),
                        scale_a(236.0),
                    ),
                    Color32::from_rgba_premultiplied(
                        scale_a(62.0),
                        scale_a(66.0),
                        scale_a(74.0),
                        scale_a(225.0),
                    ),
                    Rounding::same(8.0),
                ),
            };
            p.rect(card, card_round, card_fill, Stroke::new(1.0_f32, card_border));
            if surface_style == SurfaceStyle::SolidMatte {
                let top_bar = Rect::from_min_size(
                    Pos2::new(card.min.x + 12.0, card.min.y + 2.0),
                    Vec2::new(42.0, 2.5),
                );
                p.rect_filled(top_bar, Rounding::same(1.25), mul_alpha(accent, op));
            }
            p.text(
                Pos2::new(bar_left, card.min.y + 12.0),
                egui::Align2::LEFT_TOP,
                if playing { "Now playing..." } else { "Paused" },
                FontId::proportional(12.5),
                premul_white(scale_a(205.0)),
            );

            let title_font = FontId::proportional(12.0);
            let time_col = premul_white(scale_a(230.0));
            let time_galley = p.layout_no_wrap(time_str.clone(), title_font.clone(), time_col);
            let time_w = time_galley.size().x;
            let max_title_w = (bar_right - bar_left - time_w - 16.0).max(40.0);
            let elided_title = elide_text_to_width(p, &title, &title_font, max_title_w);

            let title_clip = Rect::from_min_max(
                Pos2::new(bar_left, card.min.y + 28.0),
                Pos2::new((bar_right - time_w - 10.0).max(bar_left + 20.0), card.min.y + 52.0),
            );
            p.with_clip_rect(title_clip).text(
                Pos2::new(bar_left, card.min.y + 32.0),
                egui::Align2::LEFT_TOP,
                elided_title,
                title_font.clone(),
                premul_white(scale_a(250.0)),
            );
            p.text(
                Pos2::new(bar_right, card.min.y + 32.0),
                egui::Align2::RIGHT_TOP,
                time_str,
                title_font,
                time_col,
            );
            p.line_segment(
                [Pos2::new(bar_left, bar_y), Pos2::new(bar_right, bar_y)],
                Stroke::new(2.0_f32, premul_white(scale_a(55.0))),
            );
            let fill_col = match surface_style {
                SurfaceStyle::SolidMatte => {
                    let a = scale_a(255.0);
                    let s = f32::from(a) / 255.0;
                    Color32::from_rgba_premultiplied(
                        (f32::from(accent.r()) * s).round() as u8,
                        (f32::from(accent.g()) * s).round() as u8,
                        (f32::from(accent.b()) * s).round() as u8,
                        a,
                    )
                }
                SurfaceStyle::FrostedAcrylic => {
                    if self.config.settings.sync_accent_with_wallpaper {
                        let a = scale_a(255.0);
                        let s = f32::from(a) / 255.0;
                        let r = ((f32::from(accent.r()) * 0.55 + 255.0 * 0.45) * s).round() as u8;
                        let g = ((f32::from(accent.g()) * 0.55 + 255.0 * 0.45) * s).round() as u8;
                        let b = ((f32::from(accent.b()) * 0.55 + 255.0 * 0.45) * s).round() as u8;
                        Color32::from_rgba_premultiplied(r, g, b, a)
                    } else {
                        premul_white(scale_a(255.0))
                    }
                }
            };
            p.line_segment(
                [Pos2::new(bar_left, bar_y), Pos2::new(head, bar_y)],
                Stroke::new(2.6_f32, fill_col),
            );
            p.rect_filled(
                Rect::from_center_size(Pos2::new(head, bar_y), Vec2::new(4.0, 13.0)),
                Rounding::same(2.0),
                fill_col,
            );
        }

        let bar_hit =
            Rect::from_min_max(Pos2::new(bar_left, bar_y - 10.0), Pos2::new(bar_right, bar_y + 10.0));
        let bar_resp = ui.allocate_rect(bar_hit, Sense::click_and_drag());
        if (bar_resp.clicked() || bar_resp.dragged()) && op > 0.5 && dur > 0.0 {
            if let Some(pointer) = bar_resp.interact_pointer_pos() {
                let r = ((pointer.x - bar_left) / (bar_right - bar_left)).clamp(0.0, 1.0) as f64;
                if let Some(m) = &mut self.media {
                    m.position_secs = r * dur;
                    self.media_synced_at = Instant::now();
                }
                if bar_resp.clicked() || bar_resp.drag_stopped() {
                    let _ = self
                        .media_cmd_tx
                        .send(MediaWorkerCmd::Command(MediaCommand::SeekRatio(r), dur));
                }
                ctx.request_repaint();
            }
        }

        let cy = card.min.y + 101.0;
        let cx = card.center().x;
        let fg_col = premul_white(scale_a(255.0));
        let mut clicked_cmd: Option<MediaCommand> = None;

        for (dx, cmd, kind) in [
            (-36.0_f32, MediaCommand::Previous, 0u8),
            (0.0_f32, MediaCommand::TogglePlayPause, if playing { 1 } else { 2 }),
            (36.0_f32, MediaCommand::Next, 3),
        ] {
            let r = Rect::from_center_size(Pos2::new(cx + dx, cy), Vec2::splat(30.0));
            let resp = ui.allocate_rect(r, Sense::click());
            let pressing = resp.is_pointer_button_down_on();
            if resp.hovered() || pressing {
                ui.painter().circle_filled(
                    r.center(),
                    14.5,
                    Color32::from_rgba_premultiplied(
                        scale_a(if pressing { 82.0 } else { 54.0 }),
                        scale_a(if pressing { 90.0 } else { 60.0 }),
                        scale_a(if pressing { 108.0 } else { 74.0 }),
                        scale_a(if pressing { 185.0 } else { 135.0 }),
                    ),
                );
            }
            let c = r.center();
            let s = if pressing { 0.88_f32 } else { 1.0_f32 };
            let p = ui.painter();
            match kind {
                0 => {
                    p.line_segment(
                        [Pos2::new(c.x - 5.0 * s, c.y - 5.0 * s), Pos2::new(c.x - 5.0 * s, c.y + 5.0 * s)],
                        Stroke::new(1.8_f32, fg_col),
                    );
                    p.add(egui::Shape::convex_polygon(
                        vec![
                            Pos2::new(c.x + 5.0 * s, c.y - 5.0 * s),
                            Pos2::new(c.x - 3.0 * s, c.y),
                            Pos2::new(c.x + 5.0 * s, c.y + 5.0 * s),
                        ],
                        fg_col,
                        Stroke::NONE,
                    ));
                }
                1 => {
                    p.rect_filled(
                        Rect::from_min_max(
                            Pos2::new(c.x - 4.5 * s, c.y - 5.5 * s),
                            Pos2::new(c.x - 1.5 * s, c.y + 5.5 * s),
                        ),
                        Rounding::same(1.0),
                        fg_col,
                    );
                    p.rect_filled(
                        Rect::from_min_max(
                            Pos2::new(c.x + 1.5 * s, c.y - 5.5 * s),
                            Pos2::new(c.x + 4.5 * s, c.y + 5.5 * s),
                        ),
                        Rounding::same(1.0),
                        fg_col,
                    );
                }
                2 => {
                    p.add(egui::Shape::convex_polygon(
                        vec![
                            Pos2::new(c.x - 4.0 * s, c.y - 6.0 * s),
                            Pos2::new(c.x + 6.0 * s, c.y),
                            Pos2::new(c.x - 4.0 * s, c.y + 6.0 * s),
                        ],
                        fg_col,
                        Stroke::NONE,
                    ));
                }
                _ => {
                    p.add(egui::Shape::convex_polygon(
                        vec![
                            Pos2::new(c.x - 5.0 * s, c.y - 5.0 * s),
                            Pos2::new(c.x + 3.0 * s, c.y),
                            Pos2::new(c.x - 5.0 * s, c.y + 5.0 * s),
                        ],
                        fg_col,
                        Stroke::NONE,
                    ));
                    p.line_segment(
                        [Pos2::new(c.x + 5.0 * s, c.y - 5.0 * s), Pos2::new(c.x + 5.0 * s, c.y + 5.0 * s)],
                        Stroke::new(1.8_f32, fg_col),
                    );
                }
            }
            if resp.clicked() && op > 0.5 {
                clicked_cmd = Some(cmd);
            }
        }

        if let Some(cmd) = clicked_cmd {
            match cmd {
                MediaCommand::TogglePlayPause => {
                    if let Some(m) = &mut self.media {
                        m.position_secs = pos_s;
                        m.playing = !m.playing;
                        self.media_synced_at = Instant::now();
                        if m.playing {
                            self.music_has_been_active = true;
                            self.music_playing_since_stop = None;
                        } else {
                            self.music_playing_since_stop = Some(Instant::now());
                        }
                    }
                }
                MediaCommand::Next | MediaCommand::Previous => {
                    if let Some(m) = &mut self.media {
                        m.position_secs = 0.0;
                        self.media_synced_at = Instant::now();
                    }
                    self.media_track_hold_until = Some(Instant::now() + Duration::from_millis(2500));
                }
                MediaCommand::SeekRatio(_) => {}
            }
            let _ = self.media_cmd_tx.send(MediaWorkerCmd::Command(cmd, dur));
            ctx.request_repaint();
        }
    }
}

fn spawn_media_watcher(
    ctx: egui::Context,
    enabled: Arc<AtomicBool>,
    sleeping: Arc<AtomicBool>,
) -> (Sender<MediaWorkerCmd>, Receiver<Option<MediaInfo>>) {
    let (cmd_tx, cmd_rx) = mpsc::channel::<MediaWorkerCmd>();
    let (snap_tx, snap_rx) = mpsc::channel::<Option<MediaInfo>>();
    thread::spawn(move || {
        let mut last_playing = false;
        let mut last_title: Option<String> = None;
        loop {
            let active = enabled.load(Ordering::Relaxed) && !sleeping.load(Ordering::Relaxed);
            let wait = if !active {
                Duration::from_millis(650)
            } else if last_playing {
                Duration::from_millis(850)
            } else {
                Duration::from_millis(1400)
            };
            match cmd_rx.recv_timeout(wait) {
                Ok(MediaWorkerCmd::Command(cmd, dur)) => {
                    let is_skip = matches!(cmd, MediaCommand::Next | MediaCommand::Previous);
                    send_media_command(cmd, dur);
                    if is_skip {
                        let mut delivered = false;
                        for delay_ms in [110u64, 160, 220, 300] {
                            thread::sleep(Duration::from_millis(delay_ms));
                            if !enabled.load(Ordering::Relaxed) || sleeping.load(Ordering::Relaxed)
                            {
                                break;
                            }
                            if let Some(next) = read_system_media() {
                                let title_changed = last_title.as_deref() != Some(next.title.as_str());
                                if title_changed {
                                    last_playing = next.playing;
                                    last_title = Some(next.title.clone());
                                    let _ = snap_tx.send(Some(next));
                                    ctx.request_repaint();
                                    delivered = true;
                                    break;
                                }
                            }
                        }
                        if !delivered
                            && enabled.load(Ordering::Relaxed)
                            && !sleeping.load(Ordering::Relaxed)
                        {
                            if let Some(next) = read_system_media() {
                                last_playing = next.playing;
                                last_title = Some(next.title.clone());
                                let _ = snap_tx.send(Some(next));
                                ctx.request_repaint();
                            }
                        }
                    } else {
                        thread::sleep(Duration::from_millis(180));
                        if enabled.load(Ordering::Relaxed) && !sleeping.load(Ordering::Relaxed) {
                            let next = read_system_media();
                            last_playing = next.as_ref().is_some_and(|m| m.playing);
                            if let Some(ref m) = next {
                                last_title = Some(m.title.clone());
                            }
                            let _ = snap_tx.send(next);
                            ctx.request_repaint();
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    if enabled.load(Ordering::Relaxed) && !sleeping.load(Ordering::Relaxed) {
                        let next = read_system_media();
                        last_playing = next.as_ref().is_some_and(|m| m.playing);
                        last_title = next.as_ref().map(|m| m.title.clone());
                        let _ = snap_tx.send(next);
                        ctx.request_repaint();
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    });
    (cmd_tx, snap_rx)
}

fn spawn_sleep_watcher(ctx: egui::Context, sleeping: Arc<AtomicBool>) -> Thread {
    let join = thread::spawn(move || loop {
        if !sleeping.load(Ordering::Relaxed) {
            thread::park_timeout(Duration::from_millis(600));
            continue;
        }
        if !is_fullscreen_busy() {
            ctx.request_repaint();
            thread::sleep(Duration::from_millis(90));
        } else {
            thread::sleep(Duration::from_millis(55));
        }
    });
    join.thread().clone()
}

pub(crate) fn cover_crop_uv(tex_size: [usize; 2], rect_size: Vec2) -> Rect {
    let tw = tex_size[0] as f32;
    let th = tex_size[1] as f32;
    if tw <= 1.0 || th <= 1.0 || rect_size.x <= 1.0 || rect_size.y <= 1.0 {
        return Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    }
    let tex_aspect = tw / th;
    let rect_aspect = rect_size.x / rect_size.y;
    if (tex_aspect - rect_aspect).abs() < 0.01 {
        return Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    }
    if tex_aspect > rect_aspect {
        let keep_u = (rect_aspect / tex_aspect).clamp(0.1, 1.0);
        let pad = (1.0 - keep_u) * 0.5;
        Rect::from_min_max(Pos2::new(pad, 0.0), Pos2::new(1.0 - pad, 1.0))
    } else {
        let keep_v = (tex_aspect / rect_aspect).clamp(0.1, 1.0);
        let pad = (1.0 - keep_v) * 0.5;
        Rect::from_min_max(Pos2::new(0.0, pad), Pos2::new(1.0, 1.0 - pad))
    }
}

fn spawn_cover_loader(
    ctx: egui::Context,
) -> (
    Sender<(String, u32)>,
    Receiver<(String, u32, Option<ColorImage>)>,
) {
    let (req_tx, req_rx) = mpsc::channel::<(String, u32)>();
    let (res_tx, res_rx) = mpsc::channel::<(String, u32, Option<ColorImage>)>();
    thread::spawn(move || {
        while let Ok((path, req_w)) = req_rx.recv() {
            let target_w = req_w.max(320);
            let target_h = (target_w / 2).max(160);
            let img_opt = image::open(&path).ok().map(|img| {
                let sw = img.width().max(1) as f32;
                let sh = img.height().max(1) as f32;
                let scale = (target_w as f32 / sw).max(target_h as f32 / sh);
                let resized = if scale < 0.96 {
                    let nw = ((sw * scale).round() as u32).max(target_w);
                    let nh = ((sh * scale).round() as u32).max(target_h);
                    img.resize_exact(nw, nh, image::imageops::FilterType::Lanczos3)
                } else {
                    img
                };
                let rgba = resized.to_rgba8();
                let size = [rgba.width() as usize, rgba.height() as usize];
                ColorImage::from_rgba_unmultiplied(size, rgba.as_raw())
            });
            if res_tx.send((path, req_w, img_opt)).is_err() {
                break;
            }
            ctx.request_repaint();
        }
    });
    (req_tx, res_rx)
}

fn single_pad_dir(mask: u16) -> u16 {
    if (mask & PAD_LEFT) != 0 {
        PAD_LEFT
    } else if (mask & PAD_RIGHT) != 0 {
        PAD_RIGHT
    } else if (mask & PAD_UP) != 0 {
        PAD_UP
    } else if (mask & PAD_DOWN) != 0 {
        PAD_DOWN
    } else {
        0
    }
}

fn spawn_pad_watcher(ctx: egui::Context, enabled: Arc<AtomicBool>) -> Receiver<PadSnapshot> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut pad = XboxPad::default();
        let mut was_connected = false;
        let mut stable_buttons = 0u16;
        let mut prev_stable = 0u16;
        let mut release_counts = [0u8; 16];

        loop {
            if !enabled.load(Ordering::Relaxed) {
                if was_connected {
                    pad = XboxPad::default();
                    was_connected = false;
                    stable_buttons = 0;
                    prev_stable = 0;
                    release_counts = [0u8; 16];
                    let _ = tx.send(PadSnapshot {
                        connected: false,
                        buttons: 0,
                        pressed_edges: 0,
                    });
                    ctx.request_repaint();
                }
                thread::sleep(Duration::from_millis(450));
                continue;
            }

            match pad.read() {
                None => {
                    if was_connected {
                        was_connected = false;
                        stable_buttons = 0;
                        prev_stable = 0;
                        release_counts = [0u8; 16];
                        let _ = tx.send(PadSnapshot {
                            connected: false,
                            buttons: 0,
                            pressed_edges: 0,
                        });
                        ctx.request_repaint();
                    }
                    thread::sleep(Duration::from_millis(850));
                }
                Some(raw_buttons) => {
                    let mut notify_ui = false;
                    let mut pressed_edges = 0u16;
                    if !was_connected {
                        was_connected = true;
                        stable_buttons = raw_buttons;
                        prev_stable = raw_buttons;
                        release_counts = [0u8; 16];
                        notify_ui = true;
                    } else {
                        for bit_idx in 0..16 {
                            let bit = 1u16 << bit_idx;
                            if (raw_buttons & bit) != 0 {
                                stable_buttons |= bit;
                                release_counts[bit_idx] = 0;
                            } else if (stable_buttons & bit) != 0 {
                                release_counts[bit_idx] = release_counts[bit_idx].saturating_add(1);
                                if release_counts[bit_idx] >= 2 {
                                    stable_buttons &= !bit;
                                    release_counts[bit_idx] = 0;
                                }
                            }
                        }
                        pressed_edges = stable_buttons & !prev_stable;
                        if stable_buttons != prev_stable || stable_buttons != 0 {
                            prev_stable = stable_buttons;
                            notify_ui = true;
                        }
                    }
                    if notify_ui {
                        let _ = tx.send(PadSnapshot {
                            connected: true,
                            buttons: stable_buttons,
                            pressed_edges,
                        });
                        ctx.request_repaint();
                    }
                    thread::sleep(Duration::from_millis(16));
                }
            }
        }
    });
    rx
}

fn premul_white(alpha: u8) -> Color32 {
    Color32::from_rgba_premultiplied(alpha, alpha, alpha, alpha)
}

fn mul_alpha(col: Color32, factor: f32) -> Color32 {
    let f = factor.clamp(0.0, 1.0);
    if f >= 0.999 {
        return col;
    }
    Color32::from_rgba_premultiplied(
        (f32::from(col.r()) * f).round() as u8,
        (f32::from(col.g()) * f).round() as u8,
        (f32::from(col.b()) * f).round() as u8,
        (f32::from(col.a()) * f).round() as u8,
    )
}

fn ease_out_cubic(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
}

fn app_surface_card_style(
    style: SurfaceStyle,
    clarity: f32,
    hov_t: f32,
) -> (Color32, Stroke) {
    match style {
        SurfaceStyle::FrostedAcrylic => (
            Color32::from_rgba_premultiplied(
                (14.0 + hov_t * 16.0) as u8,
                (18.0 + hov_t * 18.0) as u8,
                (26.0 + hov_t * 22.0) as u8,
                (28.0 + 132.0 * clarity + hov_t * 48.0).min(220.0) as u8,
            ),
            Stroke::new(
                1.0_f32,
                premul_white((28.0 + 30.0 * clarity).round() as u8),
            ),
        ),
        SurfaceStyle::SolidMatte => (
            Color32::from_rgba_premultiplied(
                (27.0 + hov_t * 12.0) as u8,
                (29.0 + hov_t * 12.0) as u8,
                (34.0 + hov_t * 14.0) as u8,
                (210.0 + hov_t * 26.0).min(238.0) as u8,
            ),
            Stroke::new(1.0_f32, Color32::from_rgba_premultiplied(64, 68, 76, 210)),
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_hub_surface_capsule(
    painter: &egui::Painter,
    rect: Rect,
    style: SurfaceStyle,
    hov_t: f32,
    highlighted: bool,
    accent: Color32,
    idle_fill_a: u8,
    idle_border_a: u8,
    alpha: f32,
) {
    let round = match style {
        SurfaceStyle::FrostedAcrylic => rect.height() * 0.5,
        SurfaceStyle::SolidMatte => 9.0,
    };
    let (fill, border_col) = match style {
        SurfaceStyle::FrostedAcrylic => {
            let fill = if highlighted {
                let tint = 0.14 + 0.08 * hov_t;
                let base = 16.0 + 18.0 * hov_t;
                let a = (178.0 + 36.0 * hov_t).round() as u8;
                Color32::from_rgba_premultiplied(
                    (base + f32::from(accent.r()) * tint).min(255.0).round() as u8,
                    (base + f32::from(accent.g()) * tint).min(255.0).round() as u8,
                    ((base + 6.0) + f32::from(accent.b()) * tint).min(255.0).round() as u8,
                    a,
                )
            } else {
                let base_a = f32::from(idle_fill_a) + (182.0 - f32::from(idle_fill_a)) * hov_t;
                let r = (14.0 + 26.0 * hov_t).round() as u8;
                let g = (17.0 + 26.0 * hov_t).round() as u8;
                let b = (24.0 + 30.0 * hov_t).round() as u8;
                Color32::from_rgba_premultiplied(r, g, b, base_a.round() as u8)
            };
            let border = if highlighted {
                mul_alpha(accent, 0.78 + 0.22 * hov_t)
            } else {
                let ba = (f32::from(idle_border_a) + (140.0 - f32::from(idle_border_a)) * hov_t)
                    .round() as u8;
                premul_white(ba)
            };
            (fill, border)
        }
        SurfaceStyle::SolidMatte => {
            let fill = if highlighted {
                Color32::from_rgba_premultiplied(
                    (34.0 + f32::from(accent.r()) * 0.16).min(255.0) as u8,
                    (36.0 + f32::from(accent.g()) * 0.16).min(255.0) as u8,
                    (42.0 + f32::from(accent.b()) * 0.16).min(255.0) as u8,
                    238,
                )
            } else {
                Color32::from_rgba_premultiplied(
                    (26.0 + 18.0 * hov_t) as u8,
                    (28.0 + 19.0 * hov_t) as u8,
                    (33.0 + 22.0 * hov_t) as u8,
                    (222.0 + 18.0 * hov_t) as u8,
                )
            };
            let border = if highlighted || hov_t > 0.2 {
                mul_alpha(accent, 0.65 + 0.35 * hov_t)
            } else {
                Color32::from_rgba_premultiplied(64, 68, 76, 220)
            };
            (fill, border)
        }
    };
    let stroke_w = if highlighted { 1.35_f32 } else { 1.0_f32 };
    painter.rect(
        rect,
        Rounding::same(round),
        mul_alpha(fill, alpha),
        Stroke::new(stroke_w, mul_alpha(border_col, alpha)),
    );
}

fn paint_hub_tooltip(
    ctx: &egui::Context,
    top_center: Pos2,
    text: &str,
    style: SurfaceStyle,
    clarity: f32,
    alpha: f32,
) {
    let lp = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::new("koko_hub_tooltip"),
    ));
    let font = FontId::proportional(11.5);
    let galley = lp.layout_no_wrap(text.to_string(), font.clone(), Color32::WHITE);
    let size = Vec2::new(galley.size().x + 22.0, 26.0);
    let rect = Rect::from_min_size(
        Pos2::new(top_center.x - size.x * 0.5, top_center.y),
        size,
    );
    let (fill, border, round) = match style {
        SurfaceStyle::FrostedAcrylic => {
            let bg_a = ((0.55 + 0.28 * clarity) * 255.0 * alpha).round() as u8;
            (
                Color32::from_rgba_premultiplied(
                    (14.0 * alpha).round() as u8,
                    (17.0 * alpha).round() as u8,
                    (24.0 * alpha).round() as u8,
                    bg_a,
                ),
                mul_alpha(premul_white(78), alpha),
                Rounding::same(13.0),
            )
        }
        SurfaceStyle::SolidMatte => (
            mul_alpha(Color32::from_rgba_premultiplied(26, 28, 33, 236), alpha),
            mul_alpha(Color32::from_rgba_premultiplied(64, 68, 76, 225), alpha),
            Rounding::same(8.0),
        ),
    };
    lp.rect(rect, round, fill, Stroke::new(1.0_f32, border));
    lp.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        font,
        mul_alpha(premul_white(245), alpha),
    );
}

#[derive(Clone, Copy)]
enum HubIconShape {
    HomeDesktop,
    HomeKoko,
    Gear,
    Gamepad,
    Music,
    Weather(WeatherIconKind),
}

impl HubIconShape {
    fn cache_key(self) -> &'static str {
        match self {
            HubIconShape::HomeDesktop => "hub_home_desktop_min",
            HubIconShape::HomeKoko => "hub_home_koko_min",
            HubIconShape::Gear => "hub_settings_min",
            HubIconShape::Gamepad => "hub_gamepad_min",
            HubIconShape::Music => "hub_music_min",
            HubIconShape::Weather(WeatherIconKind::Clear) => "hub_wx_clear_min",
            HubIconShape::Weather(WeatherIconKind::PartlyCloudy) => "hub_wx_partly_min",
            HubIconShape::Weather(WeatherIconKind::Cloudy) => "hub_wx_cloudy_min",
            HubIconShape::Weather(WeatherIconKind::Rain) => "hub_wx_rain_min",
            HubIconShape::Weather(WeatherIconKind::Snow) => "hub_wx_snow_min",
            HubIconShape::Weather(WeatherIconKind::Storm) => "hub_wx_storm_min",
            HubIconShape::Weather(WeatherIconKind::Fog) => "hub_wx_fog_min",
        }
    }

    fn png_bytes(self) -> &'static [u8] {
        match self {
            HubIconShape::HomeDesktop => HUB_HOME_DESKTOP_PNG,
            HubIconShape::HomeKoko => HUB_HOME_KOKO_PNG,
            HubIconShape::Gear => HUB_SETTINGS_PNG,
            HubIconShape::Gamepad => HUB_GAMEPAD_PNG,
            HubIconShape::Music => HUB_MUSIC_PNG,
            HubIconShape::Weather(WeatherIconKind::Clear) => HUB_WX_CLEAR_PNG,
            HubIconShape::Weather(WeatherIconKind::PartlyCloudy) => HUB_WX_PARTLY_PNG,
            HubIconShape::Weather(WeatherIconKind::Cloudy) => HUB_WX_CLOUDY_PNG,
            HubIconShape::Weather(WeatherIconKind::Rain) => HUB_WX_RAIN_PNG,
            HubIconShape::Weather(WeatherIconKind::Snow) => HUB_WX_SNOW_PNG,
            HubIconShape::Weather(WeatherIconKind::Storm) => HUB_WX_STORM_PNG,
            HubIconShape::Weather(WeatherIconKind::Fog) => HUB_WX_FOG_PNG,
        }
    }
}

fn paint_music_glyph(
    painter: &egui::Painter,
    c: Pos2,
    color: Color32,
    scale: f32,
    time_s: f64,
) {
    let t = time_s as f32;
    let heights = [
        (4.5 + ((t * 5.2).sin() * 0.5 + 0.5) * 7.5) * scale,
        (5.5 + ((t * 6.4 + 1.8).sin() * 0.5 + 0.5) * 8.0) * scale,
        (4.5 + ((t * 5.8 + 3.4).sin() * 0.5 + 0.5) * 7.0) * scale,
    ];
    for (i, h) in heights.iter().enumerate() {
        let x = c.x + (i as f32 - 1.0) * (3.8 * scale);
        let bar = Rect::from_center_size(Pos2::new(x, c.y), Vec2::new(1.8 * scale, *h));
        painter.rect_filled(bar, Rounding::same(0.9 * scale), color);
    }
}

fn paint_live_wallpaper(
    painter: &egui::Painter,
    screen: Rect,
    tex: &TextureHandle,
    video_size: Option<[u32; 2]>,
    fit: WallpaperFit,
    alpha: f32,
) {
    let [tw, th] = tex.size();
    let [vw, vh] = video_size.unwrap_or([tw as u32, th as u32]);
    let vw = (vw.max(1)) as f32;
    let vh = (vh.max(1)) as f32;
    let sw = screen.width().max(1.0);
    let sh = screen.height().max(1.0);
    let full_uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    let tint = premul_white((alpha.clamp(0.0, 1.0) * 255.0).round() as u8);

    match fit {
        WallpaperFit::Stretch => {
            painter.image(tex.id(), screen, full_uv, tint);
        }
        WallpaperFit::Cover => {
            let v_aspect = vw / vh;
            let s_aspect = sw / sh;
            let uv = if v_aspect > s_aspect {
                let u_span = (s_aspect / v_aspect).clamp(0.01, 1.0);
                let u0 = (1.0 - u_span) * 0.5;
                Rect::from_min_max(Pos2::new(u0, 0.0), Pos2::new(u0 + u_span, 1.0))
            } else {
                let v_span = (v_aspect / s_aspect).clamp(0.01, 1.0);
                let v0 = (1.0 - v_span) * 0.5;
                Rect::from_min_max(Pos2::new(0.0, v0), Pos2::new(1.0, v0 + v_span))
            };
            painter.image(tex.id(), screen, uv, tint);
        }
        WallpaperFit::Contain => {
            painter.rect_filled(screen, Rounding::ZERO, mul_alpha(Color32::BLACK, alpha));
            let scale = (sw / vw).min(sh / vh);
            let dest = Rect::from_center_size(screen.center(), Vec2::new(vw * scale, vh * scale));
            painter.image(tex.id(), dest, full_uv, tint);
        }
        WallpaperFit::Center => {
            painter.rect_filled(screen, Rounding::ZERO, mul_alpha(Color32::BLACK, alpha));
            let draw_w = vw.min(sw);
            let draw_h = vh.min(sh);
            let u_span = (draw_w / vw).clamp(0.01, 1.0);
            let v_span = (draw_h / vh).clamp(0.01, 1.0);
            let u0 = (1.0 - u_span) * 0.5;
            let v0 = (1.0 - v_span) * 0.5;
            let dest = Rect::from_center_size(screen.center(), Vec2::new(draw_w, draw_h));
            let uv = Rect::from_min_max(Pos2::new(u0, v0), Pos2::new(u0 + u_span, v0 + v_span));
            painter.image(tex.id(), dest, uv, tint);
        }
    }
}

fn paint_vertical_scrim(painter: &egui::Painter, rect: Rect, stops: &[(f32, u8)]) {
    if stops.len() < 2 {
        return;
    }
    let mut mesh = egui::epaint::Mesh::default();
    let uv = egui::epaint::WHITE_UV;
    for &(t, a) in stops {
        let tt = t.clamp(0.0, 1.0);
        let y = rect.min.y + (rect.max.y - rect.min.y) * tt;
        let col = Color32::from_rgba_premultiplied(0, 0, 0, a);
        mesh.vertices.push(egui::epaint::Vertex {
            pos: Pos2::new(rect.min.x, y),
            uv,
            color: col,
        });
        mesh.vertices.push(egui::epaint::Vertex {
            pos: Pos2::new(rect.max.x, y),
            uv,
            color: col,
        });
    }
    for row in 0..stops.len() - 1 {
        let i0 = (row * 2) as u32;
        let i1 = i0 + 1;
        let i2 = i0 + 2;
        let i3 = i0 + 3;
        mesh.indices.extend_from_slice(&[i0, i1, i3, i0, i3, i2]);
    }
    painter.add(egui::Shape::mesh(mesh));
}

fn rounded_rect_polygon(rect: Rect, rounding: f32) -> Vec<Pos2> {
    let r = rounding.clamp(0.0, rect.width().min(rect.height()) * 0.5);
    if r < 0.5 {
        return vec![
            rect.left_top(),
            rect.right_top(),
            rect.right_bottom(),
            rect.left_bottom(),
        ];
    }
    let segs = 6usize;
    let corners = [
        (
            Pos2::new(rect.min.x + r, rect.min.y + r),
            std::f32::consts::PI,
            std::f32::consts::PI * 1.5,
        ),
        (
            Pos2::new(rect.max.x - r, rect.min.y + r),
            std::f32::consts::PI * 1.5,
            std::f32::consts::TAU,
        ),
        (
            Pos2::new(rect.max.x - r, rect.max.y - r),
            0.0,
            std::f32::consts::FRAC_PI_2,
        ),
        (
            Pos2::new(rect.min.x + r, rect.max.y - r),
            std::f32::consts::FRAC_PI_2,
            std::f32::consts::PI,
        ),
    ];
    let mut pts: Vec<Pos2> = Vec::with_capacity(corners.len() * (segs + 1));
    for (center, a0, a1) in corners {
        for i in 0..=segs {
            let a = a0 + (a1 - a0) * (i as f32 / segs as f32);
            let p = Pos2::new(center.x + r * a.cos(), center.y + r * a.sin());
            if pts.last().map_or(true, |prev: &Pos2| (*prev - p).length_sq() > 0.001) {
                pts.push(p);
            }
        }
    }
    pts
}

fn clip_poly_x_range(poly: &[Pos2], x0: f32, x1: f32) -> Vec<Pos2> {
    let clip_half = |pts: &[Pos2], keep_ge: bool, bound: f32| -> Vec<Pos2> {
        if pts.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(pts.len() + 2);
        for i in 0..pts.len() {
            let a = pts[i];
            let b = pts[(i + 1) % pts.len()];
            let a_in = if keep_ge { a.x >= bound } else { a.x <= bound };
            let b_in = if keep_ge { b.x >= bound } else { b.x <= bound };
            if a_in != b_in && (b.x - a.x).abs() > 1e-6 {
                let t = ((bound - a.x) / (b.x - a.x)).clamp(0.0, 1.0);
                out.push(Pos2::new(bound, a.y + (b.y - a.y) * t));
            }
            if b_in {
                out.push(b);
            }
        }
        out
    };
    let s1 = clip_half(poly, true, x0);
    clip_half(&s1, false, x1)
}

fn build_x_breakpoints(min_x: f32, max_x: f32, fade: HorizontalFade) -> Vec<f32> {
    let start = min_x.max(fade.clip_min_x);
    let end = max_x.min(fade.clip_max_x);
    if end <= start + 0.1 {
        return Vec::new();
    }
    let mut xs = vec![start, end];
    if fade.left_strength > 0.001 {
        let z0 = start.max(fade.clip_min_x);
        let z1 = end.min(fade.left_end);
        if z1 > z0 + 0.1 {
            let steps = (((z1 - z0) / 8.0).ceil() as usize).clamp(1, 16);
            for s in 1..=steps {
                xs.push(z0 + (z1 - z0) * (s as f32 / steps as f32));
            }
        }
    }
    if fade.right_strength > 0.001 {
        let z0 = start.max(fade.right_start);
        let z1 = end.min(fade.clip_max_x);
        if z1 > z0 + 0.1 {
            let steps = (((z1 - z0) / 8.0).ceil() as usize).clamp(1, 16);
            for s in 0..steps {
                xs.push(z0 + (z1 - z0) * (s as f32 / steps as f32));
            }
        }
    }
    xs.sort_by(|a, b| a.total_cmp(b));
    xs.dedup_by(|a, b| (*a - *b).abs() < 0.25);
    xs
}

fn paint_rounded_mesh_faded(
    painter: &egui::Painter,
    tex_id: egui::TextureId,
    rect: Rect,
    uv_rect: Rect,
    rounding: f32,
    tint: Color32,
    fade: HorizontalFade,
) {
    if rect.width() <= 0.5 || rect.height() <= 0.5 || tint.a() == 0 {
        return;
    }
    if rect.max.x <= fade.clip_min_x || rect.min.x >= fade.clip_max_x {
        return;
    }
    let xs = build_x_breakpoints(rect.min.x, rect.max.x, fade);
    if xs.len() < 2 {
        return;
    }
    let poly = rounded_rect_polygon(rect, rounding);
    let mut mesh = egui::epaint::Mesh::default();
    mesh.texture_id = tex_id;
    let w = rect.width().max(1.0);
    let h = rect.height().max(1.0);
    for pair in xs.windows(2) {
        let sub = clip_poly_x_range(&poly, pair[0], pair[1]);
        if sub.len() < 3 {
            continue;
        }
        let base = mesh.vertices.len() as u32;
        for p in &sub {
            let ux = ((p.x - rect.min.x) / w).clamp(0.0, 1.0);
            let vy = ((p.y - rect.min.y) / h).clamp(0.0, 1.0);
            let uv = Pos2::new(
                uv_rect.min.x + (uv_rect.max.x - uv_rect.min.x) * ux,
                uv_rect.min.y + (uv_rect.max.y - uv_rect.min.y) * vy,
            );
            mesh.vertices.push(egui::epaint::Vertex {
                pos: *p,
                uv,
                color: mul_alpha(tint, fade.alpha_at(p.x)),
            });
        }
        for k in 1..(sub.len() - 1) {
            mesh.indices.extend_from_slice(&[
                base,
                base + k as u32,
                base + (k + 1) as u32,
            ]);
        }
    }
    if !mesh.indices.is_empty() {
        painter.add(egui::Shape::mesh(mesh));
    }
}

fn paint_rounded_rect_faded(
    painter: &egui::Painter,
    rect: Rect,
    rounding: f32,
    fill: Color32,
    fade: HorizontalFade,
) {
    if fill.a() == 0 {
        return;
    }
    if fade.is_clear(rect.min.x, rect.max.x) {
        painter.rect_filled(rect, Rounding::same(rounding), fill);
        return;
    }
    let white_uv = Rect::from_min_max(egui::epaint::WHITE_UV, egui::epaint::WHITE_UV);
    paint_rounded_mesh_faded(
        painter,
        egui::TextureId::default(),
        rect,
        white_uv,
        rounding,
        fill,
        fade,
    );
}

fn paint_rounded_image_faded(
    ui: &mut egui::Ui,
    tex_id: egui::TextureId,
    rect: Rect,
    uv_rect: Rect,
    rounding: f32,
    tint: Color32,
    fade: HorizontalFade,
) {
    if fade.is_clear(rect.min.x, rect.max.x) {
        egui::Image::new(egui::load::SizedTexture::new(tex_id, rect.size()))
            .uv(uv_rect)
            .rounding(Rounding::same(rounding))
            .tint(tint)
            .paint_at(ui, rect);
        return;
    }
    paint_rounded_mesh_faded(ui.painter(), tex_id, rect, uv_rect, rounding, tint, fade);
}

fn paint_rounded_stroke_faded(
    painter: &egui::Painter,
    rect: Rect,
    rounding: f32,
    stroke: Stroke,
    fade: HorizontalFade,
) {
    if stroke.width <= 0.0 || stroke.color.a() == 0 {
        return;
    }
    if fade.is_clear(rect.min.x - stroke.width, rect.max.x + stroke.width) {
        painter.rect_stroke(rect, Rounding::same(rounding), stroke);
        return;
    }
    if rect.max.x + stroke.width <= fade.clip_min_x || rect.min.x - stroke.width >= fade.clip_max_x {
        return;
    }
    let hw = stroke.width * 0.5;
    let outer_rect = rect.expand(hw);
    let inner_rect = rect.shrink(hw);
    let r_out = (rounding + hw).clamp(0.0, outer_rect.width().min(outer_rect.height()) * 0.5);
    let r_in = (rounding - hw).max(0.0).clamp(0.0, inner_rect.width().min(inner_rect.height()) * 0.5);

    let segs = 6usize;
    let mut ring: Vec<(Pos2, Pos2)> = Vec::new();
    let corners = [
        (
            Pos2::new(outer_rect.min.x + r_out, outer_rect.min.y + r_out),
            Pos2::new(inner_rect.min.x + r_in, inner_rect.min.y + r_in),
            std::f32::consts::PI,
            std::f32::consts::PI * 1.5,
        ),
        (
            Pos2::new(outer_rect.max.x - r_out, outer_rect.min.y + r_out),
            Pos2::new(inner_rect.max.x - r_in, inner_rect.min.y + r_in),
            std::f32::consts::PI * 1.5,
            std::f32::consts::TAU,
        ),
        (
            Pos2::new(outer_rect.max.x - r_out, outer_rect.max.y - r_out),
            Pos2::new(inner_rect.max.x - r_in, inner_rect.max.y - r_in),
            0.0,
            std::f32::consts::FRAC_PI_2,
        ),
        (
            Pos2::new(outer_rect.min.x + r_out, outer_rect.max.y - r_out),
            Pos2::new(inner_rect.min.x + r_in, inner_rect.max.y - r_in),
            std::f32::consts::FRAC_PI_2,
            std::f32::consts::PI,
        ),
    ];
    for (ci, &(co, ci_p, a0, a1)) in corners.iter().enumerate() {
        for s in 0..=segs {
            let a = a0 + (a1 - a0) * (s as f32 / segs as f32);
            let po = Pos2::new(co.x + r_out * a.cos(), co.y + r_out * a.sin());
            let pi = Pos2::new(ci_p.x + r_in * a.cos(), ci_p.y + r_in * a.sin());
            ring.push((po, pi));
        }
        // Subdivide long top/bottom horizontal edges so alpha gradient is accurate
        if ci == 0 || ci == 2 {
            let next_c = corners[(ci + 1) % 4];
            let next_a = next_c.2;
            let o_start = ring.last().unwrap().0;
            let i_start = ring.last().unwrap().1;
            let o_end = Pos2::new(
                next_c.0.x + r_out * next_a.cos(),
                next_c.0.y + r_out * next_a.sin(),
            );
            let i_end = Pos2::new(
                next_c.1.x + r_in * next_a.cos(),
                next_c.1.y + r_in * next_a.sin(),
            );
            let span = (o_end.x - o_start.x).abs();
            let steps = (span / 10.0).ceil() as usize;
            if steps > 1 {
                for k in 1..steps {
                    let t = k as f32 / steps as f32;
                    ring.push((o_start.lerp(o_end, t), i_start.lerp(i_end, t)));
                }
            }
        }
    }

    let mut mesh = egui::epaint::Mesh::default();
    let uv = egui::epaint::WHITE_UV;
    let n = ring.len();
    for (po, pi) in &ring {
        mesh.vertices.push(egui::epaint::Vertex {
            pos: *po,
            uv,
            color: mul_alpha(stroke.color, fade.alpha_at(po.x)),
        });
        mesh.vertices.push(egui::epaint::Vertex {
            pos: *pi,
            uv,
            color: mul_alpha(stroke.color, fade.alpha_at(pi.x)),
        });
    }
    for i in 0..n {
        let j = (i + 1) % n;
        let o0 = (i * 2) as u32;
        let i0 = o0 + 1;
        let o1 = (j * 2) as u32;
        let i1 = o1 + 1;
        mesh.indices.extend_from_slice(&[o0, o1, i1, o0, i1, i0]);
    }
    painter.add(egui::Shape::mesh(mesh));
}

fn paint_horizontal_faded_line(
    painter: &egui::Painter,
    a: Pos2,
    b: Pos2,
    stroke: Stroke,
    fade: HorizontalFade,
) {
    if fade.is_clear(a.x.min(b.x), a.x.max(b.x)) {
        painter.line_segment([a, b], stroke);
        return;
    }
    let steps = (((b.x - a.x).abs() / 6.0).ceil() as usize).clamp(1, 24);
    for i in 0..steps {
        let t0 = i as f32 / steps as f32;
        let t1 = (i + 1) as f32 / steps as f32;
        let p0 = a.lerp(b, t0);
        let p1 = a.lerp(b, t1);
        let alpha = fade.alpha_at((p0.x + p1.x) * 0.5);
        if alpha > 0.01 {
            painter.line_segment([p0, p1], Stroke::new(stroke.width, mul_alpha(stroke.color, alpha)));
        }
    }
}

fn draw_shadowed_text_faded(
    painter: &egui::Painter,
    pos: Pos2,
    align: egui::Align2,
    text: &str,
    font: FontId,
    color: Color32,
    fade: HorizontalFade,
) {
    if fade.left_strength <= 0.001 && fade.right_strength <= 0.001 {
        draw_shadowed_text(painter, pos, align, text, font, color);
        return;
    }
    let total_w = painter
        .layout_no_wrap(text.to_string(), font.clone(), Color32::WHITE)
        .size()
        .x;
    let min_x = match align.x() {
        egui::Align::Min => pos.x,
        egui::Align::Center => pos.x - total_w * 0.5,
        egui::Align::Max => pos.x - total_w,
    };
    let max_x = min_x + total_w;
    if fade.is_clear(min_x, max_x) {
        draw_shadowed_text(painter, pos, align, text, font, color);
        return;
    }
    if max_x <= fade.clip_min_x || min_x >= fade.clip_max_x {
        return;
    }
    let ch_align = if align.y() == egui::Align::Center {
        egui::Align2::LEFT_CENTER
    } else {
        egui::Align2::LEFT_TOP
    };
    for (byte_idx, ch) in text.char_indices() {
        let end = byte_idx + ch.len_utf8();
        let w_before = if byte_idx == 0 {
            0.0
        } else {
            painter
                .layout_no_wrap(text[..byte_idx].to_string(), font.clone(), Color32::WHITE)
                .size()
                .x
        };
        let w_after = painter
            .layout_no_wrap(text[..end].to_string(), font.clone(), Color32::WHITE)
            .size()
            .x;
        let cx = min_x + (w_before + w_after) * 0.5;
        let a = fade.alpha_at(cx);
        if a > 0.01 {
            draw_shadowed_text(
                painter,
                Pos2::new(min_x + w_before, pos.y),
                ch_align,
                &text[byte_idx..end],
                font.clone(),
                mul_alpha(color, a),
            );
        }
    }
}

fn elide_text_to_width(painter: &egui::Painter, text: &str, font: &FontId, max_w: f32) -> String {
    let full_w = painter
        .layout_no_wrap(text.to_string(), font.clone(), Color32::WHITE)
        .size()
        .x;
    if full_w <= max_w {
        return text.to_string();
    }
    let mut out = String::new();
    for ch in text.chars() {
        let mut cand = out.clone();
        cand.push(ch);
        cand.push('…');
        let w = painter
            .layout_no_wrap(cand, font.clone(), Color32::WHITE)
            .size()
            .x;
        if w > max_w {
            break;
        }
        out.push(ch);
    }
    if out.is_empty() {
        "…".to_string()
    } else {
        out.push('…');
        out
    }
}

fn draw_shadowed_text(
    painter: &egui::Painter,
    pos: Pos2,
    align: egui::Align2,
    text: &str,
    font: FontId,
    color: Color32,
) {
    let alpha_scale = f32::from(color.a()) / 255.0;
    let shadow_a = (180.0 * alpha_scale).round() as u8;
    painter.text(
        pos + Vec2::new(0.0, 1.2),
        align,
        text,
        font.clone(),
        Color32::from_rgba_premultiplied(0, 0, 0, shadow_a),
    );
    painter.text(pos, align, text, font, color);
}

fn icon_style_cache_key(cfg: &LauncherConfig) -> String {
    format!(
        "{:?}|{}|{}",
        cfg.settings.app_icon_style,
        cfg.settings.app_icon_size,
        cfg.settings.app_hover_zoom
    )
}

fn is_full_bleed_icon(pixels: &[u8], w: u32, h: u32) -> bool {
    if w < 16 || h < 16 || pixels.len() != (w * h * 4) as usize {
        return false;
    }
    let mut total = 0u32;
    let mut opaque = 0u32;
    let x_hi = w - 2;
    let y_hi = h - 2;
    for x in (1..w.saturating_sub(1)).step_by((w / 16).max(1) as usize) {
        for y in [1, y_hi] {
            total += 1;
            if pixels[((y * w + x) * 4 + 3) as usize] >= 180 {
                opaque += 1;
            }
        }
    }
    for y in (1..h.saturating_sub(1)).step_by((h / 16).max(1) as usize) {
        for x in [1, x_hi] {
            total += 1;
            if pixels[((y * w + x) * 4 + 3) as usize] >= 180 {
                opaque += 1;
            }
        }
    }
    total > 0 && (opaque * 100 / total) >= 70
}

fn apply_icon_style(pixels: &mut [u8], style: &IconColorStyle) {
    match style {
        IconColorStyle::Color => {}
        IconColorStyle::Monochrome => {
            for px in pixels.chunks_exact_mut(4) {
                let lum =
                    ((u16::from(px[0]) * 77 + u16::from(px[1]) * 150 + u16::from(px[2]) * 29) >> 8)
                        as u8;
                px[0] = lum;
                px[1] = lum;
                px[2] = lum;
            }
        }
    }
}

fn dominant_card_color(pixels: &[u8]) -> Color32 {
    let mut r_sum = 0.0_f32;
    let mut g_sum = 0.0_f32;
    let mut b_sum = 0.0_f32;
    let mut weight = 0.0_f32;
    for px in pixels.chunks_exact(4) {
        if px[3] < 24 {
            continue;
        }
        let w = f32::from(px[3]) / 255.0;
        r_sum += f32::from(px[0]) * w;
        g_sum += f32::from(px[1]) * w;
        b_sum += f32::from(px[2]) * w;
        weight += w;
    }
    if weight <= 0.05 {
        return Color32::from_rgba_premultiplied(36, 40, 48, 235);
    }
    let a = 235.0_f32 / 255.0;
    let r = (r_sum / weight).clamp(24.0, 220.0) * a;
    let g = (g_sum / weight).clamp(24.0, 220.0) * a;
    let b = (b_sum / weight).clamp(24.0, 220.0) * a;
    Color32::from_rgba_premultiplied(r as u8, g as u8, b as u8, 235)
}
