use eframe::egui::ColorImage;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum HubGlyphKind {
    HomeShell,
    HomeArrowUp,
    Gamepad,
    Gear,
    CircleMask,
    DesktopDots,
}

#[inline]
fn sd_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let denom = bax * bax + bay * bay;
    let h = if denom > 1e-6 {
        ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (pax - bax * h).hypot(pay - bay * h)
}

#[inline]
fn sd_polyline_dist(px: f32, py: f32, pts: &[[f32; 2]], closed: bool) -> f32 {
    let mut best = f32::MAX;
    if pts.len() < 2 {
        return best;
    }
    for w in pts.windows(2) {
        let d = sd_segment(px, py, w[0][0], w[0][1], w[1][0], w[1][1]);
        if d < best {
            best = d;
        }
    }
    if closed {
        let a = pts[pts.len() - 1];
        let b = pts[0];
        let d = sd_segment(px, py, a[0], a[1], b[0], b[1]);
        if d < best {
            best = d;
        }
    }
    best
}

#[inline]
fn push_quad(out: &mut Vec<[f32; 2]>, p0: [f32; 2], p1: [f32; 2], p2: [f32; 2], steps: usize) {
    for i in 1..=steps {
        let t = i as f32 / steps as f32;
        let u = 1.0 - t;
        out.push([
            u * u * p0[0] + 2.0 * u * t * p1[0] + t * t * p2[0],
            u * u * p0[1] + 2.0 * u * t * p1[1] + t * t * p2[1],
        ]);
    }
}

#[inline]
fn push_cubic(
    out: &mut Vec<[f32; 2]>,
    p0: [f32; 2],
    p1: [f32; 2],
    p2: [f32; 2],
    p3: [f32; 2],
    steps: usize,
) {
    for i in 1..=steps {
        let t = i as f32 / steps as f32;
        let u = 1.0 - t;
        let u2 = u * u;
        let t2 = t * t;
        out.push([
            u2 * u * p0[0] + 3.0 * u2 * t * p1[0] + 3.0 * u * t2 * p2[0] + t2 * t * p3[0],
            u2 * u * p0[1] + 3.0 * u2 * t * p1[1] + 3.0 * u * t2 * p2[1] + t2 * t * p3[1],
        ]);
    }
}

/// Builds the Fluent Minimal unfilled house outline with soft rounded corners (24x24 space).
fn build_home_shell_pts() -> Vec<[f32; 2]> {
    let mut pts = Vec::with_capacity(64);
    pts.push([10.9, 4.95]);
    push_quad(&mut pts, [10.9, 4.95], [12.0, 4.05], [13.1, 4.95], 10);
    pts.push([19.25, 9.55]);
    push_quad(&mut pts, [19.25, 9.55], [20.1, 10.2], [20.1, 11.3], 10);
    pts.push([20.1, 18.0]);
    push_quad(&mut pts, [20.1, 18.0], [20.1, 20.1], [18.0, 20.1], 12);
    pts.push([6.0, 20.1]);
    push_quad(&mut pts, [6.0, 20.1], [3.9, 20.1], [3.9, 18.0], 12);
    pts.push([3.9, 11.3]);
    push_quad(&mut pts, [3.9, 11.3], [3.9, 10.2], [4.75, 9.55], 10);
    pts
}

/// Builds the Fluent Minimal modern curved buttonless controller contour (24x24 space).
fn build_gamepad_pts() -> Vec<[f32; 2]> {
    let mut pts = Vec::with_capacity(192);
    let p0 = [6.3, 7.6];
    pts.push(p0);
    push_cubic(&mut pts, p0, [7.5, 6.9], [8.95, 7.1], [10.0, 7.4], 16);
    pts.push([14.0, 7.4]);
    push_cubic(&mut pts, [14.0, 7.4], [15.05, 7.1], [16.5, 6.9], [17.7, 7.6], 16);
    push_cubic(&mut pts, [17.7, 7.6], [19.3, 8.5], [20.2, 10.1], [20.6, 12.15], 20);
    pts.push([21.15, 15.6]);
    push_cubic(&mut pts, [21.15, 15.6], [21.45, 17.45], [20.55, 19.0], [19.0, 19.15], 20);
    push_cubic(&mut pts, [19.0, 19.15], [17.55, 19.3], [16.45, 18.3], [15.75, 16.9], 18);
    pts.push([15.1, 15.45]);
    push_cubic(&mut pts, [15.1, 15.45], [14.7, 14.6], [14.1, 14.25], [13.2, 14.25], 14);
    pts.push([10.8, 14.25]);
    push_cubic(&mut pts, [10.8, 14.25], [9.9, 14.25], [9.3, 14.6], [8.9, 15.45], 14);
    pts.push([8.25, 16.9]);
    push_cubic(&mut pts, [8.25, 16.9], [7.55, 18.3], [6.45, 19.3], [5.0, 19.15], 18);
    push_cubic(&mut pts, [5.0, 19.15], [3.45, 19.0], [2.55, 17.45], [2.85, 15.6], 20);
    pts.push([3.4, 12.15]);
    push_cubic(&mut pts, [3.4, 12.15], [3.8, 10.1], [4.7, 8.5], p0, 20);
    pts
}

