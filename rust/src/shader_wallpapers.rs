use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use eframe::egui::{self, Color32, Mesh, PaintCallback, PaintCallbackInfo, Rect, Shape};
use eframe::egui_glow::{self, CallbackFn, ShaderVersion};
use eframe::glow::{self, HasContext as _};

use crate::theme::WeatherScene;

struct ProgramEntry {
    program: glow::Program,
    u_time: Option<glow::UniformLocation>,
    u_resolution: Option<glow::UniformLocation>,
    u_origin: Option<glow::UniformLocation>,
    u_accent1: Option<glow::UniformLocation>,
    u_accent2: Option<glow::UniformLocation>,
    u_quality: Option<glow::UniformLocation>,
}

pub struct ShaderWallpaperRenderer {
    gl_ptr: usize,
    shader_version: Option<ShaderVersion>,
    vbo: Option<glow::Buffer>,
    vao: Option<glow::VertexArray>,
    programs: HashMap<u8, ProgramEntry>,
    failed: HashSet<u8>,
    anim_time: f32,
    last_tick: Option<Instant>,
}

impl ShaderWallpaperRenderer {
    pub fn new() -> Self {
        Self {
            gl_ptr: 0,
            shader_version: None,
            vbo: None,
            vao: None,
            programs: HashMap::new(),
            failed: HashSet::new(),
            anim_time: 0.0,
            last_tick: None,
        }
    }

    pub fn scene_id(scene: WeatherScene) -> Option<u8> {
        match scene {
            WeatherScene::AuroraBorealis => Some(0),
            WeatherScene::LiquidMesh => Some(1),
            WeatherScene::DeepSpace => Some(2),
            WeatherScene::OceanCaustics => Some(3),
            WeatherScene::SolarPlasma => Some(4),
            WeatherScene::CyberGrid => Some(5),
            WeatherScene::BiolumWave => Some(6),
            _ => None,
        }
    }

    pub fn destroy(&mut self, gl: &glow::Context) {
        if self.gl_ptr == 0 {
            return;
        }
        unsafe {
            for (_, entry) in self.programs.drain() {
                gl.delete_program(entry.program);
            }
            if let Some(vao) = self.vao.take() {
                gl.delete_vertex_array(vao);
            }
            if let Some(vbo) = self.vbo.take() {
                gl.delete_buffer(vbo);
            }
        }
        self.gl_ptr = 0;
        self.shader_version = None;
        self.failed.clear();
    }

    fn advance_time(&mut self, animate: bool) -> f32 {
        let now = Instant::now();
        if animate {
            if let Some(prev) = self.last_tick {
                let dt = now.saturating_duration_since(prev).as_secs_f32().clamp(0.0, 0.1);
                self.anim_time = (self.anim_time + dt) % 10_000.0;
            }
            self.last_tick = Some(now);
        } else {
            self.last_tick = None;
        }
        self.anim_time
    }

