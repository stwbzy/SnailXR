#version 450

struct GroupData {
    vec4 center_opacity;
    vec4 right_half;
    vec4 up_half;
};

struct MemberData {
    vec4 rect;
    vec4 radius;
};

layout(set = 0, binding = 0) uniform sampler2DArray blurred_mip0;

layout(set = 0, binding = 1, std140) uniform BlurUbo {
    mat4 eye_view_proj[2];
    GroupData groups[16];
    MemberData members[16];
} ubo;

layout(push_constant) uniform ApplyPush {
    uint group;
    uint first;
    uint count;
    float brightness;
} pc;

layout(location = 0) in vec2 v_local;

layout(location = 0) out vec4 out_color;

void main() {
    GroupData g = ubo.groups[pc.group];

    // Coverage: union of the group's rounded rects, anti-aliased over
    // about one atlas texel.
    float texel = max(fwidth(v_local.x), 1e-5);
    float aa = 0.75 * texel;
    float alpha = 0.0;
    for (uint i = 0u; i < pc.count; ++i) {
        MemberData m = ubo.members[pc.first + i];
        vec2 hs = m.rect.zw;
        float r = clamp(m.radius.x, 0.0, min(hs.x, hs.y));
        vec2 q = abs(v_local - m.rect.xy) - (hs - vec2(r));
        float dist = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
        alpha = max(alpha, 1.0 - smoothstep(-aa, aa, dist));
    }
    alpha *= clamp(g.center_opacity.w, 0.0, 1.0);
    if (alpha <= 0.001) {
        discard;
    }

    // The quad layer is mono: average what each eye sees behind this point.
    vec3 world = g.center_opacity.xyz
        + (v_local.x / g.right_half.w) * g.right_half.xyz
        + (v_local.y / g.up_half.w) * g.up_half.xyz;
    vec3 sum = vec3(0.0);
    float n = 0.0;
    for (int eye = 0; eye < 2; ++eye) {
        vec4 clip = ubo.eye_view_proj[eye] * vec4(world, 1.0);
        if (clip.w > 1e-4) {
            vec2 uv = clamp(clip.xy / clip.w * 0.5 + 0.5, 0.0, 1.0);
            sum += texture(blurred_mip0, vec3(uv, float(eye))).rgb;
            n += 1.0;
        }
    }
    vec3 rgb = n > 0.0 ? sum / n : vec3(0.0);

    // Subtle visionOS frosted vibrancy lift without muddying darks.
    float luma = dot(rgb, vec3(0.2126, 0.7152, 0.0722));
    rgb = max(mix(vec3(luma), rgb, 1.10), vec3(0.0)) * pc.brightness;

    out_color = vec4(rgb * alpha, alpha);
}
