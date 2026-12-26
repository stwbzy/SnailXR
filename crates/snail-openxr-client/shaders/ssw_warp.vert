#version 450
// SSW mesh warp (plan PR-8, RFC-0007 §1; V3 depth-cut + Reflex-2 stick-turn):
// one quad per motion block, no vertex buffer. Each corner moves by `ratio`
// times the mean vector of its adjacent confident blocks, exactly like
// snail_ssw::warp (build_mesh, EyeMesh::new, EyeMesh::new_v3). Blocks that
// surely do not move ("anchors": text, menus) are drawn in place and only the
// moving side deforms. The depth key puts what moves more in front (−|mv|
// heuristic), or real inverse depth when present (§2.3).
//
// When V3 inpainting is enabled (FLAG_INPAINT), corners split cleanly into two
// watertight layers at depth or head-attachment cliffs so foreground islands
// detach cleanly from background walls without dragging them, exposing the
// background quad (z = 0.995) for 3-tier disocclusion inpainting.

layout(push_constant) uniform Push {
    vec4 src_rect;   // u0, v0, u_size, v_size of this eye inside the image
    vec2 eye_px;     // encoded eye size in pixels
    float ratio;     // r in [0, 1.5]
    float inv_quant; // 1 / quant
    uint grid_w;
    uint grid_h;
    uint block_px;
    uint eye_offset; // first block of this eye
    uint flags;      // DITHER(1) | SHARP(2) | INPAINT(4) | HIST_VALID(8)
    // Foveated encoding (snail_core::foveation): centre and edge ratios of
    // this eye. Ratios of 1 leave it linear.
    layout(offset = 64) vec4 fov;
    vec4 tan_lrud;   // tangents of this eye: left, right, up, down
    vec4 head;       // eye movement in metres (view axes), and 1/m per depth
                     // level: 0 for a field without depth
} pc;

const uint FLAG_INPAINT = 4u;

// One word per block: dx | dy << 8 (low 8 bits) | confidence << 16 | anchor << 18
// (snail_ssw::anchor_mask) | depth level << 19 | goes with the head << 26 |
// high 2 bits of dx << 27 | of dy << 29 (both are signed, 10 bits) |
// of a hand << 31.
layout(std430, set = 0, binding = 1) readonly buffer Field {
    uint blocks[];
};

struct EyeExtra {
    vec4 other_src_rect;
    vec4 other_fov;
    vec4 other_tan_lrud;
    vec4 other_shift;   // xyz = E_other_src - E_target, w = depth_cut_threshold (1/m)
    vec4 hist_src_rect;
    vec4 hist_shift;    // xyz = E_hist_src - E_target, w = depth_gate_tolerance (1/m)
    vec4 hist_rot;      // xyz = Rodrigues q_hist^-1 * q_cur, w = |angle|
    vec4 stick_rot;     // xyz = Rodrigues axis*angle in view axes, w = |angle|
    uvec4 meta;         // x = other_eye_offset, y = prev_depth_word_offset, z = prev_depth_eye_offset
};

layout(std140, set = 0, binding = 3) uniform WarpExtra {
    EyeExtra eye[2];
} ex;

layout(location = 0) out vec2 v_uv;
layout(location = 1) flat out vec4 v_src_rect;

const uvec2 CORNERS[6] = uvec2[](
    uvec2(0, 0), uvec2(1, 0), uvec2(1, 1),
    uvec2(0, 0), uvec2(1, 1), uvec2(0, 1)
);

// Mesh depth stays in front of the background quad.
const float MESH_FAR = 0.99;
const float BACKGROUND = 0.995;
// snail_ssw::HAND_NEARER: the depth measured around a hand is often its own.
const float HAND_NEARER = 1.5;

