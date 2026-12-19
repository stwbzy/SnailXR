#version 450

// One draw per blur group: a full-viewport quad over the group's atlas tile.
// The tile maps onto the group's world quad (row 0 = top edge, +Y).

struct GroupData {
    vec4 center_opacity; // xyz world centre, w opacity
    vec4 right_half;     // xyz world right * half_w, w half_w
    vec4 up_half;        // xyz world up * half_h, w half_h
};

struct MemberData {
    vec4 rect;   // xy centre in the group plane (m), zw half size (m)
    vec4 radius; // x corner radius (m)
};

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

layout(location = 0) out vec2 v_local;

const vec2 CORNERS[6] = vec2[](
    vec2(-1.0,  1.0), vec2( 1.0,  1.0), vec2( 1.0, -1.0),
    vec2(-1.0,  1.0), vec2( 1.0, -1.0), vec2(-1.0, -1.0)
);

void main() {
    GroupData g = ubo.groups[pc.group];
    vec2 c = CORNERS[gl_VertexIndex % 6];
    v_local = c * vec2(g.right_half.w, g.up_half.w);
    // Vulkan NDC -1 is the top of the viewport: the quad's +Y edge.
    gl_Position = vec4(c.x, -c.y, 0.0, 1.0);
}
