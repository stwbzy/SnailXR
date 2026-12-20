//! Draws a [`Scene`] with OpenGL ES 3: every plate, text and picture as instanced quads in one
//! call, over a see-through window.

#![allow(unsafe_code)]

use std::collections::HashMap;

use glow::HasContext;
use snail_ui::{Color, Rect};

use crate::glyphs::{Glyphs, Run};
use crate::scene::{Finish, Item, Pop, Scene, Visor};

/// Minimum side of the texture the texts are packed in; queried up to 4096.
const MIN_ATLAS: u32 = 2_048;
/// Maximum side of the glyph atlas texture.
const MAX_ATLAS: u32 = 4_096;
/// Floats per instance: rect, clip, uv or second color, color, kind.
const FLOATS: usize = 20;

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
        let place = self.uniforms.get(name);
        debug_assert!(place.is_some(), "{name} is not in the list of the program");
        place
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
    items: Program,
    quads: glow::VertexArray,
    instances: glow::Buffer,
    atlas: glow::Texture,
    /// The headset for a light panel and for a dark one.
    visors: [glow::Texture; 2],
    shelves: Shelves,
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
            for visor in self.visors {
                gl.delete_texture(visor);
            }
            gl.delete_texture(self.atlas);
            gl.delete_buffer(self.instances);
            gl.delete_vertex_array(self.quads);
            gl.delete_program(self.items.id);
        }
    }
}

fn rgba(c: Color) -> [f32; 4] {
    [c.r, c.g, c.b, c.a].map(|v| f32::from(v) / 255.0)
}

/// A picture of the headset as a texture with smaller copies: it is shown at a third of its size.
fn picture(gl: &glow::Context, pixels: &[u8]) -> Result<glow::Texture, String> {
    let (w, h) = Visor::SIZE;
    // SAFETY: `pixels` is exactly `w × h` RGBA (checked by `Visor::PIXELS`' type), and the
    // texture is kept by the painter, which deletes it.
    unsafe {
        let texture = gl.create_texture()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA8 as i32,
            w as i32,
            h as i32,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(Some(pixels)),
        );
        smooth(gl);
        gl.generate_mipmap(glow::TEXTURE_2D);
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MIN_FILTER,
            glow::LINEAR_MIPMAP_LINEAR as i32,
        );
        Ok(texture)
    }
}

