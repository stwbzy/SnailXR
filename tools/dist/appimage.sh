#!/usr/bin/env bash
# Wraps the Linux release tarball of SnailXR (see package.sh) in an AppImage that
# opens SnailXR Server. Output: <out>/SnailXR_Server-<version>-x86_64.AppImage,
# .sha256, and (when update info is enabled and zsyncmake/appimagetool is
# available) .zsync and .zsync.sha256 for AppImageUpdate differential updates.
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
DEFAULT_UPDATE_INFO='gh-releases-zsync|stwbzy|SnailXR|latest|SnailXR_Server-*-x86_64.AppImage.zsync'

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
METAINFO_SRC="$SCRIPT_DIR/io.github.stwbzy.SnailXR.metainfo.xml"

usage() {
    cat <<'EOF'
Usage: tools/dist/appimage.sh --tarball <file> --out <dir> [options]
       tools/dist/appimage.sh --tarball <file> --stage-only <dir> [options]
       tools/dist/appimage.sh --print-update-info [--update-info <str>]
       tools/dist/appimage.sh --embed-update-info <in-elf> <out-elf> [--update-info <str>]

  --tarball <file>       snailxr-<version>-linux-x86_64.tar.gz made by package.sh
  --out <dir>            where the AppImage, .sha256, and .zsync are written
  --runtime <file>       the AppImage runtime, instead of downloading it. Its
                         checksum must be the one this script expects.
  --stage-only <dir>     stage the AppDir layout into <dir> without downloading
                         the runtime or running mksquashfs (CI/testing)
  --update-info <str>    AppImageUpdate transport string embedded in .upd_info
                         (default: $SNAILXR_APPIMAGE_UPDATE_INFO or GitHub
                         Releases zsync; pass "none" or "" to disable)
  --require-zsync        fail if update info is enabled and neither zsyncmake
                         nor appimagetool is available to generate .zsync
  --use-appimagetool     pack via appimagetool -u instead of pinned runtime +
                         mksquashfs (uses $APPIMAGETOOL or appimagetool on PATH)
  --print-update-info    print the resolved update-info string and exit
  --embed-update-info    patch the .upd_info ELF section of <in-elf> into
                         <out-elf> and exit (CI/testing)

Needs mksquashfs (squashfs-tools) with zstd, binutils (objcopy/readelf) when
embedding update info, zsyncmake (zsync) for .zsync output, and curl without
--runtime.
EOF
}

die() {
    echo "appimage.sh: $*" >&2
    exit 1
}

warn() {
    echo "appimage.sh: warning: $*" >&2
}

embed_update_info() {
    local in_elf=$1 out_elf=$2 info=$3 sec_hex sec_size payload_file
    command -v readelf >/dev/null || die "'readelf' not found (binutils)"
    command -v objcopy >/dev/null || die "'objcopy' not found (binutils)"
    sec_hex=$(
        readelf -SW "$in_elf" 2>/dev/null |
            sed -n 's/.*\.upd_info[[:space:]]\+[^[:space:]]\+[[:space:]]\+[^[:space:]]\+[[:space:]]\+[^[:space:]]\+[[:space:]]\+\([0-9a-fA-F]\+\).*/\1/p' |
            head -n 1
    )
    [ -n "$sec_hex" ] || die "$in_elf has no .upd_info ELF section"
    sec_size=$((16#$sec_hex))
    if [ "$sec_size" -le 0 ]; then
        die "$in_elf has empty .upd_info section"
    fi
    if [ $((${#info} + 1)) -gt "$sec_size" ]; then
        die "update info (${#info} bytes) exceeds .upd_info section ($sec_size bytes)"
    fi
    payload_file=$(mktemp)
    printf '%s' "$info" >"$payload_file"
    truncate -s "$sec_size" "$payload_file"
    objcopy --update-section ".upd_info=$payload_file" "$in_elf" "$out_elf"
    rm -f "$payload_file"
}

TARBALL=""
OUT_DIR=""
RUNTIME=""
STAGE_ONLY=""
UPDATE_INFO="${SNAILXR_APPIMAGE_UPDATE_INFO-$DEFAULT_UPDATE_INFO}"
REQUIRE_ZSYNC=0
USE_APPIMAGETOOL=0
PRINT_UPDATE_INFO=0
EMBED_IN=""
EMBED_OUT=""

while [ "$#" -gt 0 ]; do
    case "$1" in
        --tarball | --out | --runtime | --stage-only | --update-info)
            [ "$#" -ge 2 ] || die "$1 needs a value"
            case "$1" in
                --tarball) TARBALL=$2 ;;
                --out) OUT_DIR=$2 ;;
                --runtime) RUNTIME=$2 ;;
                --stage-only) STAGE_ONLY=$2 ;;
                --update-info) UPDATE_INFO=$2 ;;
            esac
            shift 2
            ;;
        --embed-update-info)
            [ "$#" -ge 3 ] || die "--embed-update-info needs <in-elf> <out-elf>"
            EMBED_IN=$2
            EMBED_OUT=$3
            shift 3
            ;;
        --require-zsync)
            REQUIRE_ZSYNC=1
            shift
            ;;
        --use-appimagetool)
            USE_APPIMAGETOOL=1
            shift
            ;;
        --print-update-info)
            PRINT_UPDATE_INFO=1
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