// snail_core::unwarp_axis (encoded to linear), continued as a straight line
// past the image edge, where a moved corner may land.
float unwarp_axis(float e, float center, float ratio) {
    if (ratio >= 1.0) {
        return e;
    }
    float side = e < center ? -center : 1.0 - center;
    float v = (e - center) / side;
    float k = 2.0 - ratio;
    float u = v > 1.0 ? 1.0 + (v - 1.0) / ratio
                      : 2.0 * v / (k + sqrt(max(k * k - 4.0 * (k - 1.0) * v, 0.0)));
    return center + side * u;
}

// Encoded eye UV to linear eye UV.
vec2 unwarp(vec2 e) {
    return vec2(unwarp_axis(e.x, pc.fov.x, pc.fov.z), unwarp_axis(e.y, pc.fov.y, pc.fov.w));
}

// Motion of a block, in wire units.
vec2 block_motion(uint word) {
    uint dx = (word & 0xffu) | ((word >> 19) & 0x300u);
    uint dy = ((word >> 8) & 0xffu) | ((word >> 21) & 0x300u);
    return vec2(float(int(dx << 22) >> 22), float(int(dy << 22) >> 22));
}

bool is_anchor(uint word) {
    return (word & 0x40000u) != 0u;
}

bool is_attached(uint word) {
    return (word & 0x4000000u) != 0u;
}

float block_depth(uint word) {
    return float((word >> 19) & 127u) * pc.head.w;
}

vec3 rotate_rodrigues(vec3 v, vec3 axis_angle, float angle) {
    if (angle < 1e-6) {
        return v;
    }
    vec3 k = axis_angle / angle;
    float c = cos(angle);
    float s = sin(angle);
    return v * c + cross(k, v) * s + k * (dot(k, v) * (1.0 - c));
}

// snail_ssw::warp::corner_motion (V1/V2 continuous mesh), in wire units.
vec2 corner_motion(uvec2 corner) {
    vec2 sum = vec2(0.0);
    float n = 0.0;
    vec2 toward = vec2(0.0);
    bool anchors = false;
    for (int dy = -1; dy <= 0; ++dy) {
        for (int dx = -1; dx <= 0; ++dx) {
            int bx = int(corner.x) + dx;
            int by = int(corner.y) + dy;
            if (bx < 0 || by < 0 || bx >= int(pc.grid_w) || by >= int(pc.grid_h)) {
                continue;
            }
            uint word = blocks[pc.eye_offset + uint(by) * pc.grid_w + uint(bx)];
            if (is_anchor(word)) {
                anchors = true;
                toward += vec2(dx == 0 ? 1.0 : -1.0, dy == 0 ? 1.0 : -1.0);
            } else if (((word >> 16) & 3u) != 0u) {
                sum += block_motion(word);
                n += 1.0;
            }
        }
    }
    if (n == 0.0) {
        return vec2(0.0);
    }
    vec2 mv = sum / n;
    if (!anchors) {
        return mv;
    }
    float len = length(mv) * length(toward);
    if (len < 1e-6) {
        return vec2(0.0);
    }
    return mv * clamp(0.5 + dot(mv, toward) / len, 0.0, 1.0);
}

float hand_nearer(uint word) {
    return (word & 0x80000000u) != 0u ? HAND_NEARER : 1.0;
}

// Inverse depth at a corner that decides what is in front, the mean of the blocks
// around (snail_ssw::DepthField::corner, with the hands nearer), the one its parallax takes (what goes with
// the head counts as infinitely far), and the world weight (fraction of
// non-attached neighbors) for smooth watertight stick-turn rotation.
vec3 corner_depth(uvec2 corner) {
    vec3 sum = vec3(0.0);
    float n = 0.0;
    for (int dy = -1; dy <= 0; ++dy) {
        for (int dx = -1; dx <= 0; ++dx) {
            int bx = int(corner.x) + dx;
            int by = int(corner.y) + dy;
            if (bx < 0 || by < 0 || bx >= int(pc.grid_w) || by >= int(pc.grid_h)) {
                continue;
            }
            uint word = blocks[pc.eye_offset + uint(by) * pc.grid_w + uint(bx)];
            float level = float((word >> 19) & 127u);
            float world = is_attached(word) ? 0.0 : 1.0;
            sum += vec3(level * hand_nearer(word), level * world, world);
            n += 1.0;
        }
    }
    return vec3(sum.xy / n * pc.head.w, sum.z / n);
}

