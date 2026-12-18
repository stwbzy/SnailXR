//! Draws a [`Scene`] with OpenGL ES 3: the liquid with the approved shader of its design, then
//! every plate and text as instanced quads in one call.

#![allow(unsafe_code)]

use std::collections::HashMap;

use glow::HasContext;
use snail_ui::{Appearance, Color};

use crate::glyphs::{Glyphs, Run};
use crate::look::{Inks, Look};
use crate::scene::{
    Camera, Drop, Finish, Item, Mood, Pool, Scene, MAX_BALLS, MAX_DROPS, MAX_RINGS,
};

/// Minimum side of the texture the texts are packed in; queried up to 4096.
const MIN_ATLAS: u32 = 2_048;
/// Maximum side of the glyph atlas texture.
const MAX_ATLAS: u32 = 4_096;
/// Floats per instance: rect, clip, uv, color, kind.
const FLOATS: usize = 20;
/// Distance at which drops melt together.
const FUSE: f32 = 26.0;
/// Most pixels per design unit the pool is drawn at: marching rays is dear and it is all soft.
const POOL_DETAIL: f32 = 1.6;
const FULL: &str = include_str!("../shaders/liquid.vert");
const LIQUID: &str = concat!(
    include_str!("../shaders/common.glsl"),
    include_str!("../shaders/liquid.frag")
);
const POOL: &str = concat!(
    include_str!("../shaders/common.glsl"),
    include_str!("../shaders/pool.frag")
);

struct Program {
    id: glow::Program,
    uniforms: HashMap<&'static str, glow::UniformLocation>,
}

impl Program {
    fn new(
        gl: &glow::Context,
        vertex: &str,
        fragment: &str,
        names: &[&'static str],
    ) -> Result<Self, String> {
        // SAFETY: plain object creation on the current context; every object made here is
        // either deleted or kept in `Self`.
        unsafe {
            let id = gl.create_program()?;
            let mut shaders = Vec::new();
            for (kind, source) in [
                (glow::VERTEX_SHADER, vertex),
                (glow::FRAGMENT_SHADER, fragment),
            ] {
                let shader = gl.create_shader(kind)?;
                gl.shader_source(shader, source);
                gl.compile_shader(shader);
                if !gl.get_shader_compile_status(shader) {
                    let message = gl.get_shader_info_log(shader);
                    gl.delete_shader(shader);
                    for attached in shaders {
                        gl.detach_shader(id, attached);
                        gl.delete_shader(attached);
                    }
                    gl.delete_program(id);
                    return Err(message);
                }
                gl.attach_shader(id, shader);
                shaders.push(shader);
            }
            gl.link_program(id);
            let linked = gl.get_program_link_status(id);
            for shader in shaders {
                gl.detach_shader(id, shader);
                gl.delete_shader(shader);
            }
            if !linked {
                let message = gl.get_program_info_log(id);
                gl.delete_program(id);
                return Err(message);
            }
            let uniforms = names
                .iter()
                .filter_map(|name| Some((*name, gl.get_uniform_location(id, name)?)))
                .collect();
            Ok(Self { id, uniforms })
        }
    }

    fn at(&self, name: &str) -> Option<&glow::UniformLocation> {
        self.uniforms.get(name)
    }
}

/// Where a run sits in the atlas.
#[derive(Clone, Copy)]
struct Slot {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    left: i32,
    top: i32,
}

#[derive(Debug, PartialEq, Eq)]
enum PlaceErr {
    TooLarge,
    Full,
}

/// Rows of texts, packed left to right.
struct Shelves {
    side: u32,
    slots: HashMap<Run, Slot>,
    x: u32,
    y: u32,
    row: u32,
}

impl Shelves {
    fn new(side: u32) -> Self {
        Self {
            side,
            slots: HashMap::new(),
            x: 0,
            y: 0,
            row: 0,
        }
    }

    fn reset(&mut self) {
        self.slots.clear();
        self.x = 0;
        self.y = 0;
        self.row = 0;
    }

