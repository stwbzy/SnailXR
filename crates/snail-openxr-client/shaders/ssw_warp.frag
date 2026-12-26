#version 450
// SSW mesh warp and present pass: the frame on screen, sampled where each
// vertex came from, then dithered before the swapchain's 8-bit write
// (plan COLOR_10BIT_QUALITY_PLAN.md, C3).
//
// With FLAG_INPAINT set, fragments of the background quad (gl_FragCoord.z > 0.992,
// reached only on disocclusion holes thanks to Early-Z) execute 3-tier V3
// inpainting:
//   1. Stereo other-eye reprojection with depth-occlusion gate;
//   2. Quarter-resolution temporal history cache with depth-occlusion gate;
//   3. Background-only neighbor pull (never stretches foreground objects).

// The swapchain view is _SRGB: the hardware encodes what we return, so the
// dither is added in the encoded domain and decoded back here.
layout(constant_id = 0) const bool SRGB_TARGET = true;
// Compiled false on the watertight warp and present pipelines so drivers
// dead-code-eliminate inpaint_hole and its SSBO/history registers.
layout(constant_id = 1) const bool ENABLE_INPAINT = false;

layout(set = 0, binding = 0) uniform sampler2D source;
layout(std430, set = 0, binding = 1) readonly buffer Field {
    uint blocks[];
};
layout(set = 0, binding = 2) uniform sampler2D history;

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

layout(push_constant) uniform FragPush {
    vec4 src_rect;
    vec2 eye_px;
    float ratio;
    float inv_quant;
    uint grid_w;
    uint grid_h;
    uint block_px;
    uint eye_offset;
    uint flags;  // DITHER(1) | SHARP(2) | INPAINT(4) | HIST_VALID(8)
    layout(offset = 64) vec4 fov;
    vec4 tan_lrud;
    vec4 head;   // xyz = E_target - E_src, w = 1/m per depth level
} fp;

const uint DITHER = 1u;
const uint SHARP = 2u;
const uint INPAINT = 4u;
const uint HIST_VALID = 8u;

layout(location = 0) in vec2 v_uv;
layout(location = 1) flat in vec4 v_src_rect;
layout(location = 0) out vec4 color;

// Interleaved gradient noise: a fixed screen-space pattern in [0, 1) with
// little low-frequency energy, so it reads as grain finer than a step.
float gradient_noise(vec2 pixel) {
    return fract(52.9829189 * fract(dot(pixel, vec2(0.06711056, 0.00583715))));
}

vec3 srgb_encode(vec3 c) {
    c = clamp(c, 0.0, 1.0);
    return mix(1.055 * pow(c, vec3(1.0 / 2.4)) - 0.055, c * 12.92, lessThanEqual(c, vec3(0.0031308)));
}

vec3 srgb_decode(vec3 s) {
    s = clamp(s, 0.0, 1.0);
    return mix(pow((s + 0.055) / 1.055, vec3(2.4)), s / 12.92, lessThanEqual(s, vec3(0.04045)));
}

// snail_core::warp_axis: linear to encoded.
float warp_axis(float p, float center, float ratio) {
    if (ratio >= 1.0) {
        return p;
    }
    float side = p < center ? -center : 1.0 - center;
    float u = (p - center) / side;
    float k = 2.0 - ratio;
    return center + side * (u * (k - (k - 1.0) * u));
}

