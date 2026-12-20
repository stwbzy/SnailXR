#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TARGET_DIR="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
RUNTIME_DIR="${SNAILXR_OPENXR_DIR:-$REPO_ROOT/target/snailxr-openxr}"
PROFILE="release"
ACTIVE_RUNTIME_FILE="$HOME/.config/openxr/1/active_runtime.json"
ACTIVE_RUNTIME_BACKUP="$HOME/.config/openxr/1/active_runtime.json.snailxr-bak"

ACTION="build"
for arg in "$@"; do
    case "$arg" in
        --activate) ACTION="activate" ;;
        --restore) ACTION="restore" ;;
        --debug) PROFILE="debug" ;;
        --release) PROFILE="release" ;;
        --help|-h)
            cat <<'EOF'
Usage: tools/build_openxr_runtime.sh [--debug | --release] [--activate | --restore]
  (default)    Build release snail-openxr-provider and bundle target/snailxr-openxr/{libsnailxr_openxr.so,snailxr_openxr.json}
  --debug      Build debug profile instead of release
  --activate   Build + back up ~/.config/openxr/1/active_runtime.json and point OpenXR at SnailXR
  --restore    Restore previous ~/.config/openxr/1/active_runtime.json backup
EOF
            exit 0
            ;;
        *)
            echo "Unknown argument: $arg" >&2
            exit 2
            ;;
    esac
done

if [ "$ACTION" = "restore" ]; then
    if [ ! -e "$ACTIVE_RUNTIME_BACKUP" ] && [ ! -L "$ACTIVE_RUNTIME_BACKUP" ]; then
        echo "No backup found at $ACTIVE_RUNTIME_BACKUP" >&2
        exit 1
    fi
    rm -f "$ACTIVE_RUNTIME_FILE"
    mv "$ACTIVE_RUNTIME_BACKUP" "$ACTIVE_RUNTIME_FILE"
    echo "Restored OpenXR active runtime manifest from $ACTIVE_RUNTIME_BACKUP"
    exit 0
fi

cd "$REPO_ROOT"
if [ "$PROFILE" = "release" ]; then
    cargo build -p snail-openxr-provider --release
    SRC_SO="$TARGET_DIR/release/libsnail_openxr_provider.so"
else
    cargo build -p snail-openxr-provider
    SRC_SO="$TARGET_DIR/debug/libsnail_openxr_provider.so"
fi

if [ ! -f "$SRC_SO" ]; then
    echo "ERROR: Expected built shared library not found at $SRC_SO" >&2
    exit 1
fi

mkdir -p "$RUNTIME_DIR"
DEST_SO="$RUNTIME_DIR/libsnailxr_openxr.so"
MANIFEST="$RUNTIME_DIR/snailxr_openxr.json"

cp -f "$SRC_SO" "$DEST_SO"
chmod 755 "$DEST_SO"

EXPORTS="$(nm -D "$DEST_SO" | grep -E ' T xrNegotiateLoaderRuntimeInterface$' || true)"
if ! echo "$EXPORTS" | grep -q 'xrNegotiateLoaderRuntimeInterface'; then
    echo "ERROR: $DEST_SO missing required OpenXR loader entry point xrNegotiateLoaderRuntimeInterface!" >&2
    exit 1
fi

cat > "$MANIFEST" <<EOF
{
  "file_format_version": "1.0.0",
  "runtime": {
    "name": "SnailXR OpenXR Runtime",
    "library_path": "$DEST_SO",
    "functions": {
      "xrNegotiateLoaderRuntimeInterface": "xrNegotiateLoaderRuntimeInterface"
    }
  }
}
EOF

echo "Built SnailXR OpenXR runtime bundle:"
echo "  Library:  $DEST_SO"
echo "  Manifest: $MANIFEST"
echo "  Verified: $EXPORTS"

if [ "$ACTION" = "activate" ]; then
    mkdir -p "$(dirname "$ACTIVE_RUNTIME_FILE")"
    if { [ -f "$ACTIVE_RUNTIME_FILE" ] || [ -L "$ACTIVE_RUNTIME_FILE" ]; } && [ ! -e "$ACTIVE_RUNTIME_BACKUP" ] && [ ! -L "$ACTIVE_RUNTIME_BACKUP" ]; then
        if ! grep -q "$DEST_SO" "$ACTIVE_RUNTIME_FILE" 2>/dev/null; then
            cp -a "$ACTIVE_RUNTIME_FILE" "$ACTIVE_RUNTIME_BACKUP"
            echo "Backed up previous OpenXR active runtime to $ACTIVE_RUNTIME_BACKUP"
        fi
    fi
    cp -f "$MANIFEST" "$ACTIVE_RUNTIME_FILE"
    echo "Activated SnailXR OpenXR runtime in $ACTIVE_RUNTIME_FILE"
else
    echo ""
    echo "Run a single game with SnailXR OpenXR:"
    echo "  XR_RUNTIME_JSON=\"$MANIFEST\" <your-openxr-game>"
    echo ""
    echo "To activate globally (~/.config/openxr/1/active_runtime.json): $0 --activate"
    echo "To restore previous runtime later:                             $0 --restore"
fi
