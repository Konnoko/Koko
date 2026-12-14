use std::env;
use std::fs;
use std::path::PathBuf;

fn render_koko_bgra_bottom_up(sz: usize) -> Vec<u8> {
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

    let mut bgra = Vec::with_capacity(sz * sz * 4);
    let aa_w = (2.0 / sz as f32).max(0.028);
    // Win32 DIB rows are stored bottom-up
    for py_i in (0..sz).rev() {
        for px_i in 0..sz {
            let mut sum = [0.0_f32; 4];
            for sy in 0..SS {
                let y = ((py_i as f32 + (sy as f32 + 0.5) / SS as f32) / sz as f32) * 2.0 - 1.0;
                for sx in 0..SS {
                    let x =
                        ((px_i as f32 + (sx as f32 + 0.5) / SS as f32) / sz as f32) * 2.0 - 1.0;

                    let d_bg = sd_rbox(x, y, 0.88, 0.88, 0.36);
                    let bg_cov = ((-d_bg / aa_w) + 0.5).clamp(0.0, 1.0);
                    let grad = ((y + 1.0) * 0.5).clamp(0.0, 1.0);
                    let rim = (-d_bg).clamp(0.0, 0.065) / 0.065;
                    let rim_boost = (1.0 - rim) * 0.14;
                    let bg_r = (0.11 - grad * 0.05 + rim_boost).clamp(0.0, 1.0);
                    let bg_g = (0.14 - grad * 0.06 + rim_boost).clamp(0.0, 1.0);
                    let bg_b = (0.22 - grad * 0.08 + rim_boost * 1.2).clamp(0.0, 1.0);

                    let mut pr = bg_r * bg_cov;
                    let mut pg = bg_g * bg_cov;
                    let mut pb = bg_b * bg_cov;
                    let mut pa = bg_cov;

                    let d_stem = sd_cap(x, y, -0.30, -0.44, -0.30, 0.44, 0.105);
                    let d_arm = sd_cap(x, y, -0.18, 0.02, 0.32, -0.44, 0.10);
                    let d_leg = sd_cap(x, y, -0.05, -0.08, 0.34, 0.44, 0.10);
                    let d_k = d_stem.min(d_arm).min(d_leg);
                    let k_cov = ((-d_k / aa_w) + 0.5).clamp(0.0, 1.0);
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
                bgra.extend_from_slice(&[b, g, r, a_u8]);
            } else {
                bgra.extend_from_slice(&[0, 0, 0, 0]);
            }
        }
    }
    bgra
}

fn build_rt_icon_dib(sz: usize) -> Vec<u8> {
    let xor_pixels = render_koko_bgra_bottom_up(sz);
    let and_row_bytes = ((sz + 31) / 32) * 4;
    let and_size = and_row_bytes * sz;

    let mut out = Vec::with_capacity(40 + xor_pixels.len() + and_size);
    // BITMAPINFOHEADER (40 bytes)
    out.extend_from_slice(&40u32.to_le_bytes()); // biSize
    out.extend_from_slice(&(sz as i32).to_le_bytes()); // biWidth
    out.extend_from_slice(&((sz * 2) as i32).to_le_bytes()); // biHeight (2x for XOR+AND)
    out.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    out.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    out.extend_from_slice(&0u32.to_le_bytes()); // biCompression (BI_RGB)
    out.extend_from_slice(&((xor_pixels.len() + and_size) as u32).to_le_bytes()); // biSizeImage
    out.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
    out.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
    out.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
    out.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant
    out.extend_from_slice(&xor_pixels);
    out.resize(out.len() + and_size, 0);
    out
}

fn push_res_entry(res: &mut Vec<u8>, type_id: u16, name_id: u16, mem_flags: u16, lang_id: u16, data: &[u8]) {
    res.extend_from_slice(&(data.len() as u32).to_le_bytes()); // DataSize
    res.extend_from_slice(&32u32.to_le_bytes()); // HeaderSize
    res.extend_from_slice(&0xFFFFu16.to_le_bytes());
    res.extend_from_slice(&type_id.to_le_bytes());
    res.extend_from_slice(&0xFFFFu16.to_le_bytes());
    res.extend_from_slice(&name_id.to_le_bytes());
    res.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    res.extend_from_slice(&mem_flags.to_le_bytes()); // MemoryFlags
    res.extend_from_slice(&lang_id.to_le_bytes()); // LanguageId
    res.extend_from_slice(&0u32.to_le_bytes()); // Version
    res.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    res.extend_from_slice(data);
    while res.len() % 4 != 0 {
        res.push(0);
    }
}

fn build_windows_icon_res() -> Vec<u8> {
    const SIZES: [usize; 5] = [16, 32, 48, 64, 256];
    let mut res = Vec::new();
    // Standard 32-byte empty .res file header
    push_res_entry(&mut res, 0, 0, 0, 0, &[]);

    let mut group = Vec::with_capacity(6 + SIZES.len() * 14);
    group.extend_from_slice(&0u16.to_le_bytes()); // idReserved
    group.extend_from_slice(&1u16.to_le_bytes()); // idType (1 = icon)
    group.extend_from_slice(&(SIZES.len() as u16).to_le_bytes()); // idCount

    for (idx, &sz) in SIZES.iter().enumerate() {
        let icon_id = (idx + 1) as u16;
        let dib = build_rt_icon_dib(sz);
        push_res_entry(&mut res, 3, icon_id, 0x1010, 0x0409, &dib); // RT_ICON = 3

        let wh = if sz >= 256 { 0u8 } else { sz as u8 };
        group.push(wh); // bWidth
        group.push(wh); // bHeight
        group.push(0); // bColorCount
        group.push(0); // bReserved
        group.extend_from_slice(&1u16.to_le_bytes()); // wPlanes
        group.extend_from_slice(&32u16.to_le_bytes()); // wBitCount
        group.extend_from_slice(&(dib.len() as u32).to_le_bytes()); // dwBytesInRes
        group.extend_from_slice(&icon_id.to_le_bytes()); // nID
    }

    push_res_entry(&mut res, 14, 1, 0x1030, 0x0409, &group); // RT_GROUP_ICON = 14
    res
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let res_path = out_dir.join("koko_icon.res");
    fs::write(&res_path, build_windows_icon_res()).expect("write koko_icon.res");
    println!("cargo:rustc-link-arg-bins={}", res_path.display());
}
