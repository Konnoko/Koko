use crate::steam::detect_local_steam_games;
use crate::windows_api::discover_browsers;
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogKind {
    SteamGame,
    NonSteamGame,
    Application,
}

#[derive(Debug, Clone)]
pub struct CatalogItem {
    pub name: String,
    pub path: String,
    pub preview_image: String,
    pub kind: CatalogKind,
    pub source: String,
}

pub fn find_steam_install_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for env_key in ["PROGRAMFILES(X86)", "PROGRAMFILES", "LOCALAPPDATA"] {
        if let Ok(val) = std::env::var(env_key) {
            roots.push(PathBuf::from(val).join("Steam"));
        }
    }
    #[cfg(windows)]
    {
        use winreg::enums::*;
        use winreg::RegKey;
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        if let Ok(k) = hkcu.open_subkey(r"Software\Valve\Steam") {
            if let Ok(p) = k.get_value::<String, _>("SteamPath") {
                roots.push(PathBuf::from(p));
            }
        }
        let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
        for sub in [r"SOFTWARE\WOW6432Node\Valve\Steam", r"SOFTWARE\Valve\Steam"] {
            if let Ok(k) = hklm.open_subkey(sub) {
                if let Ok(p) = k.get_value::<String, _>("InstallPath") {
                    roots.push(PathBuf::from(p));
                }
            }
        }
    }
    for drive in ["C", "D", "E", "F"] {
        roots.push(PathBuf::from(format!(r"{drive}:\Steam")));
    }
    let mut seen = HashSet::new();
    roots.retain(|p| p.is_dir() && seen.insert(p.to_string_lossy().to_ascii_lowercase()));
    roots
}

pub fn find_local_steam_artwork(appid: &str, steam_roots: &[PathBuf]) -> Option<String> {
    let sub_candidates = [
        format!("{appid}_header.jpg"),
        "header.jpg".to_string(),
        format!("{appid}_library_hero.jpg"),
        "library_hero.jpg".to_string(),
        format!("{appid}_library_600x900.jpg"),
        "library_600x900.jpg".to_string(),
    ];
    for root in steam_roots {
        let libcache = root.join("appcache").join("librarycache");
        if !libcache.is_dir() {
            continue;
        }
        for fname in &sub_candidates {
            let flat = libcache.join(fname);
            if flat.is_file() {
                return Some(flat.to_string_lossy().into_owned());
            }
            let nested = libcache.join(appid).join(fname);
            if nested.is_file() {
                return Some(nested.to_string_lossy().into_owned());
            }
        }
    }
    None
}

pub fn scan_steam_catalog() -> Vec<CatalogItem> {
    let steam_roots = find_steam_install_roots();
    detect_local_steam_games()
        .into_iter()
        .map(|(appid, name, path)| {
            let preview_image = find_local_steam_artwork(&appid, &steam_roots).unwrap_or_default();
            CatalogItem {
                name,
                path,
                preview_image,
                kind: CatalogKind::SteamGame,
                source: "Steam".to_string(),
            }
        })
        .collect()
}

