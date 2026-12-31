#version 450
#extension GL_GOOGLE_include_directive : require
// One part of a Touch Plus controller.
#include "controller.glsl"
layout(location = 0) in vec3 position;
layout(location = 1) in vec3 normal;
layout(location = 2) in vec2 uv;
layout(location = 0) out vec3 at;
layout(location = 1) out vec3 facing;
layout(location = 2) out vec2 texel;
// Drawn twice: the second pass must land on the depth of the first.
invariant gl_Position;
void main() {
    gl_Position = part.clip_from_part * vec4(position, 1.0);
    at = position;
    facing = normal;
    texel = uv;
}
