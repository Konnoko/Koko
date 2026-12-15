use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TileItem {
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub icon: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub hidden: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_played: Option<f64>,
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub row: u8,
}

fn is_false(v: &bool) -> bool {
    !*v
}

fn is_zero_u8(v: &u8) -> bool {
    *v == 0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IconColorStyle {
    #[serde(alias = "tinted")]
    Color,
    Monochrome,
}

impl Default for IconColorStyle {
    fn default() -> Self {
        Self::Color
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MusicPosition {
    TopRight,
    TopLeft,
}

impl<'de> Deserialize<'de> for MusicPosition {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Ok(match raw.as_str() {
            "top_left" => Self::TopLeft,
            _ => Self::TopRight,
        })
    }
}

impl Default for MusicPosition {
    fn default() -> Self {
        Self::TopRight
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingsTheme {
    Auto,
    Light,
    Dark,
}

impl Default for SettingsTheme {
    fn default() -> Self {
        Self::Auto
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WallpaperFit {
    Cover,
    Contain,
    Stretch,
    Center,
}

impl Default for WallpaperFit {
    fn default() -> Self {
        Self::Cover
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceStyle {
    #[serde(alias = "steam", alias = "glass", alias = "acrylic", alias = "frosted")]
    FrostedAcrylic,
    #[serde(alias = "xbox_series")]
    SolidMatte,
}

impl Default for SurfaceStyle {
    fn default() -> Self {
        Self::FrostedAcrylic
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LauncherSettings {
    pub onboarding_completed: bool,
    pub fill_autohide_taskbar: bool,
    pub eco_sleep_enabled: bool,

    // Appearance & Theme
    pub settings_theme: SettingsTheme,
    pub surface_style: SurfaceStyle,
    pub sync_accent_with_wallpaper: bool,
    pub custom_accent_rgb: [u8; 3],
    pub bg_brightness: i32,
    pub ui_clarity: u8,
    pub taskbar_distance: i32,
    pub icon_roundness: u8,
    pub hide_separator: bool,

    // Hub Center & Startup
    pub top_hub_enabled: bool,
    pub hub_icon_scale: u16,
    pub startup_animation_enabled: bool,
    pub hide_desktop_hint: bool,
    pub hide_settings_hint: bool,

    // Live Wallpaper
    pub live_wallpaper_enabled: bool,
    pub live_wallpaper_path: String,
    pub live_wallpaper_fit: WallpaperFit,
    pub live_wallpaper_fps: u8,
    pub live_wallpaper_volume: u8,
    pub live_wallpaper_muted: bool,
    pub live_wallpaper_pause_hidden: bool,

    // Applications
    pub hide_applications: bool,
    pub hide_applications_label: bool,
    pub app_icon_size: u16,
    pub app_hover_zoom: u16,
    pub app_icon_style: IconColorStyle,
    pub app_icon_glass_bg: bool,
    pub app_two_rows: bool,

    // Games
    pub game_cover_width: u16,
    pub game_hover_zoom: u16,
    #[allow(dead_code)]
    pub game_grid_rows: u8,
    pub game_visible_limit: u16,

    // Weather
    pub show_weather: bool,
    pub weather_show_city: bool,
    pub weather_font_size: u8,
    pub weather_unit: String,
    pub weather_city: String,
    pub weather_provider: String,
    pub weather_interval_min: u16,

    // Music
    pub show_music_player: bool,
    pub music_position: MusicPosition,

    // Controller
    pub controller_enabled: bool,
    pub controller_compact_idle: bool,
    pub controller_sound_enabled: bool,
    pub controller_reorder_enabled: bool,
}

impl Default for LauncherSettings {
    fn default() -> Self {
        Self {
            onboarding_completed: false,
            fill_autohide_taskbar: true,
            eco_sleep_enabled: true,
            settings_theme: SettingsTheme::Auto,
            surface_style: SurfaceStyle::FrostedAcrylic,
            sync_accent_with_wallpaper: true,
            custom_accent_rgb: [37, 99, 235],
            bg_brightness: 0,
            ui_clarity: 0,
            taskbar_distance: 0,
            icon_roundness: 20,
            hide_separator: true,
            top_hub_enabled: true,
            hub_icon_scale: 100,
            startup_animation_enabled: true,
            hide_desktop_hint: false,
            hide_settings_hint: false,
            live_wallpaper_enabled: false,
            live_wallpaper_path: String::new(),
            live_wallpaper_fit: WallpaperFit::Cover,
            live_wallpaper_fps: 30,
            live_wallpaper_volume: 25,
            live_wallpaper_muted: false,
            live_wallpaper_pause_hidden: true,
            hide_applications: false,
            hide_applications_label: false,
            app_icon_size: 40,
            app_hover_zoom: 10,
            app_icon_style: IconColorStyle::Color,
            app_icon_glass_bg: false,
            app_two_rows: false,
            game_cover_width: 300,
            game_hover_zoom: 5,
            game_grid_rows: 1,
            game_visible_limit: 0,
            show_weather: true,
            weather_show_city: false,
            weather_font_size: 16,
            weather_unit: "C".to_string(),
            weather_city: String::new(),
            weather_provider: "wttr".to_string(),
            weather_interval_min: 30,
            show_music_player: true,
            music_position: MusicPosition::TopRight,
            controller_enabled: true,
            controller_compact_idle: true,
            controller_sound_enabled: true,
            controller_reorder_enabled: true,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LauncherConfig {
    pub apps: Vec<TileItem>,
    pub steam_games: Vec<TileItem>,
    pub settings: LauncherSettings,
}

pub struct AppPaths {
    pub config_file: PathBuf,
    pub covers_dir: PathBuf,
    pub custom_covers_dir: PathBuf,
    pub icons_dir: PathBuf,
    pub shortcuts_dir: PathBuf,
}

impl AppPaths {
    pub fn resolve() -> Self {
        let docs = crate::windows_api::documents_dir();
        let data_dir = docs.join("Koko");
        let _ = fs::create_dir_all(&data_dir);
        let covers_dir = data_dir.join("covers");
        let custom_covers_dir = data_dir.join("custom_covers");
        let icons_dir = data_dir.join("icons");
        let shortcuts_dir = data_dir.join("Shortcuts");
        let _ = fs::create_dir_all(&covers_dir);
        let _ = fs::create_dir_all(&custom_covers_dir);
        let _ = fs::create_dir_all(&icons_dir);
        let _ = fs::create_dir_all(&shortcuts_dir);
        Self {
            config_file: data_dir.join("tiles_config.json"),
            covers_dir,
            custom_covers_dir,
            icons_dir,
            shortcuts_dir,
        }
    }
}

impl LauncherConfig {
    pub fn load(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        let has_onboarding_flag = raw.contains("\"onboarding_completed\"");
        if let Ok(mut cfg) = serde_json::from_str::<Self>(&raw) {
            if !has_onboarding_flag && (!cfg.apps.is_empty() || !cfg.steam_games.is_empty()) {
                cfg.settings.onboarding_completed = true;
            }
            return cfg;
        }
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
            return Self::default();
        };
        let apps: Vec<TileItem> = val
            .get("apps")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let steam_games: Vec<TileItem> = val
            .get("steam_games")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let mut settings: LauncherSettings = val
            .get("settings")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        if !has_onboarding_flag && (!apps.is_empty() || !steam_games.is_empty()) {
            settings.onboarding_completed = true;
        }
        Self {
            apps,
            steam_games,
            settings,
        }
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
        fs::write(&tmp, json)?;
        fs::rename(tmp, path)?;
        Ok(())
    }
}

pub fn copy_asset_to_dir(src: &Path, dest_dir: &Path, hint: &str) -> String {
    if !src.is_file() {
        return src.to_string_lossy().into_owned();
    }
    if src.starts_with(dest_dir) {
        return src.to_string_lossy().into_owned();
    }
    let _ = fs::create_dir_all(dest_dir);
    let ext = src
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("png");
    let safe_hint: String = hint
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' })
        .collect();
    let stem = if safe_hint.is_empty() { "cover" } else { safe_hint.as_str() };
    let mut dest = dest_dir.join(format!("{stem}.{ext}"));
    let mut idx = 2u32;
    while dest.exists() {
        dest = dest_dir.join(format!("{stem}_{idx}.{ext}"));
        idx += 1;
    }
    if fs::copy(src, &dest).is_ok() {
        dest.to_string_lossy().into_owned()
    } else {
        src.to_string_lossy().into_owned()
    }
}
