use crate::theme::WeatherScene;
use egui::{Color32, Pos2, Rect, Stroke, Vec2};
use std::f32::consts::{FRAC_PI_2, FRAC_PI_3, PI, TAU};

pub struct WeatherFxParams {
    pub scene: WeatherScene,
    pub t: f32,
    pub wind_kmh: f32,
    pub humidity: f32,
    pub motion: bool,
    pub lightweight: bool,
    pub overlay_only: bool,
}

/// Renders physically-inspired, multi-layered 60fps 3D perspective + vector weather effects.
/// Returns `true` when continuous VSync animation frames should be requested.
pub fn draw_weather_effects(painter: &egui::Painter, rect: Rect, p: &WeatherFxParams) -> bool {
    let alpha_scale = if p.overlay_only { 0.68_f32 } else { 1.0_f32 };
    match p.scene {
        WeatherScene::Rain => {
            draw_rain_or_storm(painter, rect, p, false, alpha_scale);
            true
        }
        WeatherScene::Storm => {
            draw_rain_or_storm(painter, rect, p, true, alpha_scale);
            true
        }
        WeatherScene::Snow => {
            draw_snow(painter, rect, p, alpha_scale);
            true
        }
        WeatherScene::ClearDay => {
            draw_clear_day(painter, rect, p, alpha_scale);
            p.motion
        }
        WeatherScene::Golden => {
            draw_golden_hour(painter, rect, p, alpha_scale);
            p.motion
        }
        WeatherScene::Cloudy => {
            draw_cloudy(painter, rect, p, alpha_scale);
            p.motion
        }
        WeatherScene::Fog => {
            draw_fog(painter, rect, p, alpha_scale);
            p.motion
        }
        WeatherScene::ClearNight | WeatherScene::LiveEarth => {
            draw_night_sky(painter, rect, p, alpha_scale);
            p.motion
        }
        _ => false,
    }
}

// =============================================================================
// 3D Vector Math, Perspective Camera & Deterministic Hashes
// =============================================================================

#[derive(Clone, Copy, Debug)]
struct Vec3 {
    x: f32,
    y: f32,
    z: f32,
}

impl Vec3 {
    #[inline]
    const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    #[inline]
    fn add(self, o: Self) -> Self {
        Self::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }

    #[inline]
    fn scale(self, s: f32) -> Self {
        Self::new(self.x * s, self.y * s, self.z * s)
    }

    #[inline]
    fn rotate_euler(self, rx: f32, ry: f32, rz: f32) -> Self {
        // Rotate around X
        let (sx, cx) = rx.sin_cos();
        let y1 = self.y * cx - self.z * sx;
        let z1 = self.y * sx + self.z * cx;
        // Rotate around Y
        let (sy, cy) = ry.sin_cos();
        let x2 = self.x * cy + z1 * sy;
        let z2 = -self.x * sy + z1 * cy;
        // Rotate around Z
        let (sz, cz) = rz.sin_cos();
        let x3 = x2 * cz - y1 * sz;
        let y3 = x2 * sz + y1 * cz;
        Self::new(x3, y3, z2)
    }
}

#[derive(Clone, Copy)]
struct Camera3D {
    sway_x: f32,
    sway_y: f32,
    focal: f32,
}

impl Camera3D {
    fn new(t: f32, motion: bool) -> Self {
        if motion {
            Self {
                sway_x: (t * 0.045).sin() * 0.015,
                sway_y: (t * 0.032 + 0.7).cos() * 0.009,
                focal: 1.35,
            }
        } else {
            Self {
                sway_x: 0.0,
                sway_y: 0.0,
                focal: 1.35,
            }
        }
    }

    #[inline]
    fn project(&self, pos: Vec3, rect: Rect) -> Option<(Pos2, f32)> {
        if pos.z <= 0.15 {
            return None;
        }
        let inv_z = self.focal / pos.z;
        let unit = rect.height().max(1.0) * 0.52;
        let sx = rect.center().x + (pos.x - self.sway_x) * inv_z * unit;
        let sy = rect.center().y - (pos.y - self.sway_y) * inv_z * unit;
        Some((Pos2::new(sx, sy), inv_z))
    }

    #[inline]
    fn depth_fog(z: f32, z_near: f32, z_far: f32) -> f32 {
        let f = ((z - z_near) / (z_far - z_near).max(0.01)).clamp(0.0, 1.0);
        1.0 - f * 0.82
    }
}

#[inline]
fn hash11(mut n: u32) -> f32 {
    n = n.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
    let word = ((n >> ((n >> 28).wrapping_add(4))) ^ n).wrapping_mul(277_803_737);
    let res = (word >> 22) ^ word;
    (res & 0x00FF_FFFF) as f32 / 16_777_215.0
}

#[inline]
fn hash21(idx: u32) -> (f32, f32) {
    (
        hash11(idx.wrapping_mul(16_645_25).wrapping_add(1)),
        hash11(idx.wrapping_mul(2_269_547).wrapping_add(97)),
    )
}

#[inline]
fn scale_a(a: u8, factor: f32) -> u8 {
    ((a as f32) * factor).clamp(0.0, 255.0) as u8
}

#[inline]
fn rgba(r: u8, g: u8, b: u8, a: u8, scale: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(r, g, b, scale_a(a, scale))
}

#[inline]
fn lerp_col(a: Color32, b: Color32, t: f32) -> Color32 {
    let k = t.clamp(0.0, 1.0);
    let inv = 1.0 - k;
    Color32::from_rgba_unmultiplied(
        (a.r() as f32 * inv + b.r() as f32 * k) as u8,
        (a.g() as f32 * inv + b.g() as f32 * k) as u8,
        (a.b() as f32 * inv + b.b() as f32 * k) as u8,
        (a.a() as f32 * inv + b.a() as f32 * k) as u8,
    )
}

fn wind_gust(t: f32, wind_kmh: f32) -> f32 {
    let base = (wind_kmh / 35.0).clamp(0.25, 2.2);
    let surge = 0.72
        + 0.22 * (t * 0.09).sin()
        + 0.14 * (t * 0.28 + 1.3).sin()
        + 0.08 * (t * 0.65 + 2.7).cos();
    base * surge
}

// =============================================================================
// Smooth GPU Vertex-Mesh, 3D-Shaded & Geometric Vector Primitives
// =============================================================================

fn draw_radial_glow(
    p: &egui::Painter,
    center: Pos2,
    rx: f32,
    ry: f32,
    inner: Color32,
    segs: usize,
) {
    if inner.a() == 0 || rx <= 0.5 || ry <= 0.5 {
        return;
    }
    let outer = Color32::from_rgba_unmultiplied(inner.r(), inner.g(), inner.b(), 0);
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(center, inner);
    for i in 0..segs {
        let ang = (i as f32 / segs as f32) * TAU;
        mesh.colored_vertex(
            Pos2::new(center.x + ang.cos() * rx, center.y + ang.sin() * ry),
            outer,
        );
    }
    let n = segs as u32;
    for i in 0..n {
        mesh.add_triangle(0, 1 + i, 1 + ((i + 1) % n));
    }
    p.add(egui::Shape::mesh(mesh));
}

fn draw_3d_shaded_lobe(
    p: &egui::Painter,
    center: Pos2,
    rx: f32,
    ry: f32,
    light_dir: Vec2,
    lit_col: Color32,
    mid_col: Color32,
    shadow_col: Color32,
    segs: usize,
) {
    if rx <= 1.0 || ry <= 1.0 || (lit_col.a() == 0 && mid_col.a() == 0 && shadow_col.a() == 0) {
        return;
    }
    let ldir = if light_dir.length_sq() > 0.0001 {
        light_dir.normalized()
    } else {
        Vec2::new(-0.45, -0.89)
    };
    let peak = center + Vec2::new(ldir.x * rx * 0.24, ldir.y * ry * 0.24);
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(peak, lit_col); // 0: offset lit core

    // Inner-mid shaded ring (indices 1..=segs)
    for i in 0..segs {
        let ang = (i as f32 / segs as f32) * TAU;
        let nx = ang.cos();
        let ny = ang.sin();
        let ndotl = (nx * ldir.x + ny * ldir.y) * 0.5 + 0.5;
        let ring_col = if ndotl > 0.55 {
            lerp_col(mid_col, lit_col, (ndotl - 0.55) / 0.45 * 0.55)
        } else {
            lerp_col(shadow_col, mid_col, ndotl / 0.55)
        };
        mesh.colored_vertex(
            Pos2::new(center.x + nx * rx * 0.62, center.y + ny * ry * 0.62),
            ring_col,
        );
    }

    // Feathered zero-alpha outer boundary (indices segs+1..=2*segs)
    for i in 0..segs {
        let ang = (i as f32 / segs as f32) * TAU;
        let nx = ang.cos();
        let ny = ang.sin();
        let ndotl = (nx * ldir.x + ny * ldir.y) * 0.5 + 0.5;
        let base_c = lerp_col(shadow_col, lit_col, ndotl);
        let zero_c = Color32::from_rgba_unmultiplied(base_c.r(), base_c.g(), base_c.b(), 0);
        mesh.colored_vertex(Pos2::new(center.x + nx * rx, center.y + ny * ry), zero_c);
    }

    let n = segs as u32;
    for i in 0..n {
        let next = (i + 1) % n;
        let i0 = 1 + i;
        let i1 = 1 + next;
        let o0 = 1 + n + i;
        let o1 = 1 + n + next;
        mesh.add_triangle(0, i0, i1);
        mesh.add_triangle(i0, o0, o1);
        mesh.add_triangle(i0, o1, i1);
    }
    p.add(egui::Shape::mesh(mesh));
}

