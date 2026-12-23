#!/usr/bin/env bash
# Recompiles the headset SSW mesh-warp and present shaders (plan PR-8, plan
# COLOR_10BIT_QUALITY_PLAN.md C3) to the checked-in SPIR-V. Needs glslc
# (shaderc) and, optionally, spirv-val (SPIRV-Tools).
#
# After recompiling, check the GPU against the CPU reference of snail-ssw:
#   cargo test -p snail-openxr-client --lib ssw_warp -- --nocapture
set -euo pipefail
cd "$(dirname "$0")/../crates/snail-openxr-client/shaders"
for shader in ssw_warp.vert ssw_warp.frag present.vert direct_present.frag; do
    glslc -fshader-stage="${shader##*.}" --target-env=vulkan1.1 -O "$shader" -o "$shader.spv"
    if command -v spirv-val >/dev/null; then
        spirv-val --target-env vulkan1.1 "$shader.spv"
    fi
    echo "compiled $shader.spv"
done
