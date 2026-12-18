#version 450

struct QuadData {
    vec4 center_radius; // xyz world center, w corner_radius_m
    vec4 right_half;    // xyz world right * half_w, w half_w
    vec4 up_half;       // xyz world up * half_h, w half_h
};

layout(set = 0, binding = 1, std140) uniform BlurUbo {
    mat4 eye_view_proj[2];
    QuadData quads[16];
} ubo;

layout(push_constant) uniform ApplyPush {
    uint eye;
    float brightness;
} pc;

layout(location = 0) out vec2 v_uv;
layout(location = 1) flat out vec2 v_half_size;
layout(location = 2) flat out float v_corner_r;

const vec2 CORNERS[6] = vec2[](
    vec2(-1.0,  1.0), vec2( 1.0,  1.0), vec2( 1.0, -1.0),
    vec2(-1.0,  1.0), vec2( 1.0, -1.0), vec2(-1.0, -1.0)
);

void main() {
    QuadData q = ubo.quads[gl_InstanceIndex];
    vec2 c = CORNERS[gl_VertexIndex % 6];
    vec3 world_pos = q.center_radius.xyz
        + c.x * q.right_half.xyz
        + c.y * q.up_half.xyz;

    v_uv = c * 0.5 + 0.5;
    v_half_size = vec2(q.right_half.w, q.up_half.w);
    v_corner_r = q.center_radius.w;
    gl_Position = ubo.eye_view_proj[pc.eye] * vec4(world_pos, 1.0);
}
