//! Pictures of a frame of the guide as the headset composes it, painted on
//! the PC with the real layers and the real controller mesh. A close look at
//! the shading of the controllers is in `snail-openxr-client`.

use snail_openxr_client::{OverlayClient, OverlayFrameOutput};
use snail_rendermodel as rm;

use super::super::{geometry, zen_art, MenuOverlay};
use super::*;

const MESHES: [&[u8]; 2] = [
    include_bytes!("../../../../../assets/rendermodels/touch_plus/guide_left.snailrm"),
    include_bytes!("../../../../../assets/rendermodels/touch_plus/guide_right.snailrm"),
];

struct View {
    width: usize,
    height: usize,
    eye: RigidPose,
    /// Tangent of half the height seen.
    half: f32,
    linear: [f32; 256],
    pixels: Vec<[f32; 3]>,
}

impl View {
    fn ray(&self, x: usize, y: usize) -> Vec3 {
        let up = 1.0 - 2.0 * (y as f32 + 0.5) / self.height as f32;
        let side = 2.0 * (x as f32 + 0.5) / self.width as f32 - 1.0;
        let wide = self.half * self.width as f32 / self.height as f32;
        geometry::rotate(self.eye.orientation, [side * wide, up * self.half, -1.0])
    }

    fn sky(&mut self, sky: &SkyRequest) {
        let back = geometry::conjugate(sky.orientation);
        let face = sky.cube.face;
        for index in 0..self.pixels.len() {
            let ray = self.ray(index % self.width, index / self.width);
            let direction = geometry::rotate(back, ray);
            let (side, x, y) = zen_art::cube_lookup(direction, face);
            let [x, y] = [x, y].map(|v| (v as usize).min(face as usize - 1));
            let at = ((side * face as usize + y) * face as usize + x) * 4;
            for channel in 0..3 {
                let sample = self.linear[usize::from(sky.cube.rgba[at + channel])];
                self.pixels[index][channel] = sample * sky.light * sky.opacity;
            }
        }
    }

    fn quad(
        &mut self,
        image: &OverlayImage,
        pose: RigidPose,
        size: [f32; 2],
        crop: [f32; 4],
        opacity: f32,
    ) {
        let step = 0.5;
        for index in 0..self.pixels.len() {
            let ray = self.ray(index % self.width, index / self.width);
            let Some(hit) = geometry::ray_hit_quad(self.eye.position, ray, pose, size) else {
                continue;
            };
            if !hit.inside {
                continue;
            }
            let u = crop[0] + (hit.local[0] / size[0] + 0.5) * (crop[2] - crop[0]);
            let v = crop[1] + (0.5 - hit.local[1] / size[1]) * (crop[3] - crop[1]);
            let (x, y) = (u * image.width as f32, v * image.height as f32);
            let mut sum = [0.0_f32; 4];
            for (dx, dy) in [(-step, -step), (step, -step), (-step, step), (step, step)] {
                let px = ((x + dx).max(0.0) as u32).min(image.width - 1);
                let py = ((y + dy).max(0.0) as u32).min(image.height - 1);
                let at = (py * image.width + px) as usize * 4;
                for (channel, sum) in sum.iter_mut().enumerate() {
                    let sample = image.rgba[at + channel];
                    *sum += 0.25
                        * if channel == 3 {
                            f32::from(sample) / 255.0
                        } else {
                            self.linear[usize::from(sample)]
                        };
                }
            }
            self.blend(index, sum.map(|c| c * opacity));
        }
    }

    fn blend(&mut self, index: usize, [r, g, b, a]: [f32; 4]) {
        for (pixel, over) in self.pixels[index].iter_mut().zip([r, g, b]) {
            *pixel = over + *pixel * (1.0 - a);
        }
    }

