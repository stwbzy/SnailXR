#version 450
// Present pass (plan COLOR_10BIT_QUALITY_PLAN.md, C3): draws one eye of the
// decoded side-by-side frame over the whole swapchain layer, replacing the
// vkCmdBlitImage so the fragment shader can dither the final 8-bit write.
// Same push layout as ssw_warp.vert; only src_rect is read here.

layout(push_constant) uniform Push {
    vec4 src_rect; // u0, v0, u_size, v_size of this eye inside the image
} pc;

layout(location = 0) out vec2 v_uv;
layout(location = 1) flat out vec4 v_src_rect;

const vec2 CORNERS[6] = vec2[](
    vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(1.0, 1.0),
    vec2(0.0, 0.0), vec2(1.0, 1.0), vec2(0.0, 1.0)
);

void main() {
    vec2 at = CORNERS[gl_VertexIndex % 6];
    v_src_rect = pc.src_rect;
    v_uv = pc.src_rect.xy + at * pc.src_rect.zw;
    gl_Position = vec4(at * 2.0 - 1.0, 0.5, 1.0);
}
