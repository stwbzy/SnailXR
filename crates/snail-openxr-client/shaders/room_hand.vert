#version 450
// The bones of the hands and the edges of the room, already projected for this eye.
layout(location = 0) in vec4 at;
layout(location = 1) in vec2 shade;
layout(location = 0) out vec2 across_cover;
layout(location = 1) noperspective out vec2 uv;
void main() {
    gl_Position = at;
    across_cover = shade;
    uv = at.xy / at.w * 0.5 + 0.5;
}
