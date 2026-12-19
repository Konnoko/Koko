pub mod controller_notice;
pub mod onboarding;
pub mod settings;

use crate::accent::{
    adapt_accent_for_theme, extract_accent_from_image_file, smooth_lerp_rgb, DEFAULT_ACCENT,
};
use crate::audio::{play_sound, SoundKind};
use crate::config::{
    AppPaths, IconColorStyle, LauncherConfig, SettingsTheme, TileItem, WallpaperFit,
};
use crate::icon_pipeline::{
    build_cache_key, decode_best_ico_frame, file_mtime_secs, process_icon, IconOverrides,
    IconSourceMeta,
};
use crate::live_wallpaper::LiveWallpaperEngine;
use crate::media::{read_system_media, send_media_command, MediaCommand, MediaInfo};
use crate::steam::fetch_steam_cover;
use crate::windows_api::{
    apply_rounded_corners_by_title, current_windows_desktop_backdrop, current_windows_wallpaper_path, desktop_in_front,
    extract_file_icon_with_meta, is_alt_tab_or_focus_churn, is_fullscreen_busy, is_taskbar_autohide,
    is_tray_exit_requested,
    is_windows_dark_theme, launch_target, pin_overlay_to_bottom_now,
    refresh_overlay_dwm_transparency, restore_desktop_icons_on_exit, set_desktop_icons_visible,
    set_overlay_pill_region, set_taskbar_visible, start_tray, stop_tray, sync_overlay_bottom_pin,
    take_tray_open_settings, taskbar_work_insets_px, trim_working_set,
};
use crate::xinput_pad::{
    XboxPad, PAD_A, PAD_B, PAD_DIRECTIONS, PAD_DOWN, PAD_LEFT, PAD_RIGHT, PAD_UP,
};
use controller_notice::{rasterize_hub_icon_sdf, HubGlyphKind};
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

struct BaseAppIcon {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    bg: Color32,
    tile_rgb: [u8; 3],
    has_clean_glyph: bool,
    is_passthrough: bool,
    is_full_bleed: bool,
    scale_hint: f32,
}

#[derive(Clone)]
struct AppIconEntry {
    tex: TextureHandle,
    bg: Color32,
    tile_rgb: [u8; 3],
    has_clean_glyph: bool,
    is_passthrough: bool,
    is_full_bleed: bool,
    scale_hint: f32,
}

