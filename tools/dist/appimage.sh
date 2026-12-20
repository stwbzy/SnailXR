#!/usr/bin/env bash
# Wraps the Linux release tarball of SnailXR (see package.sh) in an AppImage that
# opens SnailXR Server. Output: <out>/SnailXR_Server-<version>-x86_64.AppImage
# and .sha256
#
# An AppImage is the AppImage runtime (a static program that mounts what follows)
# and a squashfs image, so nothing else is needed to make one. The app does not
# run the server from the mount: it installs the tarball's content for the user
# with its own install.sh.
set -euo pipefail
umask 022
export LC_ALL=C

# https://github.com/AppImage/type2-runtime/releases
RUNTIME_TAG=20251108
RUNTIME_SHA256=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d
APP_ID=io.github.stwbzy.snailxr.server

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

usage() {
    cat <<'EOF'
Usage: tools/dist/appimage.sh --tarball <file> --out <dir> [--runtime <file>]
       tools/dist/appimage.sh --tarball <file> --stage-only <dir>

  --tarball <file>     snailxr-<version>-linux-x86_64.tar.gz made by package.sh
  --out <dir>          where the AppImage and its .sha256 are written
  --runtime <file>     the AppImage runtime, instead of downloading it. Its
                       checksum must be the one this script expects.
  --stage-only <dir>   stage the AppDir layout into <dir> without downloading
                       the runtime or running mksquashfs (CI/testing)

Needs mksquashfs (squashfs-tools) with zstd, and curl without --runtime.
EOF
}

die() {
    echo "appimage.sh: $*" >&2
    exit 1
}

TARBALL=""
OUT_DIR=""
RUNTIME=""
STAGE_ONLY=""
while [ "$#" -gt 0 ]; do
    case "$1" in
        --tarball | --out | --runtime | --stage-only)
            [ -n "${2:-}" ] || die "$1 needs a value"
            case "$1" in
                --tarball) TARBALL=$2 ;;
                --out) OUT_DIR=$2 ;;
                --runtime) RUNTIME=$2 ;;
                --stage-only) STAGE_ONLY=$2 ;;
            esac
            shift 2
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
[ -n "$TARBALL" ] || {
    usage >&2
    exit 2
}
if [ -n "$STAGE_ONLY" ] && [ -n "$OUT_DIR" ]; then
    die "--stage-only and --out cannot be combined"
fi
if [ -z "$STAGE_ONLY" ] && [ -z "$OUT_DIR" ]; then
    usage >&2
    exit 2
fi
[ -f "$TARBALL" ] || die "$TARBALL not found"
if [ -z "$STAGE_ONLY" ]; then
    command -v mksquashfs >/dev/null || die "'mksquashfs' not found (squashfs-tools)"
fi

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

if [ -z "$STAGE_ONLY" ]; then
    if [ -z "$RUNTIME" ]; then
        RUNTIME=$WORK/runtime
        curl -sSfL --retry 3 -o "$RUNTIME" \
            "https://github.com/AppImage/type2-runtime/releases/download/$RUNTIME_TAG/runtime-x86_64"
    fi
    echo "$RUNTIME_SHA256  $RUNTIME" | sha256sum -c --status - || die "the AppImage runtime is not the expected one"
fi

APPDIR=$WORK/AppDir
PAYLOAD=$APPDIR/usr/share/snailxr
mkdir -p "$PAYLOAD"
tar -xzf "$TARBALL" -C "$PAYLOAD" --strip-components=1 --no-same-owner
for file in VERSION release-info install.sh bin/snailxr-hub bin/snail-server; do
    [ -f "$PAYLOAD/$file" ] || die "$TARBALL has no $file"
done
VERSION=$(head -n 1 "$PAYLOAD/VERSION")
case "$VERSION" in
    "" | .* | */* | *[[:space:]]*) die "invalid VERSION file: '$VERSION'" ;;
esac

# Licence of a library inside the runtime; the others are in THIRD_PARTY_NOTICES.md.
install -D -m 0644 "$SCRIPT_DIR/LGPL-2.1.txt" "$APPDIR/usr/share/licenses/snailxr/LGPL-2.1.txt"

ln -s usr/share/snailxr/bin/snailxr-hub "$APPDIR/AppRun"
{
    cat "$PAYLOAD/snailxr-server.desktop"
    printf 'X-AppImage-Version=%s\n' "$VERSION"
} >"$APPDIR/$APP_ID.desktop"
ln -s usr/share/snailxr/snailxr-server.png "$APPDIR/$APP_ID.png"
ln -s "$APP_ID.png" "$APPDIR/.DirIcon"

# The same date as the tarball's files: the same tarball gives the same AppImage.
EPOCH=$(stat -c %Y "$PAYLOAD/VERSION")
find "$APPDIR" -exec touch -h -d "@$EPOCH" {} +

if [ -n "$STAGE_ONLY" ]; then
    mkdir -p "$STAGE_ONLY"
    cp -a "$APPDIR/." "$STAGE_ONLY/"
    echo "appimage.sh: staged AppDir in $STAGE_ONLY"
    exit 0
fi

env -u SOURCE_DATE_EPOCH mksquashfs "$APPDIR" "$WORK/image" -root-owned -noappend -no-progress -quiet \
    -no-xattrs -comp zstd -Xcompression-level 19 -b 256K -mkfs-time "$EPOCH" >/dev/null

NAME=SnailXR_Server-$VERSION-x86_64.AppImage
mkdir -p "$OUT_DIR"
rm -f "$OUT_DIR/$NAME" # it may be running
cat "$RUNTIME" "$WORK/image" >"$OUT_DIR/$NAME"
chmod 0755 "$OUT_DIR/$NAME"
(cd "$OUT_DIR" && sha256sum "$NAME" >"$NAME.sha256")
echo "appimage.sh: wrote $OUT_DIR/$NAME ($(du -h "$OUT_DIR/$NAME" | cut -f1))"
