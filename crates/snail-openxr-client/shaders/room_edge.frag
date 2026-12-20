#version 450
#extension GL_GOOGLE_include_directive : require
#include "room_common.glsl"
// A straight edge of the room, behind whatever stands in front of it.
layout(binding = 4) uniform sampler2DArray seen;
LOOK;
layout(push_constant) uniform Push { vec4 turn[2]; vec4 eye[2]; vec4 tans[2]; vec4 origin; vec4 look; } p;
layout(location = 0) in vec2 across_cover;
layout(location = 1) noperspective in vec2 uv;
layout(location = 0) out vec4 color;
void main() {
    int eye = int(p.look.x);
    float far = 1.0 / gl_FragCoord.w;
    float inv = textureLod(seen, vec3(uv, p.look.x), 0.0).x;
    float cover = inv > 0.0 ? 1.0 - smoothstep(0.08, 0.16, far - 1.0 / inv) : 1.0;
    vec4 tans = p.tans[eye];
    vec3 way = turned(p.turn[eye], vec3(mix(tans.x, tans.y, uv.x), mix(tans.z, tans.w, uv.y), -1.0));
    vec3 from = p.eye[eye].xyz;
    cover *= mix(1.0, nearness(from + way * far, from, look.hands), look.show.x);
    // As bright as the outlines of `room_tones.frag`.
    cover *= min(1.0, 1.3 * (0.35 + 0.55 * min(1.0, 0.8 / far)));
    cover *= 1.0 - smoothstep(0.5, 1.0, abs(across_cover.x));
    color = vec4(look.tint.rgb, 1.0) * cover * look.tint.w;
}