    fn controller(&mut self, model: &ControllerModel) {
        let mesh = rm::parse(MESHES[usize::from(model.right)]).unwrap();
        let to_aim = rm::rigid_inverse(&rm::aim_in_raw(!model.right));
        let back = geometry::conjugate(self.eye.orientation);
        let eye = self.eye.position;
        let value = |source: rm::ResponseSource| {
            let bit = |mask: u64| f32::from(u8::from(pressed(Some(model.input), mask)));
            match source {
                rm::ResponseSource::Trigger => model.input.trigger,
                rm::ResponseSource::Squeeze => model.input.grip,
                rm::ResponseSource::ThumbstickClick => bit(touch_plus_buttons::THUMBSTICK_CLICK),
                rm::ResponseSource::ThumbstickX => (model.input.thumbstick[0] + 1.0) * 0.5,
                rm::ResponseSource::ThumbstickY => (1.0 - model.input.thumbstick[1]) * 0.5,
                _ => 0.0,
            }
        };
        let world = |moved: &rm::Mat34, point: Vec3| {
            let local = rm::apply(&to_aim, rm::apply(moved, point));
            geometry::add(
                model.pose.position,
                geometry::rotate(model.pose.orientation, geometry::scale(local, model.scale)),
            )
        };
        let mut depth = vec![(f32::MAX, [0.0_f32; 4]); self.pixels.len()];
        let key = unit([-0.4, 0.8, 0.5]);
        for part in &mesh.components {
            let moved = part.transform(value);
            let lit = part_of(&part.name).map_or(0.0, |lit| model.lit[lit as usize]);
            for triangle in part.indices.chunks(3) {
                let corners = [0, 1, 2]
                    .map(|i| world(&moved, part.vertices[usize::from(triangle[i])].position));
                let normal = unit(cross(
                    geometry::sub(corners[1], corners[0]),
                    geometry::sub(corners[2], corners[0]),
                ));
                let toward = unit(geometry::sub(eye, corners[0]));
                let facing = dot(normal, toward).abs();
                let light = 0.5 + 0.5 * dot(normal, key) * dot(normal, toward).signum();
                let hot = [0.003, 0.23, 1.0_f32];
                let (color, alpha) = if model.ghost {
                    let edge = (1.0 - facing).powi(2);
                    let white = [0.62, 0.70, 0.78].map(|c| c + (1.0 - c) * light.max(edge));
                    (
                        std::array::from_fn::<f32, 3, _>(|i| white[i] + (hot[i] - white[i]) * lit),
                        (0.46 + 0.49 * edge).max(0.97 * lit),
                    )
                } else {
                    let shade = 0.12 + 0.75 * light;
                    let tint = (lit * 1.6).min(1.0);
                    (
                        std::array::from_fn(|i| shade * (1.0 + (hot[i] - 1.0) * tint)),
                        1.0,
                    )
                };
                let alpha = alpha * model.opacity;
                let color = [color[0] * alpha, color[1] * alpha, color[2] * alpha, alpha];
                let place = corners.map(|p| geometry::rotate(back, geometry::sub(p, eye)));
                if place.iter().any(|p| p[2] > -0.05) {
                    continue;
                }
                let (w, h) = (self.width as f32, self.height as f32);
                let on = place.map(|p| {
                    let y = p[1] / -p[2] / self.half;
                    let x = p[0] / -p[2] / self.half * h / w;
                    [(x + 1.0) * 0.5 * w, (1.0 - y) * 0.5 * h]
                });
                let edge = |a: [f32; 2], b: [f32; 2], p: [f32; 2]| {
                    (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
                };
                let area = edge(on[0], on[1], on[2]);
                if area.abs() < 1e-6 {
                    continue;
                }
                let range = |axis: usize, most: usize| {
                    let low = on.iter().map(|p| p[axis]).fold(f32::MAX, f32::min);
                    let high = on.iter().map(|p| p[axis]).fold(f32::MIN, f32::max);
                    (low.max(0.0) as usize)..((high.max(0.0) as usize + 1).min(most))
                };
                for y in range(1, self.height) {
                    for x in range(0, self.width) {
                        let p = [x as f32 + 0.5, y as f32 + 0.5];
                        let share = [
                            edge(on[1], on[2], p) / area,
                            edge(on[2], on[0], p) / area,
                            edge(on[0], on[1], p) / area,
                        ];
                        if share.iter().any(|s| *s < 0.0) {
                            continue;
                        }
                        let far = -(0..3).map(|i| share[i] * place[i][2]).sum::<f32>();
                        let slot = &mut depth[y * self.width + x];
                        if far < slot.0 {
                            *slot = (far, color);
                        }
                    }
                }
            }
        }
        for (index, (far, color)) in depth.into_iter().enumerate() {
            if far < f32::MAX {
                self.blend(index, color);
            }
        }
    }
}

fn part_of(name: &str) -> Option<ControllerPart> {
    Some(match name {
        "trigger" => ControllerPart::Trigger,
        "button_grip" => ControllerPart::Grip,
        "thumbstick" => ControllerPart::Stick,
        "button_x" | "button_a" => ControllerPart::Low,
        "button_y" | "button_b" => ControllerPart::High,
        // The body carries the menu button; its light is not drawn here.
        _ => return None,
    })
}

fn unit(v: Vec3) -> Vec3 {
    geometry::normalize(v).unwrap_or([0.0, 0.0, 1.0])
}

fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot(a: Vec3, b: Vec3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Writes `output` as seen from `eye` to `path` (PPM).
pub(super) fn save(
    menu: &mut MenuOverlay,
    output: &OverlayFrameOutput,
    eye: RigidPose,
    path: &std::path::Path,
) {
    let linear = std::array::from_fn(|i| {
        let c = i as f32 / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    });
    let (width, height) = (1280, 860);
    let mut view = View {
        width,
        height,
        eye,
        half: 0.62,
        linear,
        pixels: vec![[0.0; 3]; width * height],
    };
    if let Some(sky) = &output.sky {
        view.sky(sky);
        for layer in &sky.scenery {
            let SceneryShape::Quad { size } = layer.shape else {
                continue;
            };
            let image = &sky.scenery_images[layer.image];
            let opacity = layer.opacity * sky.opacity;
            view.quad(image, layer.pose, size, [0.0, 0.0, 1.0, 1.0], opacity);
        }
    }
    let mut quads = |view: &mut View, quads: &[OverlayQuad]| {
        for quad in quads {
            if let Some(image) = menu.latest_image(quad.layer, 0) {
                view.quad(&image, quad.pose, quad.size, quad.crop, quad.opacity);
            }
        }
    };
    quads(&mut view, &output.quads);
    for model in &output.controllers {
        view.controller(model);
    }
    quads(&mut view, &output.foreground_quads);
    let mut file = format!("P6\n{width} {height}\n255\n").into_bytes();
    for pixel in &view.pixels {
        file.extend(pixel.map(|c| (art::to_srgb(c) * 255.0).round() as u8));
    }
    std::fs::write(path, file).unwrap();
}
