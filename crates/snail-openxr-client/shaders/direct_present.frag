#version 450
// VQ-5: the decoder's own image drawn straight onto the swapchain, without
// the linear rgba16f copy of sample_external.comp in between. `source` has an
// immutable YCbCr sampler, so it returns sRGB-coded RGB.
// Drawn with present.vert, which only reads `src_rect`.

// The swapchain view is _SRGB: the hardware encodes what we return.
layout(constant_id = 0) const bool SRGB_TARGET = true;

layout(set = 0, binding = 0) uniform sampler2D source;
layout(push_constant) uniform Push {
    vec4 src_rect;     // u0, v0, u_size, v_size of this eye inside the image
    vec4 fov;          // centre and edge ratios, as in ssw_warp.frag
    vec2 half_texel;   // half a luma texel in UV
    uint dither;       // 0 = off, otherwise on
} pc;
layout(location = 0) in vec2 v_uv;
layout(location = 1) flat in vec4 v_src_rect;
layout(location = 0) out vec4 color;

// As in ssw_warp.frag.
float gradient_noise(vec2 pixel) {
    return fract(52.9829189 * fract(dot(pixel, vec2(0.06711056, 0.00583715))));
}

vec3 srgb_decode(vec3 s) {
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

void main() {
    vec2 uv = v_uv;
    if (min(pc.fov.z, pc.fov.w) < 1.0) {
        vec2 eye = (v_uv - v_src_rect.xy) / v_src_rect.zw;
        eye = vec2(warp_axis(eye.x, pc.fov.x, pc.fov.z), warp_axis(eye.y, pc.fov.y, pc.fov.w));
        uv = v_src_rect.xy + eye * v_src_rect.zw;
    }
    uv = clamp(uv, v_src_rect.xy + pc.half_texel, v_src_rect.xy + v_src_rect.zw - pc.half_texel);
    vec3 rgb = clamp(texture(source, uv).rgb, 0.0, 1.0);
    if (pc.dither != 0u) {
        // The picture is already sRGB-coded: pick the 8-bit level right here.
        float u = clamp(gradient_noise(gl_FragCoord.xy), 0.002, 0.998);
        rgb = floor(rgb * 255.0 + u) / 255.0;
    }
    color = vec4(SRGB_TARGET ? srgb_decode(rgb) : rgb, 1.0);
}
