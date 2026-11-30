#!/usr/bin/env bash
# Installs the SnailXR desktop capture helper with cap_sys_admin (ADR-0010).
#
# Builds snail-capture as you, then (sudo, once) copies it root-owned to
# $PREFIX and grants it cap_sys_admin, which DRM_IOCTL_MODE_GETFB2 needs to
# hand out scanout buffers. snail-server itself never gets the capability.
# Undo with tools/uninstall_capture_helper.sh.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PREFIX="${SNAILXR_CAPTURE_PREFIX:-/usr/local/libexec/snailxr}"
BINARY="$PREFIX/snail-capture"

find_sbin_tool() {
    if command -v "$1" >/dev/null 2>&1; then
        command -v "$1"
    elif [ -x "/usr/sbin/$1" ]; then
        printf '/usr/sbin/%s\n' "$1"
    elif [ -x "/sbin/$1" ]; then
        printf '/sbin/%s\n' "$1"
    else
        return 1
    fi
}

for tool in cargo sudo install; do
    if ! command -v "$tool" >/dev/null; then
        echo "install_capture_helper: '$tool' not found" >&2
        exit 1
    fi
done
SETCAP_BIN=$(find_sbin_tool setcap) || {
    echo "install_capture_helper: 'setcap' not found (setcap/getcap come with libcap)" >&2
    exit 1
}
GETCAP_BIN=$(find_sbin_tool getcap) || {
    echo "install_capture_helper: 'getcap' not found (setcap/getcap come with libcap)" >&2
    exit 1
}

echo "Building snail-capture (release)…"
cargo build --release --manifest-path "$REPO_ROOT/Cargo.toml" -p snail-capture
BUILT="$REPO_ROOT/target/release/snail-capture"

echo "Installing $BINARY with cap_sys_admin (sudo)…"
sudo install -d -o root -g root -m 0755 "$PREFIX"
sudo install -o root -g root -m 0755 "$BUILT" "$BINARY"
sudo "$SETCAP_BIN" cap_sys_admin+ep "$BINARY"
"$GETCAP_BIN" "$BINARY"

echo
"$BINARY" probe | tail -n 1
echo
echo "Run it with: $BINARY serve"