#[allow(clippy::too_many_arguments)]
fn draw_3d_cloud_volume(
    p: &egui::Painter,
    cam: Camera3D,
    rect: Rect,
    pos3: Vec3,
    scale3: f32,
    light_dir: Vec2,
    top_col: Color32,
    mid_col: Color32,
    belly_col: Color32,
    segs: usize,
) {
    // 5 3D lobes with (dx, dy, dz, rx, ry, is_upper) sorted back-to-front by z
    let raw_lobes = [
        (-0.48_f32, -0.02_f32, 0.28_f32, 0.54_f32, 0.25_f32, false),
        (0.46, -0.04, 0.22, 0.52, 0.24, false),
        (-0.26, 0.08, 0.05, 0.44, 0.28, true),
        (0.28, 0.06, -0.04, 0.42, 0.26, true),
        (0.0, 0.14, -0.14, 0.56, 0.34, true),
    ];
    let mut order = [0usize, 1, 2, 3, 4];
    order.sort_by(|&a, &b| {
        let za = pos3.z + raw_lobes[a].2 * scale3;
        let zb = pos3.z + raw_lobes[b].2 * scale3;
        zb.partial_cmp(&za).unwrap_or(std::cmp::Ordering::Equal)
    });

    let unit = rect.height().max(1.0) * 0.52;
    for idx in order {
        let (dx, dy, dz, rx3, ry3, is_upper) = raw_lobes[idx];
        let wp = pos3.add(Vec3::new(dx * scale3, dy * scale3, dz * scale3));
        if let Some((sc, inv_z)) = cam.project(wp, rect) {
            let rx = rx3 * scale3 * inv_z * unit;
            let ry = ry3 * scale3 * inv_z * unit;
            if sc.x + rx < rect.left() - 80.0
                || sc.x - rx > rect.right() + 80.0
                || sc.y + ry < rect.top() - 80.0
                || sc.y - ry > rect.bottom() + 80.0
            {
                continue;
            }
            let (lit, mid, shd) = if is_upper {
                (top_col, mid_col, belly_col)
            } else {
                (mid_col, belly_col, belly_col)
            };
            draw_3d_shaded_lobe(p, sc, rx, ry, light_dir, lit, mid, shd, segs);
        }
    }
}

fn draw_3d_dendritic_snowflake(
    p: &egui::Painter,
    cam: Camera3D,
    rect: Rect,
    pos3: Vec3,
    rot: Vec3,
    radius3: f32,
    col: Color32,
) {
    if col.a() == 0 {
        return;
    }
    let Some((_, inv_z)) = cam.project(pos3, rect) else {
        return;
    };
    let sw = (0.75 + inv_z * 0.85).clamp(0.6, 2.2);
    let stroke = Stroke::new(sw, col);

    let xform = |local: Vec3| -> Option<Pos2> {
        let wp = pos3.add(local.rotate_euler(rot.x, rot.y, rot.z));
        cam.project(wp, rect).map(|(pt, _)| pt)
    };

    let Some(center_2d) = cam.project(pos3, rect).map(|(pt, _)| pt) else {
        return;
    };

    // Crisp 6-arm dendritic crystal arms + 2 tiers of +/-60° angled barbs + hex center ring
    let mut hex_pts = [Pos2::ZERO; 6];
    let mut hex_len = 0usize;
    for k in 0..6 {
        let ang = k as f32 * FRAC_PI_3;
        let dir = Vec3::new(ang.cos(), ang.sin(), 0.0);
        if let Some(hpt) = xform(dir.scale(radius3 * 0.19)) {
            hex_pts[hex_len] = hpt;
            hex_len += 1;
        }
        if let Some(tip) = xform(dir.scale(radius3)) {
            p.line_segment([center_2d, tip], stroke);
        }

        // Two tiers of symmetric crystal barbs
        for &(t_frac, barb_frac) in &[(0.45_f32, 0.28_f32), (0.74_f32, 0.18_f32)] {
            let root3 = dir.scale(radius3 * t_frac);
            if let Some(root_2d) = xform(root3) {
                for sign in [-1.0_f32, 1.0_f32] {
                    let b_ang = ang + sign * FRAC_PI_3;
                    let b_tip3 = root3.add(Vec3::new(
                        b_ang.cos() * radius3 * barb_frac,
                        b_ang.sin() * radius3 * barb_frac,
                        0.0,
                    ));
                    if let Some(b_tip_2d) = xform(b_tip3) {
                        p.line_segment([root_2d, b_tip_2d], stroke);
                    }
                }
            }
        }
    }
    if hex_len == 6 {
        let hex_stroke = Stroke::new(sw * 0.85, col);
        for k in 0..6 {
            p.line_segment([hex_pts[k], hex_pts[(k + 1) % 6]], hex_stroke);
        }
    }
}

fn draw_3d_ground_ring(
    p: &egui::Painter,
    cam: Camera3D,
    rect: Rect,
    pos3: Vec3,
    radius3: f32,
    col: Color32,
    stroke_w: f32,
) {
    if col.a() == 0 {
        return;
    }
    const SEGS: usize = 16;
    let mut pts = [Pos2::ZERO; SEGS];
    let mut count = 0usize;
    for i in 0..SEGS {
        let a = (i as f32 / SEGS as f32) * TAU;
        let wp = Vec3::new(pos3.x + a.cos() * radius3, pos3.y, pos3.z + a.sin() * radius3);
        if let Some((pt, _)) = cam.project(wp, rect) {
            pts[count] = pt;
            count += 1;
        }
    }
    if count >= 8 {
        let stroke = Stroke::new(stroke_w, col);
        for i in 0..count {
            p.line_segment([pts[i], pts[(i + 1) % count]], stroke);
        }
    }
}

fn draw_vector_teardrop(
    p: &egui::Painter,
    center: Pos2,
    r: f32,
    tilt_rad: f32,
    fill: Color32,
    rim: Color32,
    highlight: Color32,
) {
    if r <= 0.5 {
        return;
    }
    let segs = 18usize;
    let (st, ct) = tilt_rad.sin_cos();
    let rot_pt = |lx: f32, ly: f32| -> Pos2 {
        Pos2::new(center.x + lx * ct - ly * st, center.y + lx * st + ly * ct)
    };

    // Smooth parametric teardrop: pointed tip at top (-1.45*r), rounded bulb at bottom (+0.95*r)
    let mut pts = Vec::with_capacity(segs);
    for i in 0..segs {
        let u = (i as f32 / segs as f32) * TAU;
        let s = u.sin();
        let c = u.cos();
        // Sharpen upper half (c < 0) into a droplet tip
        let pinch = 0.5 + 0.5 * (u * 0.5).sin().abs().powf(0.85);
        let lx = s * r * 0.86 * (0.42 + 0.58 * pinch);
        let ly = -c * r * 1.15 - (1.0 - c) * r * 0.14;
        pts.push(rot_pt(lx, ly));
    }

    if fill.a() > 0 {
        let hub = rot_pt(0.0, r * 0.25);
        let mut mesh = egui::Mesh::default();
        mesh.colored_vertex(hub, fill);
        for &pt in &pts {
            mesh.colored_vertex(pt, fill);
        }
        let n = pts.len() as u32;
        for i in 0..n {
            mesh.add_triangle(0, 1 + i, 1 + ((i + 1) % n));
        }
        p.add(egui::Shape::mesh(mesh));
    }
    if rim.a() > 0 {
        p.add(egui::Shape::closed_line(pts, Stroke::new((r * 0.16).clamp(0.7, 1.5), rim)));
    }
    if highlight.a() > 0 {
        p.circle_filled(
            rot_pt(-r * 0.24, r * 0.18),
            (r * 0.23).max(0.75),
            highlight,
        );
    }
}

fn draw_vector_crescent_moon(
    p: &egui::Painter,
    center: Pos2,
    r: f32,
    lit_col: Color32,
    dim_col: Color32,
    glow_col: Color32,
) {
    if r <= 1.0 {
        return;
    }
    if glow_col.a() > 0 {
        draw_radial_glow(p, center, r * 3.4, r * 3.4, glow_col, 18);
    }
    // Geometric vector crescent lune strip: outer limb arc + inner terminator ellipse arc
    let steps = 24usize;
    let tilt = -0.45_f32;
    let (st, ct) = tilt.sin_cos();
    let rot_pt = |lx: f32, ly: f32| -> Pos2 {
        Pos2::new(center.x + lx * ct - ly * st, center.y + lx * st + ly * ct)
    };

    let mut mesh = egui::Mesh::default();
    for i in 0..=steps {
        let f = i as f32 / steps as f32;
        // Theta spans bottom cusp (+PI/2) around sunlit left limb (PI) to top cusp (3*PI/2)
        let theta = FRAC_PI_2 + f * PI;
        let x_out = theta.cos() * r;
        let y = theta.sin() * r;
        // Terminator ellipse bends slightly toward center to sculpt a true 3D lit crescent
        let x_in = theta.cos() * (r * 0.34);
        let tip_fade = (f * PI).sin().powf(0.45);
        let c_out = Color32::from_rgba_unmultiplied(
            lit_col.r(),
            lit_col.g(),
            lit_col.b(),
            (lit_col.a() as f32 * (0.55 + 0.45 * tip_fade)) as u8,
        );
        let c_in = Color32::from_rgba_unmultiplied(
            dim_col.r(),
            dim_col.g(),
            dim_col.b(),
            (dim_col.a() as f32 * tip_fade) as u8,
        );
        mesh.colored_vertex(rot_pt(x_out, y), c_out);
        mesh.colored_vertex(rot_pt(x_in, y), c_in);
    }
    for i in 0..(steps as u32) {
        let k = i * 2;
        mesh.add_triangle(k, k + 1, k + 3);
        mesh.add_triangle(k, k + 3, k + 2);
    }
    p.add(egui::Shape::mesh(mesh));
}

fn draw_vector_hexagon_flare(
    p: &egui::Painter,
    center: Pos2,
    r: f32,
    rot: f32,
    fill: Color32,
    edge_col: Color32,
) {
    if r <= 1.0 || (fill.a() == 0 && edge_col.a() == 0) {
        return;
    }
    let mut pts = Vec::with_capacity(6);
    for k in 0..6 {
        let a = rot + k as f32 * FRAC_PI_3;
        pts.push(Pos2::new(center.x + a.cos() * r, center.y + a.sin() * r));
    }
    p.add(egui::Shape::convex_polygon(
        pts,
        fill,
        Stroke::new(0.9_f32, edge_col),
    ));
}