    fn place(&mut self, width: u32, height: u32) -> Result<(u32, u32), PlaceErr> {
        let (w, h) = (width + 2, height + 2);
        if w > self.side || h > self.side {
            return Err(PlaceErr::TooLarge);
        }
        if self.x + w > self.side {
            self.x = 0;
            self.y += self.row;
            self.row = 0;
        }
        if self.y + h > self.side {
            return Err(PlaceErr::Full);
        }
        let at = (self.x + 1, self.y + 1);
        self.x += w;
        self.row = self.row.max(h);
        Ok(at)
    }
}

/// The GPU side of the window.
pub struct Painter {
    gl: glow::Context,
    liquid: Program,
    /// The water of Perla, compiled the first time it is needed; `None` inside if it cannot be.
    pool: Option<Option<Program>>,
    items: Program,
    /// Nothing is read from it: the liquid's triangle comes from the vertex number.
    empty: glow::VertexArray,
    quads: glow::VertexArray,
    instances: glow::Buffer,
    atlas: glow::Texture,
    shelves: Shelves,
    /// The liquid at less than full resolution, for a slow GPU.
    half: Option<(glow::Framebuffer, glow::Texture, (i32, i32))>,
    palettes: [f32; 32 * 4],
    data: Vec<f32>,
    /// Signalled when the GPU has drawn the last frame.
    fence: Option<glow::Fence>,
}

impl std::ops::Drop for Painter {
    fn drop(&mut self) {
        let gl = &self.gl;
        // SAFETY: every object belongs to `self.gl`, and the GL context outlives `Painter`.
        unsafe {
            if let Some(fence) = self.fence.take() {
                gl.delete_sync(fence);
            }
            if let Some((buffer, texture, _)) = self.half.take() {
                gl.delete_framebuffer(buffer);
                gl.delete_texture(texture);
            }
            gl.delete_texture(self.atlas);
            gl.delete_buffer(self.instances);
            gl.delete_vertex_array(self.quads);
            gl.delete_vertex_array(self.empty);
            gl.delete_program(self.items.id);
            if let Some(Some(pool)) = self.pool.take() {
                gl.delete_program(pool.id);
            }
            gl.delete_program(self.liquid.id);
        }
    }
}

fn rgb(c: Color) -> [f32; 3] {
    [c.r, c.g, c.b].map(|v| f32::from(v) / 255.0)
}

fn rgba(c: Color) -> [f32; 4] {
    [c.r, c.g, c.b, c.a].map(|v| f32::from(v) / 255.0)
}

/// The eight colors the item shader wants of a look.
fn palette(inks: &Inks) -> [f32; 32] {
    let mut out = [0.0; 32];
    let colors = inks.liquid.iter().chain(&inks.rim);
    for (slot, color) in out.as_chunks_mut::<4>().0.iter_mut().zip(colors) {
        slot.copy_from_slice(&rgba(*color));
    }
    out[24..27].copy_from_slice(&rgb(inks.liquid_rim));
    out[27] = inks.glare;
    out[28..32].copy_from_slice(&rgba(inks.shadow));
    out
}

impl Painter {
    /// Compiles everything on the current context.
    pub fn new(gl: glow::Context) -> Result<Self, String> {
        let liquid = Program::new(
            &gl,
            FULL,
            LIQUID,
            &[
                "uRes", "uPx", "uT", "uBody", "uRim", "uSsw", "uSky", "uLit", "uKey", "uW", "uM",
                "uAmb", "uExp", "uN", "uHas", "uA", "uB", "uC", "uK", "uPlate", "uPlateA",
            ],
        )?;
        let items = Program::new(
            &gl,
            include_str!("../shaders/item.vert"),
            include_str!("../shaders/item.frag"),
            &[
                "uView",
                "uUnit",
                "uAtlas",
                "uPalette",
                "uGo",
                "uAccent",
                "uChannelLit",
                "uPool",
            ],
        )?;
        // SAFETY: object creation and state set-up on the current context; sizes match the
        // buffers given and `Painter::drop` deletes them.
        let (atlas_side, (empty, quads, instances, atlas)) = unsafe {
            let max_tex = gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE).max(0) as u32;
            let atlas_side = max_tex.clamp(MIN_ATLAS, MAX_ATLAS);
            let empty = gl.create_vertex_array()?;
            let quads = gl.create_vertex_array()?;
            let instances = gl.create_buffer()?;
            gl.bind_vertex_array(Some(quads));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(instances));
            for index in 0..5 {
                gl.enable_vertex_attrib_array(index);
                gl.vertex_attrib_pointer_f32(
                    index,
                    4,
                    glow::FLOAT,
                    false,
                    (FLOATS * 4) as i32,
                    index as i32 * 16,
                );
                gl.vertex_attrib_divisor(index, 1);
            }
            let atlas = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(atlas));
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::R8 as i32,
                atlas_side as i32,
                atlas_side as i32,
                0,
                glow::RED,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&vec![0; (atlas_side * atlas_side) as usize])),
            );
            smooth(&gl);
            (atlas_side, (empty, quads, instances, atlas))
        };
        let mut palettes = [0.0; 128];
        for (slot, appearance) in palettes
            .as_chunks_mut::<32>()
            .0
            .iter_mut()
            .zip(Appearance::CLASSIC)
        {
            slot.copy_from_slice(&palette(&Look::of(appearance).inks));
        }
        Ok(Self {
            gl,
            liquid,
            pool: None,
            items,
            empty,
            quads,
            instances,
            atlas,
            shelves: Shelves::new(atlas_side),
            half: None,
            palettes,
            data: Vec::new(),
            fence: None,
        })
    }

    /// Draws `scene` into the current surface, `width × height` pixels. `quality` is the share of
    /// the resolution the liquid is drawn at.
    pub fn draw(
        &mut self,
        scene: &Scene,
        glyphs: &mut Glyphs,
        width: u32,
        height: u32,
        quality: f32,
    ) {
        let view = (width.max(1) as i32, height.max(1) as i32);
        self.pour(scene, view, quality);
        self.lay(scene, glyphs, view);
        // SAFETY: a fence of the current context; the one before is deleted, not waited for.
        unsafe {
            if let Some(old) = self.fence.take() {
                self.gl.delete_sync(old);
            }
            self.fence = self.gl.fence_sync(glow::SYNC_GPU_COMMANDS_COMPLETE, 0).ok();
        }
    }

    /// The GPU is still drawing the last frame.
    pub fn busy(&mut self) -> bool {
        let Some(fence) = self.fence else {
            return false;
        };
        // SAFETY: the fence is alive until deleted right below.
        unsafe {
            let state = self
                .gl
                .client_wait_sync(fence, glow::SYNC_FLUSH_COMMANDS_BIT, 0);
            if state == glow::TIMEOUT_EXPIRED {
                return true;
            }
            self.gl.delete_sync(fence);
        }
        self.fence = None;
        false
    }

    /// Compiles the water if it was never tried. False if this driver cannot.
    fn fill(&mut self) -> bool {
        let gl = &self.gl;
        let pool = self.pool.get_or_insert_with(|| {
            let names = [
                "uRes", "uPx", "uT", "uBody", "uRim", "uSsw", "uSky", "uLit", "uKey", "uW", "uM",
                "uAmb", "uExp", "uN", "uS", "uQ", "uRing", "uK", "uKG", "uCam", "uGhost", "uSleep",
            ];
            Program::new(gl, FULL, POOL, &names)
                .map_err(|error| eprintln!("snailxr-hub: plain drops instead of water ({error})"))
                .ok()
        });
        pool.is_some()
    }

    /// The liquid, at full resolution or through a smaller buffer.
    fn pour(&mut self, scene: &Scene, view: (i32, i32), quality: f32) {
        let pool = scene.pool.as_ref().filter(|_| self.fill());
        let quality = if pool.is_some() {
            quality.min(POOL_DETAIL / scene.scale)
        } else {
            quality
        };
        let small = (
            ((view.0 as f32 * quality).round() as i32).max(1),
            ((view.1 as f32 * quality).round() as i32).max(1),
        );
        let buffer = if quality < 0.99 {
            self.buffer(small)
        } else {
            None
        };
        let target = if buffer.is_some() { small } else { view };
        let detail = target.0 as f32 / scene.size.0;
        // SAFETY: every object belongs to the current context.
        unsafe {
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, buffer);
            self.gl.viewport(0, 0, target.0, target.1);
            self.gl.disable(glow::BLEND);
            self.gl.disable(glow::DEPTH_TEST);
        }
        match (pool, &self.pool) {
            (Some(pool), Some(Some(program))) => {
                self.matter(program, scene, detail);
                self.water(program, pool);
            }
            _ => {
                let flat = scene.pool.as_ref().map(Pool::flat);
                self.matter(&self.liquid, scene, detail);
                self.drops(scene, flat.as_deref().unwrap_or(&scene.drops));
            }
        }
        let gl = &self.gl;
        // SAFETY: draws the three vertices the shader makes by itself, and copies between two
        // framebuffers of the current context.
        unsafe {
            gl.bind_vertex_array(Some(self.empty));
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            if buffer.is_some() {
                gl.bind_framebuffer(glow::READ_FRAMEBUFFER, buffer);
                gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, None);
                gl.blit_framebuffer(
                    0,
                    0,
                    small.0,
                    small.1,
                    0,
                    0,
                    view.0,
                    view.1,
                    glow::COLOR_BUFFER_BIT,
                    glow::LINEAR,
                );
                gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            }
        }
    }

    /// Puts `program` in use with the colors of the look.
    fn matter(&self, program: &Program, scene: &Scene, detail: f32) {
        let gl = &self.gl;
        let m = &scene.matter;
        let flat = |c: &[[f32; 3]; 3]| -> [f32; 9] { std::array::from_fn(|i| c[i / 3][i % 3]) };
        let u = |name| program.at(name);
        // SAFETY: the uniform slices have the lengths the shader declares.
        unsafe {
            gl.use_program(Some(program.id));
            gl.uniform_2_f32(u("uRes"), scene.size.0, scene.size.1);
            gl.uniform_1_f32(u("uPx"), detail);
            gl.uniform_1_f32(u("uT"), scene.time);
            gl.uniform_3_f32_slice(u("uBody"), &flat(&m.body));
            gl.uniform_3_f32_slice(u("uRim"), &flat(&m.rim));
            gl.uniform_3_f32_slice(u("uSsw"), &flat(&m.ssw));
            gl.uniform_3_f32_slice(u("uSky"), &flat(&m.sky));
            gl.uniform_3_f32_slice(u("uLit"), &flat(&m.lit));
            gl.uniform_3_f32_slice(u("uKey"), &m.key);
            gl.uniform_4_f32_slice(u("uW"), &m.room);
            gl.uniform_4_f32_slice(u("uM"), &m.coat);
            gl.uniform_1_f32(u("uAmb"), m.light[0]);
            gl.uniform_1_f32(u("uExp"), m.light[1]);
        }
    }

    /// What Rocío's shader draws.
    fn drops(&self, scene: &Scene, drops: &[Drop]) {
        let gl = &self.gl;
        let (a, b, c) = pack(drops);
        let count = drops.len().min(MAX_DROPS);
        let layer = |n: u8| f32::from(u8::from(drops.iter().any(|d| d.layer == n)));
        let plate = &scene.matter.plate;
        let u = |name| self.liquid.at(name);
        // SAFETY: as in `matter`, whose program is in use.
        unsafe {
            gl.uniform_1_i32(u("uN"), count as i32);
            gl.uniform_3_f32(u("uHas"), layer(0), layer(1), layer(2));
            gl.uniform_4_f32_slice(u("uA"), &a);
            gl.uniform_4_f32_slice(u("uB"), &b);
            gl.uniform_4_f32_slice(u("uC"), &c);
            gl.uniform_1_f32(u("uK"), FUSE);
            gl.uniform_3_f32_slice(u("uPlate"), &plate[..3]);
            gl.uniform_1_f32(u("uPlateA"), plate[3]);
        }
    }

    /// What Perla's shader draws.
    fn water(&self, program: &Program, pool: &Pool) {
        let gl = &self.gl;
        let (mut s, mut q) = ([0.0; MAX_BALLS * 4], [0.0; MAX_BALLS * 4]);
        let mut rings = [0.0; MAX_RINGS * 4];
        let slots = s.as_chunks_mut::<4>().0.iter_mut();
        for ((s, q), ball) in slots.zip(q.as_chunks_mut::<4>().0).zip(&pool.balls) {
            let [x, y, z] = ball.at;
            *s = [x, y, z, ball.radius];
            *q = [ball.squash, ball.ssw, ball.sleep, 0.0];
        }
        for (slot, ring) in rings.as_chunks_mut::<4>().0.iter_mut().zip(&pool.rings) {
            *slot = [ring.x, ring.z, ring.age, ring.strength];
        }
        let ([x, y, z], radius) = pool.bubble;
        let eye = &pool.camera;
        let u = |name| program.at(name);
        // SAFETY: as in `matter`, whose program is in use.
        unsafe {
            gl.uniform_1_i32(u("uN"), pool.balls.len().min(MAX_BALLS) as i32);
            gl.uniform_4_f32_slice(u("uS"), &s);
            gl.uniform_4_f32_slice(u("uQ"), &q);
            gl.uniform_4_f32_slice(u("uRing"), &rings);
            gl.uniform_1_f32(u("uK"), pool.fuse);
            gl.uniform_1_f32(u("uKG"), pool.sink);
            gl.uniform_4_f32(u("uCam"), eye.at.x, eye.at.y, eye.scale, Camera::TILT);
            gl.uniform_4_f32(u("uGhost"), x, y, z, radius);
            gl.uniform_1_f32(u("uSleep"), pool.sleep);
        }
    }

    /// The smaller buffer, made or remade for `size`. `None` if the driver refuses.
    fn buffer(&mut self, size: (i32, i32)) -> Option<glow::Framebuffer> {
        if let Some((buffer, _, have)) = &self.half {
            if *have == size {
                return Some(*buffer);
            }
        }
        let gl = &self.gl;
        // SAFETY: deletes only objects made here, and completes the new ones before use.
        unsafe {
            if let Some((buffer, texture, _)) = self.half.take() {
                gl.delete_framebuffer(buffer);
                gl.delete_texture(texture);
            }
            let texture = gl.create_texture().ok()?;
            let Ok(buffer) = gl.create_framebuffer() else {
                gl.delete_texture(texture);
                return None;
            };
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                size.0,
                size.1,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            smooth(gl);
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(buffer));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(texture),
                0,
            );
            let whole =
                gl.check_framebuffer_status(glow::FRAMEBUFFER) == glow::FRAMEBUFFER_COMPLETE;
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            if !whole {
                gl.delete_framebuffer(buffer);
                gl.delete_texture(texture);
                return None;
            }
            self.half = Some((buffer, texture, size));
            Some(buffer)
        }
    }

    /// Plates and texts.
    fn lay(&mut self, scene: &Scene, glyphs: &mut Glyphs, view: (i32, i32)) {
        let mut data = std::mem::take(&mut self.data);
        data.clear();
        if !self.collect(scene, glyphs, &mut data) {
            // The atlas filled up: start it over with only what this frame shows.
            self.shelves.reset();
            data.clear();
            self.collect(scene, glyphs, &mut data);
        }
        let gl = &self.gl;
        let inks = &scene.inks;
        let now = palette(inks);
        let mut palettes = [0.0; 160];
        palettes[..128].copy_from_slice(&self.palettes);
        palettes[128..].copy_from_slice(&now);
        let mut go = [0.0; 16];
        for (slot, color) in go
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(inks.go.iter().chain([&inks.go_ink]))
        {
            slot.copy_from_slice(&rgba(*color));
        }
        let pool = rgba(scene.hollow());
        let lit = scene.matter.ssw[0].map(|v| v.powf(1.0 / 2.2));
        // SAFETY: the instance buffer holds exactly `data.len() / FLOATS` instances laid out as
        // the vertex array expects, and every object belongs to the current context.
        unsafe {
            gl.viewport(0, 0, view.0, view.1);
            gl.use_program(Some(self.items.id));
            let u = |name| self.items.at(name);
            gl.uniform_2_f32(u("uView"), view.0 as f32, view.1 as f32);
            gl.uniform_1_f32(u("uUnit"), scene.scale);
            gl.uniform_1_i32(u("uAtlas"), 0);
            gl.uniform_4_f32_slice(u("uPalette"), &palettes);
            gl.uniform_4_f32_slice(u("uGo"), &go);
            gl.uniform_4_f32_slice(u("uAccent"), &rgba(inks.accent));
            gl.uniform_4_f32(u("uChannelLit"), lit[0], lit[1], lit[2], 1.0);
            gl.uniform_4_f32_slice(u("uPool"), &pool);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.atlas));
            gl.enable(glow::BLEND);
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            // The window must stay opaque, whatever is laid over the liquid.
            gl.color_mask(true, true, true, false);
            gl.bind_vertex_array(Some(self.quads));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.instances));
            let bytes: &[u8] = std::slice::from_raw_parts(data.as_ptr().cast(), data.len() * 4);
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes, glow::STREAM_DRAW);
            gl.draw_arrays_instanced(glow::TRIANGLE_STRIP, 0, 4, (data.len() / FLOATS) as i32);
            gl.color_mask(true, true, true, true);
            gl.bind_vertex_array(None);
        }
        self.data = data;
    }

    /// Fills the instances; false when a text does not fit in the atlas.
    fn collect(&mut self, scene: &Scene, glyphs: &mut Glyphs, data: &mut Vec<f32>) -> bool {
        let s = scene.scale;
        let mut whole = true;
        for item in &scene.items {
            match item {
                Item::Plate(plate) => {
                    if plate.alpha <= 0.004 || plate.rect.w <= 0.0 || plate.rect.h <= 0.0 {
                        continue;
                    }
                    let (kind, color, palette) = match plate.finish {
                        Finish::Flat(color) => (0.0, rgba(color), 4.0),
                        Finish::GlassWindow => (8.0, rgba(Color::rgba(22, 25, 32, 224)), 4.0),
                        Finish::GlassCard => (9.0, rgba(Color::rgba(255, 255, 255, 13)), 4.0),
                        Finish::Pool => (1.0, [0.0; 4], 4.0),
                        Finish::Liquid => (2.0, [0.0; 4], 4.0),
                        Finish::Sample(look) => (2.0, [0.0; 4], look.min(3) as f32),
                        Finish::Go => (3.0, [0.0; 4], 4.0),
                        Finish::Channel => (4.0, [0.0; 4], 4.0),
                        Finish::Knob => (5.0, [0.0; 4], 4.0),
                        Finish::Ring => (6.0, rgba(scene.inks.accent_ink), 4.0),
                    };
                    let r = plate.rect;
                    let c = plate.clip;
                    data.extend([r.x * s, r.y * s, r.w * s, r.h * s]);
                    data.extend([c.x * s, c.y * s, c.right() * s, c.bottom() * s]);
                    data.extend([0.0; 4]);
                    data.extend(color);
                    data.extend([kind, plate.radius * s, plate.alpha, palette]);
                }
                Item::Text(text) => {
                    if text.alpha <= 0.004 {
                        continue;
                    }
                    let slot = match self.slot(&text.run, glyphs) {
                        Ok(slot) => slot,
                        Err(PlaceErr::Full) => {
                            whole = false;
                            continue;
                        }
                        Err(PlaceErr::TooLarge) => continue,
                    };
                    if slot.width == 0 {
                        continue;
                    }
                    let (mut x, mut y) = (text.at.x * s, text.at.y * s);
                    if text.snap {
                        (x, y) = (x.round(), y.round());
                    }
                    let (w, h) = (slot.width as f32, slot.height as f32);
                    let c = text.clip;
                    data.extend([x + slot.left as f32, y + slot.top as f32, w, h]);
                    data.extend([c.x * s, c.y * s, c.right() * s, c.bottom() * s]);
                    data.extend([slot.x as f32, slot.y as f32, w, h]);
                    data.extend(rgba(text.color));
                    data.extend([7.0, 0.0, text.alpha, 0.0]);
                }
            }
        }
        whole
    }

    /// The run's place in the atlas, uploading it the first time.
    fn slot(&mut self, run: &Run, glyphs: &mut Glyphs) -> Result<Slot, PlaceErr> {
        if let Some(slot) = self.shelves.slots.get(run) {
            return Ok(*slot);
        }
        let mask = glyphs.mask(run);
        let mut slot = Slot {
            x: 0,
            y: 0,
            width: mask.width,
            height: mask.height,
            left: mask.left,
            top: mask.top,
        };
        if mask.width > 0 {
            (slot.x, slot.y) = self.shelves.place(mask.width, mask.height)?;
            // A clear border, so the linear filter never reaches the neighbour's letters.
            let (w, h) = ((mask.width + 2) as usize, (mask.height + 2) as usize);
            let mut pixels = vec![0_u8; w * h];
            for (y, row) in mask.coverage.chunks_exact(mask.width as usize).enumerate() {
                let start = (y + 1) * w + 1;
                pixels[start..start + row.len()].copy_from_slice(row);
            }
            let gl = &self.gl;
            // SAFETY: the rectangle is inside the atlas (`place`) and `pixels` covers it.
            unsafe {
                gl.active_texture(glow::TEXTURE0);
                gl.bind_texture(glow::TEXTURE_2D, Some(self.atlas));
                gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
                gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    slot.x as i32 - 1,
                    slot.y as i32 - 1,
                    w as i32,
                    h as i32,
                    glow::RED,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(&pixels)),
                );
            }
        }
        self.shelves.slots.insert(run.clone(), slot);
        Ok(slot)
    }

    /// Waits for the GPU and returns the picture, top row first, RGBA. For `--selftest`.
    pub fn read(&self, width: u32, height: u32) -> Vec<u8> {
        let stride = width as usize * 4;
        let mut pixels = vec![0_u8; stride * height as usize];
        // SAFETY: the buffer is exactly `width × height` RGBA bytes.
        unsafe {
            self.gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
            self.gl.read_pixels(
                0,
                0,
                width as i32,
                height as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut pixels)),
            );
        }
        pixels
            .chunks_exact(stride)
            .rev()
            .flatten()
            .copied()
            .collect()
    }

    /// Waits until everything asked so far is drawn.
    pub fn finish(&self) {
        // SAFETY: no arguments; the context is current.
        unsafe { self.gl.finish() }
    }
}

