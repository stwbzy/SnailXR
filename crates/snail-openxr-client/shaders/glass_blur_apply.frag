#version 450

layout(set = 0, binding = 0) uniform sampler2DArray blurred_mip0;

layout(push_constant) uniform ApplyPush {
    uint eye;
    float brightness;
} pc;

layout(location = 0) in vec2 v_uv;
layout(location = 1) flat in vec2 v_half_size;
layout(location = 2) flat in float v_corner_r;

layout(location = 0) out vec4 out_color;

void main() {
    vec2 p = (v_uv - 0.5) * (v_half_size * 2.0);
    float r = clamp(v_corner_r, 0.0, min(v_half_size.x, v_half_size.y));
    vec2 q = abs(p) - (v_half_size - vec2(r));
    float dist = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
    float aa = max(fwidth(dist), 0.0005);
    float alpha = 1.0 - smoothstep(-aa, aa, dist);
    if (alpha <= 0.001) {
        discard;
    }

    vec2 screen_uv = gl_FragCoord.xy / vec2(512.0, 512.0);
    vec3 rgb = texture(blurred_mip0, vec3(clamp(screen_uv, 0.0, 1.0), float(pc.eye))).rgb;

    // Subtle visionOS frosted vibrancy lift without muddying darks.
    float luma = dot(rgb, vec3(0.2126, 0.7152, 0.0722));
    rgb = max(mix(vec3(luma), rgb, 1.10), vec3(0.0)) * pc.brightness;

    out_color = vec4(rgb * alpha, alpha);
}
