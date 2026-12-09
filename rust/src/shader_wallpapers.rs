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

struct BlitProgram {
    program: glow::Program,
    u_tex: Option<glow::UniformLocation>,
    u_resolution: Option<glow::UniformLocation>,
    u_origin: Option<glow::UniformLocation>,
}

pub struct ShaderWallpaperRenderer {
    gl_ptr: usize,
    shader_version: Option<ShaderVersion>,
    vbo: Option<glow::Buffer>,
    vao: Option<glow::VertexArray>,
    fbo: Option<glow::Framebuffer>,
    fbo_tex: Option<glow::Texture>,
    fbo_size: (i32, i32),
    fbo_failed: bool,
    blit_prog: Option<BlitProgram>,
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
            fbo: None,
            fbo_tex: None,
            fbo_size: (0, 0),
            fbo_failed: false,
            blit_prog: None,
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
            if let Some(blit) = self.blit_prog.take() {
                gl.delete_program(blit.program);
            }
            if let Some(fbo) = self.fbo.take() {
                gl.delete_framebuffer(fbo);
            }
            if let Some(tex) = self.fbo_tex.take() {
                gl.delete_texture(tex);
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
        self.fbo_size = (0, 0);
        self.fbo_failed = false;
        self.failed.clear();
    }

    fn advance_time(&mut self, animate: bool) -> f32 {
        let now = Instant::now();
        if animate {
            if let Some(prev) = self.last_tick {
                let dt = now.saturating_duration_since(prev).as_secs_f32().clamp(0.0, 0.1);
                // Keep u_time bounded cleanly for FP16/FP32 phase precision (200 * PI).
                self.anim_time = (self.anim_time + dt) % 628.3185;
            }
            self.last_tick = Some(now);
        } else {
            self.last_tick = None;
        }
        self.anim_time
    }

    fn target_fbo_size(sid: u8, vp_w: i32, vp_h: i32, lightweight: bool) -> (i32, i32) {
        let base_w: i32 = match (sid, lightweight) {
            (2 | 5, false) => 640, // Crisp detail scenes: DeepSpace, CyberGrid (9x fewer pixels than 1080p)
            (2 | 5, true) => 480,
            (_, false) => 384,     // Soft atmospheric scenes (25x fewer pixels than 1080p)
            (_, true) => 288,
        };
        let aspect_h = (base_w as f32 * (vp_h.max(1) as f32 / vp_w.max(1) as f32)).round() as i32;
        let max_h = if matches!(sid, 2 | 5) { 720 } else { 512 };
        (base_w.min(vp_w.max(64)), aspect_h.clamp(64, max_h).min(vp_h.max(64)))
    }

    fn ensure_gl_context(&mut self, gl: &Arc<glow::Context>) {
        let current_ptr = Arc::as_ptr(gl) as usize;
        if self.gl_ptr != current_ptr {
            // Android EGL context recreation invalidates old GL handles; never delete stale ones on the new context.
            self.shader_version = None;
            self.vbo = None;
            self.vao = None;
            self.fbo = None;
            self.fbo_tex = None;
            self.fbo_size = (0, 0);
            self.fbo_failed = false;
            self.blit_prog = None;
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

    fn ensure_fbo(
        &mut self,
        gl: &glow::Context,
        shader_version: ShaderVersion,
        target_w: i32,
        target_h: i32,
        restore_fbo: Option<glow::Framebuffer>,
    ) -> bool {
        if self.fbo_failed {
            return false;
        }
        if self.blit_prog.is_none() {
            match Self::compile_blit_program(gl, shader_version) {
                Ok(prog) => self.blit_prog = Some(prog),
                Err(err) => {
                    log::error!("shader_wallpapers: blit shader failed: {err}");
                    self.fbo_failed = true;
                    return false;
                }
            }
        }
        if self.fbo.is_some() && self.fbo_tex.is_some() && self.fbo_size == (target_w, target_h) {
            return true;
        }

        unsafe {
            let fbo = match self.fbo {
                Some(f) => f,
                None => match gl.create_framebuffer() {
                    Ok(f) => {
                        self.fbo = Some(f);
                        f
                    }
                    Err(err) => {
                        log::error!("shader_wallpapers: create_framebuffer failed: {err}");
                        if let Some(b) = self.blit_prog.take() {
                            gl.delete_program(b.program);
                        }
                        self.fbo_failed = true;
                        return false;
                    }
                },
            };
            let tex = match self.fbo_tex {
                Some(t) => t,
                None => match gl.create_texture() {
                    Ok(t) => {
                        self.fbo_tex = Some(t);
                        t
                    }
                    Err(err) => {
                        log::error!("shader_wallpapers: create_texture failed: {err}");
                        if let Some(f) = self.fbo.take() {
                            gl.delete_framebuffer(f);
                        }
                        if let Some(b) = self.blit_prog.take() {
                            gl.delete_program(b.program);
                        }
                        self.fbo_failed = true;
                        return false;
                    }
                },
            };

            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA as i32,
                target_w,
                target_h,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );

            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(tex),
                0,
            );
            let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
            gl.bind_framebuffer(glow::FRAMEBUFFER, restore_fbo);
            gl.bind_texture(glow::TEXTURE_2D, None);

            if status != glow::FRAMEBUFFER_COMPLETE {
                log::warn!("shader_wallpapers: FBO incomplete (status=0x{status:X}), falling back to direct render");
                if let Some(f) = self.fbo.take() {
                    gl.delete_framebuffer(f);
                }
                if let Some(t) = self.fbo_tex.take() {
                    gl.delete_texture(t);
                }
                if let Some(b) = self.blit_prog.take() {
                    gl.delete_program(b.program);
                }
                self.fbo_size = (0, 0);
                self.fbo_failed = true;
                return false;
            }
            self.fbo_size = (target_w, target_h);
            true
        }
    }

