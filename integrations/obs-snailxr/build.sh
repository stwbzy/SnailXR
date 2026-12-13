#!/usr/bin/env bash
# Builds the SnailXR OBS source (needs the libobs headers, OBS >= 28) and the
# snailxr-mirror-probe tool (libc only) into integrations/obs-snailxr/build/.
#
# Release builds (CI, inside the sniper SDK, which has no libobs):
#   OBS_INCLUDE_DIR=<dir with obs-module.h>  use these headers and do not link libobs: OBS
#                                            already has it loaded when it opens the plugin
#   OBS_PLUGIN_OUT=<dir>                     write there instead of build/
#
# -std=gnu11 keeps glibc's C23 symbol aliases (GLIBC_2.38) out, so the same
# .so also loads inside the OBS Flatpak runtime.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
out="${OBS_PLUGIN_OUT:-$here/build}"
mkdir -p "$out"
cc="${CC:-cc}"
common=(-std=gnu11 -O2 -Wall -Wextra -Werror -fPIC)

"$cc" "${common[@]}" "$here/src/snailxr_mirror_probe.c" "$here/src/snailxr_mirror.c" \
    -o "$out/snailxr-mirror-probe"
echo "built $out/snailxr-mirror-probe"

obs_cflags=()
obs_libs=()
if [ -n "${OBS_INCLUDE_DIR:-}" ]; then
    if [ ! -f "$OBS_INCLUDE_DIR/obs-module.h" ]; then
        echo "OBS_INCLUDE_DIR=$OBS_INCLUDE_DIR has no obs-module.h" >&2
        exit 1
    fi
    obs_cflags=("-I$OBS_INCLUDE_DIR")
elif command -v pkg-config >/dev/null 2>&1 && pkg-config --exists libobs; then
    obs_include=$(pkg-config --variable=includedir libobs 2>/dev/null || true)
    # Some distributions' libobs.pc omit the obs/ include directory.
    raw_cflags=()
    read -ra raw_cflags <<<"$(pkg-config --cflags libobs)"
    for tok in "${raw_cflags[@]}"; do
        case "$tok" in
            -std=*|-Werror) continue ;;
            *) obs_cflags+=("$tok") ;;
        esac
    done
    obs_cflags+=("-I${obs_include:-/usr/include}/obs")
    read -ra obs_libs <<<"$(pkg-config --libs libobs)"
elif [ -f /usr/include/obs/obs-module.h ]; then
    obs_cflags=(-I/usr/include/obs -DHAVE_OBSCONFIG_H)
    obs_libs=(-lobs)
else
    rm -f "$out/snailxr-source.so"
    echo "libobs headers not found (install obs-studio or its -devel package); skipping the plugin" >&2
    exit 0
fi
# libobs' headers include <simde/x86/sse2.h>; use the shim if simde is missing.
if ! echo '#include <simde/x86/sse2.h>' | "$cc" -E -x c - >/dev/null 2>&1; then
    obs_cflags+=("-I$here/compat")
fi
# The «VRChat camera (SnailXR)» source (crates/snail-spout-obs, Rust) is a
# static library linked into the same .so. SNAILXR_SPOUT=0, or no cargo,
# builds the VR view alone.
spout_args=()
if [ "${SNAILXR_SPOUT:-1}" != 0 ] && command -v cargo >/dev/null 2>&1; then
    root="$(cd "$here/../.." && pwd)"
    "$cc" -std=gnu11 -fsyntax-only "${obs_cflags[@]}" "$root/crates/snail-spout-obs/check/obs_abi_check.c"
    cargo build --release --locked --manifest-path "$root/Cargo.toml" -p snail-spout-obs
    target_dir="${CARGO_TARGET_DIR:-$root/target}"
    # --exclude-libs keeps the Rust symbols out of the plugin's exports.
    spout_args=(-DSNAILXR_SPOUT "$target_dir/release/libsnail_spout_obs.a"
        -Wl,--exclude-libs,ALL -Wl,--gc-sections -lgcc_s -lutil -lrt -lm -ldl)
else
    echo "building without the VRChat camera source (SNAILXR_SPOUT=0 or no cargo)" >&2
fi
"$cc" "${common[@]}" -fvisibility=hidden -shared "${obs_cflags[@]}" \
    "$here/src/snailxr_source.c" "$here/src/snailxr_mirror.c" \
    "${spout_args[@]}" "${obs_libs[@]}" -lpthread -o "$out/snailxr-source.so"
echo "built $out/snailxr-source.so"
