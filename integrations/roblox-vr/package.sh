#!/usr/bin/env bash
# Package a completed integrations/roblox-vr build into the companion tarball:
#   snailxr-roblox-vr-<VERSION>-linux-x86_64.tar.gz (+ .sha256)
set -euo pipefail

HERE="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
VERSION=""
BUILD_DIR="$HERE/build-roblox-launcher"
SOURCE_DIR="$HERE/mocktail-vr"
DEPS_DIR="$HERE/build-roblox-launcher-deps/root/usr"
OUT_DIR="$HERE/dist"
MOCKTAIL_COMMIT="eaebb866bc04e79562a1e5416dd6aaa7568f36cb"

while [[ $# -gt 0 ]]; do
    case "$1" in
        --version) VERSION="${2:?}"; shift 2 ;;
        --build-dir) BUILD_DIR="${2:?}"; shift 2 ;;
        --source-dir) SOURCE_DIR="${2:?}"; shift 2 ;;
        --deps-dir) DEPS_DIR="${2:?}"; shift 2 ;;
        --out) OUT_DIR="${2:?}"; shift 2 ;;
        *) echo "Unknown argument: $1" >&2; exit 2 ;;
    esac
done

[[ -n "$VERSION" ]] || { echo "Usage: $0 --version <VERSION> [--build-dir DIR] [--out DIR]" >&2; exit 2; }
[[ -d "$BUILD_DIR" ]] || { echo "Build directory not found: $BUILD_DIR (run launcher/build.sh first)" >&2; exit 1; }
[[ -d "$SOURCE_DIR/config" ]] || { echo "Mocktail config directory not found: $SOURCE_DIR/config" >&2; exit 1; }

STAGE_ROOT="$(mktemp -d)"
trap 'rm -rf -- "$STAGE_ROOT"' EXIT
PKG_NAME="snailxr-roblox-vr-${VERSION}"
STAGE="$STAGE_ROOT/$PKG_NAME"
mkdir -p "$STAGE/bin" "$STAGE/config" "$STAGE/launcher" "$STAGE/tools"

REQUIRED_BINS=(
    mocktail
    mocktail_updater
    mocktail-vr-probe
    snailxr-roblox-canary
    snailxr-roblox-import
)
OPTIONAL_BINS=(
    mocktail_cookie_helper
    mocktail_failure_dialog
    mocktail_webview_helper
)
REQUIRED_SHIMS=(
    libandroid.so
    libc.so
    libdl.so
    libEGL.so
    libGLESv2.so
    liblog.so
    libm.so
    libmediandk.so
    libmocktail_audio_sdl.so
    libOpenMAXAL.so
    libOpenSLES.so
    libvulkan.so
    libz.so
)

for bin in "${REQUIRED_BINS[@]}"; do
    [[ -f "$BUILD_DIR/$bin" ]] || { echo "Missing required binary: $BUILD_DIR/$bin" >&2; exit 1; }
    install -m 755 "$BUILD_DIR/$bin" "$STAGE/bin/$bin"
done
for bin in "${OPTIONAL_BINS[@]}"; do
    if [[ -f "$BUILD_DIR/$bin" ]]; then
        install -m 755 "$BUILD_DIR/$bin" "$STAGE/bin/$bin"
    fi
done
for so in "${REQUIRED_SHIMS[@]}"; do
    [[ -f "$BUILD_DIR/$so" ]] || { echo "Missing required guest runtime shim: $BUILD_DIR/$so" >&2; exit 1; }
    install -m 755 "$BUILD_DIR/$so" "$STAGE/bin/$so"
done

# Bundle non-core runtime libraries (SDL3, SDL3_ttf, yaml, utf8proc, elf,
# minizip, capstone, plutovg/plutosvg) so the companion tarball runs without
# requiring distro-specific dev/runtime packages. Core OS, GPU, audio, and
# TLS libraries stay on the host.
BUNDLE_LIB_PATTERNS=(
    'libSDL3.so*'
    'libSDL3_ttf.so*'
    'libutf8proc.so*'
    'libyaml-0.so*'
    'libelf.so*'
    'libminizip.so*'
    'libcapstone.so*'
    'libplutovg.so*'
    'libplutosvg.so*'
)

matches_bundle_lib() {
    local name="$1"
    local pat
    for pat in "${BUNDLE_LIB_PATTERNS[@]}"; do
        # shellcheck disable=SC2053
        if [[ "$name" == $pat ]]; then
            return 0
        fi
    done
    return 1
}

