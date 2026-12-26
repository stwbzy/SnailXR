// Contrast Adaptive Sharpening, after AMD FidelityFX CAS 1.0 (sharpen only):
// https://github.com/GPUOpen-Effects/FidelityFX-CAS
//
//   amount = sqrt(min(lowest, 1 - highest) / highest)   centre + 4 neighbours
//   weight = amount * -1 / mix(8, 5, sharpness)
//   result = (weight * (n + s + w + e) + c) / (1 + 4 * weight)
//
// As upstream it works on linear light (it "does not function well on sRGB")
// and only clips to 0..1: clipping to the range of the neighbours instead takes
// away the very overshoot that sharpens.
//
// SnailXR changes: reads stay inside one eye of a possibly shared texture, the
// amount comes from the luma, and below CAS_FULL_AT the strength fades to zero,
// so 0 is the untouched image instead of upstream's mildest sharpening. 1 is
// AMD's strongest; from there to 2 `edge_boost` adds what CAS leaves out: next
// to black or white its amount is zero, which is where text and outlines are.
//
// Copyright (c) 2020 Advanced Micro Devices, Inc. All rights reserved.
// SPDX-License-Identifier: MIT
// Full licence text: ../THIRD_PARTY_LICENSES.md
//
// The including shader provides tex_left, tex_right and linear_to_srgb.
// `cas_weight` in ../src/sampling.rs is the CPU reference.

const float CAS_FULL_AT = 0.2;
const float EDGE_BOOST = 1.8;

float luma_approx(vec3 c) {
    return 0.5 * c.g + 0.25 * (c.r + c.b);
}

// Working space: linear light. An sRGB-coded source is squared (upstream's
// "gamma 2.0" shortcut), which cas_store undoes exactly.
vec3 cas_load(vec3 raw, uint need_oetf) {
    vec3 c = clamp(raw, 0.0, 1.0);
    return (need_oetf != 0u) ? c : c * c;
}

vec3 cas_store(vec3 c, uint need_oetf) {
    vec3 cl = clamp(c, 0.0, 1.0);
    return (need_oetf != 0u) ? linear_to_srgb(cl) : sqrt(cl);
}

vec3 cas_tap(bool is_right, vec2 uv, vec2 uv_lo, vec2 uv_hi, uint need_oetf) {
    vec2 p = clamp(uv, uv_lo, uv_hi);
    return cas_load(is_right ? texture(tex_right, p).rgb : texture(tex_left, p).rgb, need_oetf);
}

// Sharpens `c`; everything in the working space.
vec3 cas_resolve(vec3 c, vec3 n, vec3 s, vec3 w, vec3 e, float sharpness) {
    float lc = luma_approx(c);
    vec4 around = vec4(luma_approx(n), luma_approx(s), luma_approx(w), luma_approx(e));
    float lowest = min(lc, min(min(around.x, around.y), min(around.z, around.w)));
    float highest = max(lc, max(max(around.x, around.y), max(around.z, around.w)));
    float amount = sqrt(clamp(min(lowest, 1.0 - highest) / max(highest, 1.0e-5), 0.0, 1.0));
    float sharp = clamp(sharpness, 0.0, 1.0);
    float weight = -amount * min(sharp / CAS_FULL_AT, 1.0) / mix(8.0, 5.0, sharp);
    return ((n + s + w + e) * weight + c) / (1.0 + 4.0 * weight);
}

// What the upper half of the slider adds to every channel of the sRGB-coded
// result: the difference to a wider ring, as the eye sees it.
float edge_boost(vec3 c, vec3 ring_mean, float sharpness) {
    float over = clamp(sharpness - 1.0, 0.0, 1.0);
    return EDGE_BOOST * over * (sqrt(luma_approx(c)) - sqrt(luma_approx(ring_mean)));
}

// CAS nobody asked for: what makes up for a game drawn below the size of the
// stream. It only moves the brightness, by the same step in every channel of
// the sRGB-coded result, so colours stay as they were; and never past the
// darkest and brightest of the cross, so edges get no halo. sRGB-coded.
vec3 cas_automatic(vec3 c, vec3 n, vec3 s, vec3 w, vec3 e, float sharpness, uint need_oetf) {
    vec3 base = cas_store(c, need_oetf);
    float lc = luma_approx(base);
    vec4 around = vec4(luma_approx(cas_store(n, need_oetf)), luma_approx(cas_store(s, need_oetf)),
                       luma_approx(cas_store(w, need_oetf)), luma_approx(cas_store(e, need_oetf)));
    float lowest = min(lc, min(min(around.x, around.y), min(around.z, around.w)));
    float highest = max(lc, max(max(around.x, around.y), max(around.z, around.w)));
    float wanted = luma_approx(cas_store(cas_resolve(c, n, s, w, e, sharpness), need_oetf));
    return clamp(base + (clamp(wanted, lowest, highest) - lc), 0.0, 1.0);
}
