#!/usr/bin/env bash
# Recompiles the shaders of the «Wireframe» room (live depth shown as tones) to
# the checked-in SPIR-V. Needs glslc (shaderc) and, optionally, spirv-val.
set -euo pipefail
cd "$(dirname "$0")/../crates/snail-openxr-client/shaders"
for shader in room_integrate.comp room_cast.comp room_marks.comp room_tones.vert room_tones.frag room_hand.vert room_hand.frag room_edge.frag; do
    glslc -fshader-stage="${shader##*.}" --target-env=vulkan1.1 -O "$shader" -o "$shader.spv"
    if command -v spirv-val >/dev/null; then
        spirv-val --target-env vulkan1.1 "$shader.spv"
    fi
    echo "compiled $shader.spv"
done
