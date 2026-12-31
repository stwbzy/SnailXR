//! The Touch Plus (Quest 3 / 3S) controller in 3D: the reader of the
//! `.snailrm` files baked by `tools/rendermodels/touch_plus_model.py` and the
//! motion of its buttons.
//!
//! Shared by `snail-vrclient`, which serves the controller to the games, and
//! the Quest client, which draws it in the controller guide.
//!
//! Meshes are in the OpenVR device frame (`/pose/raw`, metres) at rest.
//! Moving components carry the WebXR animation responses: a response moves its
//! component by `pivot · L(v) · L(rest)⁻¹ · pivot⁻¹`, where `L(v)` lerps the
//! translation and slerps the rotation between `min` and `max`, and responses
//! compose from the outermost glTF node inwards. The file layout is documented
//! in the bake script.

/// Rigid transform, row-major 3×4.
pub type Mat34 = [[f32; 4]; 3];

pub const IDENTITY: Mat34 = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
];

/// `a · b`.
pub fn mul(a: &Mat34, b: &Mat34) -> Mat34 {
    std::array::from_fn(|r| {
        std::array::from_fn(|c| {
            let turned = a[r][0] * b[0][c] + a[r][1] * b[1][c] + a[r][2] * b[2][c];
            if c == 3 {
                turned + a[r][3]
            } else {
                turned
            }
        })
    })
}

/// The inverse of a rotation and a move.
pub fn rigid_inverse(m: &Mat34) -> Mat34 {
    std::array::from_fn(|i| {
        [
            m[0][i],
            m[1][i],
            m[2][i],
            -(m[0][i] * m[0][3] + m[1][i] * m[1][3] + m[2][i] * m[2][3]),
        ]
    })
}

/// `m · p` for a point.
pub fn apply(m: &Mat34, p: [f32; 3]) -> [f32; 3] {
    [0, 1, 2].map(|r| m[r][0] * p[0] + m[r][1] * p[1] + m[r][2] * p[2] + m[r][3])
}

/// Where the OpenXR `aim/pose` sits in the raw frame of a controller
/// (`openxr_aim` of Valve's `oculus_quest_plus_controller_<side>.json`; Meta's
/// runtime reports the same offsets).
pub fn aim_in_raw(left: bool) -> Mat34 {
    let (sin, cos) = (-39.4_f32).to_radians().sin_cos();
    let x = if left { 0.007 } else { -0.007 };
    [
        [1.0, 0.0, 0.0, x],
        [0.0, cos, -sin, -0.038_947_66],
        [0.0, sin, cos, 0.009_496_94],
    ]
}

/// A vertex, laid out like OpenVR's `RenderModel_Vertex_t` (8 × f32).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Vertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
}

const MAGIC: &[u8; 4] = b"SNRM";
const VERSION: u32 = 1;
const NAME_LEN: usize = 32;
const MAX_COMPONENTS: u32 = 16;
const MAX_RESPONSES: u32 = 4;

/// Input that drives a response (wire values of the bake script).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResponseSource {
    Trigger,
    Squeeze,
    ThumbstickClick,
    /// WebXR x axis: value `(x + 1) / 2`, `+x` = right.
    ThumbstickX,
    /// WebXR y axis: value `(1 - y_openvr) / 2`, WebXR `+y` = down.
    ThumbstickY,
    ButtonX,
    ButtonY,
    ButtonA,
    ButtonB,
}

impl ResponseSource {
    fn from_wire(v: u32) -> Option<Self> {
        Some(match v {
            1 => Self::Trigger,
            2 => Self::Squeeze,
            3 => Self::ThumbstickClick,
            4 => Self::ThumbstickX,
            5 => Self::ThumbstickY,
            6 => Self::ButtonX,
            7 => Self::ButtonY,
            8 => Self::ButtonA,
            9 => Self::ButtonB,
            _ => return None,
        })
    }
}

/// Translation + unit rotation quaternion `(x, y, z, w)`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Trs {
    t: [f32; 3],
    q: [f32; 4],
}