// V3 watertight 2-cluster corner evaluation (matches snail_ssw::EyeMesh::new_v3):
// splits into foreground/background clusters across depth cliffs (> cut_thresh)
// and separates head-attached blocks from world blocks.
void corner_v3(
    uvec2 corner,
    float d_self,
    bool att_self,
    bool anchor_self,
    float cut_thresh,
    out float out_inverse,
    out float out_front,
    out vec2 out_mv
) {
    uint nb_words[4];
    int nb_dx[4];
    int nb_dy[4];
    float nb_d[4];
    int nb_count = 0;
    float d_min = 1e9;
    float d_max = -1e9;
    for (int dy = -1; dy <= 0; ++dy) {
        for (int dx = -1; dx <= 0; ++dx) {
            int bx = int(corner.x) + dx;
            int by = int(corner.y) + dy;
            if (bx < 0 || by < 0 || bx >= int(pc.grid_w) || by >= int(pc.grid_h)) {
                continue;
            }
            uint word = blocks[pc.eye_offset + uint(by) * pc.grid_w + uint(bx)];
            if (is_attached(word) == att_self) {
                float d = block_depth(word);
                nb_words[nb_count] = word;
                nb_dx[nb_count] = dx;
                nb_dy[nb_count] = dy;
                nb_d[nb_count] = d;
                nb_count += 1;
                d_min = min(d_min, d);
                d_max = max(d_max, d);
            }
        }
    }

    float effective_thresh = max(cut_thresh, 0.35 * d_max);
    bool split = cut_thresh > 0.0 && (d_max - d_min) > effective_thresh;
    float d_mid = 0.5 * (d_min + d_max);
    bool self_near = d_self >= d_mid;

    float d_sum = 0.0;
    float front_sum = 0.0;
    float d_n = 0.0;
    vec2 mv_sum = vec2(0.0);
    float mv_n = 0.0;
    vec2 toward = vec2(0.0);
    bool has_anchors = false;

    for (int i = 0; i < nb_count; ++i) {
        if (split && ((nb_d[i] >= d_mid) != self_near)) {
            continue;
        }
        uint word = nb_words[i];
        d_sum += nb_d[i];
        front_sum += nb_d[i] * hand_nearer(word);
        d_n += 1.0;
        if (is_anchor(word)) {
            has_anchors = true;
            toward += vec2(nb_dx[i] == 0 ? 1.0 : -1.0, nb_dy[i] == 0 ? 1.0 : -1.0);
        } else if (((word >> 16) & 3u) != 0u) {
            mv_sum += block_motion(word);
            mv_n += 1.0;
        }
    }

    out_inverse = d_n > 0.0 ? d_sum / d_n : d_self;
    out_front = d_n > 0.0 ? front_sum / d_n : d_self;
    if (anchor_self || mv_n == 0.0) {
        out_mv = vec2(0.0);
        return;
    }
    vec2 mv = mv_sum / mv_n;
    if (!has_anchors) {
        out_mv = mv;
        return;
    }
    float len = length(mv) * length(toward);
    if (len < 1e-6) {
        out_mv = vec2(0.0);
        return;
    }
    out_mv = mv * clamp(0.5 + dot(mv, toward) / len, 0.0, 1.0);
}