fn draw_vector_bird_3d(
    p: &egui::Painter,
    cam: Camera3D,
    rect: Rect,
    pos3: Vec3,
    wing_phase: f32,
    span3: f32,
    col: Color32,
) {
    if col.a() == 0 {
        return;
    }
    let flap = wing_phase.sin();
    let lift_mid = flap * span3 * 0.24 + span3 * 0.08;
    let lift_tip = flap * span3 * 0.40 - span3 * 0.04;
    let pts3 = [
        Vec3::new(-span3, lift_tip, -span3 * 0.08),
        Vec3::new(-span3 * 0.48, lift_mid, 0.0),
        Vec3::new(0.0, 0.0, span3 * 0.05),
        Vec3::new(span3 * 0.48, lift_mid, 0.0),
        Vec3::new(span3, lift_tip, -span3 * 0.08),
    ];
    let mut pts2 = [Pos2::ZERO; 5];
    let mut count = 0usize;
    let mut avg_inv_z = 0.35_f32;
    for lp in pts3 {
        if let Some((pt, inv_z)) = cam.project(pos3.add(lp), rect) {
            pts2[count] = pt;
            count += 1;
            avg_inv_z = inv_z;
        }
    }
    if count == 5 {
        let sw = (1.1 + avg_inv_z * 1.1).clamp(1.0, 2.4);
        let stroke = Stroke::new(sw, col);
        for k in 0..4 {
            p.line_segment([pts2[k], pts2[k + 1]], stroke);
        }
    }
}

fn draw_tapered_streak(
    p: &egui::Painter,
    head: Pos2,
    tail: Pos2,
    half_w_head: f32,
    half_w_tail: f32,
    col_head: Color32,
    col_tail: Color32,
) {
    let delta = head - tail;
    let len = delta.length();
    if len < 0.5 || (col_head.a() == 0 && col_tail.a() == 0) {
        return;
    }
    let dir = delta / len;
    let perp = Vec2::new(-dir.y, dir.x);
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(head + perp * half_w_head, col_head);
    mesh.colored_vertex(head - perp * half_w_head, col_head);
    mesh.colored_vertex(tail - perp * half_w_tail, col_tail);
    mesh.colored_vertex(tail + perp * half_w_tail, col_tail);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    p.add(egui::Shape::mesh(mesh));
}

fn draw_light_shaft(
    p: &egui::Painter,
    origin: Pos2,
    angle_rad: f32,
    length: f32,
    half_w_near: f32,
    half_w_far: f32,
    col: Color32,
) {
    if col.a() == 0 {
        return;
    }
    let dir = Vec2::new(angle_rad.cos(), angle_rad.sin());
    let perp = Vec2::new(-dir.y, dir.x);
    let peak_center = origin + dir * (length * 0.14);
    let far_center = origin + dir * length;
    let half_w_peak = half_w_near + (half_w_far - half_w_near) * 0.14;
    let zero = Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 0);

    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(origin - perp * half_w_near, zero);
    mesh.colored_vertex(origin, zero);
    mesh.colored_vertex(origin + perp * half_w_near, zero);

    mesh.colored_vertex(peak_center - perp * half_w_peak, zero);
    mesh.colored_vertex(peak_center, col);
    mesh.colored_vertex(peak_center + perp * half_w_peak, zero);

    mesh.colored_vertex(far_center - perp * half_w_far, zero);
    mesh.colored_vertex(far_center, zero);
    mesh.colored_vertex(far_center + perp * half_w_far, zero);

    for row in 0..2u32 {
        let r0 = row * 3;
        let r1 = r0 + 3;
        mesh.add_triangle(r0, r0 + 1, r1 + 1);
        mesh.add_triangle(r0, r1 + 1, r1);
        mesh.add_triangle(r0 + 1, r0 + 2, r1 + 2);
        mesh.add_triangle(r0 + 1, r1 + 2, r1 + 1);
    }
    p.add(egui::Shape::mesh(mesh));
}

fn draw_soft_curtain(
    p: &egui::Painter,
    top_center: Pos2,
    bot_center: Pos2,
    half_w_top: f32,
    half_w_bot: f32,
    col_mid: Color32,
) {
    if col_mid.a() == 0 {
        return;
    }
    let delta = bot_center - top_center;
    if delta.length() < 1.0 {
        return;
    }
    let dir = delta.normalized();
    let perp = Vec2::new(-dir.y, dir.x);
    let mid_center = top_center + delta * 0.48;
    let half_w_mid = (half_w_top + half_w_bot) * 0.5;
    let zero = Color32::from_rgba_unmultiplied(col_mid.r(), col_mid.g(), col_mid.b(), 0);

    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(top_center - perp * half_w_top, zero);
    mesh.colored_vertex(top_center, zero);
    mesh.colored_vertex(top_center + perp * half_w_top, zero);
    mesh.colored_vertex(mid_center - perp * half_w_mid, zero);
    mesh.colored_vertex(mid_center, col_mid);
    mesh.colored_vertex(mid_center + perp * half_w_mid, zero);
    mesh.colored_vertex(bot_center - perp * half_w_bot, zero);
    mesh.colored_vertex(bot_center, zero);
    mesh.colored_vertex(bot_center + perp * half_w_bot, zero);

    for &(a, b, c) in &[
        (0, 1, 4),
        (0, 4, 3),
        (1, 2, 5),
        (1, 5, 4),
        (3, 4, 7),
        (3, 7, 6),
        (4, 5, 8),
        (4, 8, 7),
    ] {
        mesh.add_triangle(a, b, c);
    }
    p.add(egui::Shape::mesh(mesh));
}

// =============================================================================
// 1. Rain & Thunderstorm (3D Cloud Deck, 3D Rain Frustum, Ground Ripples, 3D Bolts, Vector Teardrops)
// =============================================================================

