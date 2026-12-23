#version 450
// SSW mesh warp and present pass: the frame on screen, sampled where each
// vertex came from, then dithered before the swapchain's 8-bit write
// (plan COLOR_10BIT_QUALITY_PLAN.md, C3).

// The swapchain view is _SRGB: the hardware encodes what we return, so the
// dither is added in the encoded domain and decoded back here.
layout(constant_id = 0) const bool SRGB_TARGET = true;

layout(set = 0, binding = 0) uniform sampler2D source;
layout(push_constant) uniform FragPush {
    layout(offset = 48) uint flags;  // DITHER | SHARP
    layout(offset = 64) vec4 fov;    // as in ssw_warp.vert
} fp;
const uint DITHER = 1u;
const uint SHARP = 2u;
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

// snail_ssw::PlaneRef::sample_sharp (Catmull-Rom) in nine bilinear fetches:
// the two middle texels of each axis share one. A plain bilinear fetch softens
// text that moved a fraction of a texel. `lo`/`hi` keep it inside this eye.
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

void main() {
    vec2 source_uv = v_uv;
    if (min(fp.fov.z, fp.fov.w) < 1.0) {
        vec2 eye = (v_uv - v_src_rect.xy) / v_src_rect.zw;
        eye = vec2(warp_axis(eye.x, fp.fov.x, fp.fov.z), warp_axis(eye.y, fp.fov.y, fp.fov.w));
        source_uv = v_src_rect.xy + eye * v_src_rect.zw;
    }
    vec2 half_texel = 0.5 / vec2(textureSize(source, 0));
    vec2 lo = v_src_rect.xy + half_texel;
    vec2 hi = v_src_rect.xy + v_src_rect.zw - half_texel;
    vec2 uv = clamp(source_uv, lo, hi);
    vec3 rgb = (fp.flags & SHARP) != 0u ? sample_sharp(uv, lo, hi) : texture(source, uv).rgb;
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