    fn ensure_gl_context(&mut self, gl: &Arc<glow::Context>) {
        let current_ptr = Arc::as_ptr(gl) as usize;
        if self.gl_ptr != current_ptr {
            // Android EGL context recreation invalidates old GL handles; never delete stale ones on the new context.
            self.shader_version = None;
            self.vbo = None;
            self.vao = None;
            self.programs.clear();
            self.failed.clear();
            self.gl_ptr = current_ptr;
        }

        if self.shader_version.is_none() {
            self.shader_version = Some(ShaderVersion::get(gl));
        }

        if self.vbo.is_none() {
            let verts: [f32; 6] = [-1.0, -1.0, 3.0, -1.0, -1.0, 3.0];
            let mut bytes = [0u8; 24];
            for (i, v) in verts.iter().enumerate() {
                bytes[i * 4..(i + 1) * 4].copy_from_slice(&v.to_ne_bytes());
            }
            unsafe {
                match gl.create_buffer() {
                    Ok(vbo) => {
                        gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
                        gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, &bytes, glow::STATIC_DRAW);
                        let use_vao = self
                            .shader_version
                            .map(|v| v.is_new_shader_interface())
                            .unwrap_or(false)
                            || gl.version().major >= 3;
                        if use_vao {
                            if let Ok(vao) = gl.create_vertex_array() {
                                gl.bind_vertex_array(Some(vao));
                                gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
                                gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 8, 0);
                                gl.enable_vertex_attrib_array(0);
                                gl.bind_vertex_array(None);
                                self.vao = Some(vao);
                            }
                        }
                        gl.bind_buffer(glow::ARRAY_BUFFER, None);
                        self.vbo = Some(vbo);
                    }
                    Err(err) => {
                        log::error!("shader_wallpapers: failed to create VBO: {err}");
                    }
                }
            }
        }
    }

    fn compile_scene_program(
        gl: &glow::Context,
        shader_version: ShaderVersion,
        sid: u8,
    ) -> Result<ProgramEntry, String> {
        let vert_prefix = if shader_version.is_new_shader_interface() {
            format!("{}in vec2 a_pos;\n", shader_version.version_declaration())
        } else {
            format!("{}attribute vec2 a_pos;\n", shader_version.version_declaration())
        };
        let vert_src = format!("{vert_prefix}{VERT_BODY}");

        let frag_precision = if shader_version.is_embedded() {
            "precision highp float;\n"
        } else {
            ""
        };
        let frag_iface = if shader_version.is_new_shader_interface() {
            "out vec4 o_frag_color;\n#define FRAG_OUT o_frag_color\n"
        } else {
            "#define FRAG_OUT gl_FragColor\n"
        };
        let frag_body = fragment_body_for_scene(sid);
        let frag_src = format!(
            "{}{}{}{}{}",
            shader_version.version_declaration(),
            frag_precision,
            frag_iface,
            COMMON_FRAG,
            frag_body
        );

        unsafe {
            let vert = compile_shader_unit(gl, glow::VERTEX_SHADER, &vert_src)?;
            let frag = match compile_shader_unit(gl, glow::FRAGMENT_SHADER, &frag_src) {
                Ok(s) => s,
                Err(e) => {
                    gl.delete_shader(vert);
                    return Err(e);
                }
            };
            let program = match gl.create_program() {
                Ok(p) => p,
                Err(e) => {
                    gl.delete_shader(vert);
                    gl.delete_shader(frag);
                    return Err(e);
                }
            };

            gl.attach_shader(program, vert);
            gl.attach_shader(program, frag);
            gl.bind_attrib_location(program, 0, "a_pos");
            gl.link_program(program);

            gl.detach_shader(program, vert);
            gl.detach_shader(program, frag);
            gl.delete_shader(vert);
            gl.delete_shader(frag);

            if !gl.get_program_link_status(program) {
                let msg = gl.get_program_info_log(program);
                gl.delete_program(program);
                return Err(format!("link error: {msg}"));
            }

            let entry = ProgramEntry {
                program,
                u_time: gl.get_uniform_location(program, "u_time"),
                u_resolution: gl.get_uniform_location(program, "u_resolution"),
                u_origin: gl.get_uniform_location(program, "u_origin"),
                u_accent1: gl.get_uniform_location(program, "u_accent1"),
                u_accent2: gl.get_uniform_location(program, "u_accent2"),
                u_quality: gl.get_uniform_location(program, "u_quality"),
            };
            Ok(entry)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render(
        &mut self,
        gl: &Arc<glow::Context>,
        info: &PaintCallbackInfo,
        sid: u8,
        time_s: f32,
        accent1: [f32; 3],
        accent2: [f32; 3],
        lightweight: bool,
    ) {
        if self.failed.contains(&sid) {
            return;
        }
        self.ensure_gl_context(gl);
        let (Some(shader_version), Some(vbo)) = (self.shader_version, self.vbo) else {
            return;
        };

        if !self.programs.contains_key(&sid) {
            match Self::compile_scene_program(gl, shader_version, sid) {
                Ok(entry) => {
                    self.programs.insert(sid, entry);
                }
                Err(err) => {
                    log::error!("shader_wallpapers: scene {sid} GLSL failed: {err}");
                    self.failed.insert(sid);
                    return;
                }
            }
        }

        let Some(entry) = self.programs.get(&sid) else {
            return;
        };
        let vp = info.viewport_in_pixels();
        if vp.width_px <= 0 || vp.height_px <= 0 {
            return;
        }

        unsafe {
            if !gl.is_program(entry.program) {
                return;
            }
            gl.disable(glow::BLEND);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);

            gl.use_program(Some(entry.program));
            gl.uniform_1_f32(entry.u_time.as_ref(), time_s);
            gl.uniform_2_f32(
                entry.u_resolution.as_ref(),
                vp.width_px as f32,
                vp.height_px as f32,
            );
            gl.uniform_2_f32(
                entry.u_origin.as_ref(),
                vp.left_px as f32,
                vp.from_bottom_px as f32,
            );
            gl.uniform_3_f32(
                entry.u_accent1.as_ref(),
                accent1[0],
                accent1[1],
                accent1[2],
            );
            gl.uniform_3_f32(
                entry.u_accent2.as_ref(),
                accent2[0],
                accent2[1],
                accent2[2],
            );
            gl.uniform_1_f32(entry.u_quality.as_ref(), if lightweight { 0.0 } else { 1.0 });

            if let Some(vao) = self.vao {
                gl.bind_vertex_array(Some(vao));
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
                gl.bind_vertex_array(None);
            } else {
                gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
                gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 8, 0);
                gl.enable_vertex_attrib_array(0);
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
                gl.disable_vertex_attrib_array(0);
                gl.bind_buffer(glow::ARRAY_BUFFER, None);
            }

            gl.use_program(None);
        }
    }
}

unsafe fn compile_shader_unit(
    gl: &glow::Context,
    shader_type: u32,
    source: &str,
) -> Result<glow::Shader, String> {
    let shader = gl.create_shader(shader_type)?;
    gl.shader_source(shader, source);
    gl.compile_shader(shader);
    if gl.get_shader_compile_status(shader) {
        Ok(shader)
    } else {
        let log_str = gl.get_shader_info_log(shader);
        gl.delete_shader(shader);
        Err(log_str)
    }
}

fn color32_to_linear_rgb(c: Color32) -> [f32; 3] {
    [
        c.r() as f32 / 255.0,
        c.g() as f32 / 255.0,
        c.b() as f32 / 255.0,
    ]
}