fn draw_rain_or_storm(
    p: &egui::Painter,
    rect: Rect,
    params: &WeatherFxParams,
    is_storm: bool,
    scale: f32,
) {
    let t = params.t;
    let w = rect.width().max(1.0);
    let h = rect.height().max(1.0);
    let cam = Camera3D::new(t, params.motion);
    let eff_wind = if is_storm {
        params.wind_kmh.max(36.0)
    } else {
        params.wind_kmh.max(12.0)
    };
    let gust = wind_gust(t, eff_wind);
    let slant = if is_storm {
        0.24 + gust * 0.11
    } else {
        0.13 + gust * 0.08
    };

    // Lightning state computed first so 3D storm clouds illuminate dynamically
    let mut strike_pulse = 0.0_f32;
    let mut strike_bucket = 0u32;
    if is_storm {
        strike_bucket = (t / 5.8).floor() as u32;
        let local_t = t - (strike_bucket as f32) * 5.8;
        let strike_offset = 1.2 + hash11(strike_bucket.wrapping_mul(31) + 7) * 3.1;
        let dt = local_t - strike_offset;
        if (0.0..0.38).contains(&dt) {
            strike_pulse = if dt < 0.075 {
                1.0 - (dt / 0.075) * 0.35
            } else if (0.12..0.22).contains(&dt) {
                (1.0 - (dt - 0.12) / 0.10).powf(0.7) * 0.92
            } else if (0.26..0.34).contains(&dt) {
                (1.0 - (dt - 0.26) / 0.08) * 0.55
            } else {
                0.0
            };
        }
    }

    // Back-to-front sorted 3D volumetric storm cloud deck overhead
    if !params.overlay_only {
        let deck_n = if params.lightweight { 3 } else { 5 };
        let mut clouds = [(0.0_f32, 0usize); 7];
        for (i, slot) in clouds[..deck_n].iter_mut().enumerate() {
            let z = 2.4 + (i as f32 / (deck_n - 1).max(1) as f32) * 2.8;
            *slot = (z, i);
        }
        clouds[..deck_n].sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));

        for &(z, i) in &clouds[..deck_n] {
            let fi = i as f32;
            let x_span = 4.6_f32;
            let x = ((fi * 1.17 + t * 0.018 * (1.0 + gust * 0.25)).rem_euclid(x_span)) - x_span * 0.5;
            let fog = Camera3D::depth_fog(z, 2.0, 6.2);
            let flash_boost = strike_pulse * 55.0;
            let top_c = rgba(
                (if is_storm { 58.0 } else { 88.0 } + flash_boost * 0.8) as u8,
                (if is_storm { 72.0 } else { 108.0 } + flash_boost * 0.9) as u8,
                (if is_storm { 104.0 } else { 138.0 } + flash_boost * 1.1) as u8,
                ((if is_storm { 68.0 } else { 48.0 }) * fog) as u8,
                scale,
            );
            let mid_c = rgba(
                (if is_storm { 34.0 } else { 52.0 } + flash_boost * 0.9) as u8,
                (if is_storm { 42.0 } else { 66.0 } + flash_boost * 1.0) as u8,
                (if is_storm { 68.0 } else { 92.0 } + flash_boost * 1.3) as u8,
                ((if is_storm { 78.0 } else { 56.0 }) * fog) as u8,
                scale,
            );
            let bel_c = rgba(
                (if is_storm { 20.0 } else { 32.0 } + flash_boost) as u8,
                (if is_storm { 26.0 } else { 42.0 } + flash_boost * 1.1) as u8,
                (if is_storm { 46.0 } else { 64.0 } + flash_boost * 1.4) as u8,
                ((if is_storm { 88.0 } else { 62.0 }) * fog) as u8,
                scale,
            );
            draw_3d_cloud_volume(
                p,
                cam,
                rect,
                Vec3::new(x * (z * 0.36), 0.72 + (i % 2) as f32 * 0.18, z),
                0.78 + (i % 3) as f32 * 0.16,
                Vec2::new(0.2, if strike_pulse > 0.05 { 0.8 } else { -0.85 }),
                top_c,
                mid_c,
                bel_c,
                10,
            );
        }
    }

    // Softly feathered diagonal rain-curtain sheets
    let curtain_count = if params.lightweight { 2 } else { 4 };
    for i in 0..curtain_count {
        let fi = i as f32;
        let phase = (t * (0.016 + fi * 0.006) + hash11(i as u32 + 11)).fract();
        let x0 = rect.left() - w * 0.15 + phase * (w * 1.3);
        let top_p = Pos2::new(x0, rect.top() - 30.0);
        let bot_p = Pos2::new(x0 - h * slant, rect.bottom() + 30.0);
        let c = rgba(185, 212, 245, if is_storm { 26 } else { 19 }, scale);
        draw_soft_curtain(p, top_p, bot_p, w * 0.14, w * 0.20, c);
    }

    // 3D Jagged Forked Lightning Bolts (Storm only)
    if is_storm && strike_pulse > 0.02 {
        let bx = -1.2 + hash11(strike_bucket.wrapping_mul(97) + 3) * 2.4;
        let bz = 2.0 + hash11(strike_bucket.wrapping_mul(19) + 1) * 1.8;
        if let Some((flash_2d, _)) = cam.project(Vec3::new(bx, 0.85, bz), rect) {
            draw_radial_glow(
                p,
                flash_2d,
                w * 0.34,
                h * 0.22,
                rgba(195, 215, 255, (strike_pulse * 115.0) as u8, scale),
                16,
            );
        }
        p.rect_filled(
            rect,
            0.0,
            rgba(210, 228, 255, (strike_pulse * 32.0) as u8, scale),
        );

        let segs = 11usize;
        let mut pts3 = Vec::with_capacity(segs + 1);
        let mut cx = bx;
        let mut cz = bz;
        let reach_y = 1.35 + hash11(strike_bucket.wrapping_mul(13) + 5) * 0.65;
        pts3.push(Vec3::new(cx, 1.05, cz));
        for s_i in 1..=segs {
            let f = s_i as f32 / segs as f32;
            cx += (hash11(strike_bucket * 100 + s_i as u32) - 0.5) * 0.26;
            cz += (hash11(strike_bucket * 140 + s_i as u32) - 0.5) * 0.22;
            pts3.push(Vec3::new(cx, 1.05 - reach_y * f, cz.max(0.9)));
        }

        let proj_poly = |src: &[Vec3]| -> Vec<Pos2> {
            src.iter().filter_map(|&v| cam.project(v, rect).map(|(pt, _)| pt)).collect()
        };
        let main_2d = proj_poly(&pts3);
        let glow_c = rgba(130, 175, 255, (strike_pulse * 75.0) as u8, scale);
        let mid_c = rgba(195, 225, 255, (strike_pulse * 185.0) as u8, scale);
        let core_c = rgba(255, 255, 255, (strike_pulse * 245.0) as u8, scale);

        for &b_idx in &[3usize, 6usize] {
            if let Some(&root) = pts3.get(b_idx) {
                let sign = if hash11(strike_bucket * 29 + b_idx as u32) > 0.5 { 1.0 } else { -1.0 };
                let mut b3 = vec![root];
                let mut cur = root;
                for k in 1..=4 {
                    cur.x += sign * (0.08 + hash11(strike_bucket * 71 + k * 7) * 0.13);
                    cur.y -= 0.12 + hash11(strike_bucket * 53 + k * 11) * 0.10;
                    cur.z += (hash11(strike_bucket * 37 + k * 5) - 0.5) * 0.16;
                    b3.push(cur);
                }
                let b2 = proj_poly(&b3);
                if b2.len() >= 2 {
                    p.add(egui::Shape::line(b2.clone(), Stroke::new(5.5_f32, glow_c)));
                    p.add(egui::Shape::line(b2, Stroke::new(1.3_f32, core_c)));
                }
            }
        }
        if main_2d.len() >= 2 {
            p.add(egui::Shape::line(main_2d.clone(), Stroke::new(9.5_f32, glow_c)));
            p.add(egui::Shape::line(main_2d.clone(), Stroke::new(3.6_f32, mid_c)));
            p.add(egui::Shape::line(main_2d, Stroke::new(1.5_f32, core_c)));
        }
    }

    // 3D Frustum Falling Rain (~110 drops full / ~50 lightweight)
    let rain_n = if params.lightweight {
        if is_storm { 56 } else { 44 }
    } else if is_storm {
        125
    } else {
        102
    };
    let speed_mul = if is_storm { 1.32 } else { 1.0 };
    for i in 0..rain_n {
        let (rx, ry) = hash21(i as u32 + 1000);
        let rz = hash11(i as u32 + 2400);
        let z = 0.65 + rz * 4.85;
        let fog = Camera3D::depth_fog(z, 0.65, 5.5);
        let fall_spd = (1.15 + ry * 0.65) * speed_mul;
        let span_y = 2.6;
        let y_top = 1.35 - ((ry * 2.0 + t * fall_spd).rem_euclid(span_y));
        let half_x = z * 1.35 + 0.4;
        let x_w = ((rx * 2.0 - 1.0) * half_x - t * slant * fall_spd * 0.45)
            .rem_euclid(half_x * 2.0)
            - half_x;

        let len3 = (0.14 + (1.0 - rz) * 0.14) * speed_mul;
        let p_tail = Vec3::new(x_w, y_top, z);
        let p_head = Vec3::new(x_w - len3 * slant, y_top - len3, z);
        if let (Some((h2, inv_z)), Some((t2, _))) =
            (cam.project(p_head, rect), cam.project(p_tail, rect))
        {
            if h2.y < rect.top() - 40.0 || t2.y > rect.bottom() + 40.0 {
                continue;
            }
            let hw = (0.42 + inv_z * 0.55).clamp(0.45, 1.85);
            let alpha = ((if is_storm { 170.0 } else { 145.0 }) * fog).clamp(18.0, 185.0) as u8;
            draw_tapered_streak(
                p,
                h2,
                t2,
                hw,
                hw * 0.22,
                rgba(212, 234, 255, alpha, scale),
                Color32::from_rgba_unmultiplied(180, 215, 250, 0),
            );
        }
    }

    // 3D Perspective Ground Splash Ripples + Micro-Droplets on Virtual Ground Plane (y = -0.94)
    let splash_n = if params.lightweight { 5 } else { 10 };
    for i in 0..splash_n {
        let phase = (t * (0.85 + hash11(i as u32 + 50) * 0.55) + hash11(i as u32 + 70)).fract();
        let gz = 1.4 + hash11(i as u32 + 90) * 2.4;
        let gx = (hash11(i as u32 + 110) * 2.0 - 1.0) * (gz * 0.85);
        let gpos = Vec3::new(gx, -0.94, gz);
        if phase < 0.55 {
            let f = phase / 0.55;
            let r3 = 0.02 + f * 0.13;
            let ring_a = ((1.0 - f) * 105.0 * Camera3D::depth_fog(gz, 1.2, 4.5)) as u8;
            draw_3d_ground_ring(
                p,
                cam,
                rect,
                gpos,
                r3,
                rgba(205, 232, 255, ring_a, scale),
                1.1,
            );
            if f < 0.72 {
                let bf = f / 0.72;
                let lift = (1.0 - (bf * 2.0 - 1.0).powi(2)) * 0.055;
                for side in [-1.0_f32, 1.0_f32] {
                    let drop3 = Vec3::new(gx + side * r3 * 0.45, gpos.y + lift, gz);
                    if let Some((pt, inv_z)) = cam.project(drop3, rect) {
                        p.circle_filled(
                            pt,
                            (0.8 + inv_z * 0.5).clamp(0.8, 1.6),
                            rgba(215, 238, 255, ring_a, scale),
                        );
                    }
                }
            }
        }
    }

    // Foreground Clinging & Sliding Vector Teardrop Glass Droplets
    let glass_n = if params.lightweight { 7 } else { 18 };
    let hum_boost = (params.humidity / 80.0).clamp(0.8, 1.25);
    for i in 0..glass_n {
        let (gx, gy) = hash21(i as u32 + 5000);
        let is_slider = i % 3 == 0;
        let base_x = rect.left() + (0.04 + gx * 0.92) * w;
        let (x, y, r) = if is_slider {
            let cyc = (t * (0.014 + (i % 4) as f32 * 0.005) + gy).fract();
            let wobble = (cyc * 26.0 + gx * 12.0).sin() * 2.6;
            let yy = rect.top() + (gy * 0.35 + cyc * 0.72) * h;
            let rr = (3.8 + hash11(i as u32 + 5200) * 2.8) * hum_boost;
            let trail_top = Pos2::new(base_x + wobble * 0.4, (yy - 32.0).max(rect.top()));
            draw_tapered_streak(
                p,
                Pos2::new(base_x + wobble, yy),
                trail_top,
                rr * 0.28,
                0.15,
                rgba(205, 228, 255, 20, scale),
                Color32::from_rgba_unmultiplied(190, 220, 250, 0),
            );
            (base_x + wobble, yy, rr)
        } else {
            let rr = (2.3 + hash11(i as u32 + 5300) * 2.6) * hum_boost;
            (base_x, rect.top() + (0.06 + gy * 0.86) * h, rr)
        };
        draw_vector_teardrop(
            p,
            Pos2::new(x, y),
            r,
            slant * 0.16,
            rgba(202, 228, 255, 30, scale),
            rgba(10, 18, 36, 72, scale),
            rgba(255, 255, 255, 170, scale),
        );
    }
}

// =============================================================================
// 2. Snowfall (3D Snow Frustum + Tumbling Dendritic Vector Crystal Flakes + Bokeh)
// =============================================================================