bundle_resolved_libs() {
    local target="$1"
    local line soname resolved real_lib
    while IFS= read -r line; do
        [[ "$line" == *"=>"* ]] || continue
        soname="$(awk '{print $1}' <<<"$line")"
        resolved="$(awk '{print $3}' <<<"$line")"
        [[ -n "$resolved" && -f "$resolved" ]] || continue
        if matches_bundle_lib "$soname"; then
            mkdir -p "$STAGE/lib"
            if [[ ! -e "$STAGE/lib/$soname" ]]; then
                real_lib="$(readlink -f -- "$resolved")"
                install -m 755 "$real_lib" "$STAGE/lib/$soname"
            fi
        fi
    done < <(ldd "$target" 2>/dev/null || true)
}

for bin in "$STAGE/bin/"*; do
    if [[ -f "$bin" ]] && file -b "$bin" 2>/dev/null | grep -q 'ELF'; then
        bundle_resolved_libs "$bin"
    fi
done
# Second pass for transitive bundled deps (e.g. libSDL3_ttf -> libplutosvg -> libplutovg).
if [[ -d "$STAGE/lib" ]]; then
    for pass in 1 2; do
        for lib in "$STAGE/lib/"*.so*; do
            [[ -f "$lib" ]] && bundle_resolved_libs "$lib"
        done
    done
fi

# Strip absolute build-tree RPATHs and replace with relocatable $ORIGIN paths.
if command -v patchelf >/dev/null 2>&1; then
    for bin in "$STAGE/bin/"*; do
        if [[ -f "$bin" && -x "$bin" ]] && file -b "$bin" 2>/dev/null | grep -q 'ELF'; then
            patchelf --set-rpath '$ORIGIN:$ORIGIN/../lib' "$bin" 2>/dev/null || true
        fi
    done
    if [[ -d "$STAGE/lib" ]]; then
        for lib in "$STAGE/lib/"*.so*; do
            if [[ -f "$lib" ]] && file -b "$lib" 2>/dev/null | grep -q 'ELF'; then
                patchelf --set-rpath '$ORIGIN' "$lib" 2>/dev/null || true
            fi
        done
    fi
fi

for cfg in roblox_compatibility.json roblox_signing_certificates.json roblox_host_abi_reference.json roblox_download_sources.json; do
    [[ -f "$SOURCE_DIR/config/$cfg" ]] || { echo "Missing config: $SOURCE_DIR/config/$cfg" >&2; exit 1; }
    install -m 644 "$SOURCE_DIR/config/$cfg" "$STAGE/config/$cfg"
done

install -m 755 "$HERE/launcher/launcher.py" "$STAGE/launcher/launcher.py"
install -m 644 "$HERE/launcher/vr_status.py" "$STAGE/launcher/vr_status.py"
install -m 755 "$HERE/tools/roblox-vr.sh" "$STAGE/tools/roblox-vr.sh"
install -m 755 "$HERE/install.sh" "$STAGE/install.sh"
install -m 644 "$HERE/README.md" "$STAGE/README.md"
install -m 644 "$HERE/THIRD_PARTY.md" "$STAGE/THIRD_PARTY.md"
if [[ -f "$SOURCE_DIR/LICENSE" ]]; then
    install -m 644 "$SOURCE_DIR/LICENSE" "$STAGE/LICENSE-MOCKTAIL"
fi

if git -C "$SOURCE_DIR" rev-parse HEAD >/dev/null 2>&1; then
    MOCKTAIL_COMMIT="$(git -C "$SOURCE_DIR" rev-parse HEAD)"
fi
cat > "$STAGE/release-info" <<EOF
version=$VERSION
arch=x86_64
mocktail_commit=$MOCKTAIL_COMMIT
EOF

mkdir -p "$OUT_DIR"
TARBALL="$OUT_DIR/snailxr-roblox-vr-${VERSION}-linux-x86_64.tar.gz"
tar --sort=name --owner=0 --group=0 --numeric-owner \
    -C "$STAGE_ROOT" -czf "$TARBALL" "$PKG_NAME"
(
    cd "$OUT_DIR"
    sha256sum "$(basename -- "$TARBALL")" > "$(basename -- "$TARBALL").sha256"
)

echo "Packaged: $TARBALL"
ls -lh "$TARBALL" "$TARBALL.sha256"
