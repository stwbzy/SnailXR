#version 450
#extension GL_GOOGLE_include_directive : require
#include "room_common.glsl"
// Black see-through squares between straight lines, fixed to the room. On walls,
// floor and furniture tops they are drawn on the flat surface itself and not on
// what the sensor measured, so its bumps do not bend them.
layout(binding = 4) uniform sampler2DArray seen;
layout(binding = 8) uniform sampler2DArray marks;
LOOK;
layout(push_constant) uniform Push { vec4 turn[2]; vec4 eye[2]; vec4 tans[2]; vec4 origin; vec4 look; } p;
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 color;
const float SQUARE = 0.25;
const float HALF_LINE = 0.003;
vec3 ray(int eye, vec2 at) {
    vec4 tans = p.tans[eye];
    return squared(turned(p.turn[eye], vec3(mix(tans.x, tans.y, at.x), mix(tans.z, tans.w, at.y), -1.0)), p.look.yz);
}
// Cover of a line `away` metres off. wide: metres per pixel.
float line_at(float away, float wide) {
    float half_line = max(HALF_LINE, 0.8 * wide);
    return 1.0 - smoothstep(half_line - 0.5 * wide, half_line + 0.7 * wide, away);
}
// Cover of the lines every `size` metres.
float lines(float at, float wide, float size) {
    // Too slanted or far to tell them apart: they fade instead of shimmering.
    return line_at(abs(fract(at / size + 0.5) - 0.5) * size, wide) * (1.0 - smoothstep(0.10, 0.30, wide / size));
}
// Cover and light of the outline of whatever stands in front of something else.
vec2 outline(int eye, ivec2 cell, ivec2 size, vec4 exact) {
    vec2 next[4], near = exact.xy;
    float far = exact.x;
    for (int i = 0; i < 4; i++) {
        next[i] = texelFetch(seen, ivec3(clamp(cell + 2 * AROUND[i], ivec2(0), size - 1), eye), 0).xy;
        // Nothing known there: that is no edge.
        if (next[i].x <= 0.0) return vec2(0.0);
        near = next[i].x > near.x ? next[i] : near;
        far = min(far, next[i].x);
    }
    // One over the distance runs evenly along anything flat, however slanted.
    float jump = max(abs(next[0].x + next[1].x - 2.0 * exact.x), abs(next[2].x + next[3].x - 2.0 * exact.x));
    float sure = smoothstep(0.05, 0.09, jump / near.x);
    if (sure <= 0.0) return vec2(0.0);
    // Straight edges are drawn on their own (`room_edge.frag`), without bumps.
    vec3 at = squared(p.eye[eye].xyz - middle(p.origin.xyz), p.look.yz) + ray(eye, uv) / near.x;
    for (int i = 0; i < int(look.show.w); i++) {
        vec3 from = look.edges[2 * i].xyz, along = look.edges[2 * i + 1].xyz - from;
        float part = clamp(dot(at - from, along) / dot(along, along), 0.0, 1.0);
        sure *= smoothstep(0.06, 0.10, distance(at, from + along * part));
    }
    if (sure <= 0.0) return vec2(0.0);
    // Half way between both, smoothed: the steps of the map do not show.
    float mean = 0.0;
    for (int i = 0; i < 9; i++) {
        mean += textureLod(seen, vec3(uv + (vec2(i % 3, i / 3) - 1.0) * 1.3 / vec2(size), eye), 0.0).x / 9.0;
    }
    float side = abs((mean - far) / (near.x - far) - 0.5);
    return vec2(sure * (1.0 - smoothstep(0.06, 0.20, side)), near.y);
}
void main() {
    int eye = int(p.look.x);
    vec4 here = textureLod(seen, vec3(uv, p.look.x), 0.0);
    ivec2 size = textureSize(seen, 0).xy;
    ivec2 cell = clamp(ivec2(uv * vec2(size)), ivec2(0), size - 1);
    vec4 exact = texelFetch(seen, ivec3(cell, eye), 0);
    vec3 from = squared(p.eye[eye].xyz - middle(p.origin.xyz), p.look.yz);
    vec3 way = ray(eye, uv);
    vec3 right = dFdx(way), down = dFdy(way);
    // Across an edge the smooth distance is between two things, on neither.
    float inv = max(abs(here.x - exact.x) < 0.04 * exact.x ? here.x : exact.x, 0.01);
    float t = 1.0 / inv;
    vec3 met = from + way * t;
    vec3 change = sqrt(dFdx(met) * dFdx(met) + dFdy(met) * dFdy(met));
    if (exact.x <= 0.0) {
        color = vec4(0.0);
        return;
    }
    vec2 mark = texelFetch(marks, ivec3(cell, eye), 0).xy;
    float line = 0.0;
    float pixel = length(right) * t;
    if (exact.z > 0.0) {
        int axis = int(exact.z) - 1;
        float slant = abs(way[axis]) > 0.001 ? way[axis] : 0.001;
        float there = (exact.w - from[axis]) / slant;
        t = there > 0.1 && abs(there - t) < 0.5 * t ? there : t;
        vec3 at = from + way * t;
        // How far the next pixel lands on the same surface.
        vec3 a = (right - way * (right[axis] / slant)) * t, b = (down - way * (down[axis] / slant)) * t;
        vec3 wide = max(sqrt(a * a + b * b), vec3(0.0005));
        for (int i = 0; i < 3; i++) {
            if (i != axis) line = max(line, lines(at[i], wide[i], SQUARE));
        }
        // Where this surface meets another one there is always a line.
        for (int i = 0; i < 4 && mark.y > 0.5; i++) {
            vec4 next = texelFetch(seen, ivec3(clamp(cell + 3 * AROUND[i], ivec2(0), size - 1), eye), 0);
            int other = int(next.z) - 1;
            if (next.z > 0.0 && other != axis && abs(next.x - exact.x) < 0.1 * exact.x) {
                line = max(line, line_at(abs(at[other] - next.w), wide[other]));
            }
        }
    } else {
        // Things in the way get smaller squares, to tell their shape. What
        // hardly changes from pixel to pixel is no line but a whole face.
        vec3 wide = max(change, vec3(0.0005));
        // Across an edge there is nothing to draw on: the outline goes there.
        float whole = 1.0 - smoothstep(4.0, 8.0, length(change) / pixel);
        for (int i = 0; i < 3; i++) {
            float crossed = whole * smoothstep(0.25, 0.6, change[i] / pixel);
            line = max(line, crossed * max(lines(met[i], wide[i], SQUARE), 0.6 * lines(met[i], wide[i], SQUARE * 0.5)));
        }
    }
    // Outlines lead and the squares stay behind them.
    vec2 edge = mark.x > 0.5 ? outline(eye, cell, size, exact) : vec2(0.0);
    line = min(1.0, max(0.75 * line * here.y, edge.x * min(1.0, 1.3 * edge.y)) * look.tint.w);
    float square = look.show.y * min(1.0, here.y * 4.0);
    color = vec4(look.tint.rgb * line, line + square * (1.0 - line));
}