fn smooth(gl: &glow::Context) {
    for (name, value) in [
        (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
        (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
        (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
        (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
    ] {
        // SAFETY: sets parameters of the texture bound by the caller.
        unsafe { gl.tex_parameter_i32(glow::TEXTURE_2D, name, value as i32) }
    }
}

type Block = [f32; MAX_DROPS * 4];

/// The drops as the three uniform arrays of the shader.
fn pack(drops: &[Drop]) -> (Block, Block, Block) {
    let (mut a, mut b, mut c) = (
        [0.0; MAX_DROPS * 4],
        [0.0; MAX_DROPS * 4],
        [0.0; MAX_DROPS * 4],
    );
    for (i, drop) in drops.iter().take(MAX_DROPS).enumerate() {
        let at = i * 4;
        let (rx, ry) = (drop.radii.0.max(0.01), drop.radii.1.max(0.01));
        let (kind, corner) = drop.lens.map_or((0.0, 0.0), |corner| (2.0, corner));
        let bevel = drop.bevel.unwrap_or_else(|| rx.min(ry).max(1.0));
        let mood = match drop.mood {
            Mood::Awake => 0.0,
            Mood::Asleep(depth) => -depth.clamp(0.0, 1.0),
            Mood::Bubble => 2.0,
        };
        a[at..at + 4].copy_from_slice(&[drop.at.x, drop.at.y, rx, ry]);
        b[at..at + 4].copy_from_slice(&[kind, corner, bevel, f32::from(drop.layer)]);
        c[at..at + 4].copy_from_slice(&[drop.axis.x, drop.axis.y, drop.ssw, mood]);
    }
    (a, b, c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_are_packed_in_rows_without_touching() {
        let mut shelves = Shelves::new(MIN_ATLAS);
        let mut taken: Vec<(u32, u32, u32, u32)> = Vec::new();
        for i in 0..400 {
            let (w, h) = (40 + i * 7 % 300, 18 + i % 23);
            let Ok((x, y)) = shelves.place(w, h) else {
                break;
            };
            assert!(x + w < MIN_ATLAS && y + h < MIN_ATLAS);
            for &(ox, oy, ow, oh) in &taken {
                let apart = x > ox + ow || ox > x + w || y > oy + oh || oy > y + h;
                assert!(apart, "{x},{y} {w}x{h} over {ox},{oy} {ow}x{oh}");
            }
            taken.push((x, y, w, h));
        }
        assert!(taken.len() > 300);
        assert_eq!(shelves.place(MIN_ATLAS, 10), Err(PlaceErr::TooLarge));
    }
}