fn draw_snow(p: &egui::Painter, rect: Rect, params: &WeatherFxParams, scale: f32) {
    let t = params.t;
    let w = rect.width().max(1.0);
    let h = rect.height().max(1.0);
    let cam = Camera3D::new(t, params.motion);
    let gust = wind_gust(t, params.wind_kmh.max(8.0));

    // Soft winter twilight spindrift & corner frost vignette
    if !params.overlay_only {
        draw_radial_glow(
            p,
            Pos2::new(rect.center().x, rect.bottom() + h * 0.04),
            w * 0.78,
            h * 0.28,
            rgba(185, 212, 245, 34, scale),
            16,
        );
        for corner in [
            rect.left_top(),
            rect.right_top(),
            rect.left_bottom(),
            rect.right_bottom(),
        ] {
            draw_radial_glow(
                p,
                corner,
                w * 0.22,
                h * 0.22,
                rgba(210, 232, 255, 20, scale),
                12,
            );
        }
    }

    // Single 3D frustum (z = 0.7..5.5) split into far flints, mid 3D-tumbling dendritic crystals, near bokeh
    let total_n = if params.lightweight { 44 } else { 96 };
    for i in 0..total_n {
        let (rx, ry) = hash21(i as u32 + 7000);
        let rz = hash11(i as u32 + 7400);
        let z = 0.72 + rz * 4.78;
        let fog = Camera3D::depth_fog(z, 0.72, 5.5);

        let fall_spd = 0.065 + (1.0 - rz) * 0.095;
        let span_y = 2.4;
        let y = 1.2 - ((ry * 2.4 + t * fall_spd).rem_euclid(span_y));
        let half_x = z * 1.45 + 0.3;
        let swirl = (t * (0.26 + rx * 0.22) + rz * 10.0).sin() * (0.09 + 0.06 * z);
        let x = ((rx * 2.0 - 1.0) * half_x + t * gust * 0.065 + swirl).rem_euclid(half_x * 2.0)
            - half_x;
        let pos3 = Vec3::new(x, y, z);

        if z > 3.4 {
            // Far crisp flints
            if let Some((pt, inv_z)) = cam.project(pos3, rect) {
                let rad = (1.1 + inv_z * 1.2).clamp(0.9, 2.2);
                p.circle_filled(pt, rad, rgba(235, 244, 255, (140.0 * fog) as u8, scale));
            }
        } else if z >= 1.4 {
            // Mid 3D-tumbling dendritic vector snowflakes (~22 full / ~10 lightweight)
            let show_dendrite = (i % 2 == 0) && (!params.lightweight || i % 4 == 0);
            if show_dendrite {
                let rot = Vec3::new(
                    t * (0.24 + rx * 0.30) + ry * TAU,
                    t * (0.30 + ry * 0.28) + rx * TAU,
                    t * (0.18 + rz * 0.24),
                );
                let radius3 = 0.036 + (1.0 - rz) * 0.032;
                if let Some((pt, inv_z)) = cam.project(pos3, rect) {
                    let glow_r = (radius3 * inv_z * h * 0.75).clamp(4.0, 14.0);
                    draw_radial_glow(
                        p,
                        pt,
                        glow_r,
                        glow_r,
                        rgba(220, 238, 255, (48.0 * fog) as u8, scale),
                        8,
                    );
                }
                draw_3d_dendritic_snowflake(
                    p,
                    cam,
                    rect,
                    pos3,
                    rot,
                    radius3,
                    rgba(248, 252, 255, (215.0 * fog) as u8, scale),
                );
            } else if let Some((pt, inv_z)) = cam.project(pos3, rect) {
                let r = (1.8 + inv_z * 1.9).clamp(1.5, 4.2);
                draw_radial_glow(
                    p,
                    pt,
                    r * 2.0,
                    r * 2.0,
                    rgba(240, 248, 255, (110.0 * fog) as u8, scale),
                    8,
                );
                p.circle_filled(pt, r * 0.55, rgba(255, 255, 255, (185.0 * fog) as u8, scale));
            }
        } else if let Some((pt, inv_z)) = cam.project(pos3, rect) {
            // Near out-of-focus foreground cinema bokeh discs
            let r = (4.8 + inv_z * 3.8).clamp(5.5, 13.5);
            draw_radial_glow(p, pt, r, r, rgba(245, 250, 255, 52, scale), 12);
        }
    }
}

// =============================================================================
// 3. Clear Day (3D Volumetric Cumulus + God-Rays + Vector Hex Flares + 3D Birds)
// =============================================================================

fn draw_clear_day(p: &egui::Painter, rect: Rect, params: &WeatherFxParams, scale: f32) {
    let t = params.t;
    let w = rect.width().max(1.0);
    let h = rect.height().max(1.0);
    let cam = Camera3D::new(t, params.motion);

    let sun = Pos2::new(
        rect.left() + w * (0.28 + if params.motion { (t * 0.012).sin() * 0.015 } else { 0.0 }),
        rect.top() + h * 0.14,
    );

    if !params.overlay_only {
        draw_radial_glow(p, sun, w * 0.42, h * 0.36, rgba(255, 214, 145, 42, scale), 20);
        draw_radial_glow(p, sun, w * 0.19, h * 0.19, rgba(255, 236, 188, 72, scale), 18);
        draw_radial_glow(p, sun, 54.0, 54.0, rgba(255, 250, 235, 135, scale), 16);
    }

    // Feathered 3x3 Crepuscular God-Rays fanning from the sun
    let ray_count = if params.lightweight { 4 } else { 7 };
    for i in 0..ray_count {
        let f = i as f32 / (ray_count - 1).max(1) as f32;
        let ang = 0.32 + f * 1.15 + if params.motion { (t * 0.035 + f * 2.0).sin() * 0.02 } else { 0.0 };
        let shimmer = if params.motion {
            0.70 + 0.30 * (t * 0.16 + f * 3.1).sin()
        } else {
            0.85
        };
        let len = (w * 0.72) * (0.72 + hash11(i as u32 + 9100) * 0.35);
        draw_light_shaft(
            p,
            sun,
            ang,
            len,
            18.0,
            78.0 + f * 38.0,
            rgba(255, 238, 195, (28.0 * shimmer) as u8, scale),
        );
    }

    // Optical horizontal streak
    draw_light_shaft(
        p,
        sun - Vec2::new(w * 0.22, 0.0),
        0.0,
        w * 0.44,
        1.5,
        2.5,
        rgba(220, 242, 255, 26, scale),
    );
    let axis = rect.center() - sun;
    for &(dist_t, radius, col, edge) in &[
        (0.45_f32, 16.0_f32, rgba(255, 224, 175, 13, scale), rgba(255, 240, 200, 22, scale)),
        (0.80_f32, 24.0_f32, rgba(165, 222, 255, 10, scale), rgba(190, 234, 255, 18, scale)),
        (1.18_f32, 12.0_f32, rgba(255, 195, 150, 12, scale), rgba(255, 215, 180, 20, scale)),
    ] {
        draw_vector_hexagon_flare(p, sun + axis * dist_t, radius, 0.28 + t * 0.01, col, edge);
    }

    // Back-to-front Painter-Sorted 3D Volumetric Cumulus Clouds
    let c_count = if params.lightweight { 2 } else { 4 };
    let mut clouds = [(0.0_f32, 0usize); 7];
    for (i, slot) in clouds[..c_count].iter_mut().enumerate() {
        *slot = (3.0 + (i as f32) * 1.15, i);
    }
    clouds[..c_count].sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    for &(z, i) in &clouds[..c_count] {
        let fi = i as f32;
        let span = 6.2;
        let cx = ((fi * 1.85 + t * (0.014 + (3.0 / z) * 0.006)).rem_euclid(span)) - span * 0.5;
        let cy = 0.52 + (i % 2) as f32 * 0.20;
        let fog = Camera3D::depth_fog(z, 2.5, 7.2);
        draw_3d_cloud_volume(
            p,
            cam,
            rect,
            Vec3::new(cx, cy, z),
            0.68 + fi * 0.08,
            Vec2::new(-0.55, -0.82),
            rgba(255, 254, 250, (44.0 * fog) as u8, scale),
            rgba(224, 236, 250, (36.0 * fog) as u8, scale),
            rgba(162, 186, 220, (28.0 * fog) as u8, scale),
            10,
        );
    }

    // Distant Flock of 3-4 Soaring 3D Vector Birds
    let bird_n = if params.lightweight { 2 } else { 4 };
    for i in 0..bird_n {
        let fi = i as f32;
        let bz = 3.2 + fi * 0.45;
        let span_b = 5.4;
        let bx = ((fi * 0.65 - 1.5 + t * 0.05).rem_euclid(span_b)) - span_b * 0.5;
        let by = 0.34 + (fi * 0.07) + (t * 0.20 + fi * 1.4).sin() * 0.05;
        draw_vector_bird_3d(
            p,
            cam,
            rect,
            Vec3::new(bx, by, bz),
            t * 2.6 + fi * 1.7,
            0.052,
            rgba(45, 62, 92, 125, scale),
        );
    }

    // 3D Sunlit Atmospheric Dust Motes
    let mote_n = if params.lightweight { 10 } else { 22 };
    for i in 0..mote_n {
        let (rx, ry) = hash21(i as u32 + 9500);
        let z = 1.1 + hash11(i as u32 + 9600) * 2.5;
        let mx = ((rx * 2.0 - 1.0) * 1.8 + t * 0.012).rem_euclid(3.6) - 1.8;
        let my = (ry * 1.6 - 0.8) + (t * 0.18 + rx * 8.0).sin() * 0.05;
        if let Some((pt, inv_z)) = cam.project(Vec3::new(mx, my, z), rect) {
            let pulse = 0.45 + 0.55 * (t * 0.45 + rx * 10.0).sin().abs();
            p.circle_filled(
                pt,
                (1.1 + inv_z * 1.2).clamp(1.0, 3.0),
                rgba(255, 246, 215, (pulse * 85.0 * Camera3D::depth_fog(z, 1.0, 4.0)) as u8, scale),
            );
        }
    }
}

// =============================================================================
// 4. Golden Hour (3D Sunset Clouds, Horizon Shimmer Ribbons, Hex Flares, Gliding Birds)
// =============================================================================

