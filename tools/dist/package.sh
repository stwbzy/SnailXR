#!/usr/bin/env bash
# Builds the Linux release tarball of SnailXR from already built release
# binaries (it compiles nothing). Output:
#   <out>/snailxr-<version>-linux-x86_64.tar.gz and .sha256
set -euo pipefail
umask 022
export LC_ALL=C

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)

usage() {
    cat <<'EOF'
Usage: tools/dist/package.sh --version <v> --bin-dir <dir> --out <dir> [options]

  --version <v>             release version without "v", e.g. 0.1.0-alpha.1
  --bin-dir <dir>           release builds of snail-server, snail-capture,
                            snailxr-hub and libsnail_vrclient.so, plus
                            libsnail_openxr_provider.so, snailxr-source.so,
                            snail-spout-bridge and snail-spout-helper.exe
                            (optional: the release workflow checks that they
                            are there)
  --out <dir>               where the tarball and its .sha256 are written
  --allow-missing-notices   do not fail without THIRD_PARTY_NOTICES.md (testing)
  --allow-missing-vaapi     do not fail if snail-server was built without VA-API
                            (testing)

Timestamps come from SOURCE_DATE_EPOCH, else from the last git commit.
Build the binaries on the oldest distribution you want to support: the build
machine's glibc sets the minimum of the release.
EOF
}

die() {
    echo "package.sh: $*" >&2
    exit 1
}
warn() { echo "package.sh: warning: $*" >&2; }

VERSION=""
BIN_DIR=""
OUT_DIR=""
ALLOW_NOTICES=0
ALLOW_VAAPI=0
while [ "$#" -gt 0 ]; do
    case "$1" in
        --version)
            VERSION=${2:-}
            shift 2 || die "--version needs a value"
            ;;
        --bin-dir)
            BIN_DIR=${2:-}
            shift 2 || die "--bin-dir needs a value"
            ;;
        --out)
            OUT_DIR=${2:-}
            shift 2 || die "--out needs a value"
            ;;
        --allow-missing-notices)
            ALLOW_NOTICES=1
            shift
            ;;
        --allow-missing-vaapi)
            ALLOW_VAAPI=1
            shift
            ;;
        --help | -h)
            usage
            exit 0
            ;;
        *)
            usage >&2
            exit 2
            ;;
    esac
done
[ -n "$VERSION" ] && [ -n "$BIN_DIR" ] && [ -n "$OUT_DIR" ] || {
    usage >&2
    exit 2
}
[[ $VERSION =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z]+(\.[0-9A-Za-z]+)*)?$ ]] ||
    die "invalid version '$VERSION' (expected e.g. 0.1.0-alpha.1)"

for tool in tar gzip sha256sum readelf nm install; do
    command -v "$tool" >/dev/null || die "'$tool' not found (readelf and nm come with binutils)"
done
for file in snail-server snail-capture snail-standable-host snailxr-hub libsnail_vrclient.so; do
    [ -f "$BIN_DIR/$file" ] || die "$BIN_DIR/$file not found"
    ELF_HEADER=$(readelf -h "$BIN_DIR/$file" 2>/dev/null || true)
    grep -q 'X86-64' <<<"$ELF_HEADER" || die "$BIN_DIR/$file is not an x86_64 ELF file"
done

EXPORTS=$(nm -D --defined-only "$BIN_DIR/libsnail_vrclient.so")
for symbol in VRClientCoreFactory HmdSystemFactory; do
    grep -Eq " $symbol\$" <<<"$EXPORTS" || die "libsnail_vrclient.so does not export $symbol"
done

# Highest versioned glibc symbol a file asks for.
max_glibc() {
    readelf -V "$1" | grep -o 'GLIBC_[0-9][0-9.]*' | sed 's/^GLIBC_//' | sort -Vu | tail -n 1
}
needed() {
    readelf -d "$1" | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p'
}

SERVER_NEEDED=$(needed "$BIN_DIR/snail-server")
if ! grep -qx 'libva.so.2' <<<"$SERVER_NEEDED"; then
    if [ "$ALLOW_VAAPI" -eq 1 ]; then
        warn "snail-server has no VA-API support"
    else
        die "snail-server was built without VA-API (libva headers missing on the build machine)"
    fi
fi
if grep -aq 'libnvidia-encode\.so' "$BIN_DIR/snail-server"; then
    NVENC=yes
else
    NVENC=no
    warn "snail-server has no NVENC support (ffnvcodec headers missing on the build machine)"
