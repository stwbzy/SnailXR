#version 450
// Black, to stand out from the lit room.
layout(location = 0) in vec2 across_cover;
layout(location = 0) out vec4 color;
void main() {
    color = vec4(vec3(0.0), (1.0 - smoothstep(0.6, 1.0, abs(across_cover.x))) * across_cover.y);
}
