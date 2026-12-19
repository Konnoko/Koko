use crate::config::IconColorStyle;
use image::{ImageFormat, RgbaImage};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

pub const ICON_PIPELINE_VERSION: &str = "ICON_PIPELINE_V5";
const MAX_WORK_SIDE: u32 = 256;
const EXTRACTION_CONFIDENCE_THRESHOLD: f32 = 0.50;
const FORCED_CONFIDENCE_THRESHOLD: f32 = 0.22;
const TILE_BASE_DARK_RGB: [f32; 3] = [18.0, 21.0, 27.0];

#[derive(Debug, Clone, Default)]
pub struct IconSourceMeta {
    pub resolved_path: String,
    pub app_id: Option<String>,
    pub exe_name: Option<String>,
    pub mtime_secs: u64,
}

impl IconSourceMeta {
    pub fn from_paths(display_path: &str, resolved_path: &str, app_id: Option<String>) -> Self {
        let chosen = if !resolved_path.is_empty() {
            resolved_path
        } else {
            display_path
        };
        let mtime_secs = file_mtime_secs(Path::new(chosen))
            .or_else(|| file_mtime_secs(Path::new(display_path)))
            .unwrap_or(0);
        let exe_name = Path::new(chosen)
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.to_ascii_lowercase())
            .filter(|s| !s.is_empty());

        Self {
            resolved_path: chosen.to_string(),
            app_id: app_id.map(|s| s.to_ascii_lowercase()).filter(|s| !s.is_empty()),
            exe_name,
            mtime_secs,
        }
    }
}

pub fn file_mtime_secs(path: &Path) -> Option<u64> {
    fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
}

