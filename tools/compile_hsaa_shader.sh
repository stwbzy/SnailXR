#!/usr/bin/env bash
# Recompiles the HSAA GPU kernel (plan HSAA-3) from Rust to the checked-in
# SPIR-V crates/snail-gpu/assets/hsaa.spv with rust-gpu. The kernel source is
# tools/hsaa-shader/shader plus crates/snail-hsaa-kernel (the per-pixel math
# shared with the CPU reference).
#
# Needs rustup: tools/hsaa-shader/rust-toolchain.toml pins the nightly that
# rust-gpu 0.11 is built against (installed on first use with rust-src,
# rustc-dev and llvm-tools). The first build compiles the rust-gpu backend and
# takes a few minutes; later ones take seconds. The rest of the workspace
# stays on stable and only loads the .spv.
#
# After recompiling, check the GPU against the CPU reference and its cost:
#   cargo test -p snail-gpu --lib hsaa -- --nocapture
#   cargo test -p snail-gpu --release --lib -- --ignored hsaa_gpu_time --nocapture
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root/tools/hsaa-shader"
cargo run --release -p hsaa-shader-builder -- "$root/crates/snail-gpu/assets/hsaa.spv"
if command -v spirv-val >/dev/null; then
    spirv-val --target-env vulkan1.1 "$root/crates/snail-gpu/assets/hsaa.spv"
fi
echo "compiled hsaa.spv"
