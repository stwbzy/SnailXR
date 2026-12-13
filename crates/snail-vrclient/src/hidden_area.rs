//! `IVRSystem::GetHiddenAreaMesh`: the corners of the eye texture the lenses
//! never show, so the game does not shade them.
//!
//! The visible outline is a superellipse that touches the middle of each edge.
//! It is centred on the lens horizontally and on the middle of the texture
//! vertically, so it is the same whichever way the game reads the V axis.
//!
//! Off unless `SNAILXR_HAM` is set: the real lens outline of the headset has
//! not been measured against it.

use crate::abi::HmdVector2_t;

/// Exponent for `SNAILXR_HAM=1`: hides about 12 % of the eye.
pub const DEFAULT_EXPONENT: f32 = 3.0;
/// Segments of the outline in each quadrant.
const STEPS: usize = 8;

/// `EHiddenAreaMeshType`.
pub const STANDARD: i32 = 0;
pub const INVERSE: i32 = 1;
pub const LINE_LOOP: i32 = 2;

/// `SNAILXR_HAM`: unset, `0` or `off` = no mesh; `1` or `on` = the default
/// outline; a number from 2 to 8 = that exponent (higher hides less).
pub fn exponent(value: Option<&str>) -> Option<f32> {
    match value?.trim().to_ascii_lowercase().as_str() {
        "1" | "on" => Some(DEFAULT_EXPONENT),
        other => other.parse().ok().filter(|n| (2.0..=8.0).contains(n)),
    }
}

/// The meshes of one eye. Never changes once built: the game keeps the pointers.
pub struct HiddenAreaMeshes {
    standard: Vec<HmdVector2_t>,
    inverse: Vec<HmdVector2_t>,
    line_loop: Vec<HmdVector2_t>,
}

impl HiddenAreaMeshes {
    /// `lens_u` is where the optical axis crosses the eye texture, 0..1.
    pub fn new(lens_u: f32, exponent: f32) -> Self {
        let lens_u = if lens_u.is_finite() {
            lens_u.clamp(0.25, 0.75)
        } else {
            0.5
        };
        let centre = [lens_u, 0.5];
        let mut meshes = Self {
            standard: Vec::with_capacity(4 * STEPS * 3),
            inverse: Vec::with_capacity(4 * STEPS * 3),
            line_loop: Vec::with_capacity(4 * STEPS),
        };
        // Counter-clockwise from the right-hand edge.
        for quadrant in 0..4 {
            let corner = [
                if quadrant == 0 || quadrant == 3 {
                    1.0
                } else {
                    0.0
                },
                if quadrant < 2 { 1.0 } else { 0.0 },
            ];
            let outline = |step: usize| {
                let angle =
                    (quadrant as f32 + step as f32 / STEPS as f32) * std::f32::consts::FRAC_PI_2;
                let (sin, cos) = angle.sin_cos();
                // The ends of each arc are exact, so they meet the edges.
                let shape = |v: f32| {
                    if v.abs() < 1.0e-6 {
                        0.0
                    } else {
                        v.signum() * v.abs().powf(2.0 / exponent)
                    }
                };
                let (x, y) = (shape(cos), shape(sin));
                HmdVector2_t {
                    v: [
                        centre[0] + x * if x < 0.0 { lens_u } else { 1.0 - lens_u },
                        centre[1] + y * 0.5,
                    ],
                }
            };
            for step in 0..STEPS {
                let (a, b) = (outline(step), outline(step + 1));
                meshes.standard.extend([HmdVector2_t { v: corner }, b, a]);
                meshes.inverse.extend([HmdVector2_t { v: centre }, a, b]);
                meshes.line_loop.push(a);
            }
        }
        meshes
    }

    /// Vertices and the count OpenVR expects: triangles, or points for the loop.
    pub fn get(&self, mesh_type: i32) -> Option<(*const HmdVector2_t, u32)> {
        let (vertices, per_item) = match mesh_type {
            STANDARD => (&self.standard, 3),
            INVERSE => (&self.inverse, 3),
            LINE_LOOP => (&self.line_loop, 1),
            _ => return None,
        };
        Some((vertices.as_ptr(), (vertices.len() / per_item) as u32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signed_area(t: &[HmdVector2_t]) -> f32 {
        let [a, b, c] = [t[0].v, t[1].v, t[2].v];
        ((b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1])) / 2.0
    }

    #[test]
    fn the_variable_is_off_by_default() {
        assert_eq!(exponent(None), None);
        assert_eq!(exponent(Some("0")), None);
        assert_eq!(exponent(Some("off")), None);
        assert_eq!(exponent(Some("12")), None);
        assert_eq!(exponent(Some("1")), Some(DEFAULT_EXPONENT));
        assert_eq!(exponent(Some("4.5")), Some(4.5));
    }

    #[test]
    fn hidden_and_visible_parts_tile_the_eye_counter_clockwise() {
        for lens_u in [0.4, 0.5, 0.6] {
            let meshes = HiddenAreaMeshes::new(lens_u, DEFAULT_EXPONENT);
            let area = |mesh: &[HmdVector2_t]| {
                mesh.as_chunks::<3>()
                    .0
                    .iter()
                    .map(|t| {
                        let area = signed_area(t);
                        assert!(area >= -1.0e-7, "clockwise triangle: {area}");
                        area
                    })
                    .sum::<f32>()
            };
            let (hidden, visible) = (area(&meshes.standard), area(&meshes.inverse));
            assert!(
                (hidden + visible - 1.0).abs() < 1.0e-4,
                "{hidden} + {visible}"
            );
            assert!((0.09..0.15).contains(&hidden), "hidden {hidden}");
        }
    }

    #[test]
    fn nothing_near_the_lens_or_the_middle_of_the_edges_is_hidden() {
        let lens_u = 0.55;
        let meshes = HiddenAreaMeshes::new(lens_u, DEFAULT_EXPONENT);
        for v in meshes.line_loop.iter().map(|p| p.v) {
            // Every outline point is outside the inscribed ellipse.
            let x = (v[0] - lens_u) / if v[0] < lens_u { lens_u } else { 1.0 - lens_u };
            let y = (v[1] - 0.5) / 0.5;
            assert!(x * x + y * y >= 1.0 - 1.0e-4, "{v:?}");
            assert!((0.0..=1.0).contains(&v[0]) && (0.0..=1.0).contains(&v[1]));
        }
        for edge in [[1.0, 0.5], [lens_u, 1.0], [0.0, 0.5], [lens_u, 0.0]] {
            assert!(
                meshes.line_loop.iter().any(|p| {
                    (p.v[0] - edge[0]).abs() < 1.0e-5 && (p.v[1] - edge[1]).abs() < 1.0e-5
                }),
                "outline misses the edge at {edge:?}"
            );
        }
        assert!(meshes.get(STANDARD).unwrap().1 == 32 && meshes.get(LINE_LOOP).unwrap().1 == 32);
        assert!(meshes.get(3).is_none());
    }
}