if [ "$UPDATE_INFO" = "none" ]; then
    UPDATE_INFO=""
fi

if [ "$PRINT_UPDATE_INFO" -eq 1 ]; then
    printf '%s\n' "$UPDATE_INFO"
    exit 0
fi

if [ -n "$EMBED_IN" ]; then
    [ -f "$EMBED_IN" ] || die "$EMBED_IN not found"
    [ -n "$UPDATE_INFO" ] || die "cannot embed empty update info"
    embed_update_info "$EMBED_IN" "$EMBED_OUT" "$UPDATE_INFO"
    exit 0
fi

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
[ -f "$METAINFO_SRC" ] || die "$METAINFO_SRC not found"

if [ -z "$STAGE_ONLY" ]; then
    if [ "$USE_APPIMAGETOOL" -eq 1 ]; then
        APPIMAGETOOL_BIN="${APPIMAGETOOL:-appimagetool}"
        command -v "$APPIMAGETOOL_BIN" >/dev/null || die "'$APPIMAGETOOL_BIN' not found"
    else
        command -v mksquashfs >/dev/null || die "'mksquashfs' not found (squashfs-tools)"
        if [ -n "$UPDATE_INFO" ] && [ "$REQUIRE_ZSYNC" -eq 1 ]; then
            command -v zsyncmake >/dev/null || die "'zsyncmake' not found (install package 'zsync')"
        fi
    fi
fi

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

if [ -z "$STAGE_ONLY" ] && [ "$USE_APPIMAGETOOL" -eq 0 ]; then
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

# AppStream metainfo for desktop software centers and AppImage integrations.
METAINFO_DST="$APPDIR/usr/share/metainfo/$APP_ID.metainfo.xml"
install -D -m 0644 "$METAINFO_SRC" "$METAINFO_DST"
if command -v appstreamcli >/dev/null 2>&1; then
    appstreamcli validate --no-net "$METAINFO_DST" >/dev/null ||
        die "AppStream metainfo validation failed: $METAINFO_SRC"
fi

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

NAME=SnailXR_Server-$VERSION-x86_64.AppImage
mkdir -p "$OUT_DIR"
rm -f "$OUT_DIR/$NAME" "$OUT_DIR/$NAME.zsync" # it may be running

if [ "$USE_APPIMAGETOOL" -eq 1 ]; then
    APPIMAGETOOL_ARGS=()
    if [ -n "$UPDATE_INFO" ]; then
        APPIMAGETOOL_ARGS+=(-u "$UPDATE_INFO")
    fi
    (cd "$OUT_DIR" && ARCH=x86_64 "$APPIMAGETOOL_BIN" "${APPIMAGETOOL_ARGS[@]}" "$APPDIR" "$OUT_DIR/$NAME")
    chmod 0755 "$OUT_DIR/$NAME"
    (cd "$OUT_DIR" && sha256sum "$NAME" >"$NAME.sha256")
    if [ -f "$OUT_DIR/$NAME.zsync" ]; then
        (cd "$OUT_DIR" && sha256sum "$NAME.zsync" >"$NAME.zsync.sha256")
    elif [ -n "$UPDATE_INFO" ] && [ "$REQUIRE_ZSYNC" -eq 1 ]; then
        die "appimagetool did not produce $OUT_DIR/$NAME.zsync"
    fi
else
    env -u SOURCE_DATE_EPOCH mksquashfs "$APPDIR" "$WORK/image" -root-owned -noappend -no-progress -quiet \
        -no-xattrs -comp zstd -Xcompression-level 19 -b 256K -mkfs-time "$EPOCH" >/dev/null

    RUNTIME_OUT=$RUNTIME
    if [ -n "$UPDATE_INFO" ]; then
        RUNTIME_OUT=$WORK/runtime-patched
        embed_update_info "$RUNTIME" "$RUNTIME_OUT" "$UPDATE_INFO"
    fi

    cat "$RUNTIME_OUT" "$WORK/image" >"$OUT_DIR/$NAME"
    chmod 0755 "$OUT_DIR/$NAME"
    (cd "$OUT_DIR" && sha256sum "$NAME" >"$NAME.sha256")

    if [ -n "$UPDATE_INFO" ]; then
        if command -v zsyncmake >/dev/null 2>&1; then
            (
                cd "$OUT_DIR"
                zsyncmake -u "$NAME" -o "$NAME.zsync" "$NAME"
                sha256sum "$NAME.zsync" >"$NAME.zsync.sha256"
            )
            echo "appimage.sh: wrote $OUT_DIR/$NAME.zsync (update info embedded)"
        elif [ "$REQUIRE_ZSYNC" -eq 1 ]; then
            die "'zsyncmake' not found (install package 'zsync')"
        else
            warn "zsyncmake not found; embedded update info in $NAME but skipped $NAME.zsync"
        fi
    fi
fi

echo "appimage.sh: wrote $OUT_DIR/$NAME ($(du -h "$OUT_DIR/$NAME" | cut -f1))"