impl Trs {
    fn from_wire(v: [f32; 7]) -> Result<Self, String> {
        let q = [v[3], v[4], v[5], v[6]];
        let norm = dot4(q, q).sqrt();
        if (norm - 1.0).abs() > 1e-3 {
            return Err(format!("quaternion norm {norm} is not 1"));
        }
        Ok(Self {
            t: [v[0], v[1], v[2]],
            q: q.map(|c| c / norm),
        })
    }

    /// Lerp of the translation and shortest-path slerp of the rotation.
    fn interpolate(a: &Self, b: &Self, s: f32) -> Self {
        let t = std::array::from_fn(|i| a.t[i] + (b.t[i] - a.t[i]) * s);
        let mut bq = b.q;
        let mut d = dot4(a.q, bq);
        if d < 0.0 {
            bq = bq.map(|c| -c);
            d = -d;
        }
        let q = if d > 0.9995 {
            let q: [f32; 4] = std::array::from_fn(|i| a.q[i] + (bq[i] - a.q[i]) * s);
            let n = dot4(q, q).sqrt();
            q.map(|c| c / n)
        } else {
            let theta = d.acos();
            let sin = theta.sin();
            let wa = ((1.0 - s) * theta).sin() / sin;
            let wb = (s * theta).sin() / sin;
            std::array::from_fn(|i| a.q[i] * wa + bq[i] * wb)
        };
        Self { t, q }
    }

    fn matrix(&self) -> Mat34 {
        let [x, y, z, w] = self.q;
        let [tx, ty, tz] = self.t;
        [
            [
                1.0 - 2.0 * (y * y + z * z),
                2.0 * (x * y - z * w),
                2.0 * (x * z + y * w),
                tx,
            ],
            [
                2.0 * (x * y + z * w),
                1.0 - 2.0 * (x * x + z * z),
                2.0 * (y * z - x * w),
                ty,
            ],
            [
                2.0 * (x * z - y * w),
                2.0 * (y * z + x * w),
                1.0 - 2.0 * (x * x + y * y),
                tz,
            ],
        ]
    }
}

fn dot4(a: [f32; 4], b: [f32; 4]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3]
}

/// One WebXR visual response: an animated glTF node above the component's mesh.
#[derive(Clone, Copy, Debug)]
pub struct Response {
    pub source: ResponseSource,
    /// `raw <- frame of the animated node's parent`, at rest.
    pivot: Mat34,
    pivot_inv: Mat34,
    min: Trs,
    max: Trs,
    rest_inv: Mat34,
}

impl Response {
    /// Rigid motion of the component in the raw frame for `value` in `0..=1`.
    pub fn delta(&self, value: f32) -> Mat34 {
        let s = if value.is_finite() {
            value.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let local = Trs::interpolate(&self.min, &self.max, s).matrix();
        let moved = mul(&mul(&self.pivot, &local), &self.rest_inv);
        mul(&moved, &self.pivot_inv)
    }
}

/// A component with its own mesh (named like SteamVR's `oculus_quest_plus_controller_*`).
#[derive(Clone, Debug)]
pub struct Component {
    pub name: String,
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u16>,
    pub responses: Vec<Response>,
}

impl Component {
    pub fn is_static(&self) -> bool {
        self.responses.is_empty()
    }

    /// How far the component has moved from rest, in the raw frame. `value`
    /// gives each input in `0..=1`.
    pub fn transform(&self, value: impl Fn(ResponseSource) -> f32) -> Mat34 {
        self.responses.iter().fold(IDENTITY, |moved, response| {
            mul(&moved, &response.delta(value(response.source)))
        })
    }
}

/// A parsed `.snailrm`.
#[derive(Clone, Debug)]
pub struct Model<'a> {
    pub components: Vec<Component>,
    pub tex_width: u16,
    pub tex_height: u16,
    /// RGBA8, `tex_width * tex_height * 4` bytes.
    pub texels: &'a [u8],
}

