use glow::HasContext;
use khronos_egl as egl;
use wayland_client::{protocol::wl_surface::WlSurface, Connection, Proxy};
use wayland_egl::WlEglSurface;

pub struct Renderer {
    egl: egl::DynamicInstance<egl::EGL1_4>,
    display: egl::Display,
    context: egl::Context,
    surface: egl::Surface,
    window: WlEglSurface,
    gl: glow::Context,
    program: glow::Program,
    buffer: glow::Buffer,
    width: i32,
    height: i32,
    scale: i32,
}
impl Renderer {
    pub fn new(
        conn: &Connection,
        surface: &WlSurface,
        width: u32,
        height: u32,
        scale: i32,
    ) -> Result<Self, String> {
        unsafe {
            let egl =
                egl::DynamicInstance::<egl::EGL1_4>::load_required().map_err(|e| e.to_string())?;
            let display = egl
                .get_display(conn.backend().display_ptr().cast())
                .ok_or("EGL display unavailable")?;
            egl.initialize(display).map_err(|e| e.to_string())?;
            egl.bind_api(egl::OPENGL_ES_API)
                .map_err(|e| e.to_string())?;
            let attrs = [
                egl::SURFACE_TYPE,
                egl::WINDOW_BIT,
                egl::RENDERABLE_TYPE,
                egl::OPENGL_ES2_BIT,
                egl::RED_SIZE,
                8,
                egl::GREEN_SIZE,
                8,
                egl::BLUE_SIZE,
                8,
                egl::ALPHA_SIZE,
                8,
                egl::NONE,
            ];
            // Prefer a multisampled EGL surface for smooth diagonal edges,
            // but remain compatible with drivers that expose no MSAA config.
            let mut multisample = attrs[..attrs.len() - 1].to_vec();
            multisample.extend_from_slice(&[egl::SAMPLE_BUFFERS, 1, egl::SAMPLES, 4, egl::NONE]);
            let config = egl
                .choose_first_config(display, &multisample)
                .ok()
                .flatten()
                .or_else(|| egl.choose_first_config(display, &attrs).ok().flatten())
                .ok_or("no EGL configuration")?;
            let context = egl
                .create_context(
                    display,
                    config,
                    None,
                    &[egl::CONTEXT_CLIENT_VERSION, 2, egl::NONE],
                )
                .map_err(|e| e.to_string())?;
            let window =
                WlEglSurface::new(surface.id(), width as i32 * scale, height as i32 * scale)
                    .map_err(|e| e.to_string())?;
            let egl_surface = egl
                .create_window_surface(display, config, window.ptr() as egl::NativeWindowType, None)
                .map_err(|e| e.to_string())?;
            egl.make_current(display, Some(egl_surface), Some(egl_surface), Some(context))
                .map_err(|e| e.to_string())?;
            let gl = glow::Context::from_loader_function(|s| {
                egl.get_proc_address(s)
                    .map_or(std::ptr::null(), |f| f as *const _)
            });
            let program = gl.create_program()?;
            for (kind, source) in [(glow::VERTEX_SHADER, "attribute vec2 pos; attribute vec2 uv; varying vec2 tex; void main(){gl_Position=vec4(pos,0.,1.);tex=uv;}"), (glow::FRAGMENT_SHADER, "#ifdef GL_FRAGMENT_PRECISION_HIGH\nprecision highp float;\n#else\nprecision mediump float;\n#endif\nvarying vec2 tex; uniform sampler2D image; uniform vec4 color; uniform float textured; uniform vec4 reveal; void main(){if(reveal.x >= 0.0){float x=gl_FragCoord.x/reveal.w; float y=gl_FragCoord.y/reveal.w; float center=reveal.y+0.18*(y-reveal.z); if(abs(x-center)>reveal.x) discard;} gl_FragColor = mix(color, texture2D(image,tex)*color,textured);}")] {
                let shader = gl.create_shader(kind)?; gl.shader_source(shader, source); gl.compile_shader(shader);
                if !gl.get_shader_compile_status(shader) { return Err(gl.get_shader_info_log(shader)); }
                gl.attach_shader(program, shader); gl.delete_shader(shader);
            }
            gl.link_program(program);
            if !gl.get_program_link_status(program) {
                return Err(gl.get_program_info_log(program));
            }
            let buffer = gl.create_buffer()?;
            gl.enable(glow::BLEND);
            gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);
            Ok(Self {
                egl,
                display,
                context,
                surface: egl_surface,
                window,
                gl,
                program,
                buffer,
                width: width as i32,
                height: height as i32,
                scale,
            })
        }
    }
    pub fn resize(&mut self, w: u32, h: u32, scale: i32) {
        self.width = w as i32;
        self.height = h as i32;
        self.scale = scale;
        self.window
            .resize(self.width * scale, self.height * scale, 0, 0);
    }
    pub fn begin(&self) {
        unsafe {
            self.gl
                .viewport(0, 0, self.width * self.scale, self.height * self.scale);
            self.gl.clear_color(0., 0., 0., 0.);
            self.gl.clear(glow::COLOR_BUFFER_BIT);
        }
        self.reveal_cards(None);
    }
    pub fn reveal_cards(&self, half_width: Option<f32>) {
        unsafe {
            self.gl.use_program(Some(self.program));
            self.gl.uniform_4_f32(
                self.gl
                    .get_uniform_location(self.program, "reveal")
                    .as_ref(),
                half_width.unwrap_or(-1.),
                self.width as f32 * 0.5,
                self.height as f32 * 0.5,
                self.scale as f32,
            );
        }
    }
    pub fn texture(&self, image: &image::RgbaImage) -> Result<glow::Texture, String> {
        unsafe {
            let t = self.gl.create_texture()?;
            self.gl.bind_texture(glow::TEXTURE_2D, Some(t));
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::LINEAR as i32,
            );
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MAG_FILTER,
                glow::LINEAR as i32,
            );
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_S,
                glow::CLAMP_TO_EDGE as i32,
            );
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_T,
                glow::CLAMP_TO_EDGE as i32,
            );
            self.gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA as i32,
                image.width() as i32,
                image.height() as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(image.as_raw())),
            );
            Ok(t)
        }
    }
    pub fn delete_texture(&self, t: glow::Texture) {
        unsafe { self.gl.delete_texture(t) }
    }
    pub fn rect(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        shear: f32,
        color: [f32; 4],
        texture: Option<glow::Texture>,
    ) {
        self.rect_uv(x, y, w, h, shear, color, texture, [0., 0., 1., 1.]);
    }
    pub fn image_rect(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        shear: f32,
        texture: glow::Texture,
        aspect: f32,
    ) {
        let target = w / h;
        let (u, v) = if aspect > target {
            (target / aspect, 1.)
        } else {
            (1., aspect / target)
        };
        self.rect_uv(
            x,
            y,
            w,
            h,
            shear,
            [1., 1., 1., 1.],
            Some(texture),
            [(1. - u) / 2., (1. - v) / 2., (1. + u) / 2., (1. + v) / 2.],
        );
    }
    fn rect_uv(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        shear: f32,
        color: [f32; 4],
        texture: Option<glow::Texture>,
        uv: [f32; 4],
    ) {
        unsafe {
            let xx = |v: f32| v * 2. / self.width as f32 - 1.;
            let yy = |v: f32| 1. - v * 2. / self.height as f32;
            let v: [f32; 24] = [
                xx(x + shear),
                yy(y),
                uv[0],
                uv[1],
                xx(x + w + shear),
                yy(y),
                uv[2],
                uv[1],
                xx(x),
                yy(y + h),
                uv[0],
                uv[3],
                xx(x),
                yy(y + h),
                uv[0],
                uv[3],
                xx(x + w + shear),
                yy(y),
                uv[2],
                uv[1],
                xx(x + w),
                yy(y + h),
                uv[2],
                uv[3],
            ];
            self.gl.use_program(Some(self.program));
            self.gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.buffer));
            let bytes =
                std::slice::from_raw_parts(v.as_ptr().cast::<u8>(), std::mem::size_of_val(&v));
            self.gl
                .buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes, glow::STREAM_DRAW);
            let p = self.gl.get_attrib_location(self.program, "pos").unwrap();
            let uv = self.gl.get_attrib_location(self.program, "uv").unwrap();
            self.gl.enable_vertex_attrib_array(p);
            self.gl
                .vertex_attrib_pointer_f32(p, 2, glow::FLOAT, false, 16, 0);
            self.gl.enable_vertex_attrib_array(uv);
            self.gl
                .vertex_attrib_pointer_f32(uv, 2, glow::FLOAT, false, 16, 8);
            self.gl.uniform_4_f32_slice(
                self.gl.get_uniform_location(self.program, "color").as_ref(),
                &color,
            );
            self.gl.uniform_1_f32(
                self.gl
                    .get_uniform_location(self.program, "textured")
                    .as_ref(),
                if texture.is_some() { 1. } else { 0. },
            );
            self.gl.active_texture(glow::TEXTURE0);
            self.gl.bind_texture(glow::TEXTURE_2D, texture);
            self.gl.uniform_1_i32(
                self.gl.get_uniform_location(self.program, "image").as_ref(),
                0,
            );
            self.gl.draw_arrays(glow::TRIANGLES, 0, 6);
        }
    }
    pub fn present(&self) -> Result<(), String> {
        self.egl
            .swap_buffers(self.display, self.surface)
            .map_err(|e| e.to_string())
    }
}
impl Drop for Renderer {
    fn drop(&mut self) {
        unsafe {
            self.gl.delete_buffer(self.buffer);
            self.gl.delete_program(self.program);
        }
        let _ = self.egl.make_current(self.display, None, None, None);
        let _ = self.egl.destroy_surface(self.display, self.surface);
        let _ = self.egl.destroy_context(self.display, self.context);
        let _ = self.egl.terminate(self.display);
    }
}