fn draw_golden_hour(p: &egui::Painter, rect: Rect, params: &WeatherFxParams, scale: f32) {
    let t = params.t;
    let w = rect.width().max(1.0);
    let h = rect.height().max(1.0);
    let cam = Camera3D::new(t, params.motion);

    let sun = Pos2::new(rect.left() + w * 0.72, rect.top() + h * 0.46);

    if !params.overlay_only {
        draw_radial_glow(
            p,
            Pos2::new(rect.left() + w * 0.66, rect.top() + h * 0.56),
            w * 0.65,
            h * 0.44,
            rgba(251, 146, 60, 56, scale),
            20,
        );
        draw_radial_glow(p, sun, w * 0.34, h * 0.28, rgba(253, 186, 116, 76, scale), 18);
        draw_radial_glow(
            p,
            Pos2::new(rect.left() + w * 0.28, rect.top() + h * 0.30),
            w * 0.45,
            h * 0.32,
            rgba(244, 114, 182, 26, scale),
            16,
        );
    }

    // Feathered Golden Crepuscular Sunbeams
    let ray_n = if params.lightweight { 3 } else { 5 };
    for i in 0..ray_n {
        let f = i as f32 / (ray_n - 1).max(1) as f32;
        let ang = PI - 0.52 + f * 0.75;
        let shimmer = if params.motion {
            0.72 + 0.28 * (t * 0.14 + f * 2.3).sin()
        } else {
            0.85
        };
        draw_light_shaft(
            p,
            sun,
            ang,
            w * 0.68,
            20.0,
            88.0,
            rgba(253, 200, 120, (30.0 * shimmer) as u8, scale),
        );
    }

    // Vector Hexagonal Sunset Lens Flares
    let axis = rect.center() - sun;
    for &(dist_t, radius, col, edge) in &[
        (0.42_f32, 17.0_f32, rgba(255, 190, 110, 13, scale), rgba(255, 220, 160, 22, scale)),
        (0.85_f32, 23.0_f32, rgba(244, 140, 180, 10, scale), rgba(255, 185, 205, 18, scale)),
    ] {
        draw_vector_hexagon_flare(p, sun + axis * dist_t, radius, 0.18 - t * 0.008, col, edge);
    }

    // Back-to-front 3D Volumetric Sunset Cloud Banks (violet crown, amber-underlit belly)
    let c_count = if params.lightweight { 2 } else { 4 };
    let mut clouds = [(0.0_f32, 0usize); 7];
    for (i, slot) in clouds[..c_count].iter_mut().enumerate() {
        *slot = (2.8 + i as f32 * 0.95, i);
    }
    clouds[..c_count].sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    for &(z, i) in &clouds[..c_count] {
        let fi = i as f32;
        let span = 6.0;
        let cx = ((fi * 1.65 + t * (0.013 + (2.5 / z) * 0.006)).rem_euclid(span)) - span * 0.5;
        let cy = 0.44 + (i % 2) as f32 * 0.18;
        let fog = Camera3D::depth_fog(z, 2.4, 6.8);
        draw_3d_cloud_volume(
            p,
            cam,
            rect,
            Vec3::new(cx, cy, z),
            0.72 + fi * 0.10,
            Vec2::new(0.45, 0.78), // underlit from lower sunset horizon
            rgba(104, 68, 124, (48.0 * fog) as u8, scale),
            rgba(210, 118, 112, (48.0 * fog) as u8, scale),
            rgba(253, 174, 92, (58.0 * fog) as u8, scale),
            10,
        );
    }

    // 3D Perspective Horizon Shimmer Ribbons near the bottom horizon
    if !params.overlay_only {
        for r_i in 0..3 {
            let hz = 2.6 + r_i as f32 * 1.1;
            let hy = -0.52 - r_i as f32 * 0.09;
            let shift = (t * (0.10 + r_i as f32 * 0.03)).sin() * 0.18;
            if let Some((hc, inv_z)) = cam.project(Vec3::new(0.35 + shift, hy, hz), rect) {
                draw_radial_glow(
                    p,
                    hc,
                    (190.0 * inv_z).max(80.0),
                    (14.0 * inv_z).max(5.0),
                    rgba(255, 206, 128, 34 - r_i as u8 * 7, scale),
                    14,
                );
            }
        }
    }

    // Distant Gliding Sunset Silhouette Birds + 3D Golden Motes
    let bird_n = if params.lightweight { 2 } else { 3 };
    for i in 0..bird_n {
        let fi = i as f32;
        let bx = ((fi * 0.52 + 0.15 - t * 0.04).rem_euclid(4.4)) - 2.2;
        let by = 0.16 + fi * 0.06 + (t * 0.16 + fi).sin() * 0.03;
        draw_vector_bird_3d(
            p,
            cam,
            rect,
            Vec3::new(bx, by, 3.3 + fi * 0.35),
            t * 2.2 + fi * 1.9,
            0.048,
            rgba(62, 32, 48, 130, scale),
        );
    }

    let motes = if params.lightweight { 10 } else { 24 };
    for i in 0..motes {
        let (rx, ry) = hash21(i as u32 + 10500);
        let z = 1.0 + hash11(i as u32 + 10600) * 2.4;
        let mx = ((rx * 2.0 - 1.0) * 1.7 - t * 0.015).rem_euclid(3.4) - 1.7;
        let my = (ry * 1.5 - 0.75) + (t * 0.22 + rx * 9.0).sin() * 0.05;
        if let Some((pt, inv_z)) = cam.project(Vec3::new(mx, my, z), rect) {
            let pulse = 0.4 + 0.6 * (t * 0.50 + ry * 12.0).sin().abs();
            p.circle_filled(
                pt,
                (1.1 + inv_z * 1.3).clamp(1.0, 3.0),
                rgba(255, 212, 140, (pulse * 95.0 * Camera3D::depth_fog(z, 1.0, 4.0)) as u8, scale),
            );
        }
    }
}

// =============================================================================
// 5. Cloudy (Back-to-Front 3D Multi-Altitude Volumetric Clouds + Silver-Lining Shafts)
// =============================================================================

fn draw_cloudy(p: &egui::Painter, rect: Rect, params: &WeatherFxParams, scale: f32) {
    let t = params.t;
    let w = rect.width().max(1.0);
    let h = rect.height().max(1.0);
    let cam = Camera3D::new(t, params.motion);
    let wind = (params.wind_kmh / 18.0).clamp(0.4, 2.5);

    // Feathered silver-lining rays breaking softly through cloud gaps
    let ray_pos = Pos2::new(
        rect.left() + w * (0.45 + if params.motion { (t * 0.022).sin() * 0.12 } else { 0.0 }),
        rect.top() + h * 0.16,
    );
    draw_light_shaft(p, ray_pos, 1.15, h * 0.72, 28.0, 120.0, rgba(220, 232, 250, 22, scale));
    draw_light_shaft(
        p,
        ray_pos + Vec2::new(110.0, 20.0),
        1.28,
        h * 0.68,
        24.0,
        100.0,
        rgba(210, 226, 248, 17, scale),
    );

    let cluster_count = if params.lightweight { 4 } else { 7 };
    let mut clusters = [(0.0_f32, 0usize); 7];
    for (i, slot) in clusters[..cluster_count].iter_mut().enumerate() {
        let depth = (i % 3) as f32;
        let z = 5.4 - depth * 1.35 + (i as f32 * 0.11);
        *slot = (z, i);
    }
    clusters[..cluster_count].sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));

    for &(z, i) in &clusters[..cluster_count] {
        let fi = i as f32;
        let depth = (i % 3) as f32;
        let speed = (0.009 + depth * 0.008) * wind;
        let span = 6.8;
        let cx = ((fi * 1.45 + t * speed).rem_euclid(span)) - span * 0.5;
        let cy = 0.58 - depth * 0.16 + (i % 2) as f32 * 0.08;
        let fog = Camera3D::depth_fog(z, 2.2, 6.2);
        let top_a = ((32.0 + depth * 8.0) * fog) as u8;
        let mid_a = ((30.0 + depth * 8.0) * fog) as u8;
        let bel_a = ((34.0 + depth * 9.0) * fog) as u8;
        draw_3d_cloud_volume(
            p,
            cam,
            rect,
            Vec3::new(cx, cy, z),
            1.10 + depth * 0.22,
            Vec2::new(-0.35, -0.9),
            rgba(224, 235, 250, top_a, scale),
            rgba(148, 166, 196, mid_a, scale),
            rgba(68, 86, 118, bel_a, scale),
            12,
        );
    }
}

// =============================================================================
// 6. Fog & Mist (3D Perspective Rolling Mist Ribbons + 3D Mist Motes)
// =============================================================================