#[derive(Clone)]
struct FastIconLookup {
    meta: IconSourceMeta,
    cache_key: String,
    checked_at: Instant,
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
    global_alpha: f32,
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
            global_alpha: 1.0,
        }
    }

    fn with_global_alpha(mut self, alpha: f32) -> Self {
        self.global_alpha = alpha.clamp(0.0, 1.0);
        self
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
        a * self.global_alpha
    }

    fn is_clear(&self, min_x: f32, max_x: f32) -> bool {
        self.global_alpha >= 0.999
            && (self.left_strength <= 0.001 || min_x >= self.left_end)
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

#[derive(Clone, PartialEq, Eq)]
struct DesktopWallpaperSig {
    path: Option<std::path::PathBuf>,
    mtime_ms: Option<u128>,
    fit: WallpaperFit,
    tiled: bool,
    bg_rgb: [u8; 3],
}

struct DesktopWallpaperPacket {
    sig: DesktopWallpaperSig,
    image: Option<ColorImage>,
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
    app_icons: HashMap<String, Option<Arc<BaseAppIcon>>>,
    app_icon_tex_cache: HashMap<(String, u32), TextureHandle>,
    app_icon_fast_lookup: HashMap<String, FastIconLookup>,
    icon_overrides: IconOverrides,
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

    // Theme & wallpaper accent sync + real desktop wallpaper texture fallback
    windows_dark: bool,
    last_theme_check: Instant,
    desktop_accent: Option<[u8; 3]>,
    desktop_accent_rx: Option<Receiver<Option<[u8; 3]>>>,
    last_desktop_accent_check: Instant,
    desktop_wp_tex: Option<TextureHandle>,
    desktop_wp_size: Option<[u32; 2]>,
    desktop_wp_fit: WallpaperFit,
    desktop_wp_tiled: bool,
    desktop_wp_bg_rgb: [u8; 3],
    desktop_wp_sig: Option<DesktopWallpaperSig>,
    desktop_wp_rx: Option<Receiver<DesktopWallpaperPacket>>,
    last_desktop_wp_check: Instant,
    live_accent: Option<[u8; 3]>,
    current_accent_rgb: [u8; 3],

    // Live Wallpaper
    live_engine: LiveWallpaperEngine,
    live_tex: Option<TextureHandle>,
    live_seq: u64,
    live_video_size: Option<[u32; 2]>,
    last_live_wallpaper_path: String,
    alt_tab_cut: bool,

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
    startup_warmed_frames: u8,
    startup_elapsed_s: f32,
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
    peek_progress: f32,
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
        let icon_overrides = IconOverrides::load(&paths.icon_overrides_file);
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
            app_icon_tex_cache: HashMap::new(),
            app_icon_fast_lookup: HashMap::new(),
            icon_overrides,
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
            windows_dark,
            last_theme_check: Instant::now(),
            desktop_accent: None,
            desktop_accent_rx: None,
            last_desktop_accent_check: Instant::now() - Duration::from_secs(60),
            desktop_wp_tex: None,
            desktop_wp_size: None,
            desktop_wp_fit: WallpaperFit::Cover,
            desktop_wp_tiled: false,
            desktop_wp_bg_rgb: [14, 18, 26],
            desktop_wp_sig: None,
            desktop_wp_rx: None,
            last_desktop_wp_check: Instant::now() - Duration::from_secs(60),
            live_accent: None,
            current_accent_rgb: DEFAULT_ACCENT,
            live_engine,
            live_tex: None,
            live_seq: 0,
            live_video_size: None,
            last_live_wallpaper_path: init_live_path,
            alt_tab_cut: false,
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
            startup_warmed_frames: 0,
            startup_elapsed_s: 0.0,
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
            peek_progress: 0.0,
            desktop_peek_t: 0.0,
            desktop_toggle_rect: None,
            hub_settings_rect: None,
        };
        let tray_icon = crate::build_koko_k_icon();
        start_tray(
            cc.egui_ctx.clone(),
            tray_icon.rgba,
            tray_icon.width,
            tray_icon.height,
        );
        if app.onboarding.is_none() {
            set_desktop_icons_visible(false);
        }
        app.trigger_desktop_accent_scan();
        app.trigger_desktop_wallpaper_scan();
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

    fn trigger_desktop_wallpaper_scan(&mut self) {
        if self.desktop_wp_rx.is_some() {
            return;
        }
        self.last_desktop_wp_check = Instant::now();
        let prev_sig = self.desktop_wp_sig.clone();
        let (tx, rx) = mpsc::channel();
        self.desktop_wp_rx = Some(rx);
        thread::spawn(move || {
            let info = current_windows_desktop_backdrop();
            let mtime_ms = info
                .path
                .as_ref()
                .and_then(|p| std::fs::metadata(p).ok())
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis());
            let sig = DesktopWallpaperSig {
                path: info.path.clone(),
                mtime_ms,
                fit: info.fit,
                tiled: info.tiled,
                bg_rgb: info.bg_rgb,
            };
            if prev_sig.as_ref() == Some(&sig) {
                return;
            }
            let image = info.path.as_deref().and_then(load_desktop_wallpaper_image);
            let _ = tx.send(DesktopWallpaperPacket { sig, image });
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

    fn resolve_app_icon_entry(
        &mut self,
        ctx: &egui::Context,
        cache_key: &str,
        base: &BaseAppIcon,
        card_side: f32,
    ) -> AppIconEntry {
        let ppp = ctx.pixels_per_point().max(1.0);
        let target_inner_px = (card_side * base.scale_hint * ppp).round().clamp(16.0, 256.0) as u32;
        let src_max = base.width.max(base.height).max(1);
        // Applications no longer zoom on hover, so we can upload exact 1x linear-light
        // premultiplied pixels with TextureOptions::LINEAR for razor-sharp 1:1 texel alignment
        // (never upscaling smaller native icons such as 48x48).
        let eff_px = target_inner_px.min(src_max);
        let tex_key = (cache_key.to_string(), eff_px);
        let tex = if let Some(cached_tex) = self.app_icon_tex_cache.get(&tex_key) {
            cached_tex.clone()
        } else {
            if self.app_icon_tex_cache.len() >= 192 {
                self.app_icon_tex_cache.clear();
            }
            let (tw, th, tex_pixels) = if src_max > eff_px {
                let (dst_w, dst_h) = if base.width >= base.height {
                    let dh = ((f64::from(eff_px) * f64::from(base.height))
                        / f64::from(base.width))
                    .round()
                    .max(1.0) as u32;
                    (eff_px, dh)
                } else {
                    let dw = ((f64::from(eff_px) * f64::from(base.width))
                        / f64::from(base.height))
                    .round()
                    .max(1.0) as u32;
                    (dw, eff_px)
                };
                downsample_rgba_linear_premul(&base.rgba, base.width, base.height, dst_w, dst_h)
            } else {
                (base.width, base.height, base.rgba.clone())
            };
            let ci = ColorImage::from_rgba_unmultiplied([tw as usize, th as usize], &tex_pixels);
            let loaded = ctx.load_texture(
                format!("app_icon::{cache_key}::{eff_px}"),
                ci,
                TextureOptions::LINEAR,
            );
            self.app_icon_tex_cache.insert(tex_key, loaded.clone());
            loaded
        };
        AppIconEntry {
            tex,
            bg: base.bg,
            tile_rgb: base.tile_rgb,
            has_clean_glyph: base.has_clean_glyph,
            is_passthrough: base.is_passthrough,
            is_full_bleed: base.is_full_bleed,
            scale_hint: base.scale_hint,
        }
    }

    fn load_app_icon(
        &mut self,
        ctx: &egui::Context,
        item: &TileItem,
        card_side: f32,
    ) -> Option<AppIconEntry> {
        let style_key = icon_style_cache_key(&self.config);
        if style_key != self.last_icon_style_key {
            self.app_icons.clear();
            self.app_icon_tex_cache.clear();
            self.app_icon_fast_lookup.clear();
            self.icon_overrides = IconOverrides::load(&self.paths.icon_overrides_file);
            self.last_icon_style_key = style_key;
        }

        let glass_mode = self.config.settings.app_icon_glass_bg;
        let auto_stylize = self.config.settings.auto_stylize_icons;
        let theme_dark = self.settings_dark_mode();
        let fast_key = format!(
            "{}|{}|{}|{}|{}",
            item.icon,
            item.path,
            theme_dark as u8,
            glass_mode as u8,
            auto_stylize as u8,
        );

        let now = Instant::now();
        if let Some(lookup) = self.app_icon_fast_lookup.get(&fast_key).cloned() {
            let needs_mtime_check = now.duration_since(lookup.checked_at) >= Duration::from_secs(5);
            let mut mtime_unchanged = true;
            if needs_mtime_check {
                let current_mtime =
                    file_mtime_secs(std::path::Path::new(&lookup.meta.resolved_path)).unwrap_or(0);
                if current_mtime != lookup.meta.mtime_secs {
                    mtime_unchanged = false;
                } else if let Some(entry_mut) = self.app_icon_fast_lookup.get_mut(&fast_key) {
                    entry_mut.checked_at = now;
                }
            }
            if mtime_unchanged {
                if let Some(cached) = self.app_icons.get(&lookup.cache_key).cloned() {
                    return cached.map(|base| {
                        self.resolve_app_icon_entry(
                            ctx,
                            &lookup.cache_key,
                            &base,
                            card_side,
                        )
                    });
                }
            } else {
                self.app_icon_fast_lookup.remove(&fast_key);
                self.app_icons.remove(&lookup.cache_key);
                self.app_icon_tex_cache
                    .retain(|(k, _), _| k != &lookup.cache_key);
            }
        }

        let extracted: Option<(u32, u32, Vec<u8>, IconSourceMeta)> = if !item.icon.is_empty() {
            let icon_path = std::path::Path::new(&item.icon);
            let custom_decoded = if icon_path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("ico"))
            {
                std::fs::read(icon_path)
                    .ok()
                    .and_then(|bytes| decode_best_ico_frame(&bytes))
            } else {
                image::open(icon_path).ok().map(|img| {
                    let resized = if img.width() > 256 || img.height() > 256 {
                        img.resize(256, 256, image::imageops::FilterType::Lanczos3)
                    } else {
                        img
                    };
                    let rgba = resized.to_rgba8();
                    (rgba.width(), rgba.height(), rgba.into_raw())
                })
            };
            custom_decoded
                .map(|(w, h, px)| {
                    let meta = IconSourceMeta::from_paths(&item.path, &item.icon, None);
                    (w, h, px, meta)
                })
                .or_else(|| extract_file_icon_with_meta(&item.path))
        } else {
            extract_file_icon_with_meta(&item.path)
        };

        let meta = extracted
            .as_ref()
            .map(|(_, _, _, m)| m.clone())
            .unwrap_or_else(|| IconSourceMeta::from_paths(&item.path, &item.icon, None));

        // Cache key includes ICON_PIPELINE version, source path/ID, mtime, theme, style, and mode,
        // and intentionally EXCLUDES corner radius, icon size, and hover zoom so dynamic sliders
        // never re-extract icons from disk.
        let cache_key = build_cache_key(
            &meta,
            &item.icon,
            &item.path,
            theme_dark,
            &self.config.settings.app_icon_style,
            auto_stylize,
            glass_mode,
        );

        let base_opt = extracted.map(|(w, h, pixels, icon_meta)| {
            let processed = process_icon(
                w,
                h,
                pixels,
                &icon_meta,
                auto_stylize,
                &self.config.settings.app_icon_style,
                &self.icon_overrides,
            );

            let premul_a = 235.0_f32 / 255.0;
            let bg = Color32::from_rgba_premultiplied(
                (f32::from(processed.tile_bg_rgb[0]) * premul_a).round() as u8,
                (f32::from(processed.tile_bg_rgb[1]) * premul_a).round() as u8,
                (f32::from(processed.tile_bg_rgb[2]) * premul_a).round() as u8,
                235,
            );
            let tile_rgb = processed.tile_bg_rgb;
            let is_full_bleed = processed.is_full_bleed;

            let scale_hint = if !auto_stylize {
                if glass_mode {
                    if is_full_bleed { 0.78 } else { 0.82 }
                } else if is_full_bleed {
                    1.0
                } else {
                    0.84
                }
            } else if glass_mode && processed.is_passthrough && processed.scale_hint >= 0.99 {
                0.82
            } else {
                processed.scale_hint
            };

            Arc::new(BaseAppIcon {
                width: processed.width,
                height: processed.height,
                rgba: processed.rgba,
                bg,
                tile_rgb,
                has_clean_glyph: processed.has_clean_glyph,
                is_passthrough: processed.is_passthrough,
                is_full_bleed,
                scale_hint,
            })
        });

        self.app_icons.insert(cache_key.clone(), base_opt.clone());
        self.app_icon_fast_lookup.insert(
            fast_key,
            FastIconLookup {
                meta,
                cache_key: cache_key.clone(),
                checked_at: now,
            },
        );
        base_opt.map(|base| {
            self.resolve_app_icon_entry(ctx, &cache_key, &base, card_side)
        })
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

    fn launch_and_settle(&mut self, target: &str) {
        let _ = launch_target(target);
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
        let alt_tab_cutting = live_on && is_alt_tab_or_focus_churn();
        self.alt_tab_cut = alt_tab_cutting;
        let pause_live = self.sleeping
            || (self.desktop_peek && self.desktop_peek_t >= 0.99)
            || (self.config.settings.live_wallpaper_pause_hidden
                && !desktop_in_front()
                && !modal_open);
        self.live_engine.sync(
            live_on,
            self.config.settings.live_wallpaper_path.trim(),
            if self.config.settings.live_wallpaper_convert_1080p30 {
                30
            } else {
                self.config.settings.live_wallpaper_fps
            },
            self.config.settings.live_wallpaper_volume,
            self.config.settings.live_wallpaper_muted,
            pause_live,
        );
        if !live_on {
            self.live_tex = None;
            self.live_seq = 0;
            self.live_video_size = None;
            self.live_accent = None;
        } else if !alt_tab_cutting {
            if let Some(pkt) = self.live_engine.take_latest_frame(self.live_seq) {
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

        if let Some(rx) = &self.desktop_wp_rx {
            match rx.try_recv() {
                Ok(pkt) => {
                    self.desktop_wp_fit = pkt.sig.fit;
                    self.desktop_wp_tiled = pkt.sig.tiled;
                    self.desktop_wp_bg_rgb = pkt.sig.bg_rgb;
                    self.desktop_wp_sig = Some(pkt.sig);
                    if let Some(img) = pkt.image {
                        let sz = [img.size[0] as u32, img.size[1] as u32];
                        self.desktop_wp_size = Some(sz);
                        if let Some(tex) = &mut self.desktop_wp_tex {
                            tex.set(img, TextureOptions::LINEAR);
                        } else {
                            self.desktop_wp_tex = Some(ctx.load_texture(
                                "koko_desktop_wallpaper",
                                img,
                                TextureOptions::LINEAR,
                            ));
                        }
                    } else {
                        self.desktop_wp_tex = None;
                        self.desktop_wp_size = None;
                    }
                    self.desktop_wp_rx = None;
                    ctx.request_repaint();
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.desktop_wp_rx = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if !live_on
            && !self.desktop_peek
            && (self.desktop_wp_sig.is_none()
                || self.last_desktop_wp_check.elapsed() >= Duration::from_secs(4))
        {
            self.trigger_desktop_wallpaper_scan();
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
            if !self.config.settings.live_wallpaper_enabled && !self.sleeping {
                trim_working_set();
            }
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
                    self.launch_and_settle(&tile.path);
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
                            self.launch_and_settle(&tile.path);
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
        if self.config.settings.hide_games {
            self.pad_focus = None;
            return;
        }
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
        if self.settings_ui.quit_requested || is_tray_exit_requested() {
            self.settings_ui.quit_requested = true;
            restore_desktop_icons_on_exit();
            stop_tray();
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if take_tray_open_settings() {
            self.sleeping = false;
            self.sleeping_flag.store(false, Ordering::Relaxed);
            if self.desktop_peek {
                self.desktop_peek = false;
                set_overlay_pill_region(None, 0);
                set_desktop_icons_visible(false);
            }
            self.startup_hint_step = StartupHintStep::None;
            self.settings_ui.open = true;
            ctx.send_viewport_cmd_to(
                egui::ViewportId::from_hash_of("koko_settings_viewport"),
                egui::ViewportCommand::Focus,
            );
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

        let screen = ctx.screen_rect();
        if screen.width() < 10.0 || screen.height() < 10.0 {
            ctx.request_repaint_after(Duration::from_millis(500));
            return;
        }

        let anim_dt = ctx.input(|i| i.unstable_dt).clamp(0.0, 0.034);
        if !self.config.settings.startup_animation_enabled {
            self.startup_done = true;
            self.startup_elapsed_s = 1.0;
        } else if !self.startup_done {
            // Wait 2 painted frames before advancing so initial OpenGL/icon/DWM setup
            // never swallows the beginning of the entrance animation.
            if self.startup_warmed_frames < 2 {
                self.startup_warmed_frames = self.startup_warmed_frames.saturating_add(1);
                self.startup_elapsed_s = 0.0;
            } else {
                self.startup_elapsed_s += anim_dt;
                if self.startup_elapsed_s >= 0.78 {
                    self.startup_elapsed_s = 0.78;
                    self.startup_done = true;
                }
            }
            if !self.startup_done {
                ctx.request_repaint();
            }
        }

        // Expand window hit region back to fullscreen BEFORE rendering return animation frames.
        if !self.desktop_peek {
            set_overlay_pill_region(None, 0);
        }
        if self.desktop_peek {
            self.peek_progress = (self.peek_progress + anim_dt / 0.30).min(1.0);
            if self.peek_progress >= 0.999 {
                self.peek_progress = 1.0;
            }
        } else {
            self.peek_progress = (self.peek_progress - anim_dt / 0.42).max(0.0);
            if self.peek_progress <= 0.001 {
                self.peek_progress = 0.0;
            }
        }
        let peek_eased = if self.desktop_peek {
            ease_out_cubic(self.peek_progress)
        } else {
            1.0 - ease_out_quint(1.0 - self.peek_progress)
        };
        self.desktop_peek_t = peek_eased;
        let peek_animating = if self.desktop_peek {
            self.peek_progress < 1.0
        } else {
            self.peek_progress > 0.0
        };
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
        refresh_overlay_dwm_transparency();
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
                    self.startup_warmed_frames = 2;
                    self.startup_elapsed_s = 0.0;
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
            ctx.request_repaint_after(Duration::from_millis(16));
        }

        let margin_x = 45.0_f32 + tb_left.max(tb_right);
        let top_y = 18.0_f32 + tb_top;

        // Staggered startup entrance curves + smooth desktop peek transition
        let bg_startup = self.startup_segment_raw(0.0, 0.38).0;
        let bg_peek_vis = 1.0 - ease_in_out_cubic(self.peek_progress);
        let bg_alpha = (bg_startup * bg_peek_vis).clamp(0.0, 1.0);
        let (top_alpha, top_dy_raw) = self.startup_segment_raw(0.06, 0.34);
        let top_dy = -top_dy_raw * 0.875;
        let sep_alpha = self.startup_segment(0.16, 0.28).0;

        // Live Wallpaper + Background brightness + smooth GPU gradient scrims
        let clarity = (self.config.settings.ui_clarity as f32 / 100.0).clamp(0.0, 1.0);
        let surface_opacity = (self.config.settings.surface_opacity as f32 / 100.0).clamp(0.0, 1.0);
        self.paint_background_layers(ctx, screen, bg_alpha, tb_bottom);

        let overlay_accent = if self.config.settings.sync_accent_with_wallpaper {
            adapt_accent_for_theme(self.current_accent_rgb, true)
        } else {
            adapt_accent_for_theme(self.config.settings.custom_accent_rgb, true)
        };

        // Music active/grace state (Hub Center Music Card)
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

        let top_y_eff = top_y + top_dy;
        let mut two_rows_raw = 0.0_f32;
        let mut app_dock_center_raw = 0.0_f32;
        let mut games_vis_raw = 0.0_f32;

        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(Color32::TRANSPARENT))
            .show(ctx, |ui| {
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

                let app_top_pad = 6.0_f32;
                let app_bottom_pad = 26.0_f32;
                let app_side_pad = 10.0_f32;
                let two_app_rows = self.config.settings.app_two_rows;
                two_rows_raw = ctx.animate_bool_with_time(
                    egui::Id::new("app_two_rows_anim"),
                    two_app_rows,
                    0.28,
                );
                let two_rows_t = ease_out_cubic(two_rows_raw);
                app_dock_center_raw = ctx.animate_bool_with_time(
                    egui::Id::new("app_dock_center_anim"),
                    self.config.settings.app_dock_centered,
                    0.32,
                );
                let app_dock_center_t = ease_out_cubic(app_dock_center_raw);
                let app_row_count = if two_app_rows || two_rows_t > 0.01 { 2usize } else { 1usize };
                let app_row_step = (icon_card_side + app_top_pad + app_bottom_pad + 4.0)
                    .max(icon_card_side + 46.0);
                let slot_w = icon_card_side + 12.0;
                self.app_slot_step_x = slot_w + 18.0;
                self.app_row_rects = [Rect::NOTHING, Rect::NOTHING];

                games_vis_raw = ctx.animate_bool_with_time(
                    egui::Id::new("games_dock_vis_anim"),
                    !self.config.settings.hide_games,
                    0.32,
                );
                let games_vis_t = ease_out_cubic(games_vis_raw);
                let show_games_dock = !self.config.settings.hide_games || games_vis_t > 0.005;
                let games_slide_dy = (1.0 - games_vis_t) * 28.0;
                let games_draw_y = games_y + games_slide_dy;

                let games_top_clear = games_y - game_zoom_half_h * 1.45 - 14.0;
                let apps_bottom_extent = if self.config.settings.hide_applications_label {
                    6.0
                } else {
                    24.0
                };
                let sep_base_active = !self.config.settings.hide_separator
                    && !self.config.settings.hide_applications;
                let sep_eff_alpha = sep_alpha * games_vis_t;
                let sep_band_h = 26.0_f32;
                let sep_y = games_top_clear - sep_band_h * 0.5 + games_slide_dy * 0.45;
                let apps_y_no_games =
                    screen.max.y - bottom_pad - icon_card_side - app_bottom_pad - 6.0;
                let apps_y_with_games = if sep_base_active {
                    games_top_clear - sep_band_h - apps_bottom_extent - icon_card_side
                } else {
                    games_top_clear - 12.0 - apps_bottom_extent - icon_card_side
                };
                let apps_base_y =
                    apps_y_no_games + (apps_y_with_games - apps_y_no_games) * games_vis_t;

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
                                    let is_drag_target_row = self.drag_state.as_ref().is_some_and(|d| {
                                        d.section == FocusSection::Apps
                                            && d.hover_target_row == row_u8
                                    });
                                    let items_w = if two_app_rows && row_idx == 1 && row_apps.is_empty() {
                                        if is_drag_target_row {
                                            slot_w
                                        } else {
                                            (slot_w * 1.85).max(136.0)
                                        }
                                    } else {
                                        let slot_count = row_apps.len() + usize::from(has_plus);
                                        if slot_count == 0 {
                                            0.0
                                        } else {
                                            (slot_count as f32) * slot_w
                                                + ((slot_count - 1) as f32) * 18.0
                                        }
                                    };
                                    let center_pad = if items_w > 0.0 {
                                        ((avail_w - items_w) * 0.5).max(0.0) * app_dock_center_t
                                    } else {
                                        0.0
                                    };
                                    ui.spacing_mut().item_spacing.x = 0.0;
                                    ui.add_space(app_side_pad);
                                    if center_pad > 0.5 {
                                        ui.add_space(center_pad);
                                    }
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

                                        let icon_entry = self.load_app_icon(
                                            ctx,
                                            item,
                                            icon_card_side,
                                        );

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
                                            0.10 + (local_idx.min(8) as f32) * 0.020,
                                            0.34,
                                        );
                                        let app_alpha = app_alpha_base * row_alpha_mult;
                                        let mut card_rect = base_rect
                                            .translate(anim_offset + Vec2::new(0.0, app_dy));
                                        let settled = anim_offset.length_sq() < 0.01
                                            && app_dy.abs() < 0.01;
                                        if settled {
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
                                            let expand_v_clip = anim_offset.y.abs() > 0.5 || app_dy.abs() > 0.25;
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
                                                let matched_transparent = self
                                                    .config
                                                    .settings
                                                    .matched_color_transparent;
                                                let auto_stylize =
                                                    self.config.settings.auto_stylize_icons;
                                                let mono_tile = self.config.settings.app_icon_style
                                                    == IconColorStyle::Monochrome;
                                                let (surface_bg, surface_border) =
                                                    app_surface_card_style(surface_opacity, hov_t);

                                                // Layer 1: Dynamic rounded tile.
                                                // - Solid Matte ALWAYS stays pure neutral matching the Hub & "+" button.
                                                // - Matched color stays solid opaque unless matched_color_transparent is enabled.
                                                let (card_bg, idle_rim) = if glass_mode {
                                                    (mul_alpha(surface_bg, app_alpha), surface_border)
                                                } else if auto_stylize {
                                                    let tint = icon_entry
                                                        .as_ref()
                                                        .map(|e| e.tile_rgb)
                                                        .unwrap_or([26, 32, 42]);
                                                    let (t_bg, t_rim) = matched_matte_tile_style(
                                                        tint,
                                                        surface_opacity,
                                                        matched_transparent,
                                                        hov_t,
                                                        mono_tile,
                                                    );
                                                    (mul_alpha(t_bg, app_alpha), t_rim)
                                                } else {
                                                    let raw_bg = icon_entry
                                                        .as_ref()
                                                        .map(|e| e.bg)
                                                        .unwrap_or_else(|| {
                                                            Color32::from_rgba_premultiplied(
                                                                36, 40, 50, 235,
                                                            )
                                                        });
                                                    let bg = if matched_transparent {
                                                        mul_alpha(raw_bg, surface_opacity)
                                                    } else {
                                                        raw_bg
                                                    };
                                                    (mul_alpha(bg, app_alpha), Stroke::NONE)
                                                };
                                                paint_rounded_rect_faded(
                                                    ui.painter(),
                                                    card_rect,
                                                    round,
                                                    card_bg,
                                                    fade,
                                                );

                                                // Layer 2: Unrounded crisp white glyph or original/passthrough icon.
                                                if let Some(entry) = icon_entry {
                                                    let is_full_frame = !glass_mode
                                                        && entry.is_passthrough
                                                        && entry.is_full_bleed
                                                        && entry.scale_hint >= 0.99;
                                                    let (tex_id, inner) = if is_full_frame {
                                                        (entry.tex.id(), card_rect)
                                                    } else if settled {
                                                        let ppp =
                                                            ctx.pixels_per_point().max(1.0);
                                                        let snap_px =
                                                            |v: f32| -> f32 { (v * ppp).round() / ppp };
                                                        let exact_side =
                                                            snap_px(card_rect.width() * entry.scale_hint)
                                                                .max(1.0 / ppp);
                                                        let min_x = snap_px(
                                                            card_rect.center().x - exact_side * 0.5,
                                                        );
                                                        let min_y = snap_px(
                                                            card_rect.center().y - exact_side * 0.5,
                                                        );
                                                        (
                                                            entry.tex.id(),
                                                            Rect::from_min_size(
                                                                Pos2::new(min_x, min_y),
                                                                Vec2::splat(exact_side),
                                                            ),
                                                        )
                                                    } else {
                                                        let target_side =
                                                            card_rect.width() * entry.scale_hint;
                                                        (
                                                            entry.tex.id(),
                                                            Rect::from_center_size(
                                                                card_rect.center(),
                                                                Vec2::splat(target_side),
                                                            ),
                                                        )
                                                    };
                                                    // Clean white glyphs have zero baked radius -> 0.0 rounding prevents double borders & halos.
                                                    let inner_round = if entry.has_clean_glyph {
                                                        0.0
                                                    } else if is_full_frame {
                                                        round
                                                    } else if !auto_stylize && glass_mode && entry.is_full_bleed {
                                                        (round * 0.62).max(5.0)
                                                    } else {
                                                        0.0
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

                                                // Layer 3: Hover border or subtle 1px matte rim drawn separately on top.
                                                let border = if hov_t > 0.02 {
                                                    let hov_border_col = premul_white(
                                                        (hov_t * 240.0).round() as u8,
                                                    );
                                                    Stroke::new(
                                                        2.0_f32,
                                                        mul_alpha(hov_border_col, app_alpha),
                                                    )
                                                } else if idle_rim.width > 0.0 && idle_rim.color.a() > 0 {
                                                    Stroke::new(
                                                        idle_rim.width,
                                                        mul_alpha(idle_rim.color, app_alpha),
                                                    )
                                                } else {
                                                    Stroke::NONE
                                                };
                                                paint_rounded_stroke_faded(
                                                    ui.painter(),
                                                    card_rect,
                                                    round,
                                                    border,
                                                    fade,
                                                );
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
                                            if ui.button("Edit application").clicked() {
                                                if let Some(real_idx) = self
                                                    .config
                                                    .apps
                                                    .iter()
                                                    .position(|a| {
                                                        !a.hidden
                                                            && a.name == item.name
                                                            && a.path == item.path
                                                    })
                                                {
                                                    let saved = self.config.apps[real_idx].clone();
                                                    self.settings_ui.edit_modal =
                                                        Some(EditTileModal::new_app(Some((
                                                            real_idx, &saved,
                                                        ))));
                                                }
                                                ui.close_menu();
                                            }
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
                                                        !a.hidden
                                                            && a.name == item.name
                                                            && a.path == item.path
                                                    })
                                                {
                                                    real.hidden = true;
                                                    let _ =
                                                        self.config.save(&self.paths.config_file);
                                                }
                                                ui.close_menu();
                                            }
                                            if ui
                                                .button("Remove from dock (does not uninstall)")
                                                .clicked()
                                            {
                                                if let Some(real_idx) = self
                                                    .config
                                                    .apps
                                                    .iter()
                                                    .position(|a| {
                                                        !a.hidden
                                                            && a.name == item.name
                                                            && a.path == item.path
                                                    })
                                                {
                                                    self.config.apps.remove(real_idx);
                                                    let _ =
                                                        self.config.save(&self.paths.config_file);
                                                }
                                                ui.close_menu();
                                            }
                                        });

                                        if resp.clicked() && self.drag_state.is_none() {
                                            self.launch_and_settle(&item.path);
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
                                            0.10 + (row_apps.len().min(8) as f32) * 0.020,
                                            0.34,
                                        );
                                        if add_alpha > 0.01 {
                                            let expand_add_clip = add_dy.abs() > 0.25;
                                            let saved_add_clip = ui.clip_rect();
                                            if expand_add_clip {
                                                ui.set_clip_rect(Rect::from_min_max(
                                                    Pos2::new(saved_add_clip.min.x, screen.min.y),
                                                    Pos2::new(saved_add_clip.max.x, screen.max.y),
                                                ));
                                            }
                                            let mut add_rect = Rect::from_center_size(
                                                Pos2::new(
                                                    add_slot.center().x,
                                                    add_slot.min.y + icon_card_side * 0.5 + add_dy,
                                                ),
                                                Vec2::splat(icon_card_side),
                                            );
                                            if add_dy.abs() < 0.01 {
                                                let ppp = ctx.pixels_per_point().max(1.0);
                                                let snap_px = |v: f32| -> f32 { (v * ppp).round() / ppp };
                                                let side_px = snap_px(add_rect.width());
                                                add_rect = Rect::from_min_size(
                                                    Pos2::new(
                                                        snap_px(add_rect.min.x),
                                                        snap_px(add_rect.min.y),
                                                    ),
                                                    Vec2::splat(side_px),
                                                );
                                            }
                                            let round = (self.config.settings.icon_roundness as f32
                                                / 100.0)
                                                * (add_rect.width() * 0.5);
                                            let (add_surface_bg, _) =
                                                app_surface_card_style(surface_opacity, add_hov);
                                            let add_bg = mul_alpha(add_surface_bg, add_alpha);
                                            let add_stroke = if add_hov > 0.02 {
                                                Stroke::new(
                                                    2.0_f32,
                                                    mul_alpha(
                                                        premul_white((add_hov * 240.0).round() as u8),
                                                        add_alpha,
                                                    ),
                                                )
                                            } else {
                                                Stroke::NONE
                                            };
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
                                            let plus_col = mul_alpha(
                                                premul_white(if add_hov > 0.1 { 255 } else { 244 }),
                                                add_alpha,
                                            );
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
                                            if expand_add_clip {
                                                ui.set_clip_rect(saved_add_clip);
                                            }
                                        }
                                        if add_resp.clicked() {
                                            self.settings_ui.add_choice_open = true;
                                        }
                                    }
                                    ui.spacing_mut().item_spacing.x = 0.0;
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

                if sep_base_active && sep_eff_alpha > 0.01 {
                    
                            let half_w = (screen.width() * 0.08).clamp(70.0, 130.0)
                                * sep_eff_alpha.clamp(0.0, 1.0);
                            let cx = screen.center().x;
                            let xs = [
                                cx - half_w,
                                cx - half_w * 0.45,
                                cx + half_w * 0.45,
                                cx + half_w,
                            ];
                            let y0 = sep_y - 1.0;
                            let y1 = sep_y + 1.0;
                            let mid_a = (84.0 * sep_eff_alpha).round().clamp(0.0, 255.0) as u8;
                            let cols = [
                                Color32::TRANSPARENT,
                                premul_white(mid_a),
                                premul_white(mid_a),
                                Color32::TRANSPARENT,
                            ];
                            let mut mesh = egui::epaint::Mesh::default();
                            let uv = egui::epaint::WHITE_UV;
                            for i in 0..4 {
                                mesh.vertices.push(egui::epaint::Vertex {
                                    pos: Pos2::new(xs[i], y0),
                                    uv,
                                    color: cols[i],
                                });
                                mesh.vertices.push(egui::epaint::Vertex {
                                    pos: Pos2::new(xs[i], y1),
                                    uv,
                                    color: cols[i],
                                });
                            }
                            for seg in 0..3u32 {
                                let i = seg * 2;
                                mesh.indices.extend_from_slice(&[
                                    i,
                                    i + 2,
                                    i + 1,
                                    i + 1,
                                    i + 2,
                                    i + 3,
                                ]);
                            }
                            ui.painter().add(egui::Shape::mesh(mesh));
                        
                }

                // Games bar (1 row, horizontal edge fade, smooth hide/show slide & fade, hovered cover on top)
                if self.config.settings.hide_games {
                    self.pad_focus = None;
                }
                if show_games_dock {
                let zoom_pad = game_zoom_half_h * 1.45 + 14.0;
                let side_pad = (cover_w * game_zoom_ratio * 0.5 + 4.0).clamp(12.0, margin_x);
                let games_area = Rect::from_min_size(
                    Pos2::new(margin_x - side_pad, games_draw_y - zoom_pad),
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
                )
                .with_global_alpha(games_vis_t);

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
                } else {
                    self.games_scroll_max = 0.0;
                    self.games_scroll_pos = 0.0;
                    self.games_scroll_target = 0.0;
                    self.games_scroll_animating = false;
                    self.pad_focus = None;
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
                                let matched_transparent =
                                    self.config.settings.matched_color_transparent;
                                let auto_stylize = self.config.settings.auto_stylize_icons;
                                let mono_tile = self.config.settings.app_icon_style
                                    == IconColorStyle::Monochrome;
                                let (surf_bg, _) = app_surface_card_style(surface_opacity, 1.0);
                                let card_bg = if glass_mode {
                                    surf_bg
                                } else if auto_stylize {
                                    let tint = drag
                                        .ghost_app
                                        .as_ref()
                                        .map(|e| e.tile_rgb)
                                        .unwrap_or([26, 32, 42]);
                                    matched_matte_tile_style(
                                        tint,
                                        surface_opacity,
                                        matched_transparent,
                                        1.0,
                                        mono_tile,
                                    )
                                    .0
                                } else {
                                    let raw_bg = drag
                                        .ghost_app
                                        .as_ref()
                                        .map(|e| e.bg)
                                        .unwrap_or_else(|| {
                                            Color32::from_rgba_premultiplied(36, 40, 50, 235)
                                        });
                                    if matched_transparent {
                                        mul_alpha(raw_bg, surface_opacity)
                                    } else {
                                        raw_bg
                                    }
                                };
                                ui.painter().rect_filled(
                                    float_rect,
                                    Rounding::same(round),
                                    card_bg,
                                );
                                if let Some(entry) = &drag.ghost_app {
                                    let is_full_frame = !glass_mode
                                        && entry.is_passthrough
                                        && entry.is_full_bleed
                                        && entry.scale_hint >= 0.99;
                                    let inner = if is_full_frame {
                                        float_rect
                                    } else {
                                        Rect::from_center_size(
                                            float_rect.center(),
                                            Vec2::splat(float_rect.width() * entry.scale_hint),
                                        )
                                    };
                                    let inner_round = if entry.has_clean_glyph {
                                        0.0
                                    } else if is_full_frame {
                                        round
                                    } else if !auto_stylize && glass_mode && entry.is_full_bleed {
                                        (round * 0.62).max(5.0)
                                    } else {
                                        0.0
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
        let wallpaper_accent = self.live_accent.or(self.desktop_accent);
        let live_status = self.live_engine.status();
        
        let job_was_active = self.settings_ui.job_rx.is_some();
        let modal_was_open = self.settings_ui.edit_modal.is_some();
        if self.desktop_peek && self.peek_progress >= 0.999 {
            if let Some(r) = self.desktop_toggle_rect {
                // Keep a generous rectangular transparent region so egui's GPU anti-aliasing
                // renders the rounded pill corners smoothly instead of 1-bit GDI clipping.
                let pad = 6.0_f32;
                let l = ((r.min.x - screen.min.x - pad) * ppp).floor() as i32;
                let t = ((r.min.y - screen.min.y - pad) * ppp).floor() as i32;
                let r_px = ((r.max.x - screen.min.x + pad) * ppp).ceil() as i32;
                let b_px = ((r.max.y - screen.min.y + pad) * ppp).ceil() as i32;
                set_overlay_pill_region(Some([l, t, r_px, b_px]), 0);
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
                .with_transparent(true)
                .with_resizable(false)
                .with_taskbar(true)
                .with_window_level(egui::WindowLevel::Normal)
                .with_inner_size(vp_size)
                .with_position(default_pos);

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
                        dark_mode,
                        self.windows_dark,
                        settings_accent,
                        wallpaper_accent,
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
                        dark_mode,
                        self.windows_dark,
                        settings_accent,
                        wallpaper_accent,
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
            self.app_icons.clear();
            self.app_icon_tex_cache.clear();
            self.app_icon_fast_lookup.clear();
            self.icon_overrides = IconOverrides::load(&self.paths.icon_overrides_file);
        }
        if settings_changed {
            ctx.request_repaint();
        }

        let music_playing = self.media.as_ref().is_some_and(|m| m.playing)
            && self.config.settings.show_music_player;
        let live_on = self.config.settings.live_wallpaper_enabled
            && !self.config.settings.live_wallpaper_path.trim().is_empty();
        let target_accent = if !self.config.settings.sync_accent_with_wallpaper {
            DEFAULT_ACCENT
        } else if live_on {
            self.live_accent
                .or(self.desktop_accent)
                .unwrap_or(DEFAULT_ACCENT)
        } else {
            self.desktop_accent.unwrap_or(DEFAULT_ACCENT)
        };
        let dock_center_animating = app_dock_center_raw > 0.001 && app_dock_center_raw < 0.999;
        let two_rows_animating = two_rows_raw > 0.001 && two_rows_raw < 0.999;
        let games_vis_animating = games_vis_raw > 0.001 && games_vis_raw < 0.999;
        let accent_animating = self.current_accent_rgb != target_accent;
        let music_anim_active = music_playing && !self.desktop_peek && !self.sleeping;
        let pad_preview_active = self.pad_preview_until.is_some_and(|u| Instant::now() < u);
        let music_hover_active = self.hub_music_hover_until.is_some_and(|u| Instant::now() < u);

        let ui_anim_active = !self.startup_done
            || peek_animating
            || self.drag_state.is_some()
            || self.pad_reordering
            || self.pad_a_hold_start.is_some()
            || self.games_scroll_animating
            || self.apps_scroll_animating.iter().any(|&a| a)
            || any_tile_animating
            || dock_center_animating
            || two_rows_animating
            || games_vis_animating
            || accent_animating
            || music_anim_active
            || pad_preview_active
            || music_hover_active;

        if !self.sleeping && (!self.startup_done || peek_animating) {
            ctx.request_repaint();
        } else if !self.sleeping && ui_anim_active {
            ctx.request_repaint_after(Duration::from_millis(16));
        } else if self.settings_ui.job_rx.is_some() || self.settings_ui.picker_modal.is_some() {
            ctx.request_repaint_after(Duration::from_millis(60));
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        stop_tray();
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
            self.startup_segment(0.18 + (idx.min(7) as f32) * 0.028, 0.38);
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
                    .find(|g| !g.hidden && g.name == game.name && g.path == game.path)
                {
                    real.hidden = true;
                    let _ = self.config.save(&self.paths.config_file);
                }
                ui.close_menu();
            }
            if ui
                .button("Remove from dock (does not uninstall)")
                .clicked()
            {
                if let Some(real_idx) = self
                    .config
                    .steam_games
                    .iter()
                    .position(|g| !g.hidden && g.name == game.name && g.path == game.path)
                {
                    self.config.steam_games.remove(real_idx);
                    self.pad_focus = None;
                    let _ = self.config.save(&self.paths.config_file);
                }
                ui.close_menu();
            }
        });

        if resp.clicked() && self.drag_state.is_none() {
            self.launch_and_settle(&game.path);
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
        let raw = ((self.startup_elapsed_s - delay_s) / dur_s.max(0.05)).clamp(0.0, 1.0);
        let e = ease_out_quint(raw);
        (e, (1.0 - e) * 16.0)
    }

    fn startup_segment(&self, delay_s: f32, dur_s: f32) -> (f32, f32) {
        let (a, dy) = self.startup_segment_raw(delay_s, dur_s);
        let peek_vis = (1.0 - self.desktop_peek_t).clamp(0.0, 1.0);
        (a * peek_vis, dy + self.desktop_peek_t * 16.0)
    }

    fn toggle_desktop_peek(&mut self, ctx: &egui::Context) {
        self.desktop_peek = !self.desktop_peek;
        self.hub_music_hover_until = None;
        if self.desktop_peek {
            self.settings_ui.open = false;
            self.settings_ui.add_choice_open = false;
            self.settings_ui.edit_modal = None;
            self.settings_ui.picker_modal = None;
            set_desktop_icons_visible(true);
        } else {
            // Expand clip region immediately (bRedraw=false) before next animated frame renders.
            set_overlay_pill_region(None, 0);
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

        let ppp = ctx.pixels_per_point().max(1.0);
        let snap_px = |v: f32| -> f32 { (v * ppp).round() / ppp };

        let hub_t = ease_in_out_cubic(self.peek_progress);
        let aux_a = (1.0 - hub_t * 1.45).clamp(0.0, 1.0);

        // Compute resting full-size capsule layout (zero 2px squished slivers during transitions).
        let mut rest_items: Vec<(u8, f32)> = Vec::with_capacity(3);
        rest_items.push((4, icon_d));
        if show_music_slot {
            rest_items.push((2, icon_d * music_icon_vis));
        }
        rest_items.push((3, icon_d));

        let rest_total_w: f32 = rest_items.iter().map(|(_, w)| snap_px(w.max(2.0))).sum::<f32>()
            + (rest_items.len().saturating_sub(1) as f32) * gap;
        let rest_start_x = snap_px(screen.center().x - rest_total_w * 0.5);
        let toggle_solo_x = snap_px(screen.center().x - icon_d * 0.5);
        let toggle_x = snap_px(rest_start_x + (toggle_solo_x - rest_start_x) * hub_t);
        let top_y = snap_px(top_y);

        let mut layout_x = rest_start_x;
        let mut aux_slots: Vec<(u8, f32, f32)> = Vec::with_capacity(2);
        for (kind, w) in rest_items {
            let w_snap = snap_px(w.max(2.0));
            if kind != 4 {
                aux_slots.push((kind, layout_x, w_snap));
            }
            layout_x = snap_px(layout_x + w_snap + gap);
        }

        let mut music_center_x = screen.center().x;
        let mut music_rect_opt: Option<Rect> = None;
        let mut music_hovered_icon = false;

        let surface_opacity = (self.config.settings.surface_opacity as f32 / 100.0).clamp(0.0, 1.0);
        let other_alpha = alpha * aux_a;
        let icon_side_base = (20.0 * inner_scale).clamp(13.0, 30.0);
        let home_shell_tex = self.hub_icon_tex(ctx, HubIconShape::HomeShell, icon_side_base);
        let home_arrow_tex = self.hub_icon_tex(ctx, HubIconShape::HomeArrowUp, icon_side_base * 0.62);
        let desktop_dots_tex = self.hub_icon_tex(ctx, HubIconShape::DesktopDots, icon_side_base);
        let gear_tex = self.hub_icon_tex(ctx, HubIconShape::Gear, icon_side_base);

        // Draw auxiliary capsules FIRST so they smoothly tuck behind the Toggle pill.
        if aux_a > 0.01 {
            for (kind, rest_x, w_snap) in aux_slots {
                let draw_x = snap_px(rest_x + (toggle_x - rest_x) * (hub_t * 0.72));
                let rect = Rect::from_min_size(Pos2::new(draw_x, top_y), Vec2::new(w_snap, icon_d));
                match kind {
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
                            hov_t,
                            false,
                            accent,
                            surface_opacity,
                            eff_a,
                        );
                        if music_icon_vis > 0.35 && aux_a > 0.2 {
                            if is_playing_now {
                                paint_music_glyph(
                                    ui.painter(),
                                    rect.center(),
                                    mul_alpha(accent, eff_a),
                                    inner_scale,
                                    ctx.input(|i| i.time),
                                    true,
                                );
                            } else {
                                paint_music_glyph(
                                    ui.painter(),
                                    rect.center(),
                                    mul_alpha(
                                        premul_white(if hov_t > 0.1 { 255 } else { 244 }),
                                        eff_a,
                                    ),
                                    inner_scale,
                                    0.0,
                                    false,
                                );
                            }
                        }
                        if resp.clicked() && aux_a > 0.6 {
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
                            let _ = self.media_cmd_tx.send(MediaWorkerCmd::Command(
                                MediaCommand::TogglePlayPause,
                                dur,
                            ));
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
                            0.18,
                        );
                        let settings_hint_active = self.startup_hint_step
                            == StartupHintStep::Settings
                            && aux_a > 0.85
                            && !self.desktop_peek
                            && !self.settings_ui.open;
                        paint_hub_surface_capsule(
                            ui.painter(),
                            rect,
                            hov_t,
                            self.settings_ui.open || settings_hint_active,
                            accent,
                            surface_opacity,
                            other_alpha,
                        );
                        if aux_a > 0.2 {
                            let gear_snap = (icon_side_base * ppp).round().clamp(13.0, 128.0) / ppp;
                            let gear_angle = hov_t * std::f32::consts::PI;
                            let gear_col = if hov_t > 0.01 {
                                smooth_lerp_color32(premul_white(244), accent, hov_t)
                            } else {
                                premul_white(244)
                            };
                            let gear_col = mul_alpha(gear_col, other_alpha);
                            paint_rotated_tex(
                                ui.painter(),
                                rect.center(),
                                Vec2::splat(gear_snap),
                                &gear_tex,
                                gear_angle,
                                gear_col,
                            );
                        }
                        if resp.clicked() && aux_a > 0.6 {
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
        }

        // Draw primary Toggle capsule ON TOP so auxiliary buttons emerge smoothly from behind it.
        let toggle_rect = Rect::from_min_size(Pos2::new(toggle_x, top_y), Vec2::splat(icon_d));
        self.desktop_toggle_rect = Some(toggle_rect);
        let toggle_resp = ui.allocate_rect(toggle_rect, Sense::click());
        let toggle_hov_t = ctx.animate_bool_with_time(
            egui::Id::new("hub_desktop_toggle_hov"),
            toggle_resp.hovered(),
            0.15,
        );
        let desktop_hint_active = self.startup_hint_step == StartupHintStep::Desktop
            && aux_a > 0.85
            && !self.desktop_peek
            && !self.settings_ui.open;
        paint_hub_surface_capsule(
            ui.painter(),
            toggle_rect,
            toggle_hov_t,
            desktop_hint_active,
            accent,
            surface_opacity,
            alpha,
        );
        let glyph_col = mul_alpha(
            premul_white(if toggle_hov_t > 0.1 { 255 } else { 244 }),
            alpha,
        );
        let home_snap = (icon_side_base * ppp).round().clamp(13.0, 128.0) / ppp;
        let icon_rect = Rect::from_min_size(
            Pos2::new(
                snap_px(toggle_rect.center().x - home_snap * 0.5),
                snap_px(toggle_rect.center().y - home_snap * 0.5),
            ),
            Vec2::splat(home_snap),
        );
        // Overlapping seamless crossfade (never blank at midpoint, zero rotation on DesktopDots).
        let home_a = (1.0 - hub_t * 1.35).clamp(0.0, 1.0);
        let dots_a = ((hub_t - 0.15) / 0.70).clamp(0.0, 1.0);
        if home_a > 0.01 {
            let home_col = mul_alpha(glyph_col, home_a);
            paint_rotated_tex(
                ui.painter(),
                icon_rect.center(),
                Vec2::splat(home_snap),
                &home_shell_tex,
                0.0,
                home_col,
            );
            let arrow_side = home_snap * 0.62;
            let arrow_center = Pos2::new(
                icon_rect.center().x,
                icon_rect.center().y + home_snap * (1.85 / 24.0),
            );
            paint_rotated_tex(
                ui.painter(),
                arrow_center,
                Vec2::splat(arrow_side),
                &home_arrow_tex,
                0.0,
                home_col,
            );
        }
        if dots_a > 0.01 {
            let dots_col = mul_alpha(glyph_col, dots_a);
            paint_rotated_tex(
                ui.painter(),
                icon_rect.center(),
                Vec2::splat(home_snap),
                &desktop_dots_tex,
                0.0,
                dots_col,
            );
        }

        if toggle_hov_t > 0.04
            && !self.desktop_peek
            && hub_t < 0.15
            && self.startup_hint_step != StartupHintStep::Desktop
        {
            paint_hub_tooltip(
                ctx,
                Pos2::new(toggle_rect.center().x, toggle_rect.max.y + 8.0),
                "Show Desktop",
                toggle_hov_t * alpha * (1.0 - hub_t / 0.15),
            );
        }
        if toggle_resp.clicked() {
            if self.startup_hint_step == StartupHintStep::Desktop {
                self.startup_hint_step = if !self.config.settings.hide_settings_hint {
                    StartupHintStep::Settings
                } else {
                    StartupHintStep::None
                };
            }
            self.toggle_desktop_peek(ctx);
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
            let ptr_pos = ctx.input(|i| i.pointer.latest_pos().or(i.pointer.interact_pos()));
            let over_popup = ptr_pos
                .is_some_and(|p| card_rect.expand(8.0).contains(p) || bridge_rect.contains(p));
            let active_hover =
                music_hovered_icon || (over_popup && self.hub_music_hover_until.is_some());
            if active_hover && hub_t < 0.20 && !self.desktop_peek {
                self.hub_music_hover_until = Some(now + Duration::from_millis(220));
            }
            let expand_wanted = hub_t < 0.20
                && !self.desktop_peek
                && (in_music_preview || active_hover || self.hub_music_hover_until.is_some());
            let expand_t = ctx.animate_bool_with_time(
                egui::Id::new("hub_music_expand"),
                expand_wanted,
                0.20,
            );
            if expand_t > 0.01 && music_icon_vis > 0.05 && aux_a > 0.2 {
                let popup_pos = Pos2::new(card_x, card_y + (1.0 - expand_t) * 8.0);
                let eff = expand_t * alpha * music_icon_vis * aux_a;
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

        if hub_t < 0.10
            && alpha > 0.85
            && !self.desktop_peek
            && !self.settings_ui.open
            && self.startup_hint_step != StartupHintStep::None
        {
            self.paint_startup_hint_popup(ctx, screen, margin_x, accent, alpha);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_startup_hint_popup(
        &mut self,
        ctx: &egui::Context,
        screen: Rect,
        margin_x: f32,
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

        let bg_col = mul_alpha(Color32::from_rgba_premultiplied(24, 26, 32, 246), alpha);
        let border_col = mul_alpha(Color32::from_rgba_premultiplied(78, 84, 96, 232), alpha);
        let round = Rounding::same(14.0);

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
        // 2x analytical SDF texture gives crisp hardware 2:1 bilinear anti-aliasing
        // in both Koko's Hub Center and the floating Return-to-Koko button.
        let target_px = (logical_side * ppp * 2.0).round().clamp(36.0, 128.0) as u32;
        let key = (shape.cache_key(), target_px);
        if let Some(tex) = self.hub_icon_cache.get(&key) {
            return tex.clone();
        }
        let img = rasterize_hub_icon_sdf(shape.glyph_kind(), target_px);
        let tex = ctx.load_texture(
            format!("{}_{}", key.0, target_px),
            img,
            TextureOptions::LINEAR,
        );
        self.hub_icon_cache.insert(key, tex.clone());
        tex
    }

    fn paint_desktop_backdrop_layer(&self, bg_painter: &egui::Painter, screen: Rect, a: f32) {
        let [r, g, b] = self.desktop_wp_bg_rgb;
        let bg_col = mul_alpha(Color32::from_rgb(r, g, b), a);
        if let Some(tex) = &self.desktop_wp_tex {
            if self.desktop_wp_tiled {
                bg_painter.rect_filled(screen, Rounding::ZERO, bg_col);
                let [tw, th] = tex.size();
                let tw = (tw.max(1)) as f32;
                let th = (th.max(1)) as f32;
                let full_uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
                let tint = premul_white((a * 255.0).round().clamp(0.0, 255.0) as u8);
                let mut y = screen.min.y;
                while y < screen.max.y {
                    let mut x = screen.min.x;
                    while x < screen.max.x {
                        let dest = Rect::from_min_size(Pos2::new(x, y), Vec2::new(tw, th));
                        bg_painter.image(tex.id(), dest, full_uv, tint);
                        x += tw;
                    }
                    y += th;
                }
            } else {
                paint_live_wallpaper(
                    bg_painter,
                    screen,
                    tex,
                    self.desktop_wp_size,
                    self.desktop_wp_fit,
                    Color32::from_rgb(r, g, b),
                    a,
                );
            }
        } else {
            bg_painter.rect_filled(screen, Rounding::ZERO, bg_col);
        }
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
        let bg_painter = ctx.layer_painter(egui::LayerId::background());
        if self.config.settings.live_wallpaper_enabled {
            if let Some(tex) = &self.live_tex {
                paint_live_wallpaper(
                    &bg_painter,
                    screen,
                    tex,
                    self.live_video_size,
                    self.config.settings.live_wallpaper_fit,
                    Color32::BLACK,
                    a,
                );
            } else {
                self.paint_desktop_backdrop_layer(&bg_painter, screen, a);
            }
        } else {
            self.paint_desktop_backdrop_layer(&bg_painter, screen, a);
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
        _clarity: f32,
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

        {
            let p = ui.painter();
            let card_fill = Color32::from_rgba_premultiplied(
                scale_a(26.0),
                scale_a(28.0),
                scale_a(33.0),
                scale_a(236.0),
            );
            let card_border = Color32::from_rgba_premultiplied(
                scale_a(62.0),
                scale_a(66.0),
                scale_a(74.0),
                scale_a(225.0),
            );
            let card_round = Rounding::same(8.0);
            p.rect(card, card_round, card_fill, Stroke::new(1.0_f32, card_border));
            let top_bar = Rect::from_min_size(
                Pos2::new(card.min.x + 12.0, card.min.y + 2.0),
                Vec2::new(42.0, 2.5),
            );
            p.rect_filled(top_bar, Rounding::same(1.25), mul_alpha(accent, op));
            let dots = ((ctx.input(|i| i.time) * 2.2) as usize % 3) + 1;
            let status_text = if playing {
                format!("Now playing{}", ".".repeat(dots))
            } else {
                "Paused".to_string()
            };
            p.text(
                Pos2::new(bar_left, card.min.y + 12.0),
                egui::Align2::LEFT_TOP,
                &status_text,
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
            let a = scale_a(255.0);
            let s = f32::from(a) / 255.0;
            let fill_col = Color32::from_rgba_premultiplied(
                (f32::from(accent.r()) * s).round() as u8,
                (f32::from(accent.g()) * s).round() as u8,
                (f32::from(accent.b()) * s).round() as u8,
                a,
            );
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

fn ease_out_quint(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u * u * u
}

fn ease_in_out_cubic(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    if x < 0.5 {
        4.0 * x * x * x
    } else {
        let u = -2.0 * x + 2.0;
        1.0 - (u * u * u) * 0.5
    }
}

fn app_surface_card_style(surface_opacity: f32, hov_t: f32) -> (Color32, Stroke) {
    let base_a = 255.0 * surface_opacity.clamp(0.0, 1.0);
    let a = (base_a + hov_t * 18.0).clamp(0.0, 244.0).round() as u8;
    (Color32::from_rgba_premultiplied(0, 0, 0, a), Stroke::NONE)
}

fn matched_matte_tile_style(
    tile_rgb: [u8; 3],
    surface_opacity: f32,
    matched_transparent: bool,
    hov_t: f32,
    mono_tile: bool,
) -> (Color32, Stroke) {
    let op = surface_opacity.clamp(0.0, 1.0);
    let a = if matched_transparent {
        (255.0 * op + hov_t * 16.0).clamp(0.0, 244.0).round() as u8
    } else {
        255
    };
    let af = f32::from(a) / 255.0;

    let (r_unpre, g_unpre, b_unpre) = if mono_tile {
        (22.0_f32, 24.0_f32, 29.0_f32)
    } else {
        // Rich dark matte tile tinted with the app's extracted brand color.
        (
            f32::from(tile_rgb[0]).clamp(16.0, 108.0),
            f32::from(tile_rgb[1]).clamp(18.0, 108.0),
            f32::from(tile_rgb[2]).clamp(22.0, 118.0),
        )
    };

    let fill = Color32::from_rgba_premultiplied(
        (r_unpre * af).round().clamp(0.0, 255.0) as u8,
        (g_unpre * af).round().clamp(0.0, 255.0) as u8,
        (b_unpre * af).round().clamp(0.0, 255.0) as u8,
        a,
    );
    (fill, Stroke::NONE)
}

#[allow(clippy::too_many_arguments)]
fn paint_hub_surface_capsule(
    painter: &egui::Painter,
    rect: Rect,
    hov_t: f32,
    highlighted: bool,
    accent: Color32,
    surface_opacity: f32,
    alpha: f32,
) {
    let op = surface_opacity.clamp(0.0, 1.0);
    let fill = if highlighted {
        let tint = 0.08 + 0.06 * hov_t;
        let a = ((236.0 * op) + hov_t * 12.0).clamp(0.0, 244.0).round() as u8;
        let af = f32::from(a) / 255.0;
        Color32::from_rgba_premultiplied(
            (f32::from(accent.r()) * tint * af).min(255.0).round() as u8,
            (f32::from(accent.g()) * tint * af).min(255.0).round() as u8,
            (f32::from(accent.b()) * tint * af).min(255.0).round() as u8,
            a,
        )
    } else {
        let base_a = (255.0 * op + 16.0 * hov_t).clamp(0.0, 240.0).round() as u8;
        Color32::from_rgba_premultiplied(0, 0, 0, base_a)
    };
    painter.rect_filled(rect, Rounding::same(9.0), mul_alpha(fill, alpha));
}

fn paint_hub_tooltip(ctx: &egui::Context, top_center: Pos2, text: &str, alpha: f32) {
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
    let fill = mul_alpha(Color32::from_rgba_premultiplied(0, 0, 0, 232), alpha);
    let round = Rounding::same(8.0);
    lp.rect_filled(rect, round, fill);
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
    HomeShell,
    HomeArrowUp,
    DesktopDots,
    Gear,
}

impl HubIconShape {
    fn cache_key(self) -> &'static str {
        match self {
            HubIconShape::HomeShell => "hub_home_shell_sdf",
            HubIconShape::HomeArrowUp => "hub_home_arrow_sdf",
            HubIconShape::DesktopDots => "hub_desktop_dots_sdf",
            HubIconShape::Gear => "hub_settings_sdf",
        }
    }

    fn glyph_kind(self) -> HubGlyphKind {
        match self {
            HubIconShape::HomeShell => HubGlyphKind::HomeShell,
            HubIconShape::HomeArrowUp => HubGlyphKind::HomeArrowUp,
            HubIconShape::DesktopDots => HubGlyphKind::DesktopDots,
            HubIconShape::Gear => HubGlyphKind::Gear,
        }
    }
}

fn paint_rotated_tex(
    painter: &egui::Painter,
    center: Pos2,
    size: Vec2,
    tex: &TextureHandle,
    angle_rad: f32,
    tint: Color32,
) {
    if angle_rad.abs() < 0.001 {
        let rect = Rect::from_center_size(center, size);
        painter.image(
            tex.id(),
            rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            tint,
        );
        return;
    }
    if (angle_rad.abs() - std::f32::consts::PI).abs() < 0.001 {
        let rect = Rect::from_center_size(center, size);
        let mut mesh = egui::epaint::Mesh::with_texture(tex.id());
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(0, 2, 3);
        mesh.vertices.push(egui::epaint::Vertex {
            pos: rect.left_top(),
            uv: Pos2::new(1.0, 1.0),
            color: tint,
        });
        mesh.vertices.push(egui::epaint::Vertex {
            pos: rect.right_top(),
            uv: Pos2::new(0.0, 1.0),
            color: tint,
        });
        mesh.vertices.push(egui::epaint::Vertex {
            pos: rect.right_bottom(),
            uv: Pos2::new(0.0, 0.0),
            color: tint,
        });
        mesh.vertices.push(egui::epaint::Vertex {
            pos: rect.left_bottom(),
            uv: Pos2::new(1.0, 0.0),
            color: tint,
        });
        painter.add(mesh);
        return;
    }
    let cos = angle_rad.cos();
    let sin = angle_rad.sin();
    let hw = size.x * 0.5;
    let hh = size.y * 0.5;
    let rotate = |dx: f32, dy: f32| -> Pos2 {
        Pos2::new(
            center.x + dx * cos - dy * sin,
            center.y + dx * sin + dy * cos,
        )
    };
    let mut mesh = egui::epaint::Mesh::with_texture(tex.id());
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    mesh.vertices.push(egui::epaint::Vertex {
        pos: rotate(-hw, -hh),
        uv: Pos2::new(0.0, 0.0),
        color: tint,
    });
    mesh.vertices.push(egui::epaint::Vertex {
        pos: rotate(hw, -hh),
        uv: Pos2::new(1.0, 0.0),
        color: tint,
    });
    mesh.vertices.push(egui::epaint::Vertex {
        pos: rotate(hw, hh),
        uv: Pos2::new(1.0, 1.0),
        color: tint,
    });
    mesh.vertices.push(egui::epaint::Vertex {
        pos: rotate(-hw, hh),
        uv: Pos2::new(0.0, 1.0),
        color: tint,
    });
    painter.add(mesh);
}



fn smooth_lerp_color32(a: Color32, b: Color32, t: f32) -> Color32 {
    let f = t.clamp(0.0, 1.0);
    let r = (f32::from(a.r()) * (1.0 - f) + f32::from(b.r()) * f).round() as u8;
    let g = (f32::from(a.g()) * (1.0 - f) + f32::from(b.g()) * f).round() as u8;
    let bl = (f32::from(a.b()) * (1.0 - f) + f32::from(b.b()) * f).round() as u8;
    let al = (f32::from(a.a()) * (1.0 - f) + f32::from(b.a()) * f).round() as u8;
    Color32::from_rgba_premultiplied(r, g, bl, al)
}

fn paint_music_glyph(
    painter: &egui::Painter,
    c: Pos2,
    color: Color32,
    scale: f32,
    time_s: f64,
    playing: bool,
) {
    let t = time_s as f32;
    let u = (20.0 * scale).clamp(13.0, 30.0) / 24.0;
    let bar_w = 1.9 * u;
    let spacing = 4.8 * u;
    let heights = if playing {
        [
            (5.5 + ((t * 5.2).sin() * 0.5 + 0.5) * 11.0) * u,
            (6.5 + ((t * 6.4 + 1.8).sin() * 0.5 + 0.5) * 12.0) * u,
            (5.5 + ((t * 5.8 + 3.4).sin() * 0.5 + 0.5) * 10.0) * u,
        ]
    } else {
        [6.5 * u, 12.5 * u, 8.5 * u]
    };
    for (i, h) in heights.iter().enumerate() {
        let x = c.x + (i as f32 - 1.0) * spacing;
        let bar = Rect::from_center_size(Pos2::new(x, c.y), Vec2::new(bar_w, *h));
        painter.rect_filled(bar, Rounding::same(bar_w * 0.5), color);
    }
}

fn load_desktop_wallpaper_image(path: &std::path::Path) -> Option<ColorImage> {
    let bytes = std::fs::read(path).ok()?;
    let mut img = image::load_from_memory(&bytes).ok()?;
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return None;
    }
    if w > 3840 || h > 2160 {
        img = img.resize(3840, 2160, image::imageops::FilterType::Triangle);
    }
    let rgba = img.to_rgba8();
    let (rw, rh) = (rgba.width() as usize, rgba.height() as usize);
    Some(ColorImage::from_rgba_unmultiplied([rw, rh], rgba.as_raw()))
}

fn paint_live_wallpaper(
    painter: &egui::Painter,
    screen: Rect,
    tex: &TextureHandle,
    video_size: Option<[u32; 2]>,
    fit: WallpaperFit,
    letterbox_bg: Color32,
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
            // Prevent float rounding from introducing sub-pixel jitter when aspect ratios match
            let uv = if (v_aspect - s_aspect).abs() < 1e-4 {
                full_uv
            } else if v_aspect > s_aspect {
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
            painter.rect_filled(screen, Rounding::ZERO, mul_alpha(letterbox_bg, alpha));
            let scale = (sw / vw).min(sh / vh);
            let dest = Rect::from_center_size(screen.center(), Vec2::new(vw * scale, vh * scale));
            painter.image(tex.id(), dest, full_uv, tint);
        }
        WallpaperFit::Center => {
            painter.rect_filled(screen, Rounding::ZERO, mul_alpha(letterbox_bg, alpha));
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

fn srgb_u8_to_linear(v: u8) -> f32 {
    let c = f32::from(v) * (1.0 / 255.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb_u8(c: f32) -> u8 {
    let v = c.clamp(0.0, 1.0);
    let s = if v <= 0.0031308 {
        12.92 * v
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0).round().clamp(0.0, 255.0) as u8
}

/// Exact area-box downsampler operating in premultiplied linear light so small icon
/// sizes and curves avoid sRGB darkening, ringing halos, and hardware mipmap aliasing.
fn downsample_rgba_linear_premul(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> (u32, u32, Vec<u8>) {
    let sw = src_w.max(1) as usize;
    let sh = src_h.max(1) as usize;
    let dw = dst_w.max(1) as usize;
    let dh = dst_h.max(1) as usize;
    if src.len() < sw * sh * 4 || (sw == dw && sh == dh) {
        return (src_w, src_h, src.to_vec());
    }
    let mut lut = [0.0_f32; 256];
    for i in 0..256 {
        lut[i] = srgb_u8_to_linear(i as u8);
    }
    let sx_ratio = sw as f32 / dw as f32;
    let sy_ratio = sh as f32 / dh as f32;
    let mut out = vec![0u8; dw * dh * 4];
    for dy in 0..dh {
        let y0 = dy as f32 * sy_ratio;
        let y1 = (dy + 1) as f32 * sy_ratio;
        let iy0 = y0.floor() as usize;
        let iy1 = (y1.ceil() as usize).saturating_sub(1).min(sh - 1);
        for dx in 0..dw {
            let x0 = dx as f32 * sx_ratio;
            let x1 = (dx + 1) as f32 * sx_ratio;
            let ix0 = x0.floor() as usize;
            let ix1 = (x1.ceil() as usize).saturating_sub(1).min(sw - 1);
            let mut acc_r = 0.0_f32;
            let mut acc_g = 0.0_f32;
            let mut acc_b = 0.0_f32;
            let mut acc_a = 0.0_f32;
            let mut w_sum = 0.0_f32;
            for sy in iy0..=iy1 {
                let wy = y1.min((sy + 1) as f32) - y0.max(sy as f32);
                if wy <= 0.0 {
                    continue;
                }
                let row_off = sy * sw;
                for sx in ix0..=ix1 {
                    let wx = x1.min((sx + 1) as f32) - x0.max(sx as f32);
                    if wx <= 0.0 {
                        continue;
                    }
                    let w = wx * wy;
                    let si = (row_off + sx) * 4;
                    let af = f32::from(src[si + 3]) * (1.0 / 255.0);
                    let wa = w * af;
                    acc_r += lut[src[si] as usize] * wa;
                    acc_g += lut[src[si + 1] as usize] * wa;
                    acc_b += lut[src[si + 2] as usize] * wa;
                    acc_a += wa;
                    w_sum += w;
                }
            }
            if w_sum > 0.0 && acc_a > 1e-6 {
                let a_avg = (acc_a / w_sum).clamp(0.0, 1.0);
                let inv_a = 1.0 / acc_a;
                let di = (dy * dw + dx) * 4;
                out[di] = linear_to_srgb_u8(acc_r * inv_a);
                out[di + 1] = linear_to_srgb_u8(acc_g * inv_a);
                out[di + 2] = linear_to_srgb_u8(acc_b * inv_a);
                out[di + 3] = (a_avg * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    (dw as u32, dh as u32, out)
}

fn icon_style_cache_key(cfg: &LauncherConfig) -> String {
    format!(
        "{}|{:?}|{}|{}",
        crate::icon_pipeline::ICON_PIPELINE_VERSION,
        cfg.settings.app_icon_style,
        cfg.settings.auto_stylize_icons as u8,
        cfg.settings.app_icon_glass_bg as u8,
    )
}