pub fn scan_system_catalog() -> Vec<CatalogItem> {
    let mut items: Vec<CatalogItem> = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();

    let mut push_unique = |item: CatalogItem| {
        let k = format!(
            "{}|{}",
            item.name.trim().to_ascii_lowercase(),
            item.path.trim().to_ascii_lowercase()
        );
        if !item.name.trim().is_empty() && !item.path.trim().is_empty() && seen_keys.insert(k) {
            items.push(item);
        }
    };

    // 1) Epic Games Store manifests
    if let Ok(prog_data) = std::env::var("PROGRAMDATA") {
        let manifests_dir = PathBuf::from(&prog_data)
            .join("Epic")
            .join("EpicGamesLauncher")
            .join("Data")
            .join("Manifests");
        if let Ok(rd) = fs::read_dir(&manifests_dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) != Some("item") {
                    continue;
                }
                if let Ok(raw) = fs::read_to_string(&p) {
                    if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                        let name = val
                            .get("DisplayName")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        let install_loc = val
                            .get("InstallLocation")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .trim();
                        let launch_exe = val
                            .get("LaunchExecutable")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .trim();
                        if !name.is_empty() && !install_loc.is_empty() && !launch_exe.is_empty() {
                            let full_exe = Path::new(install_loc).join(launch_exe);
                            if full_exe.is_file() {
                                push_unique(CatalogItem {
                                    name,
                                    path: full_exe.to_string_lossy().into_owned(),
                                    preview_image: String::new(),
                                    kind: CatalogKind::NonSteamGame,
                                    source: "Epic Games".to_string(),
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    // 2) Installed Browsers
    for (bname, bpath) in discover_browsers() {
        push_unique(CatalogItem {
            name: bname,
            path: bpath,
            preview_image: String::new(),
            kind: CatalogKind::Application,
            source: "Browser".to_string(),
        });
    }

    // 3) Common built-in & popular Windows paths
    let win_dir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".to_string());
    let local_app = std::env::var("LOCALAPPDATA").unwrap_or_default();
    let app_data = std::env::var("APPDATA").unwrap_or_default();
    let prog_files = std::env::var("PROGRAMFILES").unwrap_or_else(|_| r"C:\Program Files".to_string());
    let prog_x86 =
        std::env::var("PROGRAMFILES(X86)").unwrap_or_else(|_| r"C:\Program Files (x86)".to_string());

    let well_known_apps: Vec<(&str, PathBuf)> = vec![
        ("File Explorer", PathBuf::from(&win_dir).join("explorer.exe")),
        ("Spotify", PathBuf::from(&app_data).join("Spotify").join("Spotify.exe")),
        (
            "Telegram",
            PathBuf::from(&app_data)
                .join("Telegram Desktop")
                .join("Telegram.exe"),
        ),
        (
            "VS Code",
            PathBuf::from(&local_app)
                .join("Programs")
                .join("Microsoft VS Code")
                .join("Code.exe"),
        ),
        (
            "Steam",
            PathBuf::from(&prog_x86).join("Steam").join("steam.exe"),
        ),
        (
            "Epic Games Launcher",
            PathBuf::from(&prog_x86)
                .join("Epic Games")
                .join("Launcher")
                .join("Portal")
                .join("Binaries")
                .join("Win64")
                .join("EpicGamesLauncher.exe"),
        ),
        (
            "OBS Studio",
            PathBuf::from(&prog_files)
                .join("obs-studio")
                .join("bin")
                .join("64bit")
                .join("obs64.exe"),
        ),
    ];
    for (name, exe) in well_known_apps {
        if exe.is_file() {
            push_unique(CatalogItem {
                name: name.to_string(),
                path: exe.to_string_lossy().into_owned(),
                preview_image: String::new(),
                kind: CatalogKind::Application,
                source: "Installed".to_string(),
            });
        }
    }

    // Discord uses versioned app-* folders under %LOCALAPPDATA%\Discord\Update.exe or app-*
    if !local_app.is_empty() {
        let discord_dir = PathBuf::from(&local_app).join("Discord");
        if discord_dir.is_dir() {
            if let Ok(rd) = fs::read_dir(&discord_dir) {
                for e in rd.flatten() {
                    let p = e.path();
                    if p.is_dir()
                        && p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.starts_with("app-"))
                    {
                        let exe = p.join("Discord.exe");
                        if exe.is_file() {
                            push_unique(CatalogItem {
                                name: "Discord".to_string(),
                                path: exe.to_string_lossy().into_owned(),
                                preview_image: String::new(),
                                kind: CatalogKind::Application,
                                source: "Installed".to_string(),
                            });
                            break;
                        }
                    }
                }
            }
        }
    }

    // 4) Start Menu & Desktop Shortcuts (.lnk / .url)
    let mut shortcut_roots: Vec<(PathBuf, &str)> = Vec::new();
    if let Ok(pd) = std::env::var("PROGRAMDATA") {
        shortcut_roots.push((
            PathBuf::from(pd)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
            "Start Menu",
        ));
    }
    if !app_data.is_empty() {
        shortcut_roots.push((
            PathBuf::from(&app_data)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
            "Start Menu",
        ));
    }
    if let Ok(up) = std::env::var("USERPROFILE") {
        shortcut_roots.push((PathBuf::from(up).join("Desktop"), "Desktop"));
    }
    if let Ok(pub_dir) = std::env::var("PUBLIC") {
        shortcut_roots.push((PathBuf::from(pub_dir).join("Desktop"), "Desktop"));
    }

    for (root, source_label) in shortcut_roots {
        collect_shortcuts_recursive(&root, 0, source_label, &mut push_unique);
    }

    items.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
    items
}

fn collect_shortcuts_recursive(
    dir: &Path,
    depth: usize,
    source_label: &str,
    push: &mut impl FnMut(CatalogItem),
) {
    if depth > 4 || !dir.is_dir() {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            let dir_low = p
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if matches!(
                dir_low.as_str(),
                "accessibility"
                    | "administrative tools"
                    | "maintenance"
                    | "startup"
                    | "windows administrative tools"
                    | "windows accessories"
                    | "windows ease of access"
                    | "windows powershell"
                    | "windows system"
            ) {
                continue;
            }
            collect_shortcuts_recursive(&p, depth + 1, source_label, push);
            continue;
        }

        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if ext != "lnk" && ext != "url" {
            continue;
        }
        let stem = p
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if stem.is_empty() || is_junk_shortcut_name(&stem) {
            continue;
        }

        let full_str = p.to_string_lossy().into_owned();
        let path_low = full_str.to_ascii_lowercase();

        // Skip Steam .url shortcuts if already managed by Steam auto-detection (keep them as NonSteam or skip? Skip duplicates of steam://rungameid/)
        let url_body = if ext == "url" {
            fs::read_to_string(&p).unwrap_or_default().to_ascii_lowercase()
        } else {
            String::new()
        };
        if url_body.contains("steam://rungameid/") {
            continue;
        }

        let is_game_shortcut = url_body.contains("com.epicgames.launcher://")
            || url_body.contains("uplay://")
            || url_body.contains("battlenet://")
            || url_body.contains("origin://")
            || url_body.contains("xbox://")
            || url_body.contains("gog://")
            || path_low.contains(r"\games\")
            || path_low.contains("riot games")
            || path_low.contains("valorant")
            || path_low.contains("league of legends")
            || path_low.contains("genshin")
            || path_low.contains("honkai")
            || path_low.contains("wuthering")
            || path_low.contains("minecraft")
            || path_low.contains("roblox");

        push(CatalogItem {
            name: stem,
            path: full_str,
            preview_image: String::new(),
            kind: if is_game_shortcut {
                CatalogKind::NonSteamGame
            } else {
                CatalogKind::Application
            },
            source: source_label.to_string(),
        });
    }
}

fn is_junk_shortcut_name(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    const BLOCKED: &[&str] = &[
        "uninstall",
        "desinstalar",
        "readme",
        "léeme",
        "leeme",
        "manual",
        "help",
        "ayuda",
        "documentation",
        "release notes",
        "license",
        "visit ",
        "website",
        "homepage",
        "support",
        "bug report",
        "crash",
        "diagnostic",
        "repair",
        "modify",
        "vcredist",
        "directx",
        "updater",
        "command prompt",
        "powershell",
        "narrator",
        "magnifier",
        "on-screen keyboard",
        "steps recorder",
        "character map",
    ];
    BLOCKED.iter().any(|b| low.contains(b))
}