/// Exact Inigo Quilez signed distance to a regular pointy-top hexagon centered at origin.
#[inline]
fn sd_hexagon_pointy(px: f32, py: f32, r: f32) -> f32 {
    let kx = -0.866_025_4_f32;
    let ky = 0.5_f32;
    let kz = 0.577_350_27_f32;
    let mut x = py.abs();
    let mut y = px.abs();
    let d = 2.0 * (kx * x + ky * y).min(0.0);
    x -= d * kx;
    y -= d * ky;
    x -= x.clamp(-kz * r, kz * r);
    y -= r;
    (x * x + y * y).sqrt() * y.signum()
}

/// Generates a pure-white anti-aliased RGBA texture using exact Euclidean SDF math.
/// Eliminates PNG minification blur, double-alpha line joints, and polygonal circle edges.
pub fn rasterize_hub_icon_sdf(kind: HubGlyphKind, size_px: u32) -> ColorImage {
    let sz = size_px.clamp(24, 192) as usize;
    let sf = sz as f32;
    let scale = 24.0 / sf; // viewBox units per pixel
    let inv_scale = sf / 24.0; // pixels per viewBox unit

    let mut pixels = Vec::with_capacity(sz * sz * 4);

    if kind == HubGlyphKind::CircleMask {
        let half = sf * 0.5;
        let radius = half - 2.0; // clean 2px transparent guard band to avoid GL edge clamp
        for y in 0..sz {
            let dy = y as f32 + 0.5 - half;
            for x in 0..sz {
                let dx = x as f32 + 0.5 - half;
                let dist = dx.hypot(dy) - radius;
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                let a = (cov * 255.0).round() as u8;
                pixels.push(255);
                pixels.push(255);
                pixels.push(255);
                pixels.push(a);
            }
        }
        return ColorImage::from_rgba_unmultiplied([sz, sz], &pixels);
    }

    let stroke_w = 1.9_f32;
    let half_sw = stroke_w * 0.5;

    let poly = match kind {
        HubGlyphKind::HomeShell => Some((build_home_shell_pts(), true)),
        HubGlyphKind::Gamepad => Some((build_gamepad_pts(), true)),
        _ => None,
    };

    for y in 0..sz {
        let vy = (y as f32 + 0.5) * scale;
        for x in 0..sz {
            let vx = (x as f32 + 0.5) * scale;
            let sdf_vb = match kind {
                HubGlyphKind::HomeShell | HubGlyphKind::Gamepad => {
                    let (ref pts, closed) = poly.as_ref().unwrap();
                    sd_polyline_dist(vx, vy, pts, *closed) - half_sw
                }
                HubGlyphKind::HomeArrowUp => {
                    // Drawn at 0.62x inside the house; compensate stroke width (1.85 / 0.62 ~= 2.95)
                    // so the arrow line weight matches the house shell exactly.
                    let arrow_half_sw = 2.95_f32 * 0.5;
                    let d_stem = sd_segment(vx, vy, 12.0, 16.8, 12.0, 7.8);
                    let d_l = sd_segment(vx, vy, 7.6, 12.0, 12.0, 7.6);
                    let d_r = sd_segment(vx, vy, 16.4, 12.0, 12.0, 7.6);
                    d_stem.min(d_l).min(d_r) - arrow_half_sw
                }
                HubGlyphKind::Gear => {
                    // Fluent Minimal rounded hexagon nut with crisp circular center bore.
                    let d_hex = (sd_hexagon_pointy(vx - 12.0, vy - 12.0, 5.75) - 1.65).abs();
                    let d_bore = ((vx - 12.0).hypot(vy - 12.0) - 3.05).abs();
                    d_hex.min(d_bore) - half_sw
                }
                HubGlyphKind::DesktopDots => {
                    // Clean 2x2 grid of filled circles for the floating "Return to Koko" button.
                    let r = 2.4_f32;
                    let d0 = (vx - 8.25).hypot(vy - 8.25);
                    let d1 = (vx - 15.75).hypot(vy - 8.25);
                    let d2 = (vx - 8.25).hypot(vy - 15.75);
                    let d3 = (vx - 15.75).hypot(vy - 15.75);
                    d0.min(d1).min(d2).min(d3) - r
                }
                HubGlyphKind::CircleMask => unreachable!(),
            };
            let dist_px = sdf_vb * inv_scale;
            let cov = (0.5 - dist_px).clamp(0.0, 1.0);
            let a = (cov * 255.0).round() as u8;
            pixels.push(255);
            pixels.push(255);
            pixels.push(255);
            pixels.push(a);
        }
    }

    ColorImage::from_rgba_unmultiplied([sz, sz], &pixels)
}
