use crate::config::TileItem;
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct SteamScanResult {
    pub detected_count: usize,
    pub added_items: Vec<TileItem>,
}

pub fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '\\' | '/' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            _ => c,
        })
        .collect();
    cleaned.trim().to_string()
}

pub fn find_steam_library_dirs() -> Vec<PathBuf> {
    let mut candidate_bases: Vec<PathBuf> = Vec::new();
    for env_key in ["PROGRAMFILES(X86)", "PROGRAMFILES", "LOCALAPPDATA"] {
        if let Ok(val) = std::env::var(env_key) {
            candidate_bases.push(PathBuf::from(val).join("Steam"));
        }
    }

    #[cfg(windows)]
    {
        use winreg::enums::*;
        use winreg::RegKey;
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        if let Ok(k) = hkcu.open_subkey(r"Software\Valve\Steam") {
            if let Ok(p) = k.get_value::<String, _>("SteamPath") {
                candidate_bases.push(PathBuf::from(p));
            }
        }
        let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
        for sub in [r"SOFTWARE\WOW6432Node\Valve\Steam", r"SOFTWARE\Valve\Steam"] {
            if let Ok(k) = hklm.open_subkey(sub) {
                if let Ok(p) = k.get_value::<String, _>("InstallPath") {
                    candidate_bases.push(PathBuf::from(p));
                }
            }
        }
    }

    for drive in ["C", "D", "E", "F"] {
        candidate_bases.push(PathBuf::from(format!(r"{drive}:\Steam")));
        candidate_bases.push(PathBuf::from(format!(r"{drive}:\SteamLibrary")));
    }

    let mut visited = HashSet::new();
    let mut steamapps_dirs = Vec::new();

    for base in candidate_bases {
        let key = base.to_string_lossy().to_ascii_lowercase();
        if !visited.insert(key) {
            continue;
        }
        let sa = base.join("steamapps");
        if sa.is_dir() {
            steamapps_dirs.push(sa.clone());
        }
        let vdf = sa.join("libraryfolders.vdf");
        if let Ok(text) = fs::read_to_string(&vdf) {
            for line in text.lines() {
                if let Some(path_val) = extract_vdf_kv(line, "path") {
                    let unescaped = path_val.replace("\\\\", "\\");
                    let lib_sa = PathBuf::from(unescaped).join("steamapps");
                    if lib_sa.is_dir()
                        && !steamapps_dirs.iter().any(|p| p.eq_ignore_ascii_case_str(&lib_sa))
                    {
                        steamapps_dirs.push(lib_sa);
                    }
                }
            }
        }
    }
    steamapps_dirs
}

trait PathCmpExt {
    fn eq_ignore_ascii_case_str(&self, other: &Path) -> bool;
}

impl PathCmpExt for PathBuf {
    fn eq_ignore_ascii_case_str(&self, other: &Path) -> bool {
        self.to_string_lossy()
            .eq_ignore_ascii_case(&other.to_string_lossy())
    }
}

fn extract_vdf_kv(line: &str, key: &str) -> Option<String> {
    let trimmed = line.trim();
    let needle = format!("\"{key}\"");
    let rest = trimmed.strip_prefix(&needle)?.trim();
    let inner = rest.strip_prefix('"')?.strip_suffix('"')?;
    Some(inner.to_string())
}

pub fn detect_local_steam_games() -> Vec<(String, String, String)> {
    let mut found = Vec::new();
    let mut seen_appids = HashSet::new();
    let ignored = [
        "steamworks common redistributables",
        "proton experimental",
        "proton hotfix",
    ];

    for sa_dir in find_steam_library_dirs() {
        let Ok(entries) = fs::read_dir(&sa_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let fname = entry.file_name().to_string_lossy().into_owned();
            if !(fname.starts_with("appmanifest_") && fname.ends_with(".acf")) {
                continue;
            }
            let Ok(text) = fs::read_to_string(entry.path()) else {
                continue;
            };
            let mut appid = None;
            let mut name = None;
            for line in text.lines() {
                if appid.is_none() {
                    appid = extract_vdf_kv(line, "appid");
                }
                if name.is_none() {
                    name = extract_vdf_kv(line, "name");
                }
                if appid.is_some() && name.is_some() {
                    break;
                }
            }
            if let (Some(id), Some(title)) = (appid, name) {
                let low = title.to_ascii_lowercase();
                if ignored.contains(&low.as_str()) || !seen_appids.insert(id.clone()) {
                    continue;
                }
                found.push((id.clone(), title, format!("steam://rungameid/{id}")));
            }
        }
    }

    found.sort_by(|a, b| a.1.to_ascii_lowercase().cmp(&b.1.to_ascii_lowercase()));
    found
}

