// The remembered room: x = signed distance (in TRUNC), y = weight, z = edge.
const ivec3 VOXELS = ivec3(160, 80, 160);
const float VOXEL = 0.04;
const float TRUNC = 0.12;
const ivec2 AROUND[4] = ivec2[](ivec2(1, 0), ivec2(-1, 0), ivec2(0, 1), ivec2(0, -1));
vec3 turned(vec4 q, vec3 v) { return v + 2.0 * cross(q.xyz, cross(q.xyz, v) + q.w * v); }
vec3 cell(vec3 world, vec3 origin) { return (world - origin) / (vec3(VOXELS) * VOXEL); }
// What the overlay asks for. hands: place, and 1 in w when known. tint: colour
// and strength. show: x = 1 to show only what is near, y = cover of the black
// squares, z = how many planes, w = how many edges. planes: axis (0, 1, 2) and
// place along it. edges: both ends of each, in the room's own frame.
const int PLANES = 16;
const int EDGES = 32;
#define LOOK layout(binding = 6) readonly buffer Look { vec4 hands[2]; vec4 tint; vec4 show; vec4 planes[PLANES]; vec4 edges[2 * EDGES]; } look
// The room's own frame: square to its walls, from the floor under the middle of
// the volume. along = cos and sin of how the walls run.
vec3 squared(vec3 v, vec2 along) { return vec3(v.x * along.x + v.z * along.y, v.y, v.z * along.x - v.x * along.y); }
// 1 within reach of the head or the hands, 0 further than a step away.
float nearness(vec3 world, vec3 eye, vec4 hands[2]) {
    float near = 1.0 - smoothstep(0.5, 1.2, distance(world, eye));
    for (int i = 0; i < 2; i++) {
        near = max(near, hands[i].w * (1.0 - smoothstep(0.15, 0.5, distance(world, hands[i].xyz))));
    }
    return near;
}
vec3 middle(vec3 origin) { return origin + vec3(3.2, 0.16, 3.2); }
