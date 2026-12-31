// What one part of a controller needs, in the frame of its own mesh: that
// keeps every normal as it was baked, however the button moves.
layout(push_constant) uniform Part {
    mat4 clip_from_part;
    vec3 eye;
    float lit;
    vec3 key;
    float opacity;
    vec3 rim;
    // 1: right controller, 2: see-through, 4: the part with the menu button.
    int flags;
} part;