fi
# Paths of the building user end up in panic messages unless remapped.
case "${HOME:-}" in
    /home/?*)
        HOME_CHECK_FILES=(
            "$BIN_DIR/snail-server"
            "$BIN_DIR/snail-capture"
            "$BIN_DIR/snail-standable-host"
            "$BIN_DIR/snailxr-hub"
            "$BIN_DIR/libsnail_vrclient.so"
        )
        [ -f "$BIN_DIR/libsnail_openxr_provider.so" ] &&
            HOME_CHECK_FILES+=("$BIN_DIR/libsnail_openxr_provider.so")
        if [ "$HOME" != /home/runner ] &&
            grep -aqF "$HOME/" "${HOME_CHECK_FILES[@]}"; then
            warn "the binaries embed paths under your home directory; publish CI builds, or build with RUSTFLAGS=--remap-path-prefix=\$HOME=/build"
        fi
        ;;
esac

NOTICES=$REPO_ROOT/THIRD_PARTY_NOTICES.md
if [ ! -f "$NOTICES" ]; then
    [ "$ALLOW_NOTICES" -eq 1 ] || die "THIRD_PARTY_NOTICES.md is missing in the repository root"
    warn "packaging WITHOUT THIRD_PARTY_NOTICES.md: do not publish this tarball"
fi

if [ -z "${SOURCE_DATE_EPOCH:-}" ]; then
    SOURCE_DATE_EPOCH=$(git -C "$REPO_ROOT" log -1 --format=%ct 2>/dev/null || echo 0)
fi

STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE"' EXIT
NAME=snailxr-$VERSION
ROOT=$STAGE/$NAME

put() { install -D -m "$1" "$2" "$ROOT/$3"; }
put 0755 "$BIN_DIR/snail-server" bin/snail-server
put 0755 "$BIN_DIR/snail-capture" bin/snail-capture
put 0755 "$BIN_DIR/snail-standable-host" bin/snail-standable-host
put 0755 "$BIN_DIR/snailxr-hub" bin/snailxr-hub
put 0755 "$BIN_DIR/libsnail_vrclient.so" openvr/bin/linux64/vrclient.so
put 0755 "$SCRIPT_DIR/vrpathreg.sh" openvr/bin/vrpathreg.sh
# Native OpenXR runtime: install.sh generates openxr/snailxr_openxr.json with
# the per-user absolute library_path.
if [ -f "$BIN_DIR/libsnail_openxr_provider.so" ]; then
    readelf -h "$BIN_DIR/libsnail_openxr_provider.so" 2>/dev/null | grep -q 'X86-64' ||
        die "$BIN_DIR/libsnail_openxr_provider.so is not an x86_64 ELF file"
    OPENXR_EXPORTS=$(nm -D --defined-only "$BIN_DIR/libsnail_openxr_provider.so")
    grep -Eq ' xrNegotiateLoaderRuntimeInterface$' <<<"$OPENXR_EXPORTS" ||
        die "libsnail_openxr_provider.so does not export xrNegotiateLoaderRuntimeInterface"
    put 0755 "$BIN_DIR/libsnail_openxr_provider.so" openxr/libsnailxr_openxr.so
    OPENXR=yes
else
    OPENXR=no
    warn "no libsnail_openxr_provider.so in $BIN_DIR: the release will not carry the OpenXR runtime"
fi
# SnailXR Server copies it into OBS with one button (crates/snail-hub-core/src/obs_plugin.rs).
if [ -f "$BIN_DIR/snailxr-source.so" ]; then
    readelf -h "$BIN_DIR/snailxr-source.so" 2>/dev/null | grep -q 'X86-64' ||
        die "$BIN_DIR/snailxr-source.so is not an x86_64 ELF file"
    put 0755 "$BIN_DIR/snailxr-source.so" obs/snailxr-source.so
    OBS_PLUGIN=yes
else
    OBS_PLUGIN=no
    warn "no snailxr-source.so in $BIN_DIR: the release will not carry the OBS plugin"
fi
# «VRChat camera (SnailXR)»: the bridge (Linux) and the helper it runs next to the
# game (Windows, under the game's Proton). The OBS button writes units that run
# bin/snail-spout-bridge, which finds the helper beside it.
if [ -f "$BIN_DIR/snail-spout-bridge" ] && [ -f "$BIN_DIR/snail-spout-helper.exe" ]; then
    readelf -h "$BIN_DIR/snail-spout-bridge" 2>/dev/null | grep -q 'X86-64' ||
        die "$BIN_DIR/snail-spout-bridge is not an x86_64 ELF file"
    head -c 2 "$BIN_DIR/snail-spout-helper.exe" | grep -q '^MZ' ||
        die "$BIN_DIR/snail-spout-helper.exe is not a Windows program"
    put 0755 "$BIN_DIR/snail-spout-bridge" bin/snail-spout-bridge
    put 0644 "$BIN_DIR/snail-spout-helper.exe" bin/snail-spout-helper.exe
    SPOUT_CAMERA=yes