vec2 warp_fov(vec2 eye_uv, vec4 fov) {
    if (min(fov.z, fov.w) >= 1.0) {
        return eye_uv;
    }
    return vec2(warp_axis(eye_uv.x, fov.x, fov.z), warp_axis(eye_uv.y, fov.y, fov.w));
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

// snail_ssw::PlaneRef::sample_sharp (Catmull-Rom) in nine bilinear fetches.
vec3 sample_sharp(vec2 uv, vec2 lo, vec2 hi) {
    vec2 size = vec2(textureSize(source, 0));
    vec2 at = uv * size;
    vec2 center = floor(at - 0.5) + 0.5;
    vec2 t = at - center;
    vec2 w0 = t * (-0.5 + t * (1.0 - 0.5 * t));
    vec2 w1 = 1.0 + t * t * (-2.5 + 1.5 * t);
    vec2 w2 = t * (0.5 + t * (2.0 - 1.5 * t));
    vec2 w3 = t * t * (-0.5 + 0.5 * t);
    vec2 w12 = w1 + w2;
    vec2 p0 = clamp((center - 1.0) / size, lo, hi);
    vec2 p12 = clamp((center + w2 / w12) / size, lo, hi);
    vec2 p3 = clamp((center + 2.0) / size, lo, hi);
    vec3 rgb = texture(source, vec2(p12.x, p12.y)).rgb * (w12.x * w12.y);
    rgb += texture(source, vec2(p0.x, p12.y)).rgb * (w0.x * w12.y);
    rgb += texture(source, vec2(p3.x, p12.y)).rgb * (w3.x * w12.y);
    rgb += texture(source, vec2(p12.x, p0.y)).rgb * (w12.x * w0.y);
    rgb += texture(source, vec2(p12.x, p3.y)).rgb * (w12.x * w3.y);
    rgb += texture(source, vec2(p0.x, p0.y)).rgb * (w0.x * w0.y);
    rgb += texture(source, vec2(p3.x, p0.y)).rgb * (w3.x * w0.y);
    rgb += texture(source, vec2(p0.x, p3.y)).rgb * (w0.x * w3.y);
    rgb += texture(source, vec2(p3.x, p3.y)).rgb * (w3.x * w3.y);
    return clamp(rgb, 0.0, 1.0);
}

vec3 sample_eye_source(vec2 encoded_uv, vec4 rect, bool sharp) {
    vec2 half_texel = 0.5 / vec2(textureSize(source, 0));
    vec2 lo = rect.xy + half_texel;
    vec2 hi = rect.xy + rect.zw - half_texel;
    vec2 uv = clamp(rect.xy + encoded_uv * rect.zw, lo, hi);
    return sharp ? sample_sharp(uv, lo, hi) : texture(source, uv).rgb;
}

vec2 read_block_depth(uint eye_off, int bx, int by, out bool attached) {
    bx = clamp(bx, 0, int(fp.grid_w) - 1);
    by = clamp(by, 0, int(fp.grid_h) - 1);
    uint word = blocks[eye_off + uint(by) * fp.grid_w + uint(bx)];
    attached = (word & 0x4000000u) != 0u;
    return vec2(float((word >> 19) & 127u) * fp.head.w, 0.0);
}

float read_prev_depth(uint word_off, uint eye_block_off, int bx, int by, out bool attached) {
    bx = clamp(bx, 0, int(fp.grid_w) - 1);
    by = clamp(by, 0, int(fp.grid_h) - 1);
    uint idx = eye_block_off + uint(by) * fp.grid_w + uint(bx);
    uint word = blocks[word_off + (idx >> 2u)];
    uint b = (word >> ((idx & 3u) * 8u)) & 0xffu;
    attached = (b & 0x80u) != 0u;
    return float(b & 0x7fu) * fp.head.w;
}

bool project_ray(vec3 ray, vec4 tan_lrud, out vec2 linear_uv) {
    if (ray.z > -1e-6) {
        linear_uv = vec2(0.0);
        return false;
    }
    vec2 top_left = tan_lrud.xz;
    vec2 span = tan_lrud.yw - top_left;
    linear_uv = (ray.xy / -ray.z - top_left) / span;
    return true;
}

vec3 inpaint_hole(vec2 target_linear, bool sharp) {
    uint eye_idx = fp.eye_offset == 0u ? 0u : 1u;
    EyeExtra ee = ex.eye[eye_idx];
    vec2 target_enc = warp_fov(target_linear, fp.fov);
    int cbx = clamp(int(floor(target_enc.x * float(fp.grid_w))), 0, int(fp.grid_w) - 1);
    int cby = clamp(int(floor(target_enc.y * float(fp.grid_h))), 0, int(fp.grid_h) - 1);

    // 1. Estimate background depth d_bg (minimum non-attached depth in 3x3 + ±2 horizontal).
    const ivec2 OFFSETS[11] = ivec2[](
        ivec2(0, 0), ivec2(-1, 0), ivec2(1, 0), ivec2(0, -1), ivec2(0, 1),
        ivec2(-1, -1), ivec2(1, -1), ivec2(-1, 1), ivec2(1, 1),
        ivec2(-2, 0), ivec2(2, 0)
    );
    float d_bg = 1e9;
    ivec2 bg_block = ivec2(cbx, cby);
    for (int i = 0; i < 11; ++i) {
        int bx = clamp(cbx + OFFSETS[i].x, 0, int(fp.grid_w) - 1);
        int by = clamp(cby + OFFSETS[i].y, 0, int(fp.grid_h) - 1);
        bool att;
        float d = read_block_depth(fp.eye_offset, bx, by, att).x;
        if (!att && d < d_bg) {
            d_bg = d;
            bg_block = ivec2(bx, by);
        }
    }
    if (d_bg > 1e8) {
        d_bg = 0.0;
    }

    vec2 top_left = fp.tan_lrud.xz;
    vec2 span = fp.tan_lrud.yw - top_left;
    vec3 ray = vec3(top_left + target_linear * span, -1.0);
    if (ee.stick_rot.w > 1e-6) {
        ray = rotate_rodrigues(ray, -ee.stick_rot.xyz, ee.stick_rot.w);
        if (ray.z < -1e-6) {
            ray = vec3(ray.xy / -ray.z, -1.0);
        }
    }

    float gate = ee.hist_shift.w;
    vec2 margin = 1.0 / max(fp.eye_px, vec2(1.0));

    // Tier 1: Stereo other-eye reprojection with occlusion gate.
    if (ee.other_src_rect.z > 0.0) {
        vec2 other_linear;
        if (project_ray(ray - ee.other_shift.xyz * d_bg, ee.other_tan_lrud, other_linear)
            && all(greaterThanEqual(other_linear, margin))
            && all(lessThanEqual(other_linear, vec2(1.0) - margin))) {
            vec2 other_enc = warp_fov(other_linear, ee.other_fov);
            int obx = clamp(int(floor(other_enc.x * float(fp.grid_w))), 0, int(fp.grid_w) - 1);
            int oby = clamp(int(floor(other_enc.y * float(fp.grid_h))), 0, int(fp.grid_h) - 1);
            bool att_o;
            float d_o = read_block_depth(ee.meta.x, obx, oby, att_o).x;
            if (!att_o && d_o <= d_bg + gate) {
                return sample_eye_source(other_enc, ee.other_src_rect, sharp);
            }
        }
    }

    // Tier 2: Quarter-resolution temporal history cache with occlusion gate
    // and exact orientation reprojection (q_hist^-1 * q_cur).
    if ((fp.flags & HIST_VALID) != 0u && ee.hist_src_rect.z > 0.0) {
        vec2 hist_linear;
        vec3 hist_ray = ray - ee.hist_shift.xyz * d_bg;
        if (ee.hist_rot.w > 1e-6) {
            hist_ray = rotate_rodrigues(hist_ray, ee.hist_rot.xyz, ee.hist_rot.w);
        }
        if (project_ray(hist_ray, fp.tan_lrud, hist_linear)
            && all(greaterThanEqual(hist_linear, margin))
            && all(lessThanEqual(hist_linear, vec2(1.0) - margin))) {
            vec2 hist_enc = warp_fov(hist_linear, fp.fov);
            int hbx = clamp(int(floor(hist_enc.x * float(fp.grid_w))), 0, int(fp.grid_w) - 1);
            int hby = clamp(int(floor(hist_enc.y * float(fp.grid_h))), 0, int(fp.grid_h) - 1);
            bool att_h;
            float d_h = read_prev_depth(ee.meta.y, ee.meta.z, hbx, hby, att_h);
            if (!att_h && d_h <= d_bg + gate) {
                vec2 hist_half = 0.5 / vec2(textureSize(history, 0));
                vec2 hlo = ee.hist_src_rect.xy + hist_half;
                vec2 hhi = ee.hist_src_rect.xy + ee.hist_src_rect.zw - hist_half;
                vec2 huv = clamp(ee.hist_src_rect.xy + hist_enc * ee.hist_src_rect.zw, hlo, hhi);
                return texture(history, huv).rgb;
            }
        }
    }

    // Tier 3: Background-only neighbor pull preserving local sub-block texture
    // continuity (never collapses a hole to one constant texel).
    vec2 src_linear;
    vec2 bg_center = (vec2(bg_block) + vec2(0.5)) / vec2(float(fp.grid_w), float(fp.grid_h));
    vec2 hole_center = (vec2(cbx, cby) + vec2(0.5)) / vec2(float(fp.grid_w), float(fp.grid_h));
    vec2 fallback_enc = clamp(target_enc + (bg_center - hole_center), vec2(0.0), vec2(1.0));
    if (project_ray(ray + fp.head.xyz * d_bg, fp.tan_lrud, src_linear)) {
        vec2 clamped = clamp(src_linear, vec2(0.0), vec2(1.0));
        vec2 src_enc = warp_fov(clamped, fp.fov);
        int sbx = clamp(int(floor(src_enc.x * float(fp.grid_w))), 0, int(fp.grid_w) - 1);
        int sby = clamp(int(floor(src_enc.y * float(fp.grid_h))), 0, int(fp.grid_h) - 1);
        bool att_s;
        float d_s = read_block_depth(fp.eye_offset, sbx, sby, att_s).x;
        if (!att_s && d_s <= d_bg + gate) {
            fallback_enc = src_enc;
        }
    }
    return sample_eye_source(fallback_enc, v_src_rect, sharp);
}

void main() {
    bool sharp = (fp.flags & SHARP) != 0u;
    vec3 rgb;
    if (ENABLE_INPAINT && (fp.flags & INPAINT) != 0u && gl_FragCoord.z > 0.992 && fp.head.w > 0.0) {
        vec2 target_linear = (v_uv - v_src_rect.xy) / v_src_rect.zw;
        rgb = inpaint_hole(target_linear, sharp);
    } else {
        vec2 eye_uv = (v_uv - v_src_rect.xy) / v_src_rect.zw;
        vec2 source_enc = warp_fov(eye_uv, fp.fov);
        rgb = sample_eye_source(source_enc, v_src_rect, sharp);
    }
    if ((fp.flags & DITHER) != 0u) {
        // Pick the 8-bit level here, floor(v * 255 + u) with u uniform in
        // (0, 1): its mean is exactly v, so smooth gradients keep their
        // value instead of stepping, and a value already on a level stays
        // there. The shader returns the exact level, so the hardware's own
        // conversion (its sRGB encode is not exact) only has to round a
        // value that is already on a level.
        float u = clamp(gradient_noise(gl_FragCoord.xy), 0.002, 0.998);
        if (SRGB_TARGET) {
            vec3 level = floor(srgb_encode(rgb) * 255.0 + u);
            rgb = srgb_decode(level / 255.0);
        } else {
            rgb = floor(clamp(rgb, 0.0, 1.0) * 255.0 + u) / 255.0;
        }
    }
    color = vec4(rgb, 1.0);
}
