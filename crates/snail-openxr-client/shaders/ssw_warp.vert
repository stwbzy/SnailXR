#version 450
// SSW mesh warp (plan PR-8, RFC-0007 §1): one quad per motion block, no
// vertex buffer. Each corner moves by `ratio` times the mean vector of its
// adjacent confident blocks, exactly like snail_ssw::warp (build_mesh and
// mesh_warp). Blocks that surely do not move ("anchors": text, menus) are
// drawn in place and only the moving side deforms. The depth key puts what
// moves more in front (−|mv| heuristic).
//
// Fields with depth (RFC-0007 §2.3): every corner, anchors included, also moves
// by the parallax of the head since the frame on screen appeared, whole and not
// scaled by `ratio`, and depth decides what is in front (snail_ssw::EyeMesh).
// The blocks of the hands (§2.4) arrive with the vectors of the controllers.

layout(push_constant) uniform Push {
    vec4 src_rect;   // u0, v0, u_size, v_size of this eye inside the image
    vec2 eye_px;     // encoded eye size in pixels
    float ratio;     // r in (0, 1.5]
    float inv_quant; // 1 / quant
    uint grid_w;
    uint grid_h;
    uint block_px;
    uint eye_offset; // first block of this eye
    // Foveated encoding (snail_core::foveation): centre and edge ratios of
    // this eye. Ratios of 1 leave it linear.
    layout(offset = 64) vec4 fov;
    vec4 tan_lrud;   // tangents of this eye: left, right, up, down
    vec4 head;       // eye movement in metres (view axes), and 1/m per depth
                     // level: 0 for a field without depth
} pc;

// One word per block: dx | dy << 8 (low 8 bits) | confidence << 16 | anchor << 18
// (snail_ssw::anchor_mask) | depth level << 19 | goes with the head << 26 |
// high 2 bits of dx << 27 | of dy << 29 (both are signed, 10 bits).
layout(std430, set = 0, binding = 1) readonly buffer Field {
    uint blocks[];
};

layout(location = 0) out vec2 v_uv;
layout(location = 1) flat out vec4 v_src_rect;

const uvec2 CORNERS[6] = uvec2[](
    uvec2(0, 0), uvec2(1, 0), uvec2(1, 1),
    uvec2(0, 0), uvec2(1, 1), uvec2(0, 1)
);

// Mesh depth stays in front of the background quad.
const float MESH_FAR = 0.99;
const float BACKGROUND = 0.995;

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

// snail_ssw::warp::corner_motion, in wire units (quant cancels in `k`).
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

// Inverse depth at a corner, the mean of the blocks around
// (snail_ssw::DepthField::corner), and the one its parallax takes: what goes
// with the head counts as infinitely far.
vec2 corner_depth(uvec2 corner) {
    vec2 sum = vec2(0.0);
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
            sum += vec2(level, (word & 0x4000000u) != 0u ? 0.0 : level);
            n += 1.0;
        }
    }
    return sum / n * pc.head.w;
}

// Linear eye UV where a point at `uv`, `inverse` deep, is seen after the eye
// moved (snail_ssw::reproject).
vec2 reproject(vec2 uv, float inverse) {
    vec2 top_left = pc.tan_lrud.xz;
    vec2 span = pc.tan_lrud.yw - top_left;
    vec3 ray = vec3(top_left + uv * span, -1.0) - pc.head.xyz * inverse;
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
        // Last quad: the unwarped eye behind the mesh, so pixels the mesh
        // leaves uncovered keep their value (as in the CPU reference).
        vec2 at = vec2(local);
        v_uv = pc.src_rect.xy + at * pc.src_rect.zw;
        gl_Position = vec4(at * 2.0 - 1.0, BACKGROUND, 1.0);
        return;
    }
    uvec2 corner = uvec2(quad % pc.grid_w, quad / pc.grid_w) + local;

    vec2 mv = vec2(0.0);
    if (!is_anchor(blocks[pc.eye_offset + quad])) {
        mv = corner_motion(corner) * pc.inv_quant;
    }

    vec2 src = min(vec2(corner) * float(pc.block_px), pc.eye_px);
    vec2 dst = src + pc.ratio * mv;
    // The field and the mesh live in encoded pixels; the screen and v_uv are
    // linear, and the fragment shader warps each sample back.
    vec2 from = unwarp(src / pc.eye_px);
    vec2 to = unwarp(dst / pc.eye_px);
    v_uv = pc.src_rect.xy + from * pc.src_rect.zw;
    float nearness = length(mv) / 256.0;
    if (pc.head.w > 0.0) {
        vec2 inverse = corner_depth(corner);
        to += reproject(from, inverse.y) - from;
        nearness = inverse.x / (128.0 * pc.head.w);
    }
    float depth = MESH_FAR * (1.0 - clamp(nearness, 0.0, 0.99));
    gl_Position = vec4(to * 2.0 - 1.0, depth, 1.0);
}