fn fallback_gradient_colors(scene: WeatherScene) -> (Color32, Color32) {
    match scene {
        WeatherScene::AuroraBorealis => (Color32::from_rgb(5, 16, 28), Color32::from_rgb(4, 8, 16)),
        WeatherScene::LiquidMesh => (Color32::from_rgb(12, 10, 28), Color32::from_rgb(5, 7, 15)),
        WeatherScene::DeepSpace => (Color32::from_rgb(6, 8, 22), Color32::from_rgb(2, 4, 10)),
        WeatherScene::OceanCaustics => (Color32::from_rgb(4, 24, 42), Color32::from_rgb(2, 9, 18)),
        WeatherScene::SolarPlasma => (Color32::from_rgb(20, 8, 8), Color32::from_rgb(5, 4, 10)),
        WeatherScene::CyberGrid => (Color32::from_rgb(16, 8, 34), Color32::from_rgb(6, 4, 18)),
        WeatherScene::BiolumWave => (Color32::from_rgb(6, 12, 28), Color32::from_rgb(3, 6, 14)),
        _ => (Color32::from_rgb(10, 16, 32), Color32::from_rgb(5, 8, 16)),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn paint_shader_wallpaper(
    renderer: Arc<Mutex<ShaderWallpaperRenderer>>,
    painter: &egui::Painter,
    rect: Rect,
    scene: WeatherScene,
    accent1: Color32,
    accent2: Color32,
    animate: bool,
    lightweight: bool,
) {
    let (top_c, bot_c) = fallback_gradient_colors(scene);
    let mut mesh = Mesh::default();
    mesh.colored_vertex(rect.left_top(), top_c);
    mesh.colored_vertex(rect.right_top(), top_c);
    mesh.colored_vertex(rect.right_bottom(), bot_c);
    mesh.colored_vertex(rect.left_bottom(), bot_c);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(Shape::mesh(mesh));

    let Some(sid) = ShaderWallpaperRenderer::scene_id(scene) else {
        return;
    };

    let (time_s, is_failed) = match renderer.lock() {
        Ok(mut guard) => {
            let t = guard.advance_time(animate);
            let f = guard.failed.contains(&sid);
            (t, f)
        }
        Err(_) => return,
    };

    if is_failed {
        return;
    }

    let a1 = color32_to_linear_rgb(accent1);
    let a2 = color32_to_linear_rgb(accent2);
    let renderer_cb = Arc::clone(&renderer);

    let cb = PaintCallback {
        rect,
        callback: Arc::new(CallbackFn::new(
            move |info: PaintCallbackInfo, gl_painter: &egui_glow::Painter| {
                if let Ok(mut state) = renderer_cb.lock() {
                    state.render(gl_painter.gl(), &info, sid, time_s, a1, a2, lightweight);
                }
            },
        )),
    };
    painter.add(Shape::Callback(cb));
}

const VERT_BODY: &str = r#"
void main() {
    gl_Position = vec4(a_pos, 0.0, 1.0);
}
"#;

const COMMON_FRAG: &str = r#"
uniform float u_time;
uniform vec2 u_resolution;
uniform vec2 u_origin;
uniform vec3 u_accent1;
uniform vec3 u_accent2;
uniform float u_quality;

float hash21(vec2 p) {
    vec3 p3 = fract(vec3(p.xyx) * 0.1031);
    p3 += dot(p3, p3.yzx + 33.33);
    return fract((p3.x + p3.y) * p3.z);
}

vec2 hash22(vec2 p) {
    vec3 p3 = fract(vec3(p.xyx) * vec3(0.1031, 0.1030, 0.0973));
    p3 += dot(p3, p3.yzx + 33.33);
    return fract((p3.xx + p3.yz) * p3.zy);
}

float vnoise(vec2 p) {
    vec2 i = floor(p);
    vec2 f = fract(p);
    vec2 u = f * f * (3.0 - 2.0 * f);
    float a = hash21(i);
    float b = hash21(i + vec2(1.0, 0.0));
    float c = hash21(i + vec2(0.0, 1.0));
    float d = hash21(i + vec2(1.0, 1.0));
    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}

float fbm4(vec2 p) {
    float val = 0.0;
    float amp = 0.5;
    mat2 rot = mat2(0.80, 0.60, -0.60, 0.80);
    for (int i = 0; i < 4; i++) {
        if (i == 3 && u_quality < 0.5) {
            break;
        }
        val += amp * vnoise(p);
        p = rot * p * 2.03 + vec2(17.1, 31.7);
        amp *= 0.5;
    }
    return val;
}

float ign(vec2 fc) {
    vec3 magic = vec3(0.06711056, 0.00583715, 52.9829189);
    return fract(magic.z * fract(dot(fc, magic.xy)));
}

vec3 finish_tv_grade(vec3 col, vec2 uv, vec2 fc) {
    vec3 mapped = col / (vec3(1.0) + col * 0.52);
    vec2 d = uv - vec2(0.5);
    float vig = 1.0 - dot(d, d) * 0.42;
    mapped *= clamp(vig, 0.68, 1.0);
    float top_legibility = smoothstep(0.0, 0.18, uv.y);
    mapped *= mix(0.84, 1.0, top_legibility);
    float dither = (ign(fc) - 0.5) / 255.0;
    return clamp(mapped + vec3(dither), 0.0, 1.0);
}
"#;

fn fragment_body_for_scene(sid: u8) -> &'static str {
    match sid {
        0 => FRAG_AURORA_BOREALIS,
        1 => FRAG_LIQUID_MESH,
        2 => FRAG_DEEP_SPACE,
        3 => FRAG_OCEAN_CAUSTICS,
        4 => FRAG_SOLAR_PLASMA,
        5 => FRAG_CYBER_GRID,
        _ => FRAG_BIOLUM_WAVE,
    }
}

const FRAG_AURORA_BOREALIS: &str = r#"
float aurora_curtain(vec2 p, float t, float seed, float base_y, float span_y) {
    float warp = fbm4(vec2(p.x * 0.95 + seed * 3.1 + t * 0.055, seed * 7.3 - t * 0.032));
    float ribbon_y = base_y + (warp - 0.5) * 0.28 + sin(p.x * 1.45 + seed * 4.2 + t * 0.16) * 0.055;
    float dy = p.y - ribbon_y;
    float under_soft = smoothstep(-0.045, 0.015, dy);
    float up_fade = exp(-max(dy, 0.0) / span_y);
    float bottom_rim = exp(-abs(dy) * 34.0);
    float rays = 0.65 + 0.35 * sin(p.x * 14.0 + warp * 9.0 + t * 0.42 + seed * 5.0);
    float micro = 0.72 + 0.28 * vnoise(vec2(p.x * 12.0 + t * 0.22, p.y * 2.6 - t * 0.15 + seed));
    return (up_fade * under_soft * 0.85 + bottom_rim * 0.55) * rays * micro;
}

void main() {
    vec2 uv = (gl_FragCoord.xy - u_origin) / max(u_resolution, vec2(1.0));
    float aspect = u_resolution.x / max(u_resolution.y, 1.0);
    vec2 p = vec2((uv.x - 0.5) * aspect, uv.y);
    float t = u_time;

    vec3 col = mix(vec3(0.016, 0.038, 0.082), vec3(0.008, 0.016, 0.042), clamp(uv.y, 0.0, 1.0));

    // Upper twinkling arctic starfield
    vec2 sg = vec2(p.x, uv.y) * 54.0;
    vec2 sid_cell = floor(sg);
    vec2 sf = fract(sg) - 0.5;
    vec2 sj = hash22(sid_cell) - 0.5;
    float sd = length(sf - sj * 0.65);
    float sp = hash21(sid_cell + vec2(11.3, 27.9));
    if (sp > 0.91 && uv.y > 0.24) {
        float tw = 0.55 + 0.45 * sin(t * (1.2 + sp * 2.5) + sp * 40.0);
        float star = smoothstep(0.11, 0.0, sd) * tw * smoothstep(0.24, 0.55, uv.y);
        col += mix(vec3(0.76, 0.88, 1.0), vec3(1.0, 0.94, 0.84), fract(sp * 19.7)) * star * 0.85;
    }

    // Three layered volumetric aurora curtains
    vec3 aurora_total = vec3(0.0);
    float h_pos = clamp((uv.y - 0.20) / 0.75, 0.0, 1.0);
    vec3 curtain_col_a = mix(vec3(0.08, 0.96, 0.58), vec3(0.12, 0.72, 0.95), smoothstep(0.0, 0.55, h_pos));
    curtain_col_a = mix(curtain_col_a, vec3(0.58, 0.26, 0.92), smoothstep(0.45, 0.95, h_pos));

    float a1 = aurora_curtain(p, t, 1.0, 0.34, 0.24);
    float a2 = aurora_curtain(p + vec2(0.32, 0.0), t * 0.85, 2.4, 0.42, 0.28);
    float a3 = aurora_curtain(p - vec2(0.25, 0.0), t * 0.70, 4.1, 0.50, 0.22);

    aurora_total += curtain_col_a * a1 * 0.72;
    aurora_total += mix(vec3(0.06, 0.88, 0.74), vec3(0.44, 0.36, 0.96), h_pos) * a2 * 0.56;
    aurora_total += mix(vec3(0.18, 0.82, 0.92), vec3(0.78, 0.28, 0.72), h_pos) * a3 * 0.42;

    float sky_mask = smoothstep(0.14, 0.24, uv.y);
    col += aurora_total * sky_mask;

    // Arctic mountain silhouette rim-lit by the aurora
    float ridge1 = 0.145 + 0.065 * fbm4(vec2(p.x * 2.2 + 1.4, 2.1));
    float ridge2 = 0.125 + 0.045 * fbm4(vec2(p.x * 3.8 + 8.2, 5.4));
    float m_h = max(ridge1, ridge2);
    float in_mtn = smoothstep(m_h + 0.004, m_h - 0.004, uv.y);
    float rim = exp(-abs(uv.y - m_h) * 140.0) * smoothstep(0.12, 0.16, uv.y);
    vec3 mtn_col = vec3(0.014, 0.024, 0.042) + aurora_total * 0.09 + vec3(0.08, 0.75, 0.58) * rim * 0.24;
    col = mix(col, mtn_col, in_mtn);

    // Calm rippled arctic fjord water reflection in bottom 13%
    float water_y = 0.125;
    if (uv.y < water_y) {
        float depth = (water_y - uv.y) / water_y;
        float ripple = (vnoise(vec2(p.x * 26.0, uv.y * 120.0 - t * 0.85)) - 0.5) * 0.035;
        vec2 rp = vec2(p.x + ripple, water_y + depth * 0.42);
        float ra = aurora_curtain(rp, t, 1.0, 0.34, 0.25) * 0.65 + aurora_curtain(rp, t * 0.85, 2.4, 0.42, 0.28) * 0.45;
        vec3 refl = mix(vec3(0.012, 0.028, 0.056), vec3(0.08, 0.78, 0.56) * ra, 0.52);
        refl += vec3(0.02, 0.04, 0.07) * (1.0 - depth) * 0.4;
        col = mix(col, refl, smoothstep(water_y, water_y - 0.01, uv.y));
    }

    FRAG_OUT = vec4(finish_tv_grade(col, uv, gl_FragCoord.xy), 1.0);
}
"#;

const FRAG_LIQUID_MESH: &str = r#"
float liquid_field(vec2 p, float t, out vec2 grad_q, out float second_f) {
    vec2 q = vec2(
        fbm4(p + vec2(t * 0.055, -t * 0.038)),
        fbm4(p + vec2(5.2 - t * 0.042, 1.3 + t * 0.048))
    );
    vec2 r = vec2(
        fbm4(p + 2.25 * q + vec2(1.7 + t * 0.068, 9.2)),
        fbm4(p + 2.25 * q + vec2(8.3, 2.8 - t * 0.054))
    );
    grad_q = q;
    second_f = clamp(length(r) * 0.72, 0.0, 1.0);
    return fbm4(p + 1.85 * r + vec2(-t * 0.025, t * 0.03));
}

void main() {
    vec2 uv = (gl_FragCoord.xy - u_origin) / max(u_resolution, vec2(1.0));
    float aspect = u_resolution.x / max(u_resolution.y, 1.0);
    vec2 p = (uv - 0.5) * vec2(aspect, 1.0) * 1.65;
    float t = u_time;

    vec2 q0;
    float rlen0;
    float f0 = liquid_field(p, t, q0, rlen0);

    vec2 eps = vec2(0.025, 0.0);
    vec2 qt;
    float rt;
    float fx = liquid_field(p + eps.xy, t, qt, rt);
    float fy = liquid_field(p + eps.yx, t, qt, rt);
    vec3 n = normalize(vec3((f0 - fx) * 14.0, (f0 - fy) * 14.0, 1.0));

    vec3 deep_base = mix(vec3(0.018, 0.022, 0.048), u_accent1 * 0.14, 0.35);
    vec3 mid_tone = mix(deep_base, u_accent1 * 0.85, smoothstep(0.22, 0.72, f0));
    vec3 col = mix(mid_tone, u_accent2 * 0.92, smoothstep(0.32, 0.88, q0.x * 0.65 + rlen0 * 0.45));

    // Silky velvet fold highlights and soft specular sheen
    vec3 light_dir = normalize(vec3(0.45, 0.65, 0.62));
    vec3 half_vec = normalize(light_dir + vec3(0.0, 0.0, 1.0));
    float diff = clamp(dot(n, light_dir), 0.0, 1.0);
    float spec = pow(max(dot(n, half_vec), 0.0001), 18.0);
    float crest = smoothstep(0.56, 0.92, f0);

    col *= 0.58 + 0.58 * diff;
    col += mix(u_accent1, vec3(0.92, 0.96, 1.0), 0.45) * spec * 0.28;
    col += u_accent2 * crest * 0.22;

    // Gentle ambient mist drift
    float mist = smoothstep(0.35, 0.85, fbm4(p * 0.8 - vec2(t * 0.02, t * 0.015)));
    col = mix(col, col * 1.15 + u_accent1 * 0.08, mist * 0.35);

    FRAG_OUT = vec4(finish_tv_grade(col, uv, gl_FragCoord.xy), 1.0);
}
"#;

const FRAG_DEEP_SPACE: &str = r#"
vec3 star_layer(vec2 p, float scale, float t, float seed) {
    vec2 gp = p * scale;
    vec2 cid = floor(gp);
    vec2 f = fract(gp) - 0.5;
    vec2 rnd = hash22(cid + vec2(seed * 17.3, seed * 31.1));
    float prob = fract(rnd.x * 23.17 + rnd.y * 11.73);
    if (prob < 0.78) {
        return vec3(0.0);
    }
    vec2 offset = (rnd - 0.5) * 0.68;
    vec2 d = f - offset;
    float dist = length(d);
    float size_v = mix(0.04, 0.14, fract(prob * 19.3));
    float core = exp(-dist * dist / (size_v * size_v));
    float tw = 0.68 + 0.32 * sin(t * (0.9 + fract(rnd.y * 7.0) * 1.8) + rnd.x * 45.0);

    // Subtle 4-point diffraction cross on the brightest 8% of stars
    float flare = 0.0;
    if (prob > 0.96) {
        float ax = exp(-abs(d.y) * 58.0) * exp(-abs(d.x) * 8.5);
        float ay = exp(-abs(d.x) * 58.0) * exp(-abs(d.y) * 8.5);
        flare = (ax + ay) * 0.42;
    }

    vec3 scol = mix(vec3(0.68, 0.82, 1.0), vec3(1.0, 0.90, 0.74), fract(rnd.x * 13.7));
    return scol * (core + flare) * tw;
}

void main() {
    vec2 uv = (gl_FragCoord.xy - u_origin) / max(u_resolution, vec2(1.0));
    float aspect = u_resolution.x / max(u_resolution.y, 1.0);
    vec2 p = (uv - 0.5) * vec2(aspect, 1.0);
    float t = u_time;

    vec3 col = mix(vec3(0.008, 0.012, 0.030), vec3(0.004, 0.006, 0.016), length(p) * 0.9);

    // Slow celestial drift coordinates
    vec2 np = p * 1.45 + vec2(t * 0.011, -t * 0.006);
    float w1 = fbm4(np + vec2(1.2, 3.4));
    float w2 = fbm4(np * 1.6 - vec2(w1 * 1.35, -t * 0.014));
    float ridge = pow(max(1.0 - abs(w2 * 2.0 - 1.0), 0.0001), 2.4);

    // Dual-palette emission nebula + accent harmony
    vec3 neb_cool = mix(vec3(0.08, 0.24, 0.62), vec3(0.14, 0.68, 0.86), w1);
    vec3 neb_warm = mix(vec3(0.46, 0.14, 0.56), u_accent2 * 0.95, w2);
    float cloud_mask = smoothstep(0.32, 0.78, w1 * 0.65 + w2 * 0.35);
    vec3 nebula = mix(neb_cool, neb_warm, smoothstep(0.38, 0.72, w2)) * cloud_mask * 0.72;
    nebula += mix(vec3(0.95, 0.52, 0.82), u_accent1, 0.35) * ridge * 0.34;

    // Dark foreground interstellar dust lanes carving cosmic depth
    float dust = smoothstep(0.46, 0.72, fbm4(np * 2.1 + vec2(4.7, -2.3) + w1 * 0.45));
    col += nebula * (1.0 - dust * 0.78);

    // Subtle cosmic core glow
    float core_dist = length(p - vec2(-0.18, 0.08));
    col += mix(vec3(0.18, 0.32, 0.68), u_accent1, 0.25) * exp(-core_dist * core_dist * 3.8) * (1.0 - dust * 0.55) * 0.28;

    // 3 parallax starfield depth layers
    col += star_layer(p + vec2(t * 0.003, 0.0), 18.0, t, 1.0) * 0.45;
    col += star_layer(p + vec2(t * 0.006, t * 0.002), 34.0, t, 2.0) * 0.65;
    col += star_layer(p + vec2(t * 0.010, -t * 0.003), 11.0, t, 3.0) * 0.95;

    FRAG_OUT = vec4(finish_tv_grade(col, uv, gl_FragCoord.xy), 1.0);
}
"#;

const FRAG_OCEAN_CAUSTICS: &str = r#"
float caustic_web(vec2 p, float t) {
    vec2 i = p;
    float c = 0.0;
    float inten = 0.055;
    mat2 rot = mat2(0.86, 0.51, -0.51, 0.86);
    for (int n = 0; n < 4; n++) {
        if (n == 3 && u_quality < 0.5) {
            break;
        }
        float fn = float(n) + 1.0;
        float tm = t * (0.45 - 0.14 / fn);
        i = rot * i * 1.18 + vec2(
            cos(tm - i.x * 1.25) + sin(tm + i.y * 1.35),
            sin(tm - i.y * 1.15) + cos(tm + i.x * 1.45)
        ) * 0.62;
        float wave = abs(sin(i.x + tm * 0.6) + cos(i.y - tm * 0.5));
        c += 1.0 / max(wave / inten, 0.09);
    }
    c /= 4.0;
    return clamp(pow(max(c * 0.13, 0.0001), 2.2), 0.0, 1.8);
}

void main() {
    vec2 uv = (gl_FragCoord.xy - u_origin) / max(u_resolution, vec2(1.0));
    float aspect = u_resolution.x / max(u_resolution.y, 1.0);
    vec2 p = vec2((uv.x - 0.5) * aspect, uv.y);
    float t = u_time;

    // Deep abyssal twilight ocean water gradient
    vec3 abyss = mix(vec3(0.008, 0.028, 0.068), vec3(0.018, 0.145, 0.255), pow(clamp(uv.y, 0.0001, 1.0), 1.35));
    vec3 col = abyss;

    // Volumetric underwater sun/moon god-rays slanting down from surface
    float slant_x = p.x - (1.0 - uv.y) * 0.16;
    float beam_noise = fbm4(vec2(slant_x * 4.2 + t * 0.08, t * 0.05));
    float beams = pow(max(smoothstep(0.26, 0.82, beam_noise), 0.0001), 1.6);
    float top_falloff = pow(clamp(uv.y, 0.0001, 1.0), 1.4) * smoothstep(1.0, 0.55, abs(p.x * 0.72));
    col += mix(vec3(0.08, 0.58, 0.78), vec3(0.42, 0.92, 0.98), beams) * beams * top_falloff * 0.52;

    // Perspective water surface / seabed refractive caustic webs
    vec2 cp = vec2(p.x * (1.25 - uv.y * 0.45), uv.y * 1.45);
    float c1 = caustic_web(cp * 2.1, t);
    float c2 = caustic_web(cp * 1.35 + vec2(3.7, -1.9), -t * 0.75);
    float caustic = c1 * 0.65 + c2 * 0.45;
    float surface_band = 0.35 + 0.65 * smoothstep(0.05, 0.95, uv.y);
    col += mix(vec3(0.06, 0.64, 0.84), vec3(0.55, 0.98, 0.96), clamp(caustic * 0.7, 0.0, 1.0)) * caustic * surface_band * 0.48;

    // Drifting bioluminescent bokeh plankton motes
    vec2 bp = p * 9.0 - vec2(t * 0.09, t * 0.24);
    vec2 bid = floor(bp);
    vec2 bf = fract(bp) - 0.5;
    vec2 br = hash22(bid);
    if (br.x > 0.74) {
        vec2 center = (br - 0.5) * 0.55 + vec2(sin(t * 1.1 + br.y * 12.0) * 0.12, 0.0);
        float d = length(bf - center);
        float rad = mix(0.08, 0.22, br.y);
        float bokeh = smoothstep(rad, rad * 0.25, d) * (0.45 + 0.55 * sin(t * 1.4 + br.x * 20.0));
        col += mix(vec3(0.24, 0.92, 0.86), u_accent1, 0.30) * bokeh * 0.36;
    }

    FRAG_OUT = vec4(finish_tv_grade(col, uv, gl_FragCoord.xy), 1.0);
}
"#;

const FRAG_SOLAR_PLASMA: &str = r#"
void main() {
    vec2 uv = (gl_FragCoord.xy - u_origin) / max(u_resolution, vec2(1.0));
    float aspect = u_resolution.x / max(u_resolution.y, 1.0);
    vec2 p = (uv - vec2(0.5, 0.56)) * vec2(aspect, 1.0);
    float t = u_time;

    float r = length(p);
    float ang = atan(p.y, p.x);

    // Deep cosmos backdrop with subtle star specks outside the corona
    vec3 col = mix(vec3(0.010, 0.008, 0.020), vec3(0.004, 0.004, 0.010), clamp(r * 0.85, 0.0, 1.0));
    vec2 sp = p * 36.0;
    vec2 sid = floor(sp);
    vec2 sf = fract(sp) - 0.5;
    float sh = hash21(sid);
    if (sh > 0.93 && r > 0.30) {
        float tw = 0.6 + 0.4 * sin(t * 1.5 + sh * 31.0);
        col += vec3(0.95, 0.88, 0.78) * smoothstep(0.11, 0.0, length(sf - (hash22(sid) - 0.5) * 0.6)) * tw * smoothstep(0.30, 0.55, r) * 0.55;
    }

    // Polar coordinates for radially streaming magnetic coronal plumes
    float sun_r = 0.165;
    float radial = max(r - sun_r, 0.0);
    vec2 polar_a = vec2(ang * 2.2, r * 3.8 - t * 0.24);
    vec2 polar_b = vec2((ang + 1.57) * 3.4, r * 5.2 - t * 0.34);
    float plume_a = fbm4(vec2(cos(ang) * 2.4, sin(ang) * 2.4) + vec2(radial * 3.5 - t * 0.22, t * 0.08));
    float plume_b = fbm4(vec2(cos(ang * 2.0) * 1.8, sin(ang * 2.0) * 1.8) - vec2(radial * 4.4 - t * 0.31, -t * 0.11));
    float rays = smoothstep(0.28, 0.82, plume_a * 0.62 + plume_b * 0.48 + 0.10 * sin(polar_a.x + polar_b.x * 0.5));

    float corona_env = exp(-radial * 4.6) * (0.55 + 0.85 * rays) + exp(-radial * 13.0) * 0.75;
    vec3 heat_col = mix(vec3(0.45, 0.05, 0.08), vec3(0.96, 0.34, 0.06), smoothstep(0.10, 0.55, corona_env));
    heat_col = mix(heat_col, vec3(1.0, 0.78, 0.32), smoothstep(0.48, 0.95, corona_env));
    heat_col = mix(heat_col, vec3(1.0, 0.97, 0.90), smoothstep(0.88, 1.35, corona_env));

    // Incandescent eclipse diamond-ring rim
    float rim_dist = abs(r - sun_r);
    float inner_ring = exp(-rim_dist * 125.0);
    float diamond = exp(-length(p - normalize(vec2(0.72, 0.68)) * sun_r) * 14.0);
    float outside = smoothstep(sun_r - 0.008, sun_r + 0.006, r);

    col += heat_col * corona_env * outside * 0.95;
    col += vec3(1.0, 0.86, 0.56) * inner_ring * 0.88;
    col += vec3(1.0, 0.95, 0.84) * diamond * 0.95;

    // Occluding dark lunar disc in center with slight atmospheric bleed on limb
    float lunar = smoothstep(sun_r + 0.003, sun_r - 0.004, r);
    vec3 lunar_col = vec3(0.012, 0.010, 0.018) + vec3(0.28, 0.06, 0.03) * exp(-max(sun_r - r, 0.0) * 55.0);
    col = mix(col, lunar_col, lunar);

    // Subtle rising solar ember sparks
    vec2 ep = p * 14.0 - vec2(0.0, t * 0.35);
    vec2 eid = floor(ep);
    vec2 ef = fract(ep) - 0.5;
    float eh = hash21(eid + vec2(9.1, 3.7));
    if (eh > 0.86 && r > sun_r + 0.04) {
        float ed = length(ef - (hash22(eid) - 0.5) * 0.55);
        float glow = smoothstep(0.10, 0.0, ed) * exp(-radial * 2.8);
        col += vec3(1.0, 0.58, 0.16) * glow * 0.75;
    }

    FRAG_OUT = vec4(finish_tv_grade(col, uv, gl_FragCoord.xy), 1.0);
}
"#;

const FRAG_CYBER_GRID: &str = r#"
void main() {
    vec2 uv = (gl_FragCoord.xy - u_origin) / max(u_resolution, vec2(1.0));
    float aspect = u_resolution.x / max(u_resolution.y, 1.0);
    vec2 p = vec2((uv.x - 0.5) * aspect, uv.y);
    float t = u_time;

    float horizon = 0.42;
    vec3 sky = mix(vec3(0.18, 0.04, 0.28), vec3(0.02, 0.02, 0.09), smoothstep(horizon, 0.96, uv.y));
    sky += vec3(0.45, 0.10, 0.38) * exp(-abs(uv.y - horizon) * 14.0) * 0.65;

    // Upper synthwave stars
    vec2 sp = vec2(p.x, uv.y) * 44.0;
    vec2 sid = floor(sp);
    vec2 sf = fract(sp) - 0.5;
    float sh = hash21(sid);
    if (sh > 0.91 && uv.y > horizon + 0.08) {
        float tw = 0.6 + 0.4 * sin(t * 1.4 + sh * 35.0);
        sky += vec3(0.84, 0.92, 1.0) * smoothstep(0.10, 0.0, length(sf - (hash22(sid) - 0.5) * 0.6)) * tw * smoothstep(horizon + 0.08, 0.72, uv.y) * 0.75;
    }

    // Segmented retro vaporwave sun hovering behind mountain skyline
    vec2 sun_pos = vec2(0.0, horizon + 0.16);
    float sd = length(p - sun_pos);
    float sun_r = 0.21;
    vec3 sun_grad = mix(vec3(1.0, 0.20, 0.55), vec3(1.0, 0.84, 0.22), clamp((p.y - (horizon - 0.02)) / 0.34, 0.0, 1.0));
    float sun_halo = exp(-sd * 5.8) * 0.55;
    sky += mix(vec3(0.96, 0.22, 0.58), vec3(1.0, 0.55, 0.22), 0.4) * sun_halo;

    if (sd < sun_r + 0.01) {
        float sun_disc = smoothstep(sun_r + 0.004, sun_r - 0.004, sd);
        float rel_y = clamp((sun_pos.y + sun_r - p.y) / (sun_r * 2.0), 0.0, 1.0);
        float stripe_phase = fract(rel_y * 11.0 - t * 0.22);
        float cut_thresh = mix(0.0, 0.58, smoothstep(0.32, 0.92, rel_y));
        float stripe_mask = smoothstep(cut_thresh, cut_thresh + 0.08, stripe_phase);
        if (rel_y < 0.30) {
            stripe_mask = 1.0;
        }
        sky = mix(sky, sun_grad * 1.15, sun_disc * stripe_mask);
    }

    // Jagged horizon mountain range rim-lit in neon magenta/cyan
    float peak_a = abs(vnoise(vec2(p.x * 4.5 + 1.2, 0.5)) - 0.5) * 2.0;
    float peak_b = vnoise(vec2(p.x * 11.0 - 3.7, 2.3)) * 0.35;
    float mtn_h = horizon + (peak_a * 0.085 + peak_b * 0.035) * smoothstep(0.06, 0.34, abs(p.x));
    float in_mtn = smoothstep(mtn_h + 0.003, mtn_h - 0.003, uv.y) * step(horizon, uv.y);
    float mtn_rim = exp(-abs(uv.y - mtn_h) * 260.0) * smoothstep(horizon, horizon + 0.01, uv.y);
    vec3 mtn_col = vec3(0.03, 0.015, 0.07) + mix(vec3(0.16, 0.86, 1.0), vec3(1.0, 0.22, 0.68), 0.5) * mtn_rim * 0.95;
    sky = mix(sky, mtn_col, in_mtn);

    vec3 col = sky;

    // Perspective 3D scrolling neon grid floor below horizon (analytic anti-aliased lines)
    if (uv.y < horizon) {
        float depth_uv = max(horizon - uv.y, 0.0018);
        float z = 0.32 / depth_uv;
        float wx = p.x * z * 1.95;
        float wz = z + t * 1.45;

        vec2 gv = abs(fract(vec2(wx, wz) - 0.5) - 0.5);
        float aa_x = clamp(0.014 * z + 0.018, 0.018, 0.32);
        float aa_z = clamp(0.016 * z + 0.020, 0.020, 0.36);
        float lx = smoothstep(aa_x * 1.8, aa_x * 0.25, gv.x);
        float lz = smoothstep(aa_z * 1.8, aa_z * 0.25, gv.y);
        float grid = clamp(max(lx, lz), 0.0, 1.0);

        float dist_fade = exp(-z * 0.048) * smoothstep(0.0, 0.035, depth_uv);
        vec3 line_col = mix(vec3(0.10, 0.92, 1.0), u_accent1, 0.28);
        vec3 floor_col = vec3(0.020, 0.010, 0.055);
        // Sun reflection shimmer down the center corridor
        float sun_refl = exp(-abs(p.x) * (5.2 - depth_uv * 6.0)) * (0.35 + 0.65 * smoothstep(0.0, 0.25, depth_uv));
        floor_col += vec3(0.95, 0.20, 0.58) * sun_refl * 0.22;
        floor_col += line_col * grid * dist_fade * 1.05;

        // Crisp neon horizon laser line
        float h_line = exp(-depth_uv * 240.0);
        floor_col += vec3(1.0, 0.38, 0.78) * h_line * 0.95;
        col = mix(sky, floor_col, smoothstep(horizon, horizon - 0.004, uv.y));
    }

    FRAG_OUT = vec4(finish_tv_grade(col, uv, gl_FragCoord.xy), 1.0);
}
"#;

const FRAG_BIOLUM_WAVE: &str = r#"
vec3 silk_ribbon(vec2 p, float t, float idx, vec3 tint) {
    float spd = 0.28 + idx * 0.045;
    float y_base = -0.22 + idx * 0.11;
    float wave = sin(p.x * (1.85 + idx * 0.22) + t * spd + idx * 1.35) * (0.13 + 0.02 * idx)
               + cos(p.x * (0.92 - idx * 0.07) - t * spd * 0.68 + idx * 2.1) * 0.085
               + (vnoise(vec2(p.x * 1.4 + idx * 3.1, t * 0.16 + idx)) - 0.5) * 0.075;

    float dy = p.y - (y_base + wave);
    float body = smoothstep(0.24, -0.18, dy) * 0.16;
    float thick_glow = exp(-abs(dy) * 10.5) * 0.42;
    float edge_rim = exp(-abs(dy) * 72.0) * 0.85;
    float shimmer = 0.78 + 0.22 * sin(p.x * 4.0 + t * 0.6 + idx * 2.4);

    vec3 rim_col = mix(tint, vec3(0.94, 0.97, 1.0), 0.55);
    return tint * (body + thick_glow) * shimmer + rim_col * edge_rim * shimmer;
}

void main() {
    vec2 uv = (gl_FragCoord.xy - u_origin) / max(u_resolution, vec2(1.0));
    float aspect = u_resolution.x / max(u_resolution.y, 1.0);
    vec2 p = (uv - 0.5) * vec2(aspect, 1.0);
    float t = u_time;

    // Deep midnight velvet XMB backdrop subtly harmonized with accent hues
    vec3 top_bg = mix(vec3(0.014, 0.022, 0.056), u_accent1 * 0.18, 0.38);
    vec3 bot_bg = mix(vec3(0.008, 0.012, 0.030), u_accent2 * 0.14, 0.30);
    vec3 col = mix(bot_bg, top_bg, clamp(uv.y, 0.0, 1.0));

    // Soft radial ambient glow behind the wave center
    col += mix(u_accent1, u_accent2, 0.5) * exp(-dot(p, p) * 1.8) * 0.14;

    // 5 overlapping flowing translucent silk ribbons
    col += silk_ribbon(p, t, 0.0, u_accent1 * 0.95);
    col += silk_ribbon(p, t, 1.0, mix(u_accent1, u_accent2, 0.45));
    col += silk_ribbon(p, t, 2.0, u_accent2 * 0.95);
    col += silk_ribbon(p, t, 3.0, mix(u_accent2, vec3(0.75, 0.88, 1.0), 0.42));
    col += silk_ribbon(p, t, 4.0, mix(u_accent1, vec3(0.88, 0.94, 1.0), 0.55)) * 0.82;

    // Delicate floating bokeh dust particles drifting along the ribbons
    vec2 dp = p * 7.5 - vec2(t * 0.12, -t * 0.04);
    vec2 did = floor(dp);
    vec2 df = fract(dp) - 0.5;
    vec2 dr = hash22(did);
    if (dr.x > 0.76) {
        vec2 center = (dr - 0.5) * 0.62 + vec2(0.0, sin(t * 0.9 + dr.y * 14.0) * 0.10);
        float d = length(df - center);
        float rad = mix(0.05, 0.16, dr.y);
        float bokeh = smoothstep(rad, rad * 0.2, d) * (0.45 + 0.55 * sin(t * 1.3 + dr.x * 24.0));
        col += mix(u_accent1, vec3(0.95, 0.98, 1.0), 0.55) * bokeh * 0.28;
    }

    FRAG_OUT = vec4(finish_tv_grade(col, uv, gl_FragCoord.xy), 1.0);
}
"#;