fn draw_fog(p: &egui::Painter, rect: Rect, params: &WeatherFxParams, scale: f32) {
    let t = params.t;
    let w = rect.width().max(1.0);
    let h = rect.height().max(1.0);
    let cam = Camera3D::new(t, params.motion);
    let wind = (params.wind_kmh / 20.0).clamp(0.35, 1.8);

    if !params.overlay_only {
        draw_radial_glow(
            p,
            Pos2::new(rect.center().x, rect.top() + h * 0.25),
            w * 0.68,
            h * 0.36,
            rgba(186, 204, 228, 36, scale),
            16,
        );
    }

    // Back-to-front 3D Perspective Sinusoidal Mist Ribbons (fading strictly to 0 on all 4 edges)
    let bands = if params.lightweight { 4 } else { 6 };
    for b_i in (0..bands).rev() {
        let fi = b_i as f32;
        let z = 1.6 + (fi / (bands - 1).max(1) as f32) * 3.8;
        let fog = Camera3D::depth_fog(z, 1.4, 6.2);
        let dir = if b_i % 2 == 0 { 1.0 } else { -0.8 };
        let base_y = -0.68 + fi * 0.22;
        let thick = 0.20 + (b_i % 2) as f32 * 0.08;
        let x_half = z * 1.45;
        let cols = if params.lightweight { 10usize } else { 14usize };
        let a_peak = ((42.0 - fi * 3.0) * fog).clamp(12.0, 48.0) as u8;
        let core_c = rgba(206, 220, 238, a_peak, scale);
        let zero = Color32::from_rgba_unmultiplied(206, 220, 238, 0);

        let mut mesh = egui::Mesh::default();
        for c_i in 0..=cols {
            let u = c_i as f32 / cols as f32;
            let x = (u * 2.0 - 1.0) * x_half;
            let wave = (u * 5.2 + t * 0.055 * wind * dir + fi * 1.7).sin() * 0.08
                + (u * 2.4 - t * 0.035 * dir).cos() * 0.05;
            let yc = base_y + wave;
            let edge_fade = (u * PI).sin().powf(0.75);
            let row_mid = Color32::from_rgba_unmultiplied(
                core_c.r(),
                core_c.g(),
                core_c.b(),
                (core_c.a() as f32 * edge_fade) as u8,
            );
            let p_top = cam
                .project(Vec3::new(x, yc + thick, z), rect)
                .map(|(pt, _)| pt)
                .unwrap_or(Pos2::new(rect.center().x, rect.top()));
            let p_mid = cam
                .project(Vec3::new(x, yc, z), rect)
                .map(|(pt, _)| pt)
                .unwrap_or(rect.center());
            let p_bot = cam
                .project(Vec3::new(x, yc - thick, z), rect)
                .map(|(pt, _)| pt)
                .unwrap_or(Pos2::new(rect.center().x, rect.bottom()));

            mesh.colored_vertex(p_top, zero);
            mesh.colored_vertex(p_mid, row_mid);
            mesh.colored_vertex(p_bot, zero);
        }
        for c_i in 0..(cols as u32) {
            let k = c_i * 3;
            mesh.add_triangle(k, k + 1, k + 4);
            mesh.add_triangle(k, k + 4, k + 3);
            mesh.add_triangle(k + 1, k + 2, k + 5);
            mesh.add_triangle(k + 1, k + 5, k + 4);
        }
        p.add(egui::Shape::mesh(mesh));
    }

    // Subtle 3D drifting mist motes
    let motes = if params.lightweight { 8 } else { 16 };
    for i in 0..motes {
        let (rx, ry) = hash21(i as u32 + 11200);
        let z = 1.2 + hash11(i as u32 + 11400) * 2.4;
        let mx = ((rx * 2.0 - 1.0) * 1.7 + t * 0.013 * wind).rem_euclid(3.4) - 1.7;
        let my = ry * 1.4 - 0.7;
        if let Some((pt, inv_z)) = cam.project(Vec3::new(mx, my, z), rect) {
            p.circle_filled(
                pt,
                (1.1 + inv_z * 0.9).clamp(1.0, 2.4),
                rgba(220, 232, 248, (48.0 * Camera3D::depth_fog(z, 1.0, 4.0)) as u8, scale),
            );
        }
    }
}

// =============================================================================
// 7. Clear Night & Live Earth (3D Celestial Hemisphere, Vector Crescent Moon, Meteors, Orbit)
// =============================================================================

fn draw_night_sky(p: &egui::Painter, rect: Rect, params: &WeatherFxParams, scale: f32) {
    let t = params.t;
    let w = rect.width().max(1.0);
    let h = rect.height().max(1.0);
    let cam = Camera3D::new(t, params.motion);
    let is_earth = params.scene == WeatherScene::LiveEarth;

    // Live Earth 3D tilted orbital vector ring + atmospheric limb glow
    if is_earth && !params.overlay_only {
        let globe_r = h * 0.47;
        let gc = rect.center() + Vec2::new(if params.motion { (t * 0.02).sin() * 4.0 } else { 0.0 }, -6.0);
        draw_radial_glow(p, gc, globe_r * 1.18, globe_r * 1.18, rgba(56, 189, 248, 36, scale), 24);
        let segs = 40usize;
        let tilt = 0.28_f32;
        let rot_y = if params.motion { t * 0.055 } else { 0.4 };
        let back_stroke = Stroke::new(1.1_f32, rgba(125, 211, 252, 42, scale));
        let front_stroke = Stroke::new(1.5_f32, rgba(165, 232, 255, 86, scale));
        let mut ring_pts = Vec::with_capacity(segs + 1);
        for i in 0..=segs {
            let a = (i as f32 / segs as f32) * TAU;
            let ring_p = Vec3::new(a.cos() * 1.04, 0.0, a.sin() * 1.04)
                .rotate_euler(0.42, rot_y, tilt);
            let sc = Pos2::new(gc.x + ring_p.x * globe_r * 1.18, gc.y - ring_p.y * globe_r * 1.18);
            ring_pts.push((sc, ring_p.z >= 0.0));
        }
        for pair in ring_pts.windows(2) {
            if !pair[0].1 && !pair[1].1 {
                p.line_segment([pair[0].0, pair[1].0], back_stroke);
            }
        }
        for pair in ring_pts.windows(2) {
            if pair[0].1 || pair[1].1 {
                p.line_segment([pair[0].0, pair[1].0], front_stroke);
            }
        }
    }

    // Milky Way scatter + True Geometric Vector Crescent Moon (ClearNight only)
    if !is_earth && !params.overlay_only {
        for k in 0..4 {
            let fk = k as f32 / 3.0;
            let mc = Pos2::new(rect.left() + w * (0.22 + fk * 0.56), rect.top() + h * (0.52 - fk * 0.34));
            draw_radial_glow(p, mc, w * 0.22, h * 0.18, rgba(110, 136, 215, 18, scale), 14);
        }
        let moon_c = Pos2::new(rect.left() + w * 0.29, rect.top() + h * 0.19);
        draw_vector_crescent_moon(
            p,
            moon_c,
            21.0,
            rgba(244, 249, 255, 225, scale),
            rgba(182, 206, 245, 72, scale),
            rgba(185, 215, 255, 38, scale),
        );
    }

    // 3D Rotating Celestial Starfield with parallax & 4/8-point vector diffraction crosses
    let star_n = if params.lightweight { 38 } else { 78 };
    let y_limit = if is_earth { -0.85 } else { -0.25 };
    let sky_yaw = if params.motion { t * 0.0035 } else { 0.0 };
    for i in 0..star_n {
        let (rx, ry) = hash21(i as u32 + 12000);
        let z_raw = 2.6 + hash11(i as u32 + 12400) * 3.8;
        let star_w = Vec3::new((rx * 2.0 - 1.0) * 4.4, (ry * (1.2 - y_limit)) + y_limit, z_raw)
            .rotate_euler(0.0, sky_yaw, 0.0);
        let Some((c, inv_z)) = cam.project(star_w, rect) else {
            continue;
        };
        if c.x < rect.left() || c.x > rect.right() || c.y < rect.top() || c.y > rect.bottom() {
            continue;
        }
        let twinkle = if params.motion {
            0.38
                + 0.42 * ((t * (0.55 + (i % 5) as f32 * 0.20) + rx * 20.0).sin() * 0.5 + 0.5)
                + 0.20 * ((t * 1.2 + ry * 14.0).cos() * 0.5 + 0.5)
        } else {
            0.78
        };
        let (sr, sg, sb) = match i % 7 {
            0 | 1 => (195, 224, 255),
            2 | 3 => (240, 246, 255),
            4 | 5 => (255, 244, 224),
            _ => (255, 216, 175),
        };
        let rad = if i % 11 == 0 {
            (1.6 + inv_z * 1.4).clamp(1.6, 2.6)
        } else if i % 4 == 0 {
            1.4
        } else {
            0.95
        };
        let alpha = (twinkle * 210.0) as u8;
        p.circle_filled(c, rad, rgba(sr, sg, sb, alpha, scale));

        if !params.lightweight && i % 11 == 0 {
            let spike_len = 6.0 + twinkle * 4.5;
            let sp_c = rgba(sr, sg, sb, (twinkle * 125.0) as u8, scale);
            p.line_segment([c - Vec2::new(spike_len, 0.0), c + Vec2::new(spike_len, 0.0)], Stroke::new(0.85_f32, sp_c));
            p.line_segment([c - Vec2::new(0.0, spike_len), c + Vec2::new(0.0, spike_len)], Stroke::new(0.85_f32, sp_c));
            // Faint diagonal 8-point diffraction glint on top stars
            let d_len = spike_len * 0.52;
            let d_c = rgba(sr, sg, sb, (twinkle * 70.0) as u8, scale);
            p.line_segment([c - Vec2::new(d_len, d_len), c + Vec2::new(d_len, d_len)], Stroke::new(0.65_f32, d_c));
            p.line_segment([c - Vec2::new(-d_len, d_len), c + Vec2::new(-d_len, d_len)], Stroke::new(0.65_f32, d_c));
        }
    }

    // 3D Perspective Shooting Stars / Meteors
    if params.motion {
        let bucket = (t / 9.5).floor() as u32;
        let local_t = t - (bucket as f32) * 9.5;
        let start_delay = 1.4 + hash11(bucket * 17 + 3) * 5.0;
        let dt = local_t - start_delay;
        if (0.0..0.85).contains(&dt) {
            let p_prog = dt / 0.85;
            let z0 = 2.8 + hash11(bucket * 11 + 2) * 1.4;
            let dir_x = if hash11(bucket * 23 + 1) > 0.45 { 1.0 } else { -1.0 };
            let start3 = Vec3::new((hash11(bucket * 41 + 9) - 0.5) * 2.2, 0.78, z0);
            let vel3 = Vec3::new(dir_x * 1.25, -0.52, -0.55);
            let head3 = start3.add(vel3.scale(p_prog));
            let tail3 = head3.add(vel3.scale(-(0.30 * (1.0 - p_prog * 0.35))));
            if let (Some((head, _)), Some((tail, _))) =
                (cam.project(head3, rect), cam.project(tail3, rect))
            {
                let fade = (1.0 - (p_prog * 2.0 - 1.0).powi(2)).clamp(0.0, 1.0);
                draw_tapered_streak(
                    p,
                    head,
                    tail,
                    1.7,
                    0.2,
                    rgba(245, 252, 255, (fade * 240.0) as u8, scale),
                    Color32::from_rgba_unmultiplied(150, 210, 255, 0),
                );
                draw_radial_glow(p, head, 6.0, 6.0, rgba(225, 245, 255, (fade * 155.0) as u8, scale), 10);
            }
        }
    }
}

