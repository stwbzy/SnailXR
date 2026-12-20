#!/usr/bin/env bash
# Installs the SnailXR desktop capture helper with cap_sys_admin (ADR-0010).
#
# Builds snail-capture as you, then (sudo, once) copies it root-owned to
# $PREFIX and grants it cap_sys_admin, which DRM_IOCTL_MODE_GETFB2 needs to
# hand out scanout buffers. snail-server itself never gets the capability.
#
# Optional dedicated-group hardening:
#   tools/install_capture_helper.sh --group snailxr
#   SNAILXR_CAPTURE_GROUP=snailxr tools/install_capture_helper.sh
# Installs the binary 0750 root:<group> so only root and members of <group>
# may execute it. Undo with tools/uninstall_capture_helper.sh.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PREFIX="${SNAILXR_CAPTURE_PREFIX:-/usr/local/libexec/snailxr}"
GROUP="${SNAILXR_CAPTURE_GROUP:-}"
DRY_RUN=0

usage() {
    cat <<'EOF'
Usage: tools/install_capture_helper.sh [OPTIONS]

Builds and installs snail-capture with cap_sys_admin+ep for zero-overhead
DRM/KMS desktop capture. Without it, snail-server automatically falls back
to xdg-desktop-portal + PipeWire (no root required).

Options:
  --group <name>   Restrict execution to root and <name> (0750 root:<name>),
                   creating the system group if needed (e.g. --group snailxr).
                   Also configurable via SNAILXR_CAPTURE_GROUP.
  --prefix <dir>   Install directory (default: /usr/local/libexec/snailxr or
                   SNAILXR_CAPTURE_PREFIX).
  --dry-run        Print the planned installation commands without running them.
  -h, --help       Show this help text.
EOF
}

while [ $# -gt 0 ]; do
    case "$1" in
        --group)
            if [ $# -lt 2 ]; then
                echo "install_capture_helper: --group requires a group name" >&2
                exit 2
            fi
            GROUP="$2"
            shift 2
            ;;
        --group=*)
            GROUP="${1#--group=}"
            shift
            ;;
        --prefix)
            if [ $# -lt 2 ]; then
                echo "install_capture_helper: --prefix requires a directory" >&2
                exit 2
            fi
            PREFIX="$2"
            shift 2
            ;;
        --prefix=*)
            PREFIX="${1#--prefix=}"
            shift
            ;;
        --dry-run)
            DRY_RUN=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "install_capture_helper: unknown option '$1' (try --help)" >&2
            exit 2
            ;;
    esac
done

if [ -n "$GROUP" ]; then
    if ! [[ "$GROUP" =~ ^[a-z_][a-z0-9_-]*$ ]] || [ "${#GROUP}" -gt 32 ]; then
        echo "install_capture_helper: invalid group name '$GROUP'" >&2
        exit 2
    fi
fi

BINARY="$PREFIX/snail-capture"
INSTALL_GROUP="${GROUP:-root}"
INSTALL_MODE="0755"
if [ -n "$GROUP" ]; then
    INSTALL_MODE="0750"
fi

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

BUILT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}/release/snail-capture"

if [ "$DRY_RUN" -eq 1 ]; then
    SETCAP_BIN=$(find_sbin_tool setcap 2>/dev/null || printf 'setcap')
    GETCAP_BIN=$(find_sbin_tool getcap 2>/dev/null || printf 'getcap')
    GROUPADD_BIN=$(find_sbin_tool groupadd 2>/dev/null || printf 'groupadd')
    echo "[dry-run] cargo build --release --manifest-path $REPO_ROOT/Cargo.toml -p snail-capture"
    if [ -n "$GROUP" ]; then
        echo "[dry-run] getent group $GROUP >/dev/null || sudo $GROUPADD_BIN --system $GROUP"
    fi
    echo "[dry-run] sudo install -d -o root -g root -m 0755 $PREFIX"
    echo "[dry-run] sudo install -o root -g $INSTALL_GROUP -m $INSTALL_MODE $BUILT $BINARY"
    echo "[dry-run] sudo $SETCAP_BIN cap_sys_admin+ep $BINARY"
    echo "[dry-run] $GETCAP_BIN $BINARY"
    if [ -n "$GROUP" ]; then
        echo "[dry-run] Add your user to '$GROUP': sudo usermod -aG $GROUP ${USER:-<user>}"
    fi
    exit 0
fi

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

if [ -n "$GROUP" ] && ! getent group "$GROUP" >/dev/null 2>&1; then
    GROUPADD_BIN=$(find_sbin_tool groupadd) || {
        echo "install_capture_helper: 'groupadd' not found to create group '$GROUP'" >&2
        exit 1
    }
    echo "Creating system group '$GROUP' (sudo)…"
    sudo "$GROUPADD_BIN" --system "$GROUP"
fi

echo "Installing $BINARY ($INSTALL_MODE root:$INSTALL_GROUP) with cap_sys_admin (sudo)…"
sudo install -d -o root -g root -m 0755 "$PREFIX"
sudo install -o root -g "$INSTALL_GROUP" -m "$INSTALL_MODE" "$BUILT" "$BINARY"
sudo "$SETCAP_BIN" cap_sys_admin+ep "$BINARY"
"$GETCAP_BIN" "$BINARY"

echo
if [ -x "$BINARY" ]; then
    "$BINARY" probe | tail -n 1
else
    echo "Installed in group-hardened mode ($INSTALL_MODE root:$GROUP)."
    echo "Your current shell cannot execute $BINARY yet."
    echo "Add your user to '$GROUP' and log out/in (or run 'newgrp $GROUP'):"
    echo "  sudo usermod -aG $GROUP ${USER:-<user>}"
fi
echo
if [ -n "$GROUP" ]; then
    if ! id -nG "${USER:-}" 2>/dev/null | tr ' ' '\n' | grep -Fxq "$GROUP"; then
        echo "Grant access to your user with:"
        echo "  sudo usermod -aG $GROUP ${USER:-<user>}"
        echo "Then log out and back in before starting snail-capture."
    fi
else
    echo "Tip: to restrict execution to a dedicated group (0750 root:snailxr), run:"
    echo "  tools/install_capture_helper.sh --group snailxr"
fi
echo "Run it with: $BINARY serve"