// Linear eye UV where a point at `uv`, `inverse` deep, is seen after the eye
// moved and optionally rotated by Reflex-2 stick-turn (snail_ssw::reproject_with_rotation).
vec2 reproject_rot(vec2 uv, float inverse, vec4 stick_rot) {
    vec2 top_left = pc.tan_lrud.xz;
    vec2 span = pc.tan_lrud.yw - top_left;
    vec3 ray = vec3(top_left + uv * span, -1.0) - pc.head.xyz * inverse;
    if (stick_rot.w > 1e-6) {
        ray = rotate_rodrigues(ray, stick_rot.xyz, stick_rot.w);
    }
    if (ray.z > -1e-6) {
        return uv;
    }
    return (ray.xy / -ray.z - top_left) / span;
}

void main() {
    v_src_rect = pc.src_rect;
    uint quad = uint(gl_VertexIndex) / 6u;
    uvec2 local = CORNERS[uint(gl_VertexIndex) % 6u];
    if (quad >= pc.grid_w * pc.grid_h) {
        // Last quad: behind the mesh (z = 0.995). Without FLAG_INPAINT it keeps
        // unwarped pixels (V1/V2); with FLAG_INPAINT Early-Z restricts the
        // fragment shader to disocclusion holes for 3-tier V3 inpainting.
        vec2 at = vec2(local);
        v_uv = pc.src_rect.xy + at * pc.src_rect.zw;
        gl_Position = vec4(at * 2.0 - 1.0, BACKGROUND, 1.0);
        return;
    }
    uvec2 corner = uvec2(quad % pc.grid_w, quad / pc.grid_w) + local;
    uint self_word = blocks[pc.eye_offset + quad];
    uint eye_idx = pc.eye_offset == 0u ? 0u : 1u;
    bool use_v3 = pc.head.w > 0.0 && (pc.flags & FLAG_INPAINT) != 0u;

    vec2 src = min(vec2(corner) * float(pc.block_px), pc.eye_px);
    vec2 from = unwarp(src / pc.eye_px);
    v_uv = pc.src_rect.xy + from * pc.src_rect.zw;

    if (use_v3) {
        float d_self = block_depth(self_word);
        bool att_self = is_attached(self_word);
        float cut_thresh = (pc.flags & FLAG_INPAINT) != 0u ? ex.eye[eye_idx].other_shift.w : 0.0;
        float inverse;
        float front;
        vec2 mv_wire;
        corner_v3(corner, d_self, att_self, is_anchor(self_word), cut_thresh, inverse, front, mv_wire);
        vec2 mv = mv_wire * pc.inv_quant;
        vec2 dst = src + pc.ratio * mv;
        vec2 to = unwarp(dst / pc.eye_px);
        float parallax = att_self ? 0.0 : inverse;
        vec4 rot = att_self ? vec4(0.0) : ex.eye[eye_idx].stick_rot;
        to += reproject_rot(from, parallax, rot) - from;
        float nearness = front / (128.0 * pc.head.w);
        float depth = MESH_FAR * (1.0 - clamp(nearness, 0.0, 0.99));
        gl_Position = vec4(to * 2.0 - 1.0, depth, 1.0);
        return;
    }

    vec2 mv = vec2(0.0);
    if (!is_anchor(self_word)) {
        mv = corner_motion(corner) * pc.inv_quant;
    }
    vec2 dst = src + pc.ratio * mv;
    // The field and the mesh live in encoded pixels; the screen and v_uv are
    // linear, and the fragment shader warps each sample back.
    vec2 to = unwarp(dst / pc.eye_px);
    float nearness = length(mv) / 256.0;
    if (pc.head.w > 0.0) {
        vec3 cd = corner_depth(corner);
        vec4 rot = ex.eye[eye_idx].stick_rot * cd.z;
        to += reproject_rot(from, cd.y, rot) - from;
        nearness = cd.x / (128.0 * pc.head.w);
    }
    float depth = MESH_FAR * (1.0 - clamp(nearness, 0.0, 0.99));
    gl_Position = vec4(to * 2.0 - 1.0, depth, 1.0);
}
