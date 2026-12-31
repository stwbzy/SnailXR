#version 450
#extension GL_GOOGLE_include_directive : require
// The controllers of the guide: solid, as the white Touch Plus looks, for the
// ones in the hands; see-through for the one that shows the gesture. Linear,
// premultiplied.
#include "controller.glsl"
layout(location = 0) in vec3 at;
layout(location = 1) in vec3 facing;
layout(location = 2) in vec2 texel;
layout(location = 0) out vec4 color;
layout(set = 0, binding = 0) uniform sampler2DArray picture;

const vec3 HOT = vec3(0.0030, 0.2307, 1.0);  // #0a84ff
const vec3 INK = vec3(0.02, 0.035, 0.05);
// The menu button in the raw frame (metres): where, and the plane of its face.
const vec3 MENU = vec3(-0.00969, 0.00805, 0.05610);
const vec3 MENU_X = vec3(0.99936, -0.03575, -0.00352);
const vec3 MENU_Y = vec3(0.02147, 0.53170, 0.84666);
// Where the picture keeps the letters of the buttons.
const vec4 LETTERS = vec4(0.411, 0.562, 0.905, 0.957);

void main() {
    vec3 n = normalize(facing);
    vec3 to_eye = normalize(part.eye - at);
    if (dot(n, to_eye) < 0.0) n = -n;
    bool ghost = (part.flags & 2) != 0;
    bool menu = (part.flags & 4) != 0;
    float drawn = texture(picture, vec3(texel, part.flags & 1)).r;
    drawn = pow(drawn, 2.2);

    float lit = part.lit;
    float bars = 0.0;
    if (menu) {
        vec3 d = at - MENU;
        lit *= 1.0 - smoothstep(0.0050, 0.0054, length(d));
        // The three bars of the button.
        vec2 p = vec2(dot(d, MENU_X), dot(d, MENU_Y));
        float soft = max(fwidth(p.y), 1e-5);
        float row = abs(p.y - 0.00136 * clamp(round(p.y / 0.00136), -1.0, 1.0));
        bars = (1.0 - smoothstep(0.0003 - soft * 0.5, 0.0003 + soft * 0.5, row))
            * (1.0 - smoothstep(0.0021 - soft * 0.5, 0.0021 + soft * 0.5, abs(p.x)))
            * step(length(d), 0.006);
    }

    float alpha;
    vec3 c;
    if (ghost) {
        float light = 0.5 + 0.5 * dot(n, part.key);
        float edge = 1.0 - max(dot(n, to_eye), 0.0);
        edge *= edge;
        c = mix(mix(vec3(0.62, 0.70, 0.78), vec3(1.0), smoothstep(0.1, 0.8, light)), vec3(1.0), edge);
        // The room is mixed in linear light: 0.46 looks like 0.60 would in sRGB.
        alpha = mix(0.46, 0.95, edge);
        c = mix(c, HOT * (0.7 + 0.5 * light), lit);
        alpha = mix(alpha, 0.97, lit);
        vec2 inside = step(LETTERS.xz, texel) * step(texel, LETTERS.yw);
        float ink = max(inside.x * inside.y * smoothstep(0.03, 0.13, drawn), bars);
        c = mix(c, mix(INK, vec3(1.0), lit), ink);
        alpha = mix(alpha, 0.95, ink);
    } else {
        vec3 light = mix(vec3(0.07, 0.10, 0.13), vec3(0.83, 0.88, 0.95), 0.5 + 0.5 * dot(n, part.key))
            + 0.95 * max(dot(n, part.key), 0.0)
            + vec3(0.87, 1.10, 1.40) * max(dot(n, part.rim), 0.0);
        vec3 tint = mix(vec3(0.66, 0.68, 0.71), HOT, min(1.0, lit * 2.6));
        // Dark parts, such as the stick, would swallow the tint.
        c = drawn * tint * light + HOT * lit * mix(0.8, 0.12, smoothstep(0.05, 0.4, drawn));
        c = min(c, vec3(1.0));
        alpha = 1.0;
    }
    alpha *= part.opacity;
    color = vec4(c * alpha, alpha);
}