else
    SPOUT_CAMERA=no
    warn "no snail-spout-bridge or snail-spout-helper.exe in $BIN_DIR: the release will not carry the VRChat camera bridge"
fi
: >"$ROOT/openvr/bin/version.txt"
put 0755 "$SCRIPT_DIR/install.sh" install.sh
put 0755 "$SCRIPT_DIR/uninstall.sh" uninstall.sh
put 0755 "$SCRIPT_DIR/snailxr-doctor" snailxr-doctor
put 0755 "$SCRIPT_DIR/snailxr-zink" snailxr-zink
put 0644 "$SCRIPT_DIR/lib/common.sh" lib/common.sh
put 0644 "$SCRIPT_DIR/snailxr.service" snailxr.service
put 0644 "$SCRIPT_DIR/snailxr-capture.service" snailxr-capture.service
put 0644 "$SCRIPT_DIR/snailxr-server.desktop" snailxr-server.desktop
put 0644 "$SCRIPT_DIR/snailxr-server.svg" snailxr-server.svg
put 0644 "$SCRIPT_DIR/snailxr-server.png" snailxr-server.png
put 0644 "$SCRIPT_DIR/INSTALL.md" INSTALL.md
put 0644 "$SCRIPT_DIR/INSTALL.es.md" INSTALL.es.md
put 0644 "$REPO_ROOT/LICENSE-MIT" LICENSE-MIT
put 0644 "$REPO_ROOT/LICENSE-APACHE" LICENSE-APACHE
if [ -f "$NOTICES" ]; then
    put 0644 "$NOTICES" THIRD_PARTY_NOTICES.md
fi
printf '%s\n' "$VERSION" >"$ROOT/VERSION"
# Tells two builds of the same version apart: the app compares it to know if it is installed.
PAYLOAD=$(cd "$ROOT" && find . -type f -print0 | sort -z | xargs -0 sha256sum | sha256sum | cut -d' ' -f1)
{
    printf 'version=%s\n' "$VERSION"
    printf 'payload=%s\n' "$PAYLOAD"
    printf 'glibc_server=%s\n' "$(max_glibc "$BIN_DIR/snail-server")"
    printf 'glibc_capture=%s\n' "$(max_glibc "$BIN_DIR/snail-capture")"
    printf 'glibc_standable_host=%s\n' "$(max_glibc "$BIN_DIR/snail-standable-host")"
    printf 'glibc_hub=%s\n' "$(max_glibc "$BIN_DIR/snailxr-hub")"
    printf 'glibc_vrclient=%s\n' "$(max_glibc "$BIN_DIR/libsnail_vrclient.so")"
    if [ "$OPENXR" = yes ]; then
        printf 'glibc_openxr=%s\n' "$(max_glibc "$BIN_DIR/libsnail_openxr_provider.so")"
    fi
    if [ "$OBS_PLUGIN" = yes ]; then
        printf 'glibc_obs_plugin=%s\n' "$(max_glibc "$BIN_DIR/snailxr-source.so")"
    fi
    if [ "$SPOUT_CAMERA" = yes ]; then
        printf 'glibc_spout_bridge=%s\n' "$(max_glibc "$BIN_DIR/snail-spout-bridge")"
    fi
    printf 'nvenc=%s\n' "$NVENC"
    printf 'openxr=%s\n' "$OPENXR"
    printf 'obs_plugin=%s\n' "$OBS_PLUGIN"
    printf 'spout_camera=%s\n' "$SPOUT_CAMERA"
} >"$ROOT/release-info"
find "$STAGE" -type d -exec chmod 0755 {} +
chmod 0644 "$ROOT/VERSION" "$ROOT/release-info" "$ROOT/openvr/bin/version.txt"

mkdir -p "$OUT_DIR"
TARBALL=$NAME-linux-x86_64.tar.gz
tar --sort=name --format=gnu --owner=0 --group=0 --numeric-owner \
    --mtime="@$SOURCE_DATE_EPOCH" -C "$STAGE" -cf - "$NAME" |
    gzip -n -9 >"$OUT_DIR/$TARBALL"
(cd "$OUT_DIR" && sha256sum "$TARBALL" >"$TARBALL.sha256")

sed 's/^/package.sh: /' "$ROOT/release-info"
echo "package.sh: wrote $OUT_DIR/$TARBALL"
cat "$OUT_DIR/$TARBALL.sha256"