// =============================================================================
// Exported Sculpted 3D Vector Weather Icon Renderer (Top Bar & Forecast Modal)
// =============================================================================

fn draw_sculpted_vector_cloud(
    p: &egui::Painter,
    c: Pos2,
    s: f32,
    lit: Color32,
    mid: Color32,
    shadow: Color32,
) {
    // Soft ambient shadow below cloud base
    draw_radial_glow(
        p,
        c + Vec2::new(0.0, 3.6 * s),
        9.5 * s,
        3.2 * s,
        Color32::from_rgba_unmultiplied(6, 12, 26, 75),
        10,
    );
    let ldir = Vec2::new(-0.45, -0.89);
    // Lower left & right puffs + flat shadowed base puff
    draw_3d_shaded_lobe(p, c + Vec2::new(-4.4 * s, 1.4 * s), 4.6 * s, 3.8 * s, ldir, mid, shadow, shadow, 10);
    draw_3d_shaded_lobe(p, c + Vec2::new(4.6 * s, 1.6 * s), 4.2 * s, 3.4 * s, ldir, mid, shadow, shadow, 10);
    // Main sculpted dome lobe
    draw_3d_shaded_lobe(p, c + Vec2::new(-0.2 * s, -0.6 * s), 6.2 * s, 5.2 * s, ldir, lit, mid, shadow, 12);
    // Crisp specular crown pill
    draw_radial_glow(
        p,
        c + Vec2::new(-1.8 * s, -3.2 * s),
        2.6 * s,
        1.5 * s,
        Color32::from_rgba_unmultiplied(255, 255, 255, 110),
        8,
    );
}

pub fn draw_vector_weather_icon(
    p: &egui::Painter,
    c: Pos2,
    condition: &str,
    scale: f32,
    t: f32,
) {
    let low = condition.to_lowercase();
    let s = scale;

    if low.contains("night") || low.contains("moon") {
        draw_vector_crescent_moon(
            p,
            c + Vec2::new(-0.8 * s, 0.4 * s),
            7.2 * s,
            Color32::from_rgb(244, 248, 255),
            Color32::from_rgba_unmultiplied(150, 185, 245, 95),
            Color32::from_rgba_unmultiplied(165, 205, 255, 70),
        );
        for &(ox, oy, r) in &[(5.4_f32, -4.5_f32, 2.2_f32), (3.8, 3.6, 1.5)] {
            let sp = c + Vec2::new(ox * s, oy * s);
            let sc = Color32::from_rgb(230, 244, 255);
            p.line_segment([sp - Vec2::new(r * s, 0.0), sp + Vec2::new(r * s, 0.0)], Stroke::new(1.1 * s, sc));
            p.line_segment([sp - Vec2::new(0.0, r * s), sp + Vec2::new(0.0, r * s)], Stroke::new(1.1 * s, sc));
        }
    } else if low.contains("clear") || low.contains("sun") {
        // 3D Solar orb + slowly rotating tapered vector rays
        draw_radial_glow(p, c, 10.5 * s, 10.5 * s, Color32::from_rgba_unmultiplied(251, 191, 36, 75), 14);
        let base_rot = t * 0.12;
        for k in 0..8 {
            let a = base_rot + k as f32 * TAU / 8.0;
            let tail = c + Vec2::new(a.cos() * 6.4 * s, a.sin() * 6.4 * s);
            let head = c + Vec2::new(a.cos() * 9.8 * s, a.sin() * 9.8 * s);
            draw_tapered_streak(
                p,
                head,
                tail,
                0.55 * s,
                1.05 * s,
                Color32::from_rgb(253, 224, 71),
                Color32::from_rgb(245, 158, 11),
            );
        }
        draw_3d_shaded_lobe(
            p,
            c,
            5.6 * s,
            5.6 * s,
            Vec2::new(-0.5, -0.86),
            Color32::from_rgb(254, 243, 199),
            Color32::from_rgb(251, 191, 36),
            Color32::from_rgb(217, 119, 6),
            14,
        );
    } else if low.contains("partly") || low.contains("mainly") {
        let sun_c = c + Vec2::new(-3.8 * s, -3.4 * s);
        draw_radial_glow(p, sun_c, 7.2 * s, 7.2 * s, Color32::from_rgba_unmultiplied(251, 191, 36, 65), 12);
        draw_3d_shaded_lobe(
            p,
            sun_c,
            4.2 * s,
            4.2 * s,
            Vec2::new(-0.5, -0.86),
            Color32::from_rgb(254, 243, 199),
            Color32::from_rgb(251, 191, 36),
            Color32::from_rgb(217, 119, 6),
            12,
        );
        draw_sculpted_vector_cloud(
            p,
            c + Vec2::new(1.5 * s, 1.8 * s),
            0.88 * s,
            Color32::from_rgb(255, 255, 255),
            Color32::from_rgb(220, 232, 248),
            Color32::from_rgb(148, 172, 206),
        );
    } else if low.contains("thunder") || low.contains("storm") {
        draw_sculpted_vector_cloud(
            p,
            c + Vec2::new(0.0, -2.2 * s),
            0.92 * s,
            Color32::from_rgb(168, 184, 214),
            Color32::from_rgb(108, 124, 158),
            Color32::from_rgb(62, 74, 108),
        );
        // Faceted 3D golden-white vector lightning bolt polygon
        let bolt_glow = c + Vec2::new(-0.2 * s, 4.4 * s);
        draw_radial_glow(p, bolt_glow, 6.2 * s, 5.8 * s, Color32::from_rgba_unmultiplied(251, 191, 36, 95), 10);
        let bolt_pts = vec![
            c + Vec2::new(0.6 * s, -0.2 * s),
            c + Vec2::new(-2.4 * s, 4.4 * s),
            c + Vec2::new(0.2 * s, 4.4 * s),
            c + Vec2::new(-1.5 * s, 8.8 * s),
            c + Vec2::new(3.0 * s, 3.2 * s),
            c + Vec2::new(0.4 * s, 3.2 * s),
        ];
        let mut mesh = egui::Mesh::default();
        mesh.colored_vertex(c + Vec2::new(0.2 * s, 3.8 * s), Color32::from_rgb(254, 249, 195));
        for &pt in &bolt_pts {
            mesh.colored_vertex(pt, Color32::from_rgb(251, 191, 36));
        }
        let n = bolt_pts.len() as u32;
        for i in 0..n {
            mesh.add_triangle(0, 1 + i, 1 + ((i + 1) % n));
        }
        p.add(egui::Shape::mesh(mesh));
    } else if low.contains("rain") || low.contains("drizzle") || low.contains("shower") {
        draw_sculpted_vector_cloud(
            p,
            c + Vec2::new(0.0, -2.2 * s),
            0.92 * s,
            Color32::from_rgb(235, 244, 255),
            Color32::from_rgb(180, 202, 232),
            Color32::from_rgb(112, 140, 182),
        );
        for (idx, dx) in [-3.4_f32, 0.2, 3.8].iter().enumerate() {
            let phase = (t * 0.72 + idx as f32 * 0.34).fract();
            let dy = 3.6 + phase * 3.8;
            let fade = (1.0 - (phase * 2.0 - 1.0).powi(2)).clamp(0.45, 1.0);
            let a = (fade * 235.0) as u8;
            draw_vector_teardrop(
                p,
                c + Vec2::new((*dx - phase * 0.8) * s, dy * s),
                1.65 * s,
                0.20,
                Color32::from_rgba_unmultiplied(56, 189, 248, a),
                Color32::from_rgba_unmultiplied(14, 116, 178, a),
                Color32::from_rgba_unmultiplied(240, 252, 255, a),
            );
        }
    } else if low.contains("snow") {
        draw_sculpted_vector_cloud(
            p,
            c + Vec2::new(0.0, -2.4 * s),
            0.88 * s,
            Color32::from_rgb(245, 250, 255),
            Color32::from_rgb(205, 224, 248),
            Color32::from_rgb(138, 168, 206),
        );
        for (idx, &(ox, oy, rr)) in [(-3.6_f32, 5.0_f32, 2.3_f32), (2.8, 5.8, 2.6)]
            .iter()
            .enumerate()
        {
            let fc = c + Vec2::new(ox * s, oy * s);
            let spin = t * 0.28 + idx as f32 * 0.9;
            let sc = Color32::from_rgb(238, 248, 255);
            for k in 0..3 {
                let a = spin + k as f32 * FRAC_PI_3;
                let v = Vec2::new(a.cos() * rr * s, a.sin() * rr * s);
                p.line_segment([fc - v, fc + v], Stroke::new(1.15 * s, sc));
            }
        }
    } else if low.contains("fog") || low.contains("mist") {
        for (idx, dy) in [-3.4_f32, 0.0, 3.4].iter().enumerate() {
            let shift = (t * 0.45 + idx as f32 * 1.2).sin() * 1.1 * s;
            let mut pts = Vec::with_capacity(7);
            for k in 0..=6 {
                let f = k as f32 / 6.0;
                let lx = (f * 2.0 - 1.0) * 6.8 * s + shift;
                let ly = *dy * s + (f * TAU + t * 0.35 + idx as f32).sin() * 0.7 * s;
                pts.push(c + Vec2::new(lx, ly));
            }
            p.add(egui::Shape::line(
                pts,
                Stroke::new(1.75 * s, Color32::from_rgb(212, 226, 244)),
            ));
        }
    } else {
        // Layered Twin 3D Clouds (back slate cloud + foreground lit pearlescent cloud)
        draw_sculpted_vector_cloud(
            p,
            c + Vec2::new(2.2 * s, -1.6 * s),
            0.76 * s,
            Color32::from_rgb(198, 214, 236),
            Color32::from_rgb(148, 170, 202),
            Color32::from_rgb(102, 126, 162),
        );
        draw_sculpted_vector_cloud(
            p,
            c + Vec2::new(-0.8 * s, 1.2 * s),
            0.94 * s,
            Color32::from_rgb(252, 254, 255),
            Color32::from_rgb(216, 230, 248),
            Color32::from_rgb(144, 168, 204),
        );
    }
}
