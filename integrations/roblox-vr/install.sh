#!/usr/bin/env bash
# Per-user installer for the SnailXR Roblox VR companion package.
# Installs into ${XDG_DATA_HOME:-$HOME/.local/share}/snailxr/roblox-vr (no root required).
set -euo pipefail

SRC="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
DEST="${SNAILXR_ROBLOX_VR_DIR:-$DATA_HOME/snailxr/roblox-vr}"

if [[ "${1:-}" == "--uninstall" ]]; then
    if [[ -d "$DEST" ]]; then
        rm -rf -- "$DEST"
        echo "Removed Roblox VR bridge from $DEST (private state kept in \${XDG_STATE_HOME:-\$HOME/.local/state}/snailxr/roblox-vr)"
    else
        echo "Roblox VR bridge is not installed at $DEST"
    fi
    exit 0
fi

for req in bin/mocktail bin/mocktail_updater bin/snailxr-roblox-canary bin/snailxr-roblox-import \
           config/roblox_compatibility.json launcher/launcher.py tools/roblox-vr.sh; do
    [[ -f "$SRC/$req" ]] || { echo "Missing $req in package directory $SRC" >&2; exit 1; }
done

mkdir -p -- "$(dirname -- "$DEST")"
TMP_DEST="${DEST}.tmp.$$"
rm -rf -- "$TMP_DEST"
mkdir -p -- "$TMP_DEST"
cp -a "$SRC/bin" "$SRC/config" "$SRC/launcher" "$SRC/tools" "$TMP_DEST/"
for optional in lib README.md THIRD_PARTY.md release-info; do
    if [[ -e "$SRC/$optional" ]]; then
        cp -a "$SRC/$optional" "$TMP_DEST/"
    fi
done
chmod 755 "$TMP_DEST/tools/roblox-vr.sh" "$TMP_DEST/launcher/launcher.py"

rm -rf -- "$DEST"
mv -- "$TMP_DEST" "$DEST"

echo "Installed SnailXR Roblox VR bridge into $DEST"
echo "Next steps:"
echo "  1. Check setup:  $DEST/tools/roblox-vr.sh doctor"
echo "  2. Import APKs:  $DEST/tools/roblox-vr.sh import-sober"
echo "  3. Launch in VR: $DEST/tools/roblox-vr.sh vr"