/// Cache key intentionally excludes launcher corner radius so the dynamic
/// corner-curvature slider works instantaneously without re-extracting glyphs.
pub fn build_cache_key(
    meta: &IconSourceMeta,
    item_icon: &str,
    item_path: &str,
    theme_dark: bool,
    color_style: &IconColorStyle,
    auto_stylize: bool,
    matte_card_mode: bool,
) -> String {
    format!(
        "{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
        ICON_PIPELINE_VERSION,
        item_icon,
        item_path,
        meta.resolved_path,
        meta.app_id.as_deref().unwrap_or(""),
        meta.mtime_secs,
        if theme_dark { "dark" } else { "light" },
        match color_style {
            IconColorStyle::Color => "color",
            IconColorStyle::Monochrome => "mono",
        },
        if auto_stylize { "auto1" } else { "auto0" },
        if matte_card_mode { "matte" } else { "match" },
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IconOverrideMode {
    Auto,
    Passthrough,
    ForceExtractGlyph,
}

impl Default for IconOverrideMode {
    fn default() -> Self {
        Self::Auto
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct IconOverrideRule {
    pub mode: IconOverrideMode,
    pub custom_tint: Option<[u8; 3]>,
    pub scale: Option<f32>,
}

/// Optional, user-extensible override map loaded from `Documents\Koko\icon_overrides.json`.
/// Never required and never a closed hardcoded dictionary.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct IconOverrides {
    pub rules: HashMap<String, IconOverrideRule>,
}

impl IconOverrides {
    pub fn load(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str::<Self>(&raw).unwrap_or_default()
    }

    pub fn lookup(&self, meta: &IconSourceMeta) -> Option<&IconOverrideRule> {
        if self.rules.is_empty() {
            return None;
        }
        if let Some(app_id) = &meta.app_id {
            if let Some(rule) = self.rules.get(app_id) {
                return Some(rule);
            }
            let prefixed = format!("app_id:{app_id}");
            if let Some(rule) = self.rules.get(&prefixed) {
                return Some(rule);
            }
        }
        if let Some(exe) = &meta.exe_name {
            if let Some(rule) = self.rules.get(exe) {
                return Some(rule);
            }
            let prefixed = format!("exe:{exe}");
            if let Some(rule) = self.rules.get(&prefixed) {
                return Some(rule);
            }
        }
        let lower_path = meta.resolved_path.to_ascii_lowercase();
        for (key, rule) in &self.rules {
            let k = key.to_ascii_lowercase();
            if k == lower_path {
                return Some(rule);
            }
            if let Some(rest) = k.strip_prefix("exe:") {
                if !rest.is_empty() && meta.exe_name.as_deref() == Some(rest) {
                    return Some(rule);
                }
            }
            if let Some(rest) = k.strip_prefix("app_id:") {
                if !rest.is_empty() && meta.app_id.as_deref() == Some(rest) {
                    return Some(rule);
                }
            }
        }
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconStrategy {
    Disabled,
    CleanAlphaWhiteGlyph,
    InnerSymbolFromBody,
    ExtractedGlyphFromContainer,
    PassthroughFallback,
    OverridePassthrough,
}

#[derive(Debug, Clone)]
pub struct ProcessedIcon {
    pub width: u32,
    pub height: u32,
    /// Unrounded RGBA image:
    /// - When `auto_stylize == true` and extraction/stylization succeeded: crisp aesthetic white
    ///   glyph with preserved internal cutouts/seams on a transparent background (no baked corners).
    /// - When `auto_stylize == false` or safe passthrough: original icon pixels.
    pub rgba: Vec<u8>,
    pub dominant_rgb: [u8; 3],
    pub tile_bg_rgb: [u8; 3],
    pub is_passthrough: bool,
    pub has_clean_glyph: bool,
    pub is_full_bleed: bool,
    pub scale_hint: f32,
    #[allow(dead_code)]
    pub confidence: f32,
    #[allow(dead_code)]
    pub strategy: IconStrategy,
}

/// Pure-Rust multi-frame `.ico` decoder that chooses the highest-resolution
/// 32-bit frame (preferring clean Vista+ PNG frames over legacy masked frames
/// and avoiding shortcut-badged small frames whenever alternatives exist).
pub fn decode_best_ico_frame(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if bytes.len() < 6 {
        return None;
    }
    let reserved = u16::from_le_bytes([bytes[0], bytes[1]]);
    let ico_type = u16::from_le_bytes([bytes[2], bytes[3]]);
    let count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
    if reserved != 0 || ico_type != 1 || count == 0 || count > 256 {
        return None;
    }
    let dir_end = 6usize.checked_add(count.checked_mul(16)?)?;
    if bytes.len() < dir_end {
        return None;
    }

    let mut candidates: Vec<(i64, u32, u32, Vec<u8>)> = Vec::new();
    for i in 0..count {
        let off = 6 + i * 16;
        let width_raw = bytes[off] as u32;
        let height_raw = bytes[off + 1] as u32;
        let bpp = u16::from_le_bytes([bytes[off + 6], bytes[off + 7]]);
        let data_size = u32::from_le_bytes(bytes[off + 8..off + 12].try_into().ok()?) as usize;
        let data_offset = u32::from_le_bytes(bytes[off + 12..off + 16].try_into().ok()?) as usize;
        if data_size == 0 {
            continue;
        }
        let end = match data_offset.checked_add(data_size) {
            Some(e) if e <= bytes.len() => e,
            _ => continue,
        };
        let slice = &bytes[data_offset..end];

        let decoded = if slice.len() >= 8 && &slice[..8] == b"\x89PNG\r\n\x1a\n" {
            image::load_from_memory_with_format(slice, ImageFormat::Png)
                .ok()
                .map(|img| {
                    let rgba = img.to_rgba8();
                    (rgba.width(), rgba.height(), rgba.into_raw(), true)
                })
        } else {
            decode_ico_dib_frame(slice).map(|(w, h, px)| (w, h, px, false))
        };

        let Some((w, h, rgba, is_png)) = decoded else {
            continue;
        };
        if w == 0 || h == 0 || rgba.len() != (w * h * 4) as usize {
            continue;
        }

        let declared_w = if width_raw == 0 { 256 } else { width_raw };
        let declared_h = if height_raw == 0 { 256 } else { height_raw };
        let area = (w.max(declared_w) as i64) * (h.max(declared_h) as i64);
        let mut score = area * 4;
        if is_png {
            score += 50_000;
        }
        if bpp >= 32 {
            score += 20_000;
        } else if bpp >= 24 {
            score += 5_000;
        }
        if looks_like_badged_frame(&rgba, w, h) {
            score -= 15_000;
        }
        candidates.push((score, w, h, rgba));
    }

    candidates.sort_by_key(|c| std::cmp::Reverse(c.0));
    candidates.into_iter().next().map(|(_, w, h, px)| (w, h, px))
}

fn decode_ico_dib_frame(slice: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if slice.len() < 40 {
        return None;
    }
    let header_size = u32::from_le_bytes(slice[0..4].try_into().ok()?) as usize;
    if header_size < 40 || header_size > slice.len() {
        return None;
    }
    let width_i = i32::from_le_bytes(slice[4..8].try_into().ok()?);
    let height_i = i32::from_le_bytes(slice[8..12].try_into().ok()?);
    let bpp = u16::from_le_bytes([slice[14], slice[15]]);
    let compression = u32::from_le_bytes(slice[16..20].try_into().ok()?);
    if compression != 0 || width_i <= 0 || height_i == 0 {
        return None;
    }
    let w = width_i as u32;
    let h = (height_i.unsigned_abs() / 2).max(1);
    if w > 512 || h > 512 {
        return None;
    }
    let top_down = height_i < 0;
    let pixel_data = &slice[header_size..];

    match bpp {
        32 => {
            let row_bytes = (w as usize).checked_mul(4)?;
            let xor_bytes = row_bytes.checked_mul(h as usize)?;
            if pixel_data.len() < xor_bytes {
                return None;
            }
            let mut out = vec![0u8; xor_bytes];
            let mut any_nonzero_alpha = false;
            for y in 0..h as usize {
                let src_y = if top_down { y } else { (h as usize - 1) - y };
                let src_row = &pixel_data[src_y * row_bytes..(src_y + 1) * row_bytes];
                let dst_row = &mut out[y * row_bytes..(y + 1) * row_bytes];
                for x in 0..w as usize {
                    let b = src_row[x * 4];
                    let g = src_row[x * 4 + 1];
                    let r = src_row[x * 4 + 2];
                    let a = src_row[x * 4 + 3];
                    if a != 0 {
                        any_nonzero_alpha = true;
                    }
                    dst_row[x * 4] = r;
                    dst_row[x * 4 + 1] = g;
                    dst_row[x * 4 + 2] = b;
                    dst_row[x * 4 + 3] = a;
                }
            }
            if !any_nonzero_alpha {
                apply_and_mask(&mut out, w as usize, h as usize, &pixel_data[xor_bytes..], top_down);
            }
            Some((w, h, out))
        }
        24 => {
            let row_stride = ((w as usize * 3 + 3) / 4) * 4;
            let xor_bytes = row_stride.checked_mul(h as usize)?;
            if pixel_data.len() < xor_bytes {
                return None;
            }
            let mut out = vec![0u8; w as usize * h as usize * 4];
            for y in 0..h as usize {
                let src_y = if top_down { y } else { (h as usize - 1) - y };
                let src_row = &pixel_data[src_y * row_stride..src_y * row_stride + w as usize * 3];
                for x in 0..w as usize {
                    let idx = (y * w as usize + x) * 4;
                    out[idx] = src_row[x * 3 + 2];
                    out[idx + 1] = src_row[x * 3 + 1];
                    out[idx + 2] = src_row[x * 3];
                    out[idx + 3] = 255;
                }
            }
            apply_and_mask(&mut out, w as usize, h as usize, &pixel_data[xor_bytes..], top_down);
            Some((w, h, out))
        }
        _ => None,
    }
}

fn apply_and_mask(rgba: &mut [u8], w: usize, h: usize, mask_data: &[u8], top_down: bool) {
    let mask_stride = ((w + 31) / 32) * 4;
    if mask_data.len() < mask_stride * h {
        return;
    }
    for y in 0..h {
        let src_y = if top_down { y } else { (h - 1) - y };
        let row = &mask_data[src_y * mask_stride..(src_y + 1) * mask_stride];
        for x in 0..w {
            let bit_transparent = (row[x / 8] >> (7 - (x % 8))) & 1 == 1;
            if bit_transparent {
                rgba[(y * w + x) * 4 + 3] = 0;
            } else if rgba[(y * w + x) * 4 + 3] == 0 {
                rgba[(y * w + x) * 4 + 3] = 255;
            }
        }
    }
}

fn looks_like_badged_frame(rgba: &[u8], w: u32, h: u32) -> bool {
    if w < 24 || h < 24 || rgba.len() != (w * h * 4) as usize {
        return false;
    }
    let bx0 = 0;
    let bx1 = (w * 32 / 100).max(6);
    let by0 = (h * 68 / 100).min(h - 6);
    let by1 = h;
    let mut white_opaque = 0u32;
    let mut total = 0u32;
    for y in by0..by1 {
        for x in bx0..bx1 {
            let idx = ((y * w + x) * 4) as usize;
            let a = rgba[idx + 3];
            if a >= 220 {
                total += 1;
                if rgba[idx] >= 225 && rgba[idx + 1] >= 225 && rgba[idx + 2] >= 225 {
                    white_opaque += 1;
                }
            }
        }
    }
    let mut other_corners_transparent = 0u32;
    for (cx, cy) in [(w - 2, 1), (1, 1), (w - 2, h - 2)] {
        if rgba[((cy * w + cx) * 4 + 3) as usize] < 40 {
            other_corners_transparent += 1;
        }
    }
    other_corners_transparent >= 2
        && total >= ((bx1 - bx0) * (by1 - by0) * 55 / 100)
        && white_opaque * 100 / total.max(1) >= 40
}

fn detect_full_bleed(pixels: &[u8], w: u32, h: u32) -> bool {
    if w < 16 || h < 16 || pixels.len() != (w * h * 4) as usize {
        return false;
    }
    let mut total = 0u32;
    let mut opaque = 0u32;
    let x_hi = w - 2;
    let y_hi = h - 2;
    let step_x = (w / 16).max(1) as usize;
    let step_y = (h / 16).max(1) as usize;
    for x in (1..w.saturating_sub(1)).step_by(step_x) {
        for y in [1, y_hi] {
            total += 1;
            if pixels[((y * w + x) * 4 + 3) as usize] >= 180 {
                opaque += 1;
            }
        }
    }
    for y in (1..h.saturating_sub(1)).step_by(step_y) {
        for x in [1, x_hi] {
            total += 1;
            if pixels[((y * w + x) * 4 + 3) as usize] >= 180 {
                opaque += 1;
            }
        }
    }
    total > 0 && (opaque * 100 / total) >= 70
}

pub fn process_icon(
    src_w: u32,
    src_h: u32,
    src_rgba: Vec<u8>,
    meta: &IconSourceMeta,
    auto_stylize: bool,
    color_style: &IconColorStyle,
    overrides: &IconOverrides,
) -> ProcessedIcon {
    if src_w == 0 || src_h == 0 || src_rgba.len() != (src_w as usize) * (src_h as usize) * 4 {
        return ProcessedIcon {
            width: 1,
            height: 1,
            rgba: vec![0, 0, 0, 0],
            dominant_rgb: [72, 82, 98],
            tile_bg_rgb: [28, 32, 40],
            is_passthrough: true,
            has_clean_glyph: false,
            is_full_bleed: false,
            scale_hint: 0.84,
            confidence: 0.0,
            strategy: IconStrategy::PassthroughFallback,
        };
    }

    let (w, h, mut pixels) = normalize_icon_size(src_w, src_h, src_rgba);
    let is_full_bleed = detect_full_bleed(&pixels, w, h);
    let rule = overrides.lookup(meta);

    let dominant_rgb = rule
        .and_then(|r| r.custom_tint)
        .unwrap_or_else(|| extract_dominant_saturated_rgb(&pixels, w, h));
    let tile_bg_rgb = blend_onto_dark_tile(dominant_rgb);

    // Toggle OFF: preserve original icon pixels untouched (only apply monochrome if selected).
    if !auto_stylize {
        apply_color_style(&mut pixels, color_style);
        return ProcessedIcon {
            width: w,
            height: h,
            rgba: pixels,
            dominant_rgb,
            tile_bg_rgb,
            is_passthrough: true,
            has_clean_glyph: false,
            is_full_bleed,
            scale_hint: if is_full_bleed { 1.0 } else { 0.84 },
            confidence: 1.0,
            strategy: IconStrategy::Disabled,
        };
    }

    if let Some(r) = rule {
        if r.mode == IconOverrideMode::Passthrough {
            apply_color_style(&mut pixels, color_style);
            return ProcessedIcon {
                width: w,
                height: h,
                rgba: pixels,
                dominant_rgb,
                tile_bg_rgb,
                is_passthrough: true,
                has_clean_glyph: false,
                is_full_bleed,
                scale_hint: r.scale.unwrap_or(0.84).clamp(0.46, 1.0),
                confidence: 1.0,
                strategy: IconStrategy::OverridePassthrough,
            };
        }
    }

    let min_confidence = match rule.map(|r| r.mode) {
        Some(IconOverrideMode::ForceExtractGlyph) => FORCED_CONFIDENCE_THRESHOLD,
        _ => EXTRACTION_CONFIDENCE_THRESHOLD,
    };

    let Some(bbox) = alpha_bounding_box(&pixels, w, h, 14) else {
        apply_color_style(&mut pixels, color_style);
        return ProcessedIcon {
            width: w,
            height: h,
            rgba: pixels,
            dominant_rgb,
            tile_bg_rgb,
            is_passthrough: true,
            has_clean_glyph: false,
            is_full_bleed,
            scale_hint: 0.84,
            confidence: 0.0,
            strategy: IconStrategy::PassthroughFallback,
        };
    };

    let geom = analyze_container_geometry(&pixels, w, h, bbox);
    let default_glyph_scale = 0.62_f32;

    // Step 1: Opaque square frame or round disc -> extract centered symbol using global contrast
    // (ZERO flood-fill), replace background with the app's dominant color, and fill symbol white.
    if geom.is_opaque_frame || geom.is_round_disc {
        if let Some(extracted) =
            extract_centered_glyph_from_container(&pixels, w, h, bbox, geom.is_round_disc)
        {
            if extracted.confidence >= min_confidence {
                let white_glyph = paint_alpha_mask_white(&extracted.rgba, extracted.width, extracted.height, extracted.bg_rgb);
                let final_dom = rule
                    .and_then(|r| r.custom_tint)
                    .unwrap_or_else(|| pick_rich_tile_tint(extracted.bg_rgb, dominant_rgb));
                let final_tile = blend_onto_dark_tile(final_dom);
                return ProcessedIcon {
                    width: extracted.width,
                    height: extracted.height,
                    rgba: white_glyph,
                    dominant_rgb: final_dom,
                    tile_bg_rgb: final_tile,
                    is_passthrough: false,
                    has_clean_glyph: true,
                    is_full_bleed: false,
                    scale_hint: rule.and_then(|r| r.scale).unwrap_or(default_glyph_scale).clamp(0.42, 0.86),
                    confidence: extracted.confidence,
                    strategy: IconStrategy::ExtractedGlyphFromContainer,
                };
            }
        }
        // Ambiguous solid frame/disc (e.g. photo/complex artwork) -> safe passthrough without destruction.
        apply_color_style(&mut pixels, color_style);
        return ProcessedIcon {
            width: w,
            height: h,
            rgba: pixels,
            dominant_rgb,
            tile_bg_rgb,
            is_passthrough: true,
            has_clean_glyph: false,
            is_full_bleed: geom.is_opaque_frame,
            scale_hint: rule.and_then(|r| r.scale).unwrap_or(if geom.is_opaque_frame {
                1.0
            } else {
                0.82
            }).clamp(0.46, 1.0),
            confidence: 0.0,
            strategy: IconStrategy::PassthroughFallback,
        };
    }

    // Step 2: Shaped silhouette (e.g. speech bubble, rounded shield, controller, hexagon) that holds
    // a solid colored body with a contrasting centered symbol inside (WhatsApp, Telegram, YouTube, Twitch...).
    if let Some(inner) = extract_inner_symbol_from_shaped_body(&pixels, w, h, bbox) {
        if inner.confidence >= min_confidence {
            let white_glyph = paint_alpha_mask_white(&inner.rgba, inner.width, inner.height, inner.bg_rgb);
            let final_dom = rule
                .and_then(|r| r.custom_tint)
                .unwrap_or_else(|| pick_rich_tile_tint(inner.bg_rgb, dominant_rgb));
            let final_tile = blend_onto_dark_tile(final_dom);
            return ProcessedIcon {
                width: inner.width,
                height: inner.height,
                rgba: white_glyph,
                dominant_rgb: final_dom,
                tile_bg_rgb: final_tile,
                is_passthrough: false,
                has_clean_glyph: true,
                is_full_bleed: false,
                scale_hint: rule.and_then(|r| r.scale).unwrap_or(default_glyph_scale).clamp(0.42, 0.86),
                confidence: inner.confidence,
                strategy: IconStrategy::InnerSymbolFromBody,
            };
        }
    }

    // Step 3: Clean alpha glyph (Chrome, VS Code, Explorer folder, Steam, Terminal, OBS, Discord...)
    // Render as an aesthetic crisp white glyph preserving internal seams and negative-space cutouts!
    let (cw, ch, cropped) = crop_and_center_square(&pixels, w, h, bbox, 0.05);
    let stylized_white = stylize_clean_alpha_to_white_glyph(&cropped, cw, ch);
    ProcessedIcon {
        width: cw,
        height: ch,
        rgba: stylized_white,
        dominant_rgb,
        tile_bg_rgb,
        is_passthrough: false,
        has_clean_glyph: true,
        is_full_bleed: false,
        scale_hint: rule.and_then(|r| r.scale).unwrap_or(default_glyph_scale).clamp(0.42, 0.86),
        confidence: 0.90,
        strategy: IconStrategy::CleanAlphaWhiteGlyph,
    }
}

/// Converts an extracted alpha silhouette into a crisp, aesthetic soft-white glyph
/// while preserving smooth anti-aliasing (no harsh aliasing or colored halos).
fn paint_alpha_mask_white(rgba: &[u8], w: u32, h: u32, _bg_rgb: [f32; 3]) -> Vec<u8> {
    let mut out = vec![0u8; (w as usize) * (h as usize) * 4];
    for i in 0..((w as usize) * (h as usize)) {
        let a = rgba[i * 4 + 3];
        if a == 0 {
            continue;
        }
        // Soft pure white (#FAFAFD) looks cleaner and less harsh than clinical #FFFFFF against dark matte tiles.
        out[i * 4] = 248;
        out[i * 4 + 1] = 250;
        out[i * 4 + 2] = 253;
        out[i * 4 + 3] = a;
    }
    out
}

/// Structure-aware white glyph stylizer for clean-alpha icons (no hardcoded app list).
/// Keeps sparse/outline silhouettes crisp and solid white, while dense multi-color or
/// multi-facet icons preserve internal perceptual color seams and contrasting cutouts
/// as negative space so the app-tinted matte tile shows cleanly through.
fn stylize_clean_alpha_to_white_glyph(rgba: &[u8], w: u32, h: u32) -> Vec<u8> {
    let uw = w as usize;
    let uh = h as usize;
    let n = uw * uh;
    if uw < 8 || uh < 8 || rgba.len() != n * 4 {
        return paint_alpha_mask_white(rgba, w, h, [0.0, 0.0, 0.0]);
    }

    let mut lum = vec![0.0_f32; n];
    let mut alpha = vec![0.0_f32; n];
    let mut opaque_count = 0usize;
    let mut min_x = uw;
    let mut min_y = uh;
    let mut max_x = 0usize;
    let mut max_y = 0usize;

    for y in 0..uh {
        for x in 0..uw {
            let i = y * uw + x;
            let a = rgba[i * 4 + 3] as f32 / 255.0;
            alpha[i] = a;
            lum[i] = (0.299 * rgba[i * 4] as f32
                + 0.587 * rgba[i * 4 + 1] as f32
                + 0.114 * rgba[i * 4 + 2] as f32)
                / 255.0;
            if a >= 0.70 {
                opaque_count += 1;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }

    if opaque_count < 16 || max_x <= min_x || max_y <= min_y {
        return paint_alpha_mask_white(rgba, w, h, [0.0, 0.0, 0.0]);
    }

    let bbox_area = ((max_x - min_x + 1) * (max_y - min_y + 1)).max(1);
    let solidity = opaque_count as f32 / bbox_area as f32;

    // 1) Compute perceptual Sobel gradient magnitude strictly inside the opaque interior
    let mut grad = vec![0.0_f32; n];
    let mut strong_edge_pixels = 0usize;
    let mut interior_pixels = 0usize;
    let mut min_l = 1.0_f32;
    let mut max_l = 0.0_f32;

    for y in 1..(uh - 1) {
        for x in 1..(uw - 1) {
            let i = y * uw + x;
            if alpha[i] < 0.75 {
                continue;
            }
            // Only measure interior gradients (ignore outer silhouette boundary against transparency)
            let n_min_a = alpha[i - 1]
                .min(alpha[i + 1])
                .min(alpha[i - uw])
                .min(alpha[i + uw]);
            if n_min_a < 0.75 {
                continue;
            }
            interior_pixels += 1;
            min_l = min_l.min(lum[i]);
            max_l = max_l.max(lum[i]);

            let d_lr = perceptual_color_dist(
                rgba[(i - 1) * 4] as f32,
                rgba[(i - 1) * 4 + 1] as f32,
                rgba[(i - 1) * 4 + 2] as f32,
                rgba[(i + 1) * 4] as f32,
                rgba[(i + 1) * 4 + 1] as f32,
                rgba[(i + 1) * 4 + 2] as f32,
            );
            let d_ud = perceptual_color_dist(
                rgba[(i - uw) * 4] as f32,
                rgba[(i - uw) * 4 + 1] as f32,
                rgba[(i - uw) * 4 + 2] as f32,
                rgba[(i + uw) * 4] as f32,
                rgba[(i + uw) * 4 + 1] as f32,
                rgba[(i + uw) * 4 + 2] as f32,
            );
            let g = d_lr.hypot(d_ud);
            grad[i] = g;
            if g >= 34.0 {
                strong_edge_pixels += 1;
            }
        }
    }

    let edge_density = strong_edge_pixels as f32 / interior_pixels.max(1) as f32;
    let lum_span = (max_l - min_l).max(0.0);

    // 2) Compute luminance mean of opaque interior for identifying dark recessed cutouts (e.g. eyes, >_)
    let mut lum_sum = 0.0_f32;
    let mut lum_cnt = 0usize;
    for i in 0..n {
        if alpha[i] >= 0.75 {
            lum_sum += lum[i];
            lum_cnt += 1;
        }
    }
    let mean_l = lum_sum / lum_cnt.max(1) as f32;

    // 3) Sparse / outline icons (VS Code, Steam arm, thin line icons): crisp solid white with subtle shading.
    if solidity <= 0.44 && edge_density < 0.08 {
        let mut out = vec![0u8; n * 4];
        for i in 0..n {
            let a = alpha[i];
            if a <= 0.01 {
                continue;
            }
            let shade = if lum_span > 0.25 {
                let norm_l = ((lum[i] - min_l) / lum_span).clamp(0.0, 1.0);
                0.84 + 0.16 * norm_l
            } else {
                1.0
            };
            out[i * 4] = (248.0 * shade).round() as u8;
            out[i * 4 + 1] = (250.0 * shade).round() as u8;
            out[i * 4 + 2] = (253.0 * shade).round() as u8;
            out[i * 4 + 3] = (a * 255.0).round().clamp(0.0, 255.0) as u8;
        }
        return out;
    }

    // 4) Dense silhouettes with internal structure (Chrome, Explorer folder, OBS, Terminal, multi-color badges):
    //    - Carve subtle negative-space grooves along true internal perceptual edges so the matte tile shows through.
    //    - Punch out high-contrast dark inner pockets (eyes, glyphs inside boxes) cleanly.
    //    - Modulate remaining facets softly between 0.80 and 1.0 white for crisp aesthetic depth.
    let mut out = vec![0u8; n * 4];
    let carve_seams = edge_density >= 0.018 && interior_pixels >= 120;
    let punch_dark_cutouts = lum_span >= 0.48 && mean_l >= 0.36;

    // Slightly dilate detected seam line by 1px for crisp legibility when downscaled on the dock.
    let mut seam_strength = vec![0.0_f32; n];
    if carve_seams {
        for y in 1..(uh - 1) {
            for x in 1..(uw - 1) {
                let i = y * uw + x;
                let g = grad[i];
                if g < 26.0 {
                    continue;
                }
                let t = ((g - 26.0) / 52.0).clamp(0.0, 1.0);
                let s = t * t * (3.0 - 2.0 * t);
                seam_strength[i] = seam_strength[i].max(s);
                for off in [i - 1, i + 1, i - uw, i + uw] {
                    seam_strength[off] = seam_strength[off].max(s * 0.55);
                }
            }
        }
    }

    for i in 0..n {
        let mut a = alpha[i];
        if a <= 0.01 {
            continue;
        }

        // Punch dark recessed inner symbols (e.g., eyes, dark >_ inside a bright terminal frame)
        if punch_dark_cutouts && a >= 0.60 && lum[i] < (mean_l - 0.34).min(0.26) {
            let cut_t = ((lum[i] - (mean_l - 0.44).max(0.02)) / 0.16).clamp(0.0, 1.0);
            a *= cut_t * 0.18;
        }

        // Carve crisp negative-space seam lines along internal color boundaries
        if carve_seams && seam_strength[i] > 0.01 {
            a *= (1.0 - seam_strength[i] * 0.88).clamp(0.08, 1.0);
        }

        if a <= 0.01 {
            continue;
        }

        // Gentle white depth modulation (never grey or muddy)
        let shade = if lum_span > 0.18 {
            let norm_l = ((lum[i] - min_l) / lum_span).clamp(0.0, 1.0);
            0.80 + 0.20 * norm_l
        } else {
            1.0
        };
        out[i * 4] = (248.0 * shade).round().clamp(0.0, 255.0) as u8;
        out[i * 4 + 1] = (250.0 * shade).round().clamp(0.0, 255.0) as u8;
        out[i * 4 + 2] = (253.0 * shade).round().clamp(0.0, 255.0) as u8;
        out[i * 4 + 3] = (a * 255.0).round().clamp(0.0, 255.0) as u8;
    }

    out
}

/// Detects shaped colored bodies (e.g. rounded speech bubble, shield, squircle, disc with tail)
/// that contain a clean contrasting inner symbol (without hardcoded app names or flood-fill).
fn extract_inner_symbol_from_shaped_body(
    pixels: &[u8],
    w: u32,
    _h: u32,
    bbox: BBox,
) -> Option<ExtractionResult> {
    let cw = bbox.width() as usize;
    let ch = bbox.height() as usize;
    if cw < 24 || ch < 24 {
        return None;
    }
    let (cx, cy) = bbox.center();
    let rx = (cw as f32 * 0.5).max(1.0);
    let ry = (ch as f32 * 0.5).max(1.0);

    // 1) Quantize opaque pixels into coarse RGB buckets to find the single dominant solid body color.
    let mut buckets: HashMap<(u8, u8, u8), (usize, f32, f32, f32)> = HashMap::new();
    let mut opaque_total = 0usize;
    for ly in 0..ch {
        let y = bbox.min_y + ly as u32;
        for lx in 0..cw {
            let x = bbox.min_x + lx as u32;
            let idx = ((y * w + x) * 4) as usize;
            if pixels[idx + 3] < 200 {
                continue;
            }
            opaque_total += 1;
            let r = pixels[idx];
            let g = pixels[idx + 1];
            let b = pixels[idx + 2];
            let key = (r / 20, g / 20, b / 20);
            let entry = buckets.entry(key).or_insert((0, 0.0, 0.0, 0.0));
            entry.0 += 1;
            entry.1 += r as f32;
            entry.2 += g as f32;
            entry.3 += b as f32;
        }
    }

    if opaque_total < 160 {
        return None;
    }

    let (_, &(best_cnt, sum_r, sum_g, sum_b)) =
        buckets.iter().max_by_key(|(_, v)| v.0)?;
    let bg_r = sum_r / best_cnt as f32;
    let bg_g = sum_g / best_cnt as f32;
    let bg_b = sum_b / best_cnt as f32;

    // Require that the dominant body color covers a substantial share of the silhouette.
    let mut body_pixels = 0usize;
    let mut border_body_pixels = 0usize;
    let mut border_opaque = 0usize;
    let max_c = bg_r.max(bg_g).max(bg_b);
    let min_c = bg_r.min(bg_g).min(bg_b);
    let body_sat = if max_c > 1.0 { (max_c - min_c) / max_c } else { 0.0 };

    // Avoid treating monochrome white/black line icons as "colored body with inner symbol".
    if body_sat < 0.20 && !(max_c < 55.0) {
        return None;
    }

    let total = cw * ch;
    let mut fg_raw_dist = vec![0.0_f32; total];
    let mut fg_src_a = vec![0.0_f32; total];
    let mut fg_dists: Vec<f32> = Vec::new();
    let mut fg_alpha = vec![0.0_f32; total];
    let mut strong_fg = 0usize;
    let mut contrast_sum = 0.0_f32;
    let mut body_dist_sum = 0.0_f32;

    for ly in 0..ch {
        let y = bbox.min_y + ly as u32;
        let ny = (y as f32 - cy) / ry;
        for lx in 0..cw {
            let x = bbox.min_x + lx as u32;
            let nx = (x as f32 - cx) / rx;
            let idx = ((y * w + x) * 4) as usize;
            let a = pixels[idx + 3] as f32 / 255.0;
            if a < 0.72 {
                continue;
            }
            let pr = pixels[idx] as f32;
            let pg = pixels[idx + 1] as f32;
            let pb = pixels[idx + 2] as f32;
            let d = perceptual_color_dist(pr, pg, pb, bg_r, bg_g, bg_b);
            let r_norm = nx.hypot(ny);

            if d <= 34.0 {
                body_pixels += 1;
                body_dist_sum += d;
            }
            if r_norm >= 0.72 {
                border_opaque += 1;
                if d <= 38.0 {
                    border_body_pixels += 1;
                }
            }

            // Exclude thin outer white outlines/shadows hugging the extreme edge of the bubble/shield.
            if r_norm <= 0.88 {
                let pos = ly * cw + lx;
                fg_raw_dist[pos] = d;
                fg_src_a[pos] = a;
                if d >= 74.0 {
                    strong_fg += 1;
                    contrast_sum += d;
                    fg_dists.push(d);
                }
            }
        }
    }

    let body_coverage = body_pixels as f32 / opaque_total as f32;
    let border_homogeneity = border_body_pixels as f32 / border_opaque.max(1) as f32;
    let fg_ratio = strong_fg as f32 / opaque_total as f32;

    if body_coverage < 0.42 || border_homogeneity < 0.58 || !(0.05..=0.48).contains(&fg_ratio) {
        return None;
    }

    // Adaptive linear alpha unmixing preserves true anti-aliased edge coverage on high-contrast
    // symbols (no binary stair-stepping or bloated strokes at 16..=80px).
    let (lin_low, lin_high) = adaptive_alpha_bounds(&mut fg_dists, 16.0, 74.0, false);
    for pos in 0..total {
        let a = fg_src_a[pos];
        if a <= 0.0 {
            continue;
        }
        let cov = ((fg_raw_dist[pos] - lin_low) / (lin_high - lin_low)).clamp(0.0, 1.0);
        fg_alpha[pos] = cov * a;
    }

    let mut visited = vec![false; total];
    let mut comp_id = vec![0u32; total];
    let mut comp_stats: Vec<(usize, f32, f32, bool)> = Vec::new();
    let mut queue = Vec::with_capacity(512);
    let mut next_id = 1u32;

    for ly in 0..ch {
        for lx in 0..cw {
            let start = ly * cw + lx;
            if visited[start] || fg_alpha[start] < 0.35 {
                continue;
            }
            let cid = next_id;
            next_id += 1;
            queue.clear();
            queue.push(start);
            visited[start] = true;
            let mut area = 0usize;
            let mut sx = 0.0_f32;
            let mut sy = 0.0_f32;
            let mut touches_edge = false;

            while let Some(cur) = queue.pop() {
                comp_id[cur] = cid;
                let cyl = cur / cw;
                let cxl = cur % cw;
                let nx = ((bbox.min_x + cxl as u32) as f32 - cx) / rx;
                let ny = ((bbox.min_y + cyl as u32) as f32 - cy) / ry;
                area += 1;
                sx += nx;
                sy += ny;
                if nx.hypot(ny) >= 0.85 {
                    touches_edge = true;
                }
                for (dx, dy) in [(-1i32, 0), (1, 0), (0, -1), (0, 1)] {
                    let nx_i = cxl as i32 + dx;
                    let ny_i = cyl as i32 + dy;
                    if nx_i < 0 || ny_i < 0 || nx_i >= cw as i32 || ny_i >= ch as i32 {
                        continue;
                    }
                    let np = (ny_i as usize) * cw + (nx_i as usize);
                    if !visited[np] && fg_alpha[np] >= 0.35 {
                        visited[np] = true;
                        queue.push(np);
                    }
                }
            }
            comp_stats.push((area, sx, sy, touches_edge));
        }
    }

    let min_part = (opaque_total as f32 * 0.004).max(6.0) as usize;
    let mut keep_comp = vec![false; comp_stats.len() + 1];
    let mut kept_area = 0usize;
    let mut kept_sx = 0.0_f32;
    let mut kept_sy = 0.0_f32;

    for (i, &(area, sx, sy, touches_edge)) in comp_stats.iter().enumerate() {
        if area < min_part {
            continue;
        }
        let dist_c = (sx / area as f32).hypot(sy / area as f32);
        if touches_edge && dist_c > 0.48 {
            continue;
        }
        if dist_c <= 0.56 {
            keep_comp[i + 1] = true;
            kept_area += area;
            kept_sx += sx;
            kept_sy += sy;
        }
    }

    if kept_area < (opaque_total as f32 * 0.04) as usize {
        return None;
    }

    let mut out_rgba = vec![0u8; total * 4];
    let mut kept_min_ny = f32::INFINITY;
    let mut kept_max_ny = f32::NEG_INFINITY;
    let mut kept_min_nx = f32::INFINITY;
    let mut kept_max_nx = f32::NEG_INFINITY;
    for ly in 0..ch {
        let y = bbox.min_y + ly as u32;
        let ny = (y as f32 - cy) / ry;
        for lx in 0..cw {
            let x = bbox.min_x + lx as u32;
            let nx = (x as f32 - cx) / rx;
            let pos = ly * cw + lx;
            let a = fg_alpha[pos];
            if a <= 0.02 {
                continue;
            }
            let cid = comp_id[pos] as usize;
            let belongs = if cid > 0 {
                keep_comp.get(cid).copied().unwrap_or(false)
            } else {
                has_kept_neighbor(&comp_id, &keep_comp, cw, ch, lx, ly)
            };
            if !belongs {
                continue;
            }
            if a >= 0.35 {
                kept_min_nx = kept_min_nx.min(nx);
                kept_max_nx = kept_max_nx.max(nx);
                kept_min_ny = kept_min_ny.min(ny);
                kept_max_ny = kept_max_ny.max(ny);
            }
            let dst = pos * 4;
            out_rgba[dst] = 248;
            out_rgba[dst + 1] = 250;
            out_rgba[dst + 2] = 253;
            out_rgba[dst + 3] = (a.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }

    // Reject accent strips/clasps pinned purely to one side or bottom of an object (e.g. folder clasp).
    let center_offset = (kept_sx / kept_area as f32).hypot(kept_sy / kept_area as f32);
    if center_offset > 0.30
        || kept_min_ny > 0.06
        || kept_max_ny < -0.06
        || kept_min_nx > 0.16
        || kept_max_nx < -0.16
    {
        return None;
    }

    let center_score = (1.0 - (center_offset - 0.08).max(0.0) * 2.2).clamp(0.0, 1.0);
    let mean_contrast = contrast_sum / strong_fg.max(1) as f32;
    let contrast_score = ((mean_contrast - 50.0) / 110.0).clamp(0.0, 1.0);
    let body_uniformity = (1.0 - (body_dist_sum / body_pixels.max(1) as f32) / 36.0).clamp(0.0, 1.0);
    let confidence = (body_coverage * 0.25
        + border_homogeneity * 0.25
        + center_score * 0.20
        + contrast_score * 0.20
        + body_uniformity * 0.10)
        .clamp(0.0, 1.0);

    let g_bbox = alpha_bounding_box(&out_rgba, cw as u32, ch as u32, 24)?;
    let (gw, gh, cropped) = crop_and_center_square(&out_rgba, cw as u32, ch as u32, g_bbox, 0.06);
    Some(ExtractionResult {
        width: gw,
        height: gh,
        rgba: cropped,
        confidence,
        bg_rgb: [bg_r, bg_g, bg_b],
    })
}

fn normalize_icon_size(w: u32, h: u32, rgba: Vec<u8>) -> (u32, u32, Vec<u8>) {
    if w <= MAX_WORK_SIDE && h <= MAX_WORK_SIDE {
        return (w, h, rgba);
    }
    if let Some(img) = RgbaImage::from_raw(w, h, rgba.clone()) {
        let scale = (MAX_WORK_SIDE as f32 / w.max(h) as f32).min(1.0);
        let nw = (w as f32 * scale).round().max(1.0) as u32;
        let nh = (h as f32 * scale).round().max(1.0) as u32;
        let resized = image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Lanczos3);
        return (resized.width(), resized.height(), resized.into_raw());
    }
    (w, h, rgba)
}

fn apply_color_style(pixels: &mut [u8], style: &IconColorStyle) {
    if *style == IconColorStyle::Monochrome {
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

fn pick_rich_tile_tint(extracted_bg: [f32; 3], fallback_dom: [u8; 3]) -> [u8; 3] {
    let r = extracted_bg[0];
    let g = extracted_bg[1];
    let b = extracted_bg[2];
    let max_c = r.max(g).max(b);
    let min_c = r.min(g).min(b);
    let sat = if max_c > 1.0 { (max_c - min_c) / max_c } else { 0.0 };
    // If container ring is plain white/gray/black, use the icon's own saturated dominant color instead.
    if sat < 0.16 && (max_c > 215.0 || max_c < 38.0) {
        fallback_dom
    } else {
        [
            r.round().clamp(0.0, 255.0) as u8,
            g.round().clamp(0.0, 255.0) as u8,
            b.round().clamp(0.0, 255.0) as u8,
        ]
    }
}

#[derive(Clone, Copy)]
struct BBox {
    min_x: u32,
    min_y: u32,
    max_x: u32,
    max_y: u32,
}

impl BBox {
    fn width(self) -> u32 {
        self.max_x - self.min_x + 1
    }
    fn height(self) -> u32 {
        self.max_y - self.min_y + 1
    }
    fn center(self) -> (f32, f32) {
        (
            self.min_x as f32 + (self.width() as f32 - 1.0) * 0.5,
            self.min_y as f32 + (self.height() as f32 - 1.0) * 0.5,
        )
    }
}

fn alpha_bounding_box(pixels: &[u8], w: u32, h: u32, threshold: u8) -> Option<BBox> {
    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    let mut found = false;
    for y in 0..h {
        for x in 0..w {
            if pixels[((y * w + x) * 4 + 3) as usize] >= threshold {
                found = true;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    if !found || max_x < min_x + 4 || max_y < min_y + 4 {
        return None;
    }
    Some(BBox {
        min_x,
        min_y,
        max_x,
        max_y,
    })
}

struct ContainerGeometry {
    is_opaque_frame: bool,
    is_round_disc: bool,
}

fn analyze_container_geometry(pixels: &[u8], w: u32, _h: u32, bbox: BBox) -> ContainerGeometry {
    let bw = bbox.width() as f32;
    let bh = bbox.height() as f32;
    let aspect = (bw / bh).max(bh / bw);
    if aspect > 1.24 {
        return ContainerGeometry {
            is_opaque_frame: false,
            is_round_disc: false,
        };
    }

    let (cx, cy) = bbox.center();
    let rx = (bw * 0.5).max(1.0);
    let ry = (bh * 0.5).max(1.0);

    let mut ring_total = 0u32;
    let mut ring_opaque = 0u32;
    let mut corner_total = [0u32; 4];
    let mut corner_opaque = [0u32; 4];
    let mut edge_total = [0u32; 4];
    let mut edge_opaque = [0u32; 4];
    let mut inner_total = 0u32;
    let mut inner_opaque = 0u32;

    for y in bbox.min_y..=bbox.max_y {
        for x in bbox.min_x..=bbox.max_x {
            let nx = (x as f32 - cx) / rx;
            let ny = (y as f32 - cy) / ry;
            let r = nx.hypot(ny);
            let a = pixels[((y * w + x) * 4 + 3) as usize];
            let op = a >= 180;

            if (0.76..=0.95).contains(&r) {
                ring_total += 1;
                if op {
                    ring_opaque += 1;
                }
            }
            if r <= 0.65 {
                inner_total += 1;
                if op {
                    inner_opaque += 1;
                }
            }
            if nx.abs() >= 0.80 && ny.abs() >= 0.80 && r >= 1.13 {
                let q = (if ny >= 0.0 { 2 } else { 0 }) + (if nx >= 0.0 { 1 } else { 0 });
                corner_total[q] += 1;
                if op {
                    corner_opaque[q] += 1;
                }
            }
            // Check each outer edge strip individually so notched folders (missing top-right strip)
            // are never misclassified as solid rectangular app tiles.
            if ny <= -0.84 && nx.abs() <= 0.85 {
                edge_total[0] += 1;
                if op {
                    edge_opaque[0] += 1;
                }
            }
            if ny >= 0.84 && nx.abs() <= 0.85 {
                edge_total[1] += 1;
                if op {
                    edge_opaque[1] += 1;
                }
            }
            if nx <= -0.84 && ny.abs() <= 0.85 {
                edge_total[2] += 1;
                if op {
                    edge_opaque[2] += 1;
                }
            }
            if nx >= 0.84 && ny.abs() <= 0.85 {
                edge_total[3] += 1;
                if op {
                    edge_opaque[3] += 1;
                }
            }
        }
    }

    let ring_ratio = ring_opaque as f32 / ring_total.max(1) as f32;
    let inner_ratio = inner_opaque as f32 / inner_total.max(1) as f32;
    let mut min_corner = 1.0_f32;
    let mut max_corner = 0.0_f32;
    let mut avg_corner = 0.0_f32;
    for q in 0..4 {
        let cr = corner_opaque[q] as f32 / corner_total[q].max(1) as f32;
        min_corner = min_corner.min(cr);
        max_corner = max_corner.max(cr);
        avg_corner += cr * 0.25;
    }
    let mut min_edge = 1.0_f32;
    for e in 0..4 {
        let er = edge_opaque[e] as f32 / edge_total[e].max(1) as f32;
        min_edge = min_edge.min(er);
    }

    let is_opaque_frame = min_corner >= 0.65
        && (max_corner - min_corner) <= 0.25
        && avg_corner >= 0.72
        && min_edge >= 0.80
        && ring_ratio >= 0.86
        && inner_ratio >= 0.88;
    let is_round_disc = avg_corner <= 0.28
        && max_corner <= 0.45
        && ring_ratio >= 0.82
        && inner_ratio >= 0.86;

    ContainerGeometry {
        is_opaque_frame,
        is_round_disc,
    }
}

#[derive(Clone, Copy)]
struct QuadSurface {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
}

impl QuadSurface {
    #[inline]
    fn eval(self, nx: f32, ny: f32) -> f32 {
        let nyf = ny as f64;
        (self.a + self.b * nx as f64 + self.c * nyf + self.d * nyf * nyf) as f32
    }
}

struct RgbBackgroundModel {
    r: QuadSurface,
    g: QuadSurface,
    b: QuadSurface,
    is_gradient: bool,
}

impl RgbBackgroundModel {
    #[inline]
    fn eval(&self, nx: f32, ny: f32) -> [f32; 3] {
        [
            self.r.eval(nx, ny).clamp(0.0, 255.0),
            self.g.eval(nx, ny).clamp(0.0, 255.0),
            self.b.eval(nx, ny).clamp(0.0, 255.0),
        ]
    }
}

fn solve_4x4(mut m: [[f64; 4]; 4], mut rhs: [f64; 4]) -> Option<[f64; 4]> {
    for col in 0..4 {
        let mut pivot_row = col;
        let mut max_abs = m[col][col].abs();
        for row in (col + 1)..4 {
            let v = m[row][col].abs();
            if v > max_abs {
                max_abs = v;
                pivot_row = row;
            }
        }
        if max_abs < 1e-9 || !max_abs.is_finite() {
            return None;
        }
        if pivot_row != col {
            m.swap(col, pivot_row);
            rhs.swap(col, pivot_row);
        }
        let piv = m[col][col];
        for row in (col + 1)..4 {
            let factor = m[row][col] / piv;
            for k in col..4 {
                m[row][k] -= factor * m[col][k];
            }
            rhs[row] -= factor * rhs[col];
        }
    }
    let mut x = [0.0_f64; 4];
    for row in (0..4).rev() {
        let mut sum = rhs[row];
        for k in (row + 1)..4 {
            sum -= m[row][k] * x[k];
        }
        let val = sum / m[row][row];
        if !val.is_finite() {
            return None;
        }
        x[row] = val;
    }
    Some(x)
}

fn hue_bin_24(r: u8, g: u8, b: u8) -> Option<usize> {
    let rf = r as f32 / 255.0;
    let gf = g as f32 / 255.0;
    let bf = b as f32 / 255.0;
    let max_c = rf.max(gf).max(bf);
    let min_c = rf.min(gf).min(bf);
    let delta = max_c - min_c;
    let sat = if max_c > 0.001 { delta / max_c } else { 0.0 };
    if sat < 0.14 || delta < 0.04 {
        return None;
    }
    let hue = if (max_c - rf).abs() < 1e-5 {
        ((gf - bf) / delta).rem_euclid(6.0)
    } else if (max_c - gf).abs() < 1e-5 {
        (bf - rf) / delta + 2.0
    } else {
        (rf - gf) / delta + 4.0
    };
    Some((((hue / 6.0) * 24.0).floor() as usize).min(23))
}

fn circ_bin_dist(a: usize, b: usize) -> usize {
    let d = a.abs_diff(b);
    d.min(24 - d)
}

fn fit_channel_surface_weighted(
    samples: &[(f32, f32, u8, u8, u8)],
    weights: &[f64],
    channel: usize,
) -> Option<QuadSurface> {
    let mut a = [[0.0_f64; 4]; 4];
    let mut rhs = [0.0_f64; 4];
    let mut wsum = 0.0_f64;
    for (i, &(nx, ny, r, g, b)) in samples.iter().enumerate() {
        let w = weights[i];
        if w <= 1e-4 {
            continue;
        }
        let y = match channel {
            0 => r as f64,
            1 => g as f64,
            _ => b as f64,
        };
        let nxf = nx as f64;
        let nyf = ny as f64;
        let xs = [1.0_f64, nxf, nyf, nyf * nyf];
        for row in 0..4 {
            for col in 0..4 {
                a[row][col] += w * xs[row] * xs[col];
            }
            rhs[row] += w * xs[row] * y;
        }
        wsum += w;
    }
    if wsum < 18.0 {
        return None;
    }
    for k in 1..4 {
        a[k][k] += 1e-3;
    }
    let coeff = solve_4x4(a, rhs)?;
    Some(QuadSurface {
        a: coeff[0],
        b: coeff[1],
        c: coeff[2],
        d: coeff[3],
    })
}

fn fit_rgb_surface_robust(
    samples: &[(f32, f32, u8, u8, u8)],
) -> Option<(RgbBackgroundModel, f32, Vec<f32>)> {
    let n = samples.len();
    if n < 32 {
        return None;
    }

    // Seed background weights from the dominant hue neighborhood so thick white/black
    // foreground strokes crossing the outer rim (e.g. arms or rings) never corrupt Pass 1.
    let mut bins = [0usize; 24];
    let mut sat_total = 0usize;
    for &(_, _, rv, gv, bv) in samples {
        if let Some(bi) = hue_bin_24(rv, gv, bv) {
            bins[bi] += 1;
            sat_total += 1;
        }
    }
    let mut best_bin = 0usize;
    let mut best_score = 0.0_f32;
    for i in 0..24 {
        let prev = (i + 23) % 24;
        let next = (i + 1) % 24;
        let score = bins[i] as f32 + (bins[prev] + bins[next]) as f32 * 0.5;
        if score > best_score {
            best_score = score;
            best_bin = i;
        }
    }
    let dom_count: usize = (0..24)
        .filter(|&i| circ_bin_dist(i, best_bin) <= 2)
        .map(|i| bins[i])
        .sum();
    let dom_frac = dom_count as f32 / n as f32;

    let mut weights = vec![1.0_f64; n];
    if sat_total * 100 >= n * 45 {
        if dom_frac < 0.55 {
            // Multi-hue outer ring (e.g. split colors / complex artwork) -> not a gradient container.
            return None;
        }
        for (i, &(_, _, rv, gv, bv)) in samples.iter().enumerate() {
            weights[i] = match hue_bin_24(rv, gv, bv) {
                Some(bi) if circ_bin_dist(bi, best_bin) <= 2 => 1.0,
                _ => 0.0,
            };
        }
    }

    // Two Cauchy IRLS passes fitting a smooth 2D + vertical-quadratic gradient surface.
    let mut model = RgbBackgroundModel {
        r: fit_channel_surface_weighted(samples, &weights, 0)?,
        g: fit_channel_surface_weighted(samples, &weights, 1)?,
        b: fit_channel_surface_weighted(samples, &weights, 2)?,
        is_gradient: true,
    };
    for _ in 0..2 {
        for (i, &(nx, ny, rv, gv, bv)) in samples.iter().enumerate() {
            let pred = model.eval(nx, ny);
            let d = perceptual_color_dist(rv as f32, gv as f32, bv as f32, pred[0], pred[1], pred[2]);
            weights[i] = if d <= 36.0 {
                let ratio = (d / 18.0) as f64;
                1.0 / (1.0 + ratio * ratio)
            } else {
                0.0
            };
        }
        if let (Some(pr), Some(pg), Some(pb)) = (
            fit_channel_surface_weighted(samples, &weights, 0),
            fit_channel_surface_weighted(samples, &weights, 1),
            fit_channel_surface_weighted(samples, &weights, 2),
        ) {
            model = RgbBackgroundModel {
                r: pr,
                g: pg,
                b: pb,
                is_gradient: true,
            };
        }
    }

    // Reject implausibly steep polynomials indicative of photos or hard-edged multi-color discs.
    for s in [model.r, model.g, model.b] {
        let mag = s.b.abs() + s.c.abs() + s.d.abs();
        if mag > 260.0 || !mag.is_finite() {
            return None;
        }
    }

    let mut close_count = 0usize;
    let mut dists = Vec::with_capacity(n);
    for &(nx, ny, rv, gv, bv) in samples {
        let pred = model.eval(nx, ny);
        let d = perceptual_color_dist(rv as f32, gv as f32, bv as f32, pred[0], pred[1], pred[2]);
        dists.push(d);
        if d <= 28.0 {
            close_count += 1;
        }
    }
    let homogeneity = close_count as f32 / n as f32;
    if homogeneity < 0.72 {
        return None;
    }

    Some((model, homogeneity, dists))
}

struct ExtractionResult {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    confidence: f32,
    bg_rgb: [f32; 3],
}

/// Global, non-flood-fill glyph extractor for uniform or smooth-gradient opaque discs and square frames.
fn extract_centered_glyph_from_container(
    pixels: &[u8],
    w: u32,
    _h: u32,
    bbox: BBox,
    is_round_disc: bool,
) -> Option<ExtractionResult> {
    let bw = bbox.width() as f32;
    let bh = bbox.height() as f32;
    let (cx, cy) = bbox.center();
    let rx = (bw * 0.5).max(1.0);
    let ry = (bh * 0.5).max(1.0);

    let mut samples: Vec<(f32, f32, u8, u8, u8)> = Vec::new();
    let mut rs = Vec::new();
    let mut gs = Vec::new();
    let mut bs = Vec::new();
    for y in bbox.min_y..=bbox.max_y {
        for x in bbox.min_x..=bbox.max_x {
            let nx = (x as f32 - cx) / rx;
            let ny = (y as f32 - cy) / ry;
            let r = nx.hypot(ny);
            let in_band = if is_round_disc {
                (0.76..=0.92).contains(&r)
            } else {
                let edge_dist = (1.0 - nx.abs()).min(1.0 - ny.abs());
                (0.03..=0.14).contains(&edge_dist)
            };
            if !in_band {
                continue;
            }
            let idx = ((y * w + x) * 4) as usize;
            if pixels[idx + 3] >= 200 {
                let rv = pixels[idx];
                let gv = pixels[idx + 1];
                let bv = pixels[idx + 2];
                samples.push((nx, ny, rv, gv, bv));
                rs.push(rv);
                gs.push(gv);
                bs.push(bv);
            }
        }
    }

    if rs.len() < 32 {
        return None;
    }

    rs.sort_unstable();
    gs.sort_unstable();
    bs.sort_unstable();
    let med_r = rs[rs.len() / 2] as f32;
    let med_g = gs[gs.len() / 2] as f32;
    let med_b = bs[bs.len() / 2] as f32;

    let mut close_count = 0usize;
    let mut flat_dists: Vec<f32> = Vec::with_capacity(samples.len());
    for &(_, _, rv, gv, bv) in &samples {
        let d = perceptual_color_dist(rv as f32, gv as f32, bv as f32, med_r, med_g, med_b);
        flat_dists.push(d);
        if d <= 30.0 {
            close_count += 1;
        }
    }
    let flat_homogeneity = close_count as f32 / samples.len() as f32;

    let (bg_model, homogeneity, mut dists, bg_rgb) = if flat_homogeneity >= 0.65 {
        (
            RgbBackgroundModel {
                r: QuadSurface { a: med_r as f64, b: 0.0, c: 0.0, d: 0.0 },
                g: QuadSurface { a: med_g as f64, b: 0.0, c: 0.0, d: 0.0 },
                b: QuadSurface { a: med_b as f64, b: 0.0, c: 0.0, d: 0.0 },
                is_gradient: false,
            },
            flat_homogeneity,
            flat_dists,
            [med_r, med_g, med_b],
        )
    } else {
        // Fallback: dominant-hue seeded IRLS quadratic surface handles nonlinear gradient
        // discs (e.g. dark navy -> bright cyan) even when white glyph arms touch the rim.
        let (grad_model, grad_hom, grad_dists) = fit_rgb_surface_robust(&samples)?;
        let center_rgb = grad_model.eval(0.0, 0.0);
        (grad_model, grad_hom, grad_dists, center_rgb)
    };

    let mut inlier_dists: Vec<f32> = dists.iter().copied().filter(|&d| d <= 32.0).collect();
    let p90_noise = if !inlier_dists.is_empty() {
        inlier_dists.sort_by(|a, b| a.total_cmp(b));
        inlier_dists[(inlier_dists.len() * 9) / 10].clamp(6.0, 24.0)
    } else {
        dists.sort_by(|a, b| a.total_cmp(b));
        dists[(dists.len() * 9) / 10].clamp(6.0, 26.0)
    };
    let seed_low = (p90_noise * 1.15).clamp(12.0, 32.0);
    let fg_high = (seed_low + 32.0).clamp(44.0, 88.0);

    let cw = bbox.width() as usize;
    let ch = bbox.height() as usize;
    let total = cw * ch;
    let mut fg_raw_dist = vec![0.0_f32; total];
    let mut fg_src_a = vec![0.0_f32; total];
    let mut fg_dists: Vec<f32> = Vec::new();
    let mut fg_alpha = vec![0.0_f32; total];
    let mut in_interior = vec![false; total];
    let mut interior_area = 0usize;
    let mut strong_contrast_sum = 0.0_f32;
    let mut strong_contrast_cnt = 0usize;

    let max_disc_r = 0.90_f32;
    let edge_inset = 0.04_f32;

    for ly in 0..ch {
        let y = bbox.min_y + ly as u32;
        let ny = (y as f32 - cy) / ry;
        for lx in 0..cw {
            let x = bbox.min_x + lx as u32;
            let nx = (x as f32 - cx) / rx;
            let inside = if is_round_disc {
                nx.hypot(ny) <= max_disc_r
            } else {
                nx.abs() <= 1.0 - edge_inset && ny.abs() <= 1.0 - edge_inset
            };
            if !inside {
                continue;
            }
            let pos = ly * cw + lx;
            in_interior[pos] = true;
            interior_area += 1;

            let idx = ((y * w + x) * 4) as usize;
            let a = pixels[idx + 3] as f32 / 255.0;
            if a < 0.25 {
                continue;
            }
            let bg = bg_model.eval(nx, ny);
            let d = perceptual_color_dist(
                pixels[idx] as f32,
                pixels[idx + 1] as f32,
                pixels[idx + 2] as f32,
                bg[0],
                bg[1],
                bg[2],
            );
            fg_raw_dist[pos] = d;
            fg_src_a[pos] = a;
            if d >= fg_high {
                strong_contrast_sum += d;
                strong_contrast_cnt += 1;
                fg_dists.push(d);
            }
        }
    }

    if interior_area < 64 || strong_contrast_cnt < 12 {
        return None;
    }

    // Adaptive linear alpha unmixing: high-contrast flat glyphs (e.g. black arcs on bright green)
    // keep their exact optical anti-aliasing instead of saturating to binary stair-steps at ~20% coverage.
    let (lin_low, lin_high) =
        adaptive_alpha_bounds(&mut fg_dists, p90_noise * 1.10, fg_high, bg_model.is_gradient);
    for pos in 0..total {
        let a = fg_src_a[pos];
        if a <= 0.0 {
            continue;
        }
        let cov = ((fg_raw_dist[pos] - lin_low) / (lin_high - lin_low)).clamp(0.0, 1.0);
        fg_alpha[pos] = cov * a;
    }

    let mut visited = vec![false; total];
    let mut comp_id = vec![0u32; total];
    let mut comp_stats: Vec<(usize, f32, f32, bool)> = Vec::new();
    let mut queue: Vec<usize> = Vec::with_capacity(1024);
    let mut next_id = 1u32;

    for ly in 0..ch {
        for lx in 0..cw {
            let start = ly * cw + lx;
            if visited[start] || fg_alpha[start] < 0.30 {
                continue;
            }
            let cid = next_id;
            next_id += 1;
            queue.clear();
            queue.push(start);
            visited[start] = true;

            let mut area = 0usize;
            let mut sum_nx = 0.0_f32;
            let mut sum_ny = 0.0_f32;
            let mut touches_rim = false;

            while let Some(cur) = queue.pop() {
                comp_id[cur] = cid;
                let cy_l = cur / cw;
                let cx_l = cur % cw;
                let nx = ((bbox.min_x + cx_l as u32) as f32 - cx) / rx;
                let ny = ((bbox.min_y + cy_l as u32) as f32 - cy) / ry;
                area += 1;
                sum_nx += nx;
                sum_ny += ny;

                if is_round_disc {
                    if nx.hypot(ny) >= max_disc_r - 0.035 {
                        touches_rim = true;
                    }
                } else if nx.abs() >= 1.0 - edge_inset - 0.035 || ny.abs() >= 1.0 - edge_inset - 0.035 {
                    touches_rim = true;
                }

                for (dx, dy) in [(-1i32, 0), (1, 0), (0, -1), (0, 1)] {
                    let nx_i = cx_l as i32 + dx;
                    let ny_i = cy_l as i32 + dy;
                    if nx_i < 0 || ny_i < 0 || nx_i >= cw as i32 || ny_i >= ch as i32 {
                        continue;
                    }
                    let npos = (ny_i as usize) * cw + (nx_i as usize);
                    if !visited[npos] && fg_alpha[npos] >= 0.30 {
                        visited[npos] = true;
                        queue.push(npos);
                    }
                }
            }
            comp_stats.push((area, sum_nx, sum_ny, touches_rim));
        }
    }

    if comp_stats.is_empty() {
        return None;
    }

    let min_part_area = (interior_area as f32 * 0.004).max(6.0) as usize;
    let mut keep_comp = vec![false; comp_stats.len() + 1];
    let mut kept_area = 0usize;
    let mut kept_sum_nx = 0.0_f32;
    let mut kept_sum_ny = 0.0_f32;
    let mut rim_touch_pixels = 0usize;

    for (i, &(area, sum_nx, sum_ny, touches_rim)) in comp_stats.iter().enumerate() {
        if area < min_part_area {
            continue;
        }
        let m_x = sum_nx / area as f32;
        let m_y = sum_ny / area as f32;
        let dist_from_center = m_x.hypot(m_y);
        if touches_rim && dist_from_center > 0.56 {
            continue;
        }
        if dist_from_center <= 0.72 {
            keep_comp[i + 1] = true;
            kept_area += area;
            kept_sum_nx += sum_nx;
            kept_sum_ny += sum_ny;
        }
    }

    if kept_area < (interior_area as f32 * 0.04) as usize {
        return None;
    }

    let mut out_rgba = vec![0u8; total * 4];
    for ly in 0..ch {
        let y = bbox.min_y + ly as u32;
        let ny = (y as f32 - cy) / ry;
        for lx in 0..cw {
            let x = bbox.min_x + lx as u32;
            let nx = (x as f32 - cx) / rx;
            let pos = ly * cw + lx;
            if !in_interior[pos] {
                continue;
            }
            let a = fg_alpha[pos];
            if a <= 0.015 {
                continue;
            }
            let cid = comp_id[pos] as usize;
            let belongs = if cid > 0 {
                keep_comp.get(cid).copied().unwrap_or(false)
            } else {
                has_kept_neighbor(&comp_id, &keep_comp, cw, ch, lx, ly)
            };
            if !belongs {
                continue;
            }

            if (is_round_disc && nx.hypot(ny) >= max_disc_r - 0.03)
                || (!is_round_disc
                    && (nx.abs() >= 1.0 - edge_inset - 0.03 || ny.abs() >= 1.0 - edge_inset - 0.03))
            {
                rim_touch_pixels += 1;
            }

            let dst_idx = pos * 4;
            out_rgba[dst_idx] = 248;
            out_rgba[dst_idx + 1] = 250;
            out_rgba[dst_idx + 2] = 253;
            out_rgba[dst_idx + 3] = (a.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }

    let fg_ratio = kept_area as f32 / interior_area as f32;
    let size_score = if (0.05..=0.58).contains(&fg_ratio) {
        1.0
    } else if fg_ratio < 0.05 {
        (fg_ratio / 0.05).clamp(0.0, 1.0)
    } else {
        ((0.84 - fg_ratio) / 0.26).clamp(0.0, 1.0)
    };

    let border_touch_ratio = rim_touch_pixels as f32 / kept_area.max(1) as f32;
    let rim_score = (1.0 - border_touch_ratio * 5.0).clamp(0.0, 1.0);

    let mean_cx = kept_sum_nx / kept_area as f32;
    let mean_cy = kept_sum_ny / kept_area as f32;
    let center_offset = mean_cx.hypot(mean_cy);
    let center_score = (1.0 - (center_offset - 0.08).max(0.0) * 2.2).clamp(0.0, 1.0);

    let mean_contrast = strong_contrast_sum / strong_contrast_cnt as f32;
    if bg_model.is_gradient && (mean_contrast < 48.0 || fg_ratio > 0.56) {
        return None;
    }
    let contrast_score = ((mean_contrast - 36.0) / 130.0).clamp(0.0, 1.0);

    let confidence = (homogeneity * 0.26
        + size_score * 0.22
        + rim_score * 0.24
        + center_score * 0.14
        + contrast_score * 0.14)
        .clamp(0.0, 1.0);

    let g_bbox = alpha_bounding_box(&out_rgba, cw as u32, ch as u32, 24)?;
    let (gw, gh, cropped) = crop_and_center_square(&out_rgba, cw as u32, ch as u32, g_bbox, 0.06);
    Some(ExtractionResult {
        width: gw,
        height: gh,
        rgba: cropped,
        confidence,
        bg_rgb,
    })
}

fn has_kept_neighbor(
    comp_id: &[u32],
    keep_comp: &[bool],
    cw: usize,
    ch: usize,
    lx: usize,
    ly: usize,
) -> bool {
    for dy in -1i32..=1 {
        for dx in -1i32..=1 {
            if dx == 0 && dy == 0 {
                continue;
            }
            let nx = lx as i32 + dx;
            let ny = ly as i32 + dy;
            if nx >= 0 && ny >= 0 && nx < cw as i32 && ny < ch as i32 {
                let cid = comp_id[(ny as usize) * cw + (nx as usize)] as usize;
                if cid > 0 && keep_comp.get(cid).copied().unwrap_or(false) {
                    return true;
                }
            }
        }
    }
    false
}

fn crop_and_center_square(
    pixels: &[u8],
    w: u32,
    _h: u32,
    bbox: BBox,
    pad_fraction: f32,
) -> (u32, u32, Vec<u8>) {
    let bw = bbox.width();
    let bh = bbox.height();
    let content_side = bw.max(bh).max(1);
    let pad = (content_side as f32 * pad_fraction).ceil() as u32;
    let out_side = content_side + pad * 2;
    let mut out = vec![0u8; (out_side as usize) * (out_side as usize) * 4];
    let dst_x0 = (out_side - bw) / 2;
    let dst_y0 = (out_side - bh) / 2;
    for row in 0..bh {
        let src_off = (((bbox.min_y + row) * w + bbox.min_x) * 4) as usize;
        let dst_off = (((dst_y0 + row) * out_side + dst_x0) * 4) as usize;
        let len = (bw * 4) as usize;
        out[dst_off..dst_off + len].copy_from_slice(&pixels[src_off..src_off + len]);
    }
    (out_side, out_side, out)
}

fn adaptive_alpha_bounds(
    fg_dists: &mut [f32],
    noise_floor: f32,
    fallback_high: f32,
    is_gradient_bg: bool,
) -> (f32, f32) {
    let low = noise_floor.clamp(8.0, 26.0);
    if fg_dists.len() < 16 {
        return (low, fallback_high.max(low + 36.0));
    }
    fg_dists.sort_by(|a, b| a.total_cmp(b));
    let n = fg_dists.len();
    let p25 = fg_dists[n / 4];
    let p50 = fg_dists[n / 2];
    let p75 = fg_dists[(n * 3) / 4];
    let rel_iqr = if p50 > 1e-3 {
        (p75 - p25) / p50
    } else {
        1.0
    };
    let high = if !is_gradient_bg && rel_iqr < 0.35 {
        // Uniform-color glyph on uniform background: recover exact linear edge coverage.
        (p50 * 0.90).max(low + 36.0)
    } else {
        // Multi-tone glyph or gradient background: widen anti-aliasing ramp safely without dimming softer parts.
        (p25 * 0.82).max(low + 56.0)
    };
    (low, high)
}

fn perceptual_color_dist(r1: f32, g1: f32, b1: f32, r2: f32, g2: f32, b2: f32) -> f32 {
    let r_mean = (r1 + r2) * 0.5;
    let dr = r1 - r2;
    let dg = g1 - g2;
    let db = b1 - b2;
    (((2.0 + r_mean / 256.0) * dr * dr)
        + (4.0 * dg * dg)
        + ((2.0 + (255.0 - r_mean) / 256.0) * db * db))
        .sqrt()
        * 0.5
}

/// Computes saturation- and area-weighted dominant color while excluding pure black,
/// pure white, and neutral border grays.
pub fn extract_dominant_saturated_rgb(pixels: &[u8], w: u32, h: u32) -> [u8; 3] {
    if w == 0 || h == 0 || pixels.len() != (w as usize) * (h as usize) * 4 {
        return [68, 78, 94];
    }
    const BINS: usize = 24;
    let mut bin_weight = [0.0_f32; BINS];
    let mut bin_r = [0.0_f32; BINS];
    let mut bin_g = [0.0_f32; BINS];
    let mut bin_b = [0.0_f32; BINS];

    let margin_x = (w / 25).min(6);
    let margin_y = (h / 25).min(6);
    let mut fallback_r = 0.0_f32;
    let mut fallback_g = 0.0_f32;
    let mut fallback_b = 0.0_f32;
    let mut fallback_w = 0.0_f32;

    for y in margin_y..h.saturating_sub(margin_y).max(margin_y + 1) {
        for x in margin_x..w.saturating_sub(margin_x).max(margin_x + 1) {
            let idx = ((y * w + x) * 4) as usize;
            let a = pixels[idx + 3];
            if a < 96 {
                continue;
            }
            let r = pixels[idx] as f32 / 255.0;
            let g = pixels[idx + 1] as f32 / 255.0;
            let b = pixels[idx + 2] as f32 / 255.0;
            let max_c = r.max(g).max(b);
            let min_c = r.min(g).min(b);
            let delta = max_c - min_c;
            let val = max_c;
            let sat = if max_c > 0.001 { delta / max_c } else { 0.0 };

            if val < 0.10 || (val > 0.94 && sat < 0.12) {
                continue;
            }
            let aw = a as f32 / 255.0;
            fallback_r += r * 255.0 * aw;
            fallback_g += g * 255.0 * aw;
            fallback_b += b * 255.0 * aw;
            fallback_w += aw;

            if sat < 0.14 || delta < 0.04 {
                continue;
            }
            let hue = if (max_c - r).abs() < 1e-5 {
                ((g - b) / delta).rem_euclid(6.0)
            } else if (max_c - g).abs() < 1e-5 {
                (b - r) / delta + 2.0
            } else {
                (r - g) / delta + 4.0
            };
            let bin = (((hue / 6.0) * BINS as f32).floor() as usize).min(BINS - 1);
            let weight = aw * sat.powf(1.6) * val.powf(0.6);
            bin_weight[bin] += weight;
            bin_r[bin] += r * 255.0 * weight;
            bin_g[bin] += g * 255.0 * weight;
            bin_b[bin] += b * 255.0 * weight;
        }
    }

    let mut best_bin = 0usize;
    let mut best_score = -1.0_f32;
    for i in 0..BINS {
        let prev = (i + BINS - 1) % BINS;
        let next = (i + 1) % BINS;
        let smooth_score = bin_weight[i] + (bin_weight[prev] + bin_weight[next]) * 0.35;
        if smooth_score > best_score {
            best_score = smooth_score;
            best_bin = i;
        }
    }

    if bin_weight[best_bin] > 0.05 {
        let inv = 1.0 / bin_weight[best_bin];
        return [
            (bin_r[best_bin] * inv).round().clamp(0.0, 255.0) as u8,
            (bin_g[best_bin] * inv).round().clamp(0.0, 255.0) as u8,
            (bin_b[best_bin] * inv).round().clamp(0.0, 255.0) as u8,
        ];
    }

    if fallback_w > 0.5 {
        let inv = 1.0 / fallback_w;
        return [
            (fallback_r * inv).round().clamp(34.0, 120.0) as u8,
            (fallback_g * inv).round().clamp(36.0, 124.0) as u8,
            (fallback_b * inv).round().clamp(42.0, 132.0) as u8,
        ];
    }

    [42, 48, 58]
}

/// Blends the extracted dominant brand color softly onto the dark matte tile base,
/// normalizing brightness so neon brand colors become deep, refined matte tiles.
pub fn blend_onto_dark_tile(dominant_rgb: [u8; 3]) -> [u8; 3] {
    let r = dominant_rgb[0] as f32;
    let g = dominant_rgb[1] as f32;
    let b = dominant_rgb[2] as f32;
    let max_c = r.max(g).max(b);
    let min_c = r.min(g).min(b);
    let sat = if max_c > 1.0 {
        (max_c - min_c) / max_c
    } else {
        0.0
    };
    let lum = (0.299 * r + 0.587 * g + 0.114 * b).max(1.0);
    let norm = (68.0 / lum).clamp(0.40, 1.25);
    let nr = (r * norm).clamp(0.0, 210.0);
    let ng = (g * norm).clamp(0.0, 210.0);
    let nb = (b * norm).clamp(0.0, 210.0);
    let mix = (0.34 + sat * 0.24).clamp(0.34, 0.56);
    [
        (TILE_BASE_DARK_RGB[0] * (1.0 - mix) + nr * mix)
            .round()
            .clamp(16.0, 96.0) as u8,
        (TILE_BASE_DARK_RGB[1] * (1.0 - mix) + ng * mix)
            .round()
            .clamp(18.0, 96.0) as u8,
        (TILE_BASE_DARK_RGB[2] * (1.0 - mix) + nb * mix)
            .round()
            .clamp(22.0, 108.0) as u8,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_solid_disc_with_glyph(size: u32, bg: [u8; 3], fg: [u8; 3]) -> Vec<u8> {
        let mut rgba = vec![0u8; (size * size * 4) as usize];
        let c = (size as f32 - 1.0) * 0.5;
        let r = size as f32 * 0.46;
        for y in 0..size {
            for x in 0..size {
                let dx = x as f32 - c;
                let dy = y as f32 - c;
                let dist = dx.hypot(dy);
                let idx = ((y * size + x) * 4) as usize;
                if dist <= r {
                    let in_glyph = dx.abs() < size as f32 * 0.16 && dy.abs() < size as f32 * 0.16;
                    let col = if in_glyph { fg } else { bg };
                    rgba[idx] = col[0];
                    rgba[idx + 1] = col[1];
                    rgba[idx + 2] = col[2];
                    rgba[idx + 3] = 255;
                }
            }
        }
        rgba
    }

    #[test]
    fn extracts_white_glyph_from_round_disc_without_flood_fill() {
        let px = make_solid_disc_with_glyph(128, [28, 128, 224], [240, 240, 240]);
        let meta = IconSourceMeta::from_paths("foo.exe", "foo.exe", None);
        let res = process_icon(
            128,
            128,
            px,
            &meta,
            true,
            &IconColorStyle::Color,
            &IconOverrides::default(),
        );
        assert_eq!(res.strategy, IconStrategy::ExtractedGlyphFromContainer);
        assert!(!res.is_passthrough);
        assert!(res.has_clean_glyph);
        assert!(res.dominant_rgb[2] > res.dominant_rgb[0] + 60);
    }

    #[test]
    fn disabled_pipeline_returns_original_pixels() {
        let px = make_solid_disc_with_glyph(64, [220, 60, 40], [255, 255, 255]);
        let orig = px.clone();
        let meta = IconSourceMeta::from_paths("app.exe", "app.exe", None);
        let res = process_icon(
            64,
            64,
            px,
            &meta,
            false,
            &IconColorStyle::Color,
            &IconOverrides::default(),
        );
        assert_eq!(res.strategy, IconStrategy::Disabled);
        assert_eq!(res.rgba, orig);
    }

    #[test]
    fn extracts_white_glyph_from_vertical_gradient_round_disc() {
        let size = 128u32;
        let mut px = vec![0u8; (size * size * 4) as usize];
        let c = (size as f32 - 1.0) * 0.5;
        let r = size as f32 * 0.46;
        for y in 0..size {
            let t = y as f32 / (size - 1) as f32;
            let bg = [
                (17.0 + t * 4.0) as u8,
                (36.0 + t * 104.0) as u8,
                (68.0 + t * 134.0) as u8,
            ];
            for x in 0..size {
                let dx = x as f32 - c;
                let dy = y as f32 - c;
                let dist = dx.hypot(dy);
                if dist <= r {
                    // Centered white piston-like arm that also grazes the lower-left edge.
                    let in_hub = (dx - 12.0).hypot(dy + 10.0) <= 18.0;
                    let in_arm = dx < 12.0 && dx > -r && (dy - (10.0 - dx * 0.45)).abs() <= 7.0;
                    let col = if in_hub || in_arm { [248, 250, 252] } else { bg };
                    let idx = ((y * size + x) * 4) as usize;
                    px[idx] = col[0];
                    px[idx + 1] = col[1];
                    px[idx + 2] = col[2];
                    px[idx + 3] = 255;
                }
            }
        }
        let meta = IconSourceMeta::from_paths("client.exe", "client.exe", None);
        let res = process_icon(
            size,
            size,
            px,
            &meta,
            true,
            &IconColorStyle::Color,
            &IconOverrides::default(),
        );
        assert_eq!(res.strategy, IconStrategy::ExtractedGlyphFromContainer);
        assert!(!res.is_passthrough);
        assert!(res.has_clean_glyph);
        assert!(res.dominant_rgb[2] > res.dominant_rgb[0] + 40);
    }

    #[test]
    fn stylizes_notched_folder_icon_instead_of_passthrough() {
        let size = 128u32;
        let mut px = vec![0u8; (size * size * 4) as usize];
        for y in 16..114 {
            for x in 10..118 {
                let in_tab = y < 34 && x < 60;
                let in_body = y >= 34;
                if in_tab || in_body {
                    let idx = ((y * size + x) * 4) as usize;
                    let col = if in_tab {
                        [225, 165, 36]
                    } else if y >= 82 && y <= 104 && x >= 32 && x <= 96 {
                        [24, 145, 226]
                    } else {
                        [250, 200, 68]
                    };
                    px[idx] = col[0];
                    px[idx + 1] = col[1];
                    px[idx + 2] = col[2];
                    px[idx + 3] = 255;
                }
            }
        }
        let meta = IconSourceMeta::from_paths("folder.exe", "folder.exe", None);
        let res = process_icon(
            size,
            size,
            px,
            &meta,
            true,
            &IconColorStyle::Color,
            &IconOverrides::default(),
        );
        assert_eq!(res.strategy, IconStrategy::CleanAlphaWhiteGlyph);
        assert!(!res.is_passthrough);
        assert!(res.has_clean_glyph);
    }

    #[test]
    fn extracts_white_glyph_from_nonlinear_gradient_disc_with_rim_arm_and_gear() {
        let size = 160u32;
        let mut px = vec![0u8; (size * size * 4) as usize];
        let c = (size as f32 - 1.0) * 0.5;
        let r = size as f32 * 0.48;
        for y in 0..size {
            let ny = (y as f32 - c) / r;
            let t = ((ny + 1.0) * 0.5).clamp(0.0, 1.0);
            let bg = [
                (17.0 + t * 2.0) as u8,
                (29.0 + 150.0 * t.powf(2.1)) as u8,
                (46.0 + 188.0 * t.powf(1.9)) as u8,
            ];
            for x in 0..size {
                let nx = (x as f32 - c) / r;
                if nx.hypot(ny) <= 1.0 {
                    let dg = (nx - 0.30).hypot(ny + 0.18);
                    let in_gear = (0.28..=0.42).contains(&dg);
                    let in_arm = nx <= -0.04 && (ny - (0.08 - (nx + 0.1) * 0.36)).abs() <= 0.18;
                    let col = if in_gear || in_arm { [252, 253, 255] } else { bg };
                    let idx = ((y * size + x) * 4) as usize;
                    px[idx] = col[0];
                    px[idx + 1] = col[1];
                    px[idx + 2] = col[2];
                    px[idx + 3] = 255;
                }
            }
        }
        let meta = IconSourceMeta::from_paths("client.exe", "client.exe", None);
        let res = process_icon(
            size,
            size,
            px,
            &meta,
            true,
            &IconColorStyle::Color,
            &IconOverrides::default(),
        );
        assert_eq!(res.strategy, IconStrategy::ExtractedGlyphFromContainer);
        assert!(!res.is_passthrough);
        assert!(res.has_clean_glyph);
        assert!(res.dominant_rgb[2] > res.dominant_rgb[0] + 40);
    }

    #[test]
    fn cache_key_includes_version_mtime_theme_and_omits_corner_radius() {
        let meta = IconSourceMeta {
            resolved_path: r"C:\Apps\custom.exe".to_string(),
            app_id: Some("abc123".to_string()),
            exe_name: Some("custom.exe".to_string()),
            mtime_secs: 1700000000,
        };
        let k1 = build_cache_key(&meta, "", "app.lnk", true, &IconColorStyle::Color, true, false);
        let k2 = build_cache_key(&meta, "", "app.lnk", false, &IconColorStyle::Color, true, false);
        assert!(k1.contains(ICON_PIPELINE_VERSION));
        assert!(k1.contains("1700000000"));
        assert_ne!(k1, k2);
    }

    #[test]
    fn preserves_smooth_antialiased_edges_on_high_contrast_disc() {
        let size = 160u32;
        let mut px = vec![0u8; (size * size * 4) as usize];
        let c = (size as f32 - 1.0) * 0.5;
        let r = size as f32 * 0.48;
        let bg = [29.0_f32, 185.0, 84.0];
        for y in 0..size {
            let dy = y as f32 - c;
            for x in 0..size {
                let dx = x as f32 - c;
                if dx.hypot(dy) <= r {
                    // Anti-aliased diagonal curved arcs mimicking high-contrast black-on-green badges.
                    let dist_arc = ((dx.hypot(dy + r * 0.35) - r * 0.55).abs()).min(
                        (dx.hypot(dy + r * 0.35) - r * 0.32).abs(),
                    );
                    let cov = (1.0 - (dist_arc - 4.0) / 1.5).clamp(0.0, 1.0);
                    let idx = ((y * size + x) * 4) as usize;
                    px[idx] = (bg[0] * (1.0 - cov)).round() as u8;
                    px[idx + 1] = (bg[1] * (1.0 - cov)).round() as u8;
                    px[idx + 2] = (bg[2] * (1.0 - cov)).round() as u8;
                    px[idx + 3] = 255;
                }
            }
        }
        let meta = IconSourceMeta::from_paths("music.exe", "music.exe", None);
        let res = process_icon(
            size,
            size,
            px,
            &meta,
            true,
            &IconColorStyle::Color,
            &IconOverrides::default(),
        );
        assert_eq!(res.strategy, IconStrategy::ExtractedGlyphFromContainer);
        let mid_alpha_count = res
            .rgba
            .chunks_exact(4)
            .filter(|p| p[3] >= 30 && p[3] <= 220)
            .count();
        assert!(mid_alpha_count > 120, "expected smooth AA edge pixels, got {mid_alpha_count}");
    }
}