const STEAM_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36";

fn normalize_title(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for word in s.split(|c: char| !c.is_alphanumeric()) {
        if word.is_empty() {
            continue;
        }
        let low = word.to_ascii_lowercase();
        match low.as_str() {
            "ii" => out.push('2'),
            "iii" => out.push('3'),
            "iv" => out.push('4'),
            "v" => out.push('5'),
            "tm" | "r" => {}
            _ => {
                for ch in low.chars().filter(|c| c.is_ascii_alphanumeric()) {
                    out.push(ch);
                }
            }
        }
    }
    out
}

fn encode_url_query(query: &str) -> String {
    query
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
            b' ' => "%20".to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn extract_steam_appid_from_path(path: &str) -> Option<String> {
    let low = path.to_ascii_lowercase();
    let idx = low.find("rungameid/")?;
    let digits: String = path[idx + "rungameid/".len()..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits.is_empty() { None } else { Some(digits) }
}

fn search_steam_candidates(query: &str, strict: bool) -> Vec<(String, Option<String>)> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let encoded = encode_url_query(trimmed);
    let wanted = normalize_title(trimmed);

    let mut raw_hits: Vec<(String, String, Option<String>)> = Vec::new();

    let url = format!("https://store.steampowered.com/api/storesearch/?term={encoded}&l=english&cc=US");
    if let Ok(resp) = ureq::get(&url)
        .set("User-Agent", STEAM_UA)
        .set("Accept", "application/json")
        .timeout(std::time::Duration::from_secs(7))
        .call()
    {
        if let Ok(json) = resp.into_json::<Value>() {
            if let Some(items) = json.get("items").and_then(|v| v.as_array()) {
                for item in items {
                    let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
                    let id_str = item
                        .get("id")
                        .and_then(|v| v.as_u64())
                        .map(|n| n.to_string())
                        .or_else(|| {
                            item.get("id")
                                .and_then(|v| v.as_str())
                                .map(str::to_string)
                        });
                    let tiny = item
                        .get("tiny_image")
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
                    if let Some(id) = id_str {
                        raw_hits.push((id, name.to_string(), tiny));
                    }
                }
            }
        }
    }

    if raw_hits.is_empty() {
        let fallback_url = format!("https://steamcommunity.com/actions/SearchApps/{encoded}");
        if let Ok(resp) = ureq::get(&fallback_url)
            .set("User-Agent", STEAM_UA)
            .set("Accept", "application/json")
            .timeout(std::time::Duration::from_secs(7))
            .call()
        {
            if let Ok(Value::Array(items)) = resp.into_json::<Value>() {
                for item in items {
                    let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
                    let id_str = item
                        .get("appid")
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                        .or_else(|| {
                            item.get("appid")
                                .and_then(|v| v.as_u64())
                                .map(|n| n.to_string())
                        });
                    let tiny = item
                        .get("logo")
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
                    if let Some(id) = id_str {
                        raw_hits.push((id, name.to_string(), tiny));
                    }
                }
            }
        }
    }

    // Score hits so exact matches beat sequels/DLCs, while !strict still accepts best match
    let mut ranked: Vec<(u8, String, Option<String>)> = Vec::new();
    for (id, name, tiny) in raw_hits {
        let norm = normalize_title(&name);
        let rank = if !wanted.is_empty() && norm == wanted {
            0
        } else if !wanted.is_empty() && norm.starts_with(&wanted) {
            1
        } else if !wanted.is_empty() && norm.contains(&wanted) {
            2
        } else if strict {
            continue;
        } else {
            3
        };
        if !ranked.iter().any(|(_, eid, _)| eid == &id) {
            ranked.push((rank, id, tiny));
        }
    }
    ranked.sort_by_key(|(r, _, _)| *r);
    ranked
        .into_iter()
        .take(4)
        .map(|(_, id, tiny)| (id, tiny))
        .collect()
}

fn fetch_appdetails_urls(appid: &str) -> Vec<String> {
    let url = format!("https://store.steampowered.com/api/appdetails?appids={appid}");
    let Ok(resp) = ureq::get(&url)
        .set("User-Agent", STEAM_UA)
        .set("Accept", "application/json")
        .timeout(std::time::Duration::from_secs(7))
        .call()
    else {
        return Vec::new();
    };
    let Ok(json) = resp.into_json::<Value>() else {
        return Vec::new();
    };
    let Some(data) = json.get(appid).and_then(|e| e.get("data")) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for key in ["capsule_image", "header_image"] {
        if let Some(raw) = data.get(key).and_then(|v| v.as_str()) {
            if key == "capsule_image" {
                let u616 = raw
                    .replace("capsule_231x87.jpg", "capsule_616x353.jpg")
                    .replace("capsule_184x69.jpg", "capsule_616x353.jpg");
                if u616 != raw {
                    out.push(u616);
                }
            }
            if key == "header_image" {
                let u616 = raw.replace("header.jpg", "capsule_616x353.jpg");
                if u616 != raw {
                    out.push(u616);
                }
                out.push(raw.to_string());
            }
        }
    }
    out
}

fn download_valid_cover(url: &str, dest: &Path) -> bool {
    let Ok(resp) = ureq::get(url)
        .set("User-Agent", STEAM_UA)
        .timeout(std::time::Duration::from_secs(7))
        .call()
    else {
        return false;
    };
    let mut bytes = Vec::new();
    if resp.into_reader().read_to_end(&mut bytes).is_err() || bytes.len() < 1024 {
        return false;
    }
    if let Ok(img) = image::load_from_memory(&bytes) {
        if img.width() >= 200 && img.height() >= 80 && fs::write(dest, &bytes).is_ok() {
            return true;
        }
    }
    false
}

/// Steam-only cover lookup: returns cached or downloaded JPG path inside `covers_dir`.
pub fn fetch_steam_cover(
    name: &str,
    path: &str,
    covers_dir: &Path,
    force_refresh: bool,
) -> Option<String> {
    let _ = fs::create_dir_all(covers_dir);
    let safe = sanitize_filename(if name.is_empty() { "cover" } else { name });
    let dest = covers_dir.join(format!("{safe}.jpg"));

    if !force_refresh && dest.is_file() {
        if let Ok((w, h)) = image::image_dimensions(&dest) {
            if w >= 200 && h >= 80 {
                return Some(dest.to_string_lossy().into_owned());
            }
        }
    }

    let app_candidates: Vec<(String, Option<String>)> =
        if let Some(id) = extract_steam_appid_from_path(path) {
            vec![(id, None)]
        } else if !name.trim().is_empty() {
            let strict = !path.is_empty() && !path.to_ascii_lowercase().starts_with("steam://");
            search_steam_candidates(name.trim(), strict)
        } else {
            Vec::new()
        };

    for (appid, tiny_opt) in app_candidates.into_iter().take(3) {
        let mut candidates = vec![
            format!("https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/{appid}/capsule_616x353.jpg"),
            format!("https://cdn.cloudflare.steamstatic.com/steam/apps/{appid}/capsule_616x353.jpg"),
            format!("https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/{appid}/capsule_616x353.jpg"),
        ];
        if let Some(tiny) = tiny_opt {
            let u616 = tiny
                .replace("capsule_231x87.jpg", "capsule_616x353.jpg")
                .replace("capsule_184x69.jpg", "capsule_616x353.jpg");
            if u616 != tiny && !candidates.contains(&u616) {
                candidates.push(u616);
            }
        }
        candidates.extend(fetch_appdetails_urls(&appid));
        candidates.push(format!(
            "https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/{appid}/header.jpg"
        ));
        candidates.push(format!(
            "https://cdn.cloudflare.steamstatic.com/steam/apps/{appid}/header.jpg"
        ));

        for url in candidates {
            if download_valid_cover(&url, &dest) {
                return Some(dest.to_string_lossy().into_owned());
            }
        }
    }
    None
}

pub fn import_new_steam_games(existing: &[TileItem], covers_dir: &Path) -> SteamScanResult {
    let detected = detect_local_steam_games();
    let existing_paths: HashSet<String> = existing
        .iter()
        .map(|g| g.path.trim().to_ascii_lowercase())
        .collect();
    let existing_names: HashSet<String> = existing
        .iter()
        .map(|g| g.name.trim().to_ascii_lowercase())
        .collect();

    let mut added = Vec::new();
    for (_id, name, path) in &detected {
        if existing_paths.contains(&path.to_ascii_lowercase())
            || existing_names.contains(&name.to_ascii_lowercase())
        {
            continue;
        }
        let icon = fetch_steam_cover(name, path, covers_dir, false).unwrap_or_default();
        added.push(TileItem {
            name: name.clone(),
            path: path.clone(),
            icon,
            hidden: false,
            last_played: None,
            row: 0,
        });
    }

    SteamScanResult {
        detected_count: detected.len(),
        added_items: added,
    }
}