impl Model<'_> {
    pub fn component(&self, name: &str) -> Option<&Component> {
        self.components.iter().find(|c| c.name == name)
    }
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(n)
            .filter(|&end| end <= self.data.len())
            .ok_or_else(|| format!("truncated at byte {} (need {n} more)", self.pos))?;
        let out = &self.data[self.pos..end];
        self.pos = end;
        Ok(out)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], String> {
        let mut out = [0_u8; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }

    fn u16(&mut self) -> Result<u16, String> {
        Ok(u16::from_le_bytes(self.array()?))
    }

    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    fn f32s<const N: usize>(&mut self) -> Result<[f32; N], String> {
        let mut out = [0.0_f32; N];
        for v in &mut out {
            *v = f32::from_le_bytes(self.array()?);
            if !v.is_finite() {
                return Err(format!("non-finite float before byte {}", self.pos));
            }
        }
        Ok(out)
    }
}

fn rigid_from_wire(v: [f32; 12]) -> Result<Mat34, String> {
    let m = [
        [v[0], v[1], v[2], v[3]],
        [v[4], v[5], v[6], v[7]],
        [v[8], v[9], v[10], v[11]],
    ];
    for i in 0..3 {
        for j in 0..3 {
            let d: f32 = (0..3).map(|k| m[i][k] * m[j][k]).sum();
            let want = if i == j { 1.0 } else { 0.0 };
            if (d - want).abs() > 1e-4 {
                return Err("pivot is not a rigid transform".into());
            }
        }
    }
    let det = m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
    if (det - 1.0).abs() > 1e-4 {
        return Err("pivot is not a proper rigid transform".into());
    }
    Ok(m)
}

fn parse_component(r: &mut Reader<'_>) -> Result<Component, String> {
    let raw_name = r.take(NAME_LEN)?;
    let len = raw_name
        .iter()
        .position(|&b| b == 0)
        .ok_or("component name is not NUL terminated")?;
    let name = std::str::from_utf8(&raw_name[..len]).map_err(|_| "component name is not UTF-8")?;
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return Err(format!("bad component name {name:?}"));
    }
    let vertex_count = r.u32()?;
    let index_count = r.u32()?;
    let response_count = r.u32()?;
    if vertex_count == 0 || vertex_count > u32::from(u16::MAX) + 1 {
        return Err(format!("{name}: bad vertex count {vertex_count}"));
    }
    if index_count == 0 || index_count % 3 != 0 {
        return Err(format!("{name}: bad index count {index_count}"));
    }
    if response_count > MAX_RESPONSES {
        return Err(format!("{name}: too many responses ({response_count})"));
    }
    let response_bytes = (response_count as usize).checked_mul(4 + (12 + 7 * 3) * 4);
    let vertex_bytes = (vertex_count as usize).checked_mul(32);
    let index_bytes = (index_count as usize)
        .checked_mul(2)
        .and_then(|n| n.checked_add(if index_count % 2 == 1 { 2 } else { 0 }));
    let needed = response_bytes
        .and_then(|a| vertex_bytes.and_then(|b| a.checked_add(b)))
        .and_then(|ab| index_bytes.and_then(|c| ab.checked_add(c)))
        .ok_or_else(|| format!("{name}: component byte size overflow"))?;
    if needed > r.remaining() {
        return Err(format!(
            "{name}: truncated component body (need {needed} bytes, have {})",
            r.remaining()
        ));
    }

    let mut responses = Vec::with_capacity(response_count as usize);
    for _ in 0..response_count {
        let wire = r.u32()?;
        let source = ResponseSource::from_wire(wire)
            .ok_or_else(|| format!("{name}: unknown response source {wire}"))?;
        let pivot = rigid_from_wire(r.f32s::<12>()?).map_err(|e| format!("{name}: {e}"))?;
        let min = Trs::from_wire(r.f32s::<7>()?).map_err(|e| format!("{name}: {e}"))?;
        let max = Trs::from_wire(r.f32s::<7>()?).map_err(|e| format!("{name}: {e}"))?;
        let rest = Trs::from_wire(r.f32s::<7>()?).map_err(|e| format!("{name}: {e}"))?;
        responses.push(Response {
            source,
            pivot,
            pivot_inv: rigid_inverse(&pivot),
            min,
            max,
            rest_inv: rigid_inverse(&rest.matrix()),
        });
    }

    let mut vertices = Vec::with_capacity(vertex_count as usize);
    for _ in 0..vertex_count {
        let v = r.f32s::<8>()?;
        vertices.push(Vertex {
            position: [v[0], v[1], v[2]],
            normal: [v[3], v[4], v[5]],
            uv: [v[6], v[7]],
        });
    }

    let mut indices = Vec::with_capacity(index_count as usize);
    for _ in 0..index_count {
        let i = r.u16()?;
        if u32::from(i) >= vertex_count {
            return Err(format!("{name}: index {i} out of range"));
        }
        indices.push(i);
    }
    if index_count % 2 == 1 {
        r.take(2)?;
    }

    Ok(Component {
        name: name.to_owned(),
        vertices,
        indices,
        responses,
    })
}

