#!/usr/bin/env bash
# Recompiles the stream compositor of snail-gpu, with its "fine" chroma pass
# (VQ-2), to the checked-in SPIR-V.
# Needs glslc (shaderc) and, optionally, spirv-val (SPIRV-Tools).
#
# After recompiling: cargo test -p snail-gpu --lib dmabuf -- --nocapture
set -euo pipefail
cd "$(dirname "$0")/../crates/snail-gpu/assets"
build() { # source, output, extra glslc arguments
    glslc -fshader-stage=compute --target-env=vulkan1.1 -O "${@:3}" "$1.comp" -o "$2.spv"
    if command -v spirv-val >/dev/null; then
        spirv-val --target-env vulkan1.1 "$2.spv"
    fi
    echo "compiled $2.spv"
}
build dynamic_sbs_nv12 dynamic_sbs_nv12
build dynamic_sbs_p010 dynamic_sbs_p010
build dynamic_sbs_nv12 dynamic_sbs_fine -DFINE_CHROMA
build fine_chroma fine_chroma_nv12
build fine_chroma fine_chroma_p010 -DP010
build shrink_eyes shrink_eyes