    fn build_headers(shader_version: ShaderVersion) -> (&'static str, String) {
        let vert_prefix = if shader_version.is_new_shader_interface() {
            "in vec2 a_pos;\n"
        } else {
            "attribute vec2 a_pos;\n"
        };
        let frag_precision = if shader_version.is_embedded() {
            "precision mediump float;\n#ifdef GL_FRAGMENT_PRECISION_HIGH\n#define HIGHP highp\n#else\n#define HIGHP mediump\n#endif\n"
        } else {
            "#define HIGHP\n"
        };
        let frag_iface = if shader_version.is_new_shader_interface() {
            "out vec4 o_frag_color;\n#define FRAG_OUT o_frag_color\n#define TEX2D texture\n"
        } else {
            "#define FRAG_OUT gl_FragColor\n#define TEX2D texture2D\n"
        };
        let frag_header = format!(
            "{}{}{}",
            shader_version.version_declaration(),
            frag_precision,
            frag_iface
        );
        (vert_prefix, frag_header)
    }

    fn compile_and_link(
        gl: &glow::Context,
        vert_src: &str,
        frag_src: &str,
    ) -> Result<glow::Program, String> {
        unsafe {
            let vert = compile_shader_unit(gl, glow::VERTEX_SHADER, vert_src)?;
            let frag = match compile_shader_unit(gl, glow::FRAGMENT_SHADER, frag_src) {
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
            Ok(program)
        }
    }

    fn compile_blit_program(
        gl: &glow::Context,
        shader_version: ShaderVersion,
    ) -> Result<BlitProgram, String> {
        let (vert_prefix, frag_header) = Self::build_headers(shader_version);
        let vert_src = format!(
            "{}{}{}",
            shader_version.version_declaration(),
            vert_prefix,
            VERT_BODY
        );
        let frag_src = format!("{frag_header}{FRAG_BLIT}");
        let program = Self::compile_and_link(gl, &vert_src, &frag_src)?;
        unsafe {
            Ok(BlitProgram {
                program,
                u_tex: gl.get_uniform_location(program, "u_tex"),
                u_resolution: gl.get_uniform_location(program, "u_resolution"),
                u_origin: gl.get_uniform_location(program, "u_origin"),
            })
        }
    }

    fn compile_scene_program(
        gl: &glow::Context,
        shader_version: ShaderVersion,
        sid: u8,
    ) -> Result<ProgramEntry, String> {
        let (vert_prefix, frag_header) = Self::build_headers(shader_version);
        let vert_src = format!(
            "{}{}{}",
            shader_version.version_declaration(),
            vert_prefix,
            VERT_BODY
        );
        let frag_body = fragment_body_for_scene(sid);
        let frag_src = format!("{frag_header}{COMMON_FRAG}{frag_body}");
        let program = Self::compile_and_link(gl, &vert_src, &frag_src)?;
        unsafe {
            Ok(ProgramEntry {
                program,
                u_time: gl.get_uniform_location(program, "u_time"),
                u_resolution: gl.get_uniform_location(program, "u_resolution"),
                u_origin: gl.get_uniform_location(program, "u_origin"),
                u_accent1: gl.get_uniform_location(program, "u_accent1"),
                u_accent2: gl.get_uniform_location(program, "u_accent2"),
                u_quality: gl.get_uniform_location(program, "u_quality"),
            })
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_fullscreen_triangle(&self, gl: &glow::Context, vbo: glow::Buffer) {
        unsafe {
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
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render(
        &mut self,
        gl_painter: &egui_glow::Painter,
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
        let gl = gl_painter.gl();
        let vp = info.viewport_in_pixels();
        if vp.width_px <= 0 || vp.height_px <= 0 {
            return;
        }

        self.ensure_gl_context(gl);
        let (Some(shader_version), Some(vbo)) = (self.shader_version, self.vbo) else {
            return;
        };

        if !self.programs.contains_key(&sid) {
            unsafe {
                for (_, old) in self.programs.drain() {
                    gl.delete_program(old.program);
                }
            }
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

        let prev_fbo = gl_painter.intermediate_fbo();
        let (fbo_w, fbo_h) = Self::target_fbo_size(sid, vp.width_px, vp.height_px, lightweight);
        let use_fbo = self.ensure_fbo(gl, shader_version, fbo_w, fbo_h, prev_fbo);

        let Some(entry) = self.programs.get(&sid) else {
            return;
        };

        unsafe {
            if !gl.is_program(entry.program) {
                return;
            }
            gl.disable(glow::BLEND);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);

            if use_fbo {
                let (Some(fbo), Some(fbo_tex), Some(blit)) =
                    (self.fbo, self.fbo_tex, self.blit_prog.as_ref())
                else {
                    return;
                };

                // Pass 1: Render shader cleanly into compact offscreen FBO (zero scissor clipping)
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
                gl.disable(glow::SCISSOR_TEST);
                gl.viewport(0, 0, fbo_w, fbo_h);

                gl.use_program(Some(entry.program));
                gl.uniform_1_f32(entry.u_time.as_ref(), time_s);
                gl.uniform_2_f32(entry.u_resolution.as_ref(), fbo_w as f32, fbo_h as f32);
                gl.uniform_2_f32(entry.u_origin.as_ref(), 0.0, 0.0);
                gl.uniform_3_f32(entry.u_accent1.as_ref(), accent1[0], accent1[1], accent1[2]);
                gl.uniform_3_f32(entry.u_accent2.as_ref(), accent2[0], accent2[1], accent2[2]);
                gl.uniform_1_f32(entry.u_quality.as_ref(), if lightweight { 0.0 } else { 1.0 });
                self.draw_fullscreen_triangle(gl, vbo);

                // Pass 2: Hardware GL_LINEAR upscale + native-res anti-banding dither to screen
                gl.bind_framebuffer(glow::FRAMEBUFFER, prev_fbo);
                gl.viewport(vp.left_px, vp.from_bottom_px, vp.width_px, vp.height_px);
                gl.enable(glow::SCISSOR_TEST);

                if gl.is_program(blit.program) {
                    gl.use_program(Some(blit.program));
                    gl.active_texture(glow::TEXTURE0);
                    gl.bind_texture(glow::TEXTURE_2D, Some(fbo_tex));
                    gl.uniform_1_i32(blit.u_tex.as_ref(), 0);
                    gl.uniform_2_f32(
                        blit.u_resolution.as_ref(),
                        vp.width_px as f32,
                        vp.height_px as f32,
                    );
                    gl.uniform_2_f32(
                        blit.u_origin.as_ref(),
                        vp.left_px as f32,
                        vp.from_bottom_px as f32,
                    );
                    self.draw_fullscreen_triangle(gl, vbo);
                    gl.bind_texture(glow::TEXTURE_2D, None);
                }
            } else {
                // Direct fallback if offscreen FBO is unsupported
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
                gl.uniform_3_f32(entry.u_accent1.as_ref(), accent1[0], accent1[1], accent1[2]);
                gl.uniform_3_f32(entry.u_accent2.as_ref(), accent2[0], accent2[1], accent2[2]);
                gl.uniform_1_f32(entry.u_quality.as_ref(), if lightweight { 0.0 } else { 1.0 });
                self.draw_fullscreen_triangle(gl, vbo);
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
        let (top_c, bot_c) = fallback_gradient_colors(scene);
        let mut mesh = Mesh::default();
        mesh.colored_vertex(rect.left_top(), top_c);
        mesh.colored_vertex(rect.right_top(), top_c);
        mesh.colored_vertex(rect.right_bottom(), bot_c);
        mesh.colored_vertex(rect.left_bottom(), bot_c);
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(0, 2, 3);
        painter.add(Shape::mesh(mesh));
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
                    state.render(gl_painter, &info, sid, time_s, a1, a2, lightweight);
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

const FRAG_BLIT: &str = r#"
uniform sampler2D u_tex;
uniform HIGHP vec2 u_resolution;
uniform HIGHP vec2 u_origin;

void main() {
    HIGHP vec2 uv = (gl_FragCoord.xy - u_origin) / max(u_resolution, vec2(1.0));
    vec3 col = TEX2D(u_tex, uv).rgb;
    HIGHP vec3 magic = vec3(0.06711056, 0.00583715, 52.9829189);
    float dither = (fract(magic.z * fract(dot(gl_FragCoord.xy, magic.xy))) - 0.5) / 255.0;
    FRAG_OUT = vec4(clamp(col + vec3(dither), 0.0, 1.0), 1.0);
}
"#;

const COMMON_FRAG: &str = r#"
uniform HIGHP float u_time;
uniform HIGHP vec2 u_resolution;
uniform HIGHP vec2 u_origin;
uniform vec3 u_accent1;
uniform vec3 u_accent2;
uniform float u_quality;

float hash21(HIGHP vec2 p) {
    HIGHP vec3 p3 = fract(vec3(p.xyx) * 0.1031);
    p3 += dot(p3, p3.yzx + 33.33);
    return fract((p3.x + p3.y) * p3.z);
}

vec2 hash22(HIGHP vec2 p) {
    HIGHP vec3 p3 = fract(vec3(p.xyx) * vec3(0.1031, 0.1030, 0.0973));
    p3 += dot(p3, p3.yzx + 33.33);
    return fract((p3.xx + p3.yz) * p3.zy);
}

vec3 finish_tv_grade(vec3 col, vec2 uv) {
    vec3 mapped = col / (vec3(1.0) + col * 0.52);
    vec2 d = uv - vec2(0.5);
    float vig = 1.0 - dot(d, d) * 0.42;
    mapped *= clamp(vig, 0.68, 1.0);
    float top_legibility = smoothstep(0.0, 0.18, uv.y);
    mapped *= mix(0.84, 1.0, top_legibility);
    return clamp(mapped, 0.0, 1.0);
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
float aurora_curtain(vec2 p, HIGHP float t, float seed, float base_y, float span_y) {
    float warp = sin(p.x * 1.45 + seed * 3.7 + t * 0.24) * 0.095
               + cos(p.x * 2.85 - t * 0.19 + seed * 5.1) * 0.055
               + sin(p.x * 0.72 + t * 0.11 - seed * 2.3) * 0.065;
    float ribbon_y = base_y + warp;
    float dy = p.y - ribbon_y;
    float under_soft = smoothstep(-0.045, 0.015, dy);
    float up_fade = exp(-max(dy, 0.0) / span_y);
    float bottom_rim = exp(-abs(dy) * 32.0);
    float rays = 0.64 + 0.36 * sin(p.x * 13.0 + warp * 24.0 + t * 0.48 + seed * 5.0);
    float micro = 0.78 + 0.22 * cos(p.x * 26.0 - p.y * 5.0 + t * 0.35 + seed);
    return (up_fade * under_soft * 0.86 + bottom_rim * 0.56) * rays * micro;
}

void main() {
    HIGHP vec2 uv = (gl_FragCoord.xy - u_origin) / max(u_resolution, vec2(1.0));
    float aspect = u_resolution.x / max(u_resolution.y, 1.0);
    vec2 p = vec2((uv.x - 0.5) * aspect, uv.y);
    HIGHP float t = u_time;

    vec3 col = mix(vec3(0.016, 0.038, 0.082), vec3(0.008, 0.016, 0.042), clamp(uv.y, 0.0, 1.0));

    // Upper twinkling arctic starfield
    vec2 sg = vec2(p.x, uv.y) * 42.0;
    vec2 sid_cell = floor(sg);
    vec2 sf = fract(sg) - 0.5;
    vec2 sj = hash22(sid_cell) - 0.5;
    float sd = length(sf - sj * 0.62);
    float sp = hash21(sid_cell + vec2(11.3, 27.9));
    if (sp > 0.90 && uv.y > 0.24) {
        float tw = 0.55 + 0.45 * sin(t * (1.2 + sp * 2.4) + sp * 40.0);
        float star = smoothstep(0.14, 0.0, sd) * tw * smoothstep(0.24, 0.55, uv.y);
        col += mix(vec3(0.76, 0.88, 1.0), vec3(1.0, 0.94, 0.84), fract(sp * 19.7)) * star * 0.80;
    }

    // Three layered analytic aurora curtains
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

    // Analytic mountain silhouette rim-lit by the aurora
    float r1 = 0.145 + 0.034 * sin(p.x * 2.6 + 1.1) + 0.018 * cos(p.x * 5.9 - 0.8);
    float r2 = 0.130 + 0.024 * cos(p.x * 4.1 + 3.2) + 0.012 * sin(p.x * 9.3 + 1.7);
    float m_h = max(r1, r2);
    float in_mtn = smoothstep(m_h + 0.004, m_h - 0.004, uv.y);
    float rim = exp(-abs(uv.y - m_h) * 140.0) * smoothstep(0.12, 0.16, uv.y);
    vec3 mtn_col = vec3(0.014, 0.024, 0.042) + aurora_total * 0.09 + vec3(0.08, 0.75, 0.58) * rim * 0.24;
    col = mix(col, mtn_col, in_mtn);

    // Calm rippled arctic fjord water reflection in bottom 13%
    float water_y = 0.125;
    if (uv.y < water_y) {
        float depth = (water_y - uv.y) / water_y;
        float ripple = sin(p.x * 28.0 + uv.y * 140.0 - t * 2.2) * 0.016
                     + cos(p.x * 15.0 - uv.y * 95.0 + t * 1.4) * 0.012;
        vec2 rp = vec2(p.x + ripple, water_y + depth * 0.42);
        float ra = aurora_curtain(rp, t, 1.0, 0.34, 0.25) * 0.65 + aurora_curtain(rp, t * 0.85, 2.4, 0.42, 0.28) * 0.45;
        vec3 refl = mix(vec3(0.012, 0.028, 0.056), vec3(0.08, 0.78, 0.56) * ra, 0.52);
        refl += vec3(0.02, 0.04, 0.07) * (1.0 - depth) * 0.4;
        col = mix(col, refl, smoothstep(water_y, water_y - 0.01, uv.y));
    }

    FRAG_OUT = vec4(finish_tv_grade(col, uv), 1.0);
}
"#;

const FRAG_LIQUID_MESH: &str = r#"
void main() {
    HIGHP vec2 uv = (gl_FragCoord.xy - u_origin) / max(u_resolution, vec2(1.0));
    float aspect = u_resolution.x / max(u_resolution.y, 1.0);
    vec2 p = (uv - 0.5) * vec2(aspect, 1.0) * 2.2;
    HIGHP float t = u_time;

    vec2 w = p;
    for (int i = 0; i < 4; i++) {
        if (i == 3 && u_quality < 0.5) {
            break;
        }
        float fi = float(i) + 1.0;
        w += (0.34 / fi) * vec2(
            sin(w.y * fi * 1.6 + t * 0.35 + fi * 1.1),
            cos(w.x * fi * 1.5 - t * 0.30 + fi * 1.7)
        );
    }

    float fold = 0.5 + 0.5 * sin(w.x * 1.85 + w.y * 1.35 + t * 0.14);
    float band = 0.5 + 0.5 * cos(w.y * 2.35 - w.x * 1.15 - t * 0.11);
    float crest = smoothstep(0.58, 0.96, fold * 0.65 + band * 0.35);

    vec3 deep_base = mix(vec3(0.018, 0.022, 0.048), u_accent1 * 0.16, 0.36);
    vec3 mid_tone = mix(deep_base, u_accent1 * 0.88, smoothstep(0.18, 0.78, fold));
    vec3 col = mix(mid_tone, u_accent2 * 0.94, smoothstep(0.28, 0.88, band));

    float sheen = pow(max(0.5 + 0.5 * sin(w.x * 3.1 - w.y * 2.4 + 0.8), 0.0001), 6.0);
    col += mix(u_accent1, vec3(0.92, 0.96, 1.0), 0.45) * sheen * 0.24;
    col += u_accent2 * crest * 0.20;

    FRAG_OUT = vec4(finish_tv_grade(col, uv), 1.0);
}
"#;

const FRAG_DEEP_SPACE: &str = r#"
vec3 star_layer(vec2 p, float scale, HIGHP float t, float seed, float allow_flare) {
    vec2 gp = p * scale;
    vec2 cid = floor(gp);
    vec2 f = fract(gp) - 0.5;
    vec2 rnd = hash22(cid + vec2(seed * 17.3, seed * 31.1));
    float prob = fract(rnd.x * 23.17 + rnd.y * 11.73);
    if (prob < 0.80) {
        return vec3(0.0);
    }
    vec2 d = f - (rnd - 0.5) * 0.66;
    float dist = length(d);
    float size_v = mix(0.045, 0.145, fract(prob * 19.3));
    float core = exp(-dist * dist / (size_v * size_v));
    float tw = 0.68 + 0.32 * sin(t * (0.9 + fract(rnd.y * 7.0) * 1.8) + rnd.x * 45.0);

    float flare = 0.0;
    if (allow_flare > 0.5 && prob > 0.96) {
        float ax = exp(-abs(d.y) * 52.0) * exp(-abs(d.x) * 8.0);
        float ay = exp(-abs(d.x) * 52.0) * exp(-abs(d.y) * 8.0);
        flare = (ax + ay) * 0.42;
    }

    vec3 scol = mix(vec3(0.68, 0.82, 1.0), vec3(1.0, 0.90, 0.74), fract(rnd.x * 13.7));
    return scol * (core + flare) * tw;
}

void main() {
    HIGHP vec2 uv = (gl_FragCoord.xy - u_origin) / max(u_resolution, vec2(1.0));
    float aspect = u_resolution.x / max(u_resolution.y, 1.0);
    vec2 p = (uv - 0.5) * vec2(aspect, 1.0);
    HIGHP float t = u_time;

    vec3 col = mix(vec3(0.008, 0.012, 0.030), vec3(0.004, 0.006, 0.016), length(p) * 0.9);

    // Fast 3-step trigonometric warped emission nebula + dark dust lane
    vec2 np = p * 2.1 + vec2(t * 0.018, -t * 0.010);
    for (int i = 0; i < 3; i++) {
        float fi = float(i) + 1.0;
        np += (0.30 / fi) * vec2(
            sin(np.y * fi * 1.75 + t * 0.08 + fi),
            cos(np.x * fi * 1.55 - t * 0.06 + fi * 1.9)
        );
    }
    float neb_w1 = 0.5 + 0.5 * sin(np.x * 1.45 + np.y * 1.15);
    float neb_w2 = 0.5 + 0.5 * cos(np.y * 1.95 - np.x * 1.35 + 1.2);
    float ridge = pow(max(1.0 - abs(neb_w2 * 2.0 - 1.0), 0.0001), 2.4);

    vec3 neb_cool = mix(vec3(0.08, 0.24, 0.62), vec3(0.14, 0.68, 0.86), neb_w1);
    vec3 neb_warm = mix(vec3(0.46, 0.14, 0.56), u_accent2 * 0.95, neb_w2);
    float cloud_mask = smoothstep(0.26, 0.82, neb_w1 * 0.60 + neb_w2 * 0.40);
    vec3 nebula = mix(neb_cool, neb_warm, smoothstep(0.32, 0.78, neb_w2)) * cloud_mask * 0.70;
    nebula += mix(vec3(0.95, 0.52, 0.82), u_accent1, 0.35) * ridge * 0.30;

    float dust_wave = 0.5 + 0.5 * sin((p.x * 1.8 - p.y * 2.4) * 2.2 + neb_w1 * 1.8 + 0.6);
    float dust = smoothstep(0.55, 0.88, dust_wave);
    col += nebula * (1.0 - dust * 0.72);

    float core_dist = length(p - vec2(-0.18, 0.08));
    col += mix(vec3(0.18, 0.32, 0.68), u_accent1, 0.25) * exp(-core_dist * core_dist * 3.8) * (1.0 - dust * 0.5) * 0.28;

    // 2 crisp star layers (distant + bright foreground)
    col += star_layer(p + vec2(t * 0.004, 0.0), 26.0, t, 1.0, 0.0) * 0.60;
    col += star_layer(p + vec2(t * 0.009, -t * 0.003), 11.5, t, 3.0, u_quality) * 0.95;

    FRAG_OUT = vec4(finish_tv_grade(col, uv), 1.0);
}
"#;

const FRAG_OCEAN_CAUSTICS: &str = r#"
float caustic_web(vec2 p, HIGHP float t) {
    vec2 i = p;
    float c = 0.0;
    float inten = 0.055;
    mat2 rot = mat2(0.86, 0.51, -0.51, 0.86);
    for (int n = 0; n < 3; n++) {
        if (n == 2 && u_quality < 0.5) {
            break;
        }
        float fn = float(n) + 1.0;
        float tm = t * (0.45 - 0.14 / fn);
        i = rot * i * 1.22 + vec2(
            cos(tm - i.x * 1.25) + sin(tm + i.y * 1.35),
            sin(tm - i.y * 1.15) + cos(tm + i.x * 1.45)
        ) * 0.62;
        float wave = abs(sin(i.x + tm * 0.6) + cos(i.y - tm * 0.5));
        c += 1.0 / max(wave / inten, 0.09);
    }
    c /= 3.0;
    return clamp(pow(max(c * 0.13, 0.0001), 2.1), 0.0, 1.8);
}

void main() {
    HIGHP vec2 uv = (gl_FragCoord.xy - u_origin) / max(u_resolution, vec2(1.0));
    float aspect = u_resolution.x / max(u_resolution.y, 1.0);
    vec2 p = vec2((uv.x - 0.5) * aspect, uv.y);
    HIGHP float t = u_time;

    vec3 col = mix(vec3(0.008, 0.028, 0.068), vec3(0.018, 0.145, 0.255), pow(clamp(uv.y, 0.0001, 1.0), 1.35));

    // Analytic swaying underwater sun/moon god-rays
    float slant_x = p.x - (1.0 - uv.y) * 0.16;
    float beam_w = 0.5 + 0.5 * (sin(slant_x * 9.5 + t * 0.38) * 0.6 + cos(slant_x * 16.0 - t * 0.26) * 0.4);
    float beams = pow(max(smoothstep(0.28, 0.88, beam_w), 0.0001), 1.5);
    float top_falloff = pow(clamp(uv.y, 0.0001, 1.0), 1.4) * smoothstep(1.0, 0.52, abs(p.x * 0.72));
    col += mix(vec3(0.08, 0.58, 0.78), vec3(0.42, 0.92, 0.98), beams) * beams * top_falloff * 0.52;

    // Single-pass perspective water refractive caustic web
    vec2 cp = vec2(p.x * (1.25 - uv.y * 0.45), uv.y * 1.45);
    float caustic = caustic_web(cp * 2.0, t);
    float surface_band = 0.35 + 0.65 * smoothstep(0.05, 0.95, uv.y);
    col += mix(vec3(0.06, 0.64, 0.84), vec3(0.55, 0.98, 0.96), clamp(caustic * 0.7, 0.0, 1.0)) * caustic * surface_band * 0.50;

    // Rising bioluminescent bokeh plankton motes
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

    FRAG_OUT = vec4(finish_tv_grade(col, uv), 1.0);
}
"#;

const FRAG_SOLAR_PLASMA: &str = r#"
void main() {
    HIGHP vec2 uv = (gl_FragCoord.xy - u_origin) / max(u_resolution, vec2(1.0));
    float aspect = u_resolution.x / max(u_resolution.y, 1.0);
    vec2 p = (uv - vec2(0.5, 0.56)) * vec2(aspect, 1.0);
    HIGHP float t = u_time;

    float r = length(p);
    float ang = (r > 0.00001) ? atan(p.y, p.x) : 0.0;

    vec3 col = mix(vec3(0.010, 0.008, 0.020), vec3(0.004, 0.004, 0.010), clamp(r * 0.85, 0.0, 1.0));
    vec2 sp = p * 34.0;
    vec2 sid = floor(sp);
    vec2 sf = fract(sp) - 0.5;
    float sh = hash21(sid);
    if (sh > 0.93 && r > 0.30) {
        float tw = 0.6 + 0.4 * sin(t * 1.5 + sh * 31.0);
        col += vec3(0.95, 0.88, 0.78) * smoothstep(0.12, 0.0, length(sf - (hash22(sid) - 0.5) * 0.6)) * tw * smoothstep(0.30, 0.55, r) * 0.55;
    }

    // Analytic polar harmonic magnetic coronal streamers flowing radially outward
    float sun_r = 0.165;
    float radial = max(r - sun_r, 0.0);
    float flow1 = sin(ang * 5.0 + radial * 6.5 - t * 0.85) * 0.36
                + cos(ang * 9.0 - radial * 10.0 + t * 0.62) * 0.24
                + sin(ang * 14.0 + radial * 14.0 - t * 1.15) * 0.16;
    float flow2 = cos(ang * 3.0 - radial * 4.5 + t * 0.42) * 0.24;
    float rays = smoothstep(-0.35, 0.75, flow1 + flow2);

    float corona_env = exp(-radial * 4.5) * (0.52 + 0.90 * rays) + exp(-radial * 13.0) * 0.76;
    vec3 heat_col = mix(vec3(0.45, 0.05, 0.08), vec3(0.96, 0.34, 0.06), smoothstep(0.10, 0.55, corona_env));
    heat_col = mix(heat_col, vec3(1.0, 0.78, 0.32), smoothstep(0.48, 0.95, corona_env));
    heat_col = mix(heat_col, vec3(1.0, 0.97, 0.90), smoothstep(0.88, 1.35, corona_env));

    float rim_dist = abs(r - sun_r);
    float inner_ring = exp(-rim_dist * 120.0);
    float diamond = exp(-length(p - normalize(vec2(0.72, 0.68)) * sun_r) * 14.0);
    float outside = smoothstep(sun_r - 0.008, sun_r + 0.006, r);

    col += heat_col * corona_env * outside * 0.95;
    col += vec3(1.0, 0.86, 0.56) * inner_ring * 0.88;
    col += vec3(1.0, 0.95, 0.84) * diamond * 0.95;

    float lunar = smoothstep(sun_r + 0.003, sun_r - 0.004, r);
    vec3 lunar_col = vec3(0.012, 0.010, 0.018) + vec3(0.28, 0.06, 0.03) * exp(-max(sun_r - r, 0.0) * 55.0);
    col = mix(col, lunar_col, lunar);

    vec2 ep = p * 14.0 - vec2(0.0, t * 0.35);
    vec2 eid = floor(ep);
    vec2 ef = fract(ep) - 0.5;
    float eh = hash21(eid + vec2(9.1, 3.7));
    if (eh > 0.86 && r > sun_r + 0.04) {
        float ed = length(ef - (hash22(eid) - 0.5) * 0.55);
        float glow = smoothstep(0.11, 0.0, ed) * exp(-radial * 2.8);
        col += vec3(1.0, 0.58, 0.16) * glow * 0.75;
    }

    FRAG_OUT = vec4(finish_tv_grade(col, uv), 1.0);
}
"#;

const FRAG_CYBER_GRID: &str = r#"
void main() {
    HIGHP vec2 uv = (gl_FragCoord.xy - u_origin) / max(u_resolution, vec2(1.0));
    float aspect = u_resolution.x / max(u_resolution.y, 1.0);
    vec2 p = vec2((uv.x - 0.5) * aspect, uv.y);
    HIGHP float t = u_time;

    float horizon = 0.42;
    vec3 sky = mix(vec3(0.18, 0.04, 0.28), vec3(0.02, 0.02, 0.09), smoothstep(horizon, 0.96, uv.y));
    sky += vec3(0.45, 0.10, 0.38) * exp(-abs(uv.y - horizon) * 14.0) * 0.65;

    vec2 sp = vec2(p.x, uv.y) * 44.0;
    vec2 sid = floor(sp);
    vec2 sf = fract(sp) - 0.5;
    float sh = hash21(sid);
    if (sh > 0.91 && uv.y > horizon + 0.08) {
        float tw = 0.6 + 0.4 * sin(t * 1.4 + sh * 35.0);
        sky += vec3(0.84, 0.92, 1.0) * smoothstep(0.10, 0.0, length(sf - (hash22(sid) - 0.5) * 0.6)) * tw * smoothstep(horizon + 0.08, 0.72, uv.y) * 0.75;
    }

    vec2 sun_pos = vec2(0.0, horizon + 0.16);
    float sd = length(p - sun_pos);
    float sun_r = 0.21;
    vec3 sun_grad = mix(vec3(1.0, 0.20, 0.55), vec3(1.0, 0.84, 0.22), clamp((p.y - (horizon - 0.02)) / 0.34, 0.0, 1.0));
    sky += mix(vec3(0.96, 0.22, 0.58), vec3(1.0, 0.55, 0.22), 0.4) * exp(-sd * 5.8) * 0.55;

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

    // Analytic jagged synthwave mountain skyline (zero hash noise calls)
    float peak_a = abs(fract(p.x * 1.65 + 0.25) - 0.5) * 2.0;
    float peak_b = abs(fract(p.x * 3.80 - 0.40) - 0.5) * 2.0 * 0.36;
    float mtn_h = horizon + (peak_a * 0.078 + peak_b * 0.032) * smoothstep(0.06, 0.34, abs(p.x));
    float in_mtn = smoothstep(mtn_h + 0.003, mtn_h - 0.003, uv.y) * step(horizon, uv.y);
    float mtn_rim = exp(-abs(uv.y - mtn_h) * 240.0) * smoothstep(horizon, horizon + 0.01, uv.y);
    vec3 mtn_col = vec3(0.03, 0.015, 0.07) + mix(vec3(0.16, 0.86, 1.0), vec3(1.0, 0.22, 0.68), 0.5) * mtn_rim * 0.95;
    sky = mix(sky, mtn_col, in_mtn);

    vec3 col = sky;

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
        float sun_refl = exp(-abs(p.x) * (5.2 - depth_uv * 6.0)) * (0.35 + 0.65 * smoothstep(0.0, 0.25, depth_uv));
        floor_col += vec3(0.95, 0.20, 0.58) * sun_refl * 0.22;
        floor_col += line_col * grid * dist_fade * 1.05;

        float h_line = exp(-depth_uv * 240.0);
        floor_col += vec3(1.0, 0.38, 0.78) * h_line * 0.95;
        col = mix(sky, floor_col, smoothstep(horizon, horizon - 0.004, uv.y));
    }

    FRAG_OUT = vec4(finish_tv_grade(col, uv), 1.0);
}
"#;

const FRAG_BIOLUM_WAVE: &str = r#"
vec3 silk_ribbon(vec2 p, HIGHP float t, float idx, vec3 tint) {
    float spd = 0.28 + idx * 0.045;
    float y_base = -0.22 + idx * 0.11;
    float wave = sin(p.x * (1.85 + idx * 0.22) + t * spd + idx * 1.35) * (0.13 + 0.02 * idx)
               + cos(p.x * (0.92 - idx * 0.07) - t * spd * 0.68 + idx * 2.1) * 0.085
               + sin(p.x * 3.1 + t * 0.22 + idx * 4.3) * 0.032;

    float dy = p.y - (y_base + wave);
    float body = smoothstep(0.24, -0.18, dy) * 0.16;
    float thick_glow = exp(-abs(dy) * 10.5) * 0.42;
    float edge_rim = exp(-abs(dy) * 72.0) * 0.85;
    float shimmer = 0.78 + 0.22 * sin(p.x * 4.0 + t * 0.6 + idx * 2.4);

    vec3 rim_col = mix(tint, vec3(0.94, 0.97, 1.0), 0.55);
    return tint * (body + thick_glow) * shimmer + rim_col * edge_rim * shimmer;
}

void main() {
    HIGHP vec2 uv = (gl_FragCoord.xy - u_origin) / max(u_resolution, vec2(1.0));
    float aspect = u_resolution.x / max(u_resolution.y, 1.0);
    vec2 p = (uv - 0.5) * vec2(aspect, 1.0);
    HIGHP float t = u_time;

    vec3 top_bg = mix(vec3(0.014, 0.022, 0.056), u_accent1 * 0.18, 0.38);
    vec3 bot_bg = mix(vec3(0.008, 0.012, 0.030), u_accent2 * 0.14, 0.30);
    vec3 col = mix(bot_bg, top_bg, clamp(uv.y, 0.0, 1.0));

    col += mix(u_accent1, u_accent2, 0.5) * exp(-dot(p, p) * 1.8) * 0.14;

    col += silk_ribbon(p, t, 0.0, u_accent1 * 0.95);
    col += silk_ribbon(p, t, 1.0, mix(u_accent1, u_accent2, 0.45));
    col += silk_ribbon(p, t, 2.0, u_accent2 * 0.95);
    col += silk_ribbon(p, t, 3.0, mix(u_accent2, vec3(0.75, 0.88, 1.0), 0.42));
    if (u_quality >= 0.5) {
        col += silk_ribbon(p, t, 4.0, mix(u_accent1, vec3(0.88, 0.94, 1.0), 0.55)) * 0.82;
    }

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

    FRAG_OUT = vec4(finish_tv_grade(col, uv), 1.0);
}
"#;