/// Parses and validates a `.snailrm` blob.
pub fn parse(blob: &[u8]) -> Result<Model<'_>, String> {
    let mut r = Reader { data: blob, pos: 0 };
    if r.take(4)? != MAGIC {
        return Err("bad magic".into());
    }
    let version = r.u32()?;
    if version != VERSION {
        return Err(format!("unsupported version {version}"));
    }
    let tex_width = r.u16()?;
    let tex_height = r.u16()?;
    if tex_width == 0 || tex_height == 0 {
        return Err("empty texture".into());
    }
    let count = r.u32()?;
    if count == 0 || count > MAX_COMPONENTS {
        return Err(format!("bad component count {count}"));
    }

    let mut components: Vec<Component> = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let comp = parse_component(&mut r)?;
        if components.iter().any(|c| c.name == comp.name) {
            return Err(format!("duplicate component {}", comp.name));
        }
        components.push(comp);
    }

    let texels = r.take(usize::from(tex_width) * usize::from(tex_height) * 4)?;
    if r.pos != blob.len() {
        return Err(format!("{} trailing bytes", blob.len() - r.pos));
    }

    Ok(Model {
        components,
        tex_width,
        tex_height,
        texels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../assets/rendermodels/touch_plus/touch_plus_left.snailrm"
    ));
    const GUIDE: [&[u8]; 2] = [
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../assets/rendermodels/touch_plus/guide_left.snailrm"
        )),
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../assets/rendermodels/touch_plus/guide_right.snailrm"
        )),
    ];

    #[test]
    fn an_improper_pivot_is_refused() {
        // Orthogonal, but its determinant is -1.
        let reflection = [-1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0];
        assert!(rigid_from_wire(reflection).is_err());
    }

    #[test]
    fn inverse_undoes_the_transform() {
        let aim = aim_in_raw(true);
        let back = mul(&rigid_inverse(&aim), &aim);
        for (row, want) in back.iter().zip(IDENTITY) {
            for (got, want) in row.iter().zip(want) {
                assert!((got - want).abs() < 1e-6, "{back:?}");
            }
        }
    }

    /// The guide draws the same shape and motion the games get, without the
    /// megabyte of colour.
    #[test]
    fn the_guide_model_is_the_same_controller_without_its_picture() {
        let full = parse(LEFT).unwrap();
        let guide = parse(GUIDE[0]).unwrap();
        assert_eq!((guide.tex_width, guide.tex_height), (1, 1));
        assert!(GUIDE.iter().all(|blob| blob.len() < 160_000));
        for (a, b) in full.components.iter().zip(&guide.components) {
            assert_eq!(a.name, b.name);
            assert_eq!(a.vertices, b.vertices);
            assert_eq!(a.indices, b.indices);
            assert_eq!(a.transform(|_| 1.0), b.transform(|_| 1.0));
        }
        let right = parse(GUIDE[1]).unwrap();
        assert!(right.component("button_a").is_some() && right.component("button_x").is_none());
    }

    #[test]
    fn the_laser_leaves_from_the_front_of_the_controller() {
        for (left, blob) in [(true, GUIDE[0]), (false, GUIDE[1])] {
            let model = parse(blob).unwrap();
            let tip = apply(&aim_in_raw(left), [0.0; 3]);
            let body = &model.component("body").unwrap().vertices;
            let near = body
                .iter()
                .map(|v| {
                    (0..3)
                        .map(|i| (v.position[i] - tip[i]).powi(2))
                        .sum::<f32>()
                })
                .fold(f32::MAX, f32::min)
                .sqrt();
            assert!(near < 0.03, "{near} m from the body");
        }
    }
}