impl Painter {
    /// Compiles everything on the current context.
    pub fn new(gl: glow::Context) -> Result<Self, String> {
        let items = Program::new(
            &gl,
            include_str!("../shaders/item.vert"),
            include_str!("../shaders/item.frag"),
            &[
                "uView", "uUnit", "uPop", "uPanel", "uRound", "uNight", "uAtlas", "uDay", "uDark",
            ],
        )?;
        // SAFETY: object creation and state set-up on the current context; sizes match the
        // buffers given and `Painter::drop` deletes them.
        let (atlas_side, quads, instances, atlas) = unsafe {
            let max_tex = gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE).max(0) as u32;
            let atlas_side = max_tex.clamp(MIN_ATLAS, MAX_ATLAS);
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
            (atlas_side, quads, instances, atlas)
        };
        let visors = [
            picture(&gl, Visor::PIXELS[0])?,
            picture(&gl, Visor::PIXELS[1])?,
        ];
        Ok(Self {
            gl,
            items,
            quads,
            instances,
            atlas,
            visors,
            shelves: Shelves::new(atlas_side),
            data: Vec::new(),
            fence: None,
        })
    }

    /// Draws `scene` into the current surface, `width × height` pixels.
    pub fn draw(&mut self, scene: &Scene, glyphs: &mut Glyphs, width: u32, height: u32) {
        let view = (width.max(1) as i32, height.max(1) as i32);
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

    fn lay(&mut self, scene: &Scene, glyphs: &mut Glyphs, view: (i32, i32)) {
        let mut data = std::mem::take(&mut self.data);
        data.clear();
        if !self.collect(scene, glyphs, &mut data) {
            // The atlas filled up: start it over with only what this frame shows.
            self.shelves.reset();
            data.clear();
            self.collect(scene, glyphs, &mut data);
        }
        let Pop { alpha, scale, from } = scene.pop;
        let count = data.len() / FLOATS;
        // Last, a plate over the whole window: it only takes part in the fade below.
        let all = scene.bounds();
        plate(
            &mut data,
            scene.scale,
            all,
            all,
            [0.0; 4],
            [0.0; 4],
            [0.0, 0.0, 1.0, 0.0],
        );
        let gl = &self.gl;
        // SAFETY: the instance buffer holds exactly `data.len() / FLOATS` instances laid out as
        // the vertex array expects, and every object belongs to the current context.
        unsafe {
            gl.viewport(0, 0, view.0, view.1);
            gl.disable(glow::DEPTH_TEST);
            gl.clear_color(0.0, 0.0, 0.0, 0.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
            gl.use_program(Some(self.items.id));
            let u = |name| self.items.at(name);
            gl.uniform_2_f32(u("uView"), view.0 as f32, view.1 as f32);
            gl.uniform_1_f32(u("uUnit"), scene.scale);
            let from = (from.x * scene.scale, from.y * scene.scale);
            gl.uniform_3_f32(u("uPop"), scale, from.0, from.1);
            let (center, s) = (scene.panel.center(), scene.scale);
            let half = (scene.panel.w * 0.5 * s, scene.panel.h * 0.5 * s);
            gl.uniform_4_f32(u("uPanel"), center.x * s, center.y * s, half.0, half.1);
            gl.uniform_1_f32(u("uRound"), scene.round * s);
            gl.uniform_1_f32(u("uNight"), scene.inks.night);
            let textures = [self.atlas, self.visors[0], self.visors[1]];
            for (i, name) in ["uAtlas", "uDay", "uDark"].into_iter().enumerate() {
                gl.uniform_1_i32(u(name), i as i32);
                gl.active_texture(glow::TEXTURE0 + i as u32);
                gl.bind_texture(glow::TEXTURE_2D, Some(textures[i]));
            }
            gl.enable(glow::BLEND);
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            gl.bind_vertex_array(Some(self.quads));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.instances));
            let bytes: &[u8] = std::slice::from_raw_parts(data.as_ptr().cast(), data.len() * 4);
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes, glow::STREAM_DRAW);
            gl.draw_arrays_instanced(glow::TRIANGLE_STRIP, 0, 4, count as i32);
            if alpha < 1.0 {
                // The panel fades as one thing: what is under its cards must not show through.
                // Scales what was drawn, and adds nothing.
                gl.blend_color(0.0, 0.0, 0.0, alpha.max(0.0));
                gl.blend_func(glow::ZERO, glow::CONSTANT_ALPHA);
                gl.uniform_3_f32(u("uPop"), 1.0, 0.0, 0.0);
                for index in 0..5 {
                    let start = count * FLOATS * 4 + index as usize * 16;
                    let stride = (FLOATS * 4) as i32;
                    gl.vertex_attrib_pointer_f32(
                        index,
                        4,
                        glow::FLOAT,
                        false,
                        stride,
                        start as i32,
                    );
                }
                gl.draw_arrays_instanced(glow::TRIANGLE_STRIP, 0, 4, 1);
                for index in 0..5 {
                    let stride = (FLOATS * 4) as i32;
                    gl.vertex_attrib_pointer_f32(
                        index,
                        4,
                        glow::FLOAT,
                        false,
                        stride,
                        index as i32 * 16,
                    );
                }
            }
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
                Item::Plate(p) => {
                    if p.alpha <= 0.004 || p.rect.w <= 0.0 || p.rect.h <= 0.0 {
                        continue;
                    }
                    let (kind, color, more, spread) = match p.finish {
                        Finish::Fill(color) => (0.0, color, color, 0.0),
                        Finish::Fade(top, bottom) => (1.0, top, bottom, 0.0),
                        Finish::Shadow(color, spread) => (2.0, color, color, spread * s),
                        Finish::Edge(top, bottom) => (3.0, top, bottom, 0.0),
                        Finish::Ring(color) => (4.0, color, color, 0.0),
                    };
                    let kind = [kind, p.radius * s, p.alpha, spread];
                    plate(data, s, p.rect, p.clip, rgba(more), rgba(color), kind);
                }
                Item::Visor(visor) if visor.alpha > 0.004 => {
                    let kind = [6.0, 0.0, visor.alpha, 0.0];
                    plate(data, s, visor.rect, visor.clip, [0.0; 4], [1.0; 4], kind);
                }
                Item::Visor(_) => {}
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
                    let (x, y) = ((text.at.x * s).round(), (text.at.y * s).round());
                    let (w, h) = (slot.width as f32, slot.height as f32);
                    let (left, top) = (slot.left as f32 * text.grow, slot.top as f32 * text.grow);
                    let c = text.clip;
                    data.extend([x + left, y + top, w * text.grow, h * text.grow]);
                    data.extend([c.x * s, c.y * s, c.right() * s, c.bottom() * s]);
                    data.extend([slot.x as f32, slot.y as f32, w, h]);
                    data.extend(rgba(text.color));
                    data.extend([5.0, 0.0, text.alpha, 0.0]);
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

/// One instance whose rectangle and clip are in design units.
fn plate(
    data: &mut Vec<f32>,
    s: f32,
    r: Rect,
    c: Rect,
    more: [f32; 4],
    color: [f32; 4],
    kind: [f32; 4],
) {
    data.extend([r.x * s, r.y * s, r.w * s, r.h * s]);
    data.extend([c.x * s, c.y * s, c.right() * s, c.bottom() * s]);
    data.extend(more);
    data.extend(color);
    data.extend(kind);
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
