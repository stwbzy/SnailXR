#!/usr/bin/env bash
# Validates tools/dist/package.sh and tools/dist/appimage.sh without network
# access or interactive tools: shell syntax, tarball layout, release-info glibc
# ceiling, AppDir staging, desktop entry, icons, and optional squashfs packing.
#
# Usage: tools/dist/test_packaging.sh [--obs-plugin <path>] [--hub <path>] [--standable-host <path>]
# MAX_GLIBC sets the glibc ceiling checked against release-info (default: 2.34).
set -euo pipefail
export LC_ALL=C

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)
MAX_GLIBC="${MAX_GLIBC:-2.34}"
OBS_PLUGIN_SRC=""
HUB_SRC=""
STANDABLE_SRC=""

die() {
    echo "test_packaging.sh: ERROR: $*" >&2
    exit 1
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --obs-plugin)
            OBS_PLUGIN_SRC=${2:-}
            shift 2 || die "--obs-plugin needs a value"
            ;;
        --hub)
            HUB_SRC=${2:-}
            shift 2 || die "--hub needs a value"
            ;;
        --standable-host)
            STANDABLE_SRC=${2:-}
            shift 2 || die "--standable-host needs a value"
            ;;
        *)
            die "unknown argument: $1"
            ;;
    esac
done

echo "== shell syntax (bash -n)"
for script in \
    "$SCRIPT_DIR/package.sh" \
    "$SCRIPT_DIR/appimage.sh" \
    "$SCRIPT_DIR/install.sh" \
    "$SCRIPT_DIR/uninstall.sh" \
    "$SCRIPT_DIR/snailxr-doctor" \
    "$SCRIPT_DIR/snailxr-zink" \
    "$SCRIPT_DIR/vrpathreg.sh" \
    "$SCRIPT_DIR/update_aur_pkgbuild.sh" \
    "$SCRIPT_DIR/lib/common.sh" \
    "$REPO_ROOT/integrations/obs-snailxr/build.sh"; do
    bash -n "$script" || die "syntax check failed: $script"
done

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

BIN_DIR="$WORK/bin"
OUT_DIR="$WORK/out"
APPDIR="$WORK/AppDir"
mkdir -p "$BIN_DIR" "$OUT_DIR"

cc="${CC:-cc}"
echo "== preparar binarios x86_64 para validación de empaquetado"
printf 'int main(void) { return 0; }\n' >"$WORK/stub.c"
"$cc" -std=gnu11 -O2 "$WORK/stub.c" -o "$BIN_DIR/snail-server"
cp "$BIN_DIR/snail-server" "$BIN_DIR/snail-capture"
cp "$BIN_DIR/snail-server" "$BIN_DIR/snail-spout-bridge"

if [ -n "$STANDABLE_SRC" ]; then
    [ -f "$STANDABLE_SRC" ] || die "missing --standable-host file: $STANDABLE_SRC"
    cp "$STANDABLE_SRC" "$BIN_DIR/snail-standable-host"
else
    cp "$BIN_DIR/snail-server" "$BIN_DIR/snail-standable-host"
fi

if [ -n "$HUB_SRC" ]; then
    [ -f "$HUB_SRC" ] || die "missing --hub file: $HUB_SRC"
    cp "$HUB_SRC" "$BIN_DIR/snailxr-hub"
else
    cp "$BIN_DIR/snail-server" "$BIN_DIR/snailxr-hub"
fi

cat >"$WORK/vrclient_stub.c" <<'EOF'
#include <string.h>
void *VRClientCoreFactory(const char *name, int *code) { if (code) *code = name ? (int)strlen(name) : 0; return 0; }
void *HmdSystemFactory(const char *name, int *code) { if (code) *code = name ? (int)strlen(name) : 0; return 0; }
EOF
"$cc" -std=gnu11 -O2 -fPIC -shared "$WORK/vrclient_stub.c" -o "$BIN_DIR/libsnail_vrclient.so"

cat >"$WORK/openxr_stub.c" <<'EOF'
#include <string.h>
int xrNegotiateLoaderRuntimeInterface(const void *info, void *req) { return (info && req) ? (int)strlen((const char *)info) : -1; }
EOF
"$cc" -std=gnu11 -O2 -fPIC -shared "$WORK/openxr_stub.c" -o "$BIN_DIR/libsnail_openxr_provider.so"

if [ -n "$OBS_PLUGIN_SRC" ]; then
    [ -f "$OBS_PLUGIN_SRC" ] || die "missing --obs-plugin file: $OBS_PLUGIN_SRC"
    cp "$OBS_PLUGIN_SRC" "$BIN_DIR/snailxr-source.so"
else
    printf '#include <string.h>\nint obs_module_load(const char *s) { return s ? (int)strlen(s) : 1; }\n' >"$WORK/obs_stub.c"
    "$cc" -std=gnu11 -O2 -fPIC -shared "$WORK/obs_stub.c" -o "$BIN_DIR/snailxr-source.so"
fi

printf 'MZ\x90\x00' >"$BIN_DIR/snail-spout-helper.exe"

VERSION="0.0.0-ci.1"
echo "== ejecutar tools/dist/package.sh"
SOURCE_DATE_EPOCH=1700000000 bash "$SCRIPT_DIR/package.sh" \
    --version "$VERSION" \
    --bin-dir "$BIN_DIR" \
    --out "$OUT_DIR" \
    --allow-missing-vaapi

TARBALL="$OUT_DIR/snailxr-$VERSION-linux-x86_64.tar.gz"
(cd "$OUT_DIR" && sha256sum -c "$(basename "$TARBALL").sha256")

echo "== comprobar contenido del tarball y release-info"
tar -tzf "$TARBALL" >"$WORK/tar-contents.txt"
for entry in \
    bin/snail-server \
    bin/snail-capture \
    bin/snail-standable-host \
    bin/snailxr-hub \
    bin/snail-spout-bridge \
    bin/snail-spout-helper.exe \
    openvr/bin/linux64/vrclient.so \
    openvr/bin/vrpathreg.sh \
    openvr/bin/version.txt \
    openxr/libsnailxr_openxr.so \
    obs/snailxr-source.so \
    install.sh \
    uninstall.sh \
    snailxr-doctor \
    snailxr-zink \
    lib/common.sh \
    snailxr.service \
    snailxr-capture.service \
    snailxr-server.desktop \
    snailxr-server.svg \
    snailxr-server.png \
    INSTALL.md \
    INSTALL.es.md \
    LICENSE-MIT \
    LICENSE-APACHE \
    THIRD_PARTY_NOTICES.md \
    VERSION \
    release-info; do
    grep -qE "^(\./)?snailxr-$VERSION/$entry\$" "$WORK/tar-contents.txt" \
        || die "falta $entry en el tarball"
done

tar -xzf "$TARBALL" -C "$WORK" "snailxr-$VERSION/release-info"
RELEASE_INFO="$WORK/snailxr-$VERSION/release-info"
grep -qx "version=$VERSION" "$RELEASE_INFO" || die "release-info sin version=$VERSION"
grep -qE '^payload=[0-9a-f]{64}$' "$RELEASE_INFO" || die "release-info sin payload SHA-256 válido"
grep -qx 'openxr=yes' "$RELEASE_INFO" || die "release-info sin openxr=yes"
grep -qx 'obs_plugin=yes' "$RELEASE_INFO" || die "release-info sin obs_plugin=yes"
grep -qx 'spout_camera=yes' "$RELEASE_INFO" || die "release-info sin spout_camera=yes"

echo "== comprobar techo de glibc en release-info (límite $MAX_GLIBC)"
for key in \
    glibc_server \
    glibc_capture \
    glibc_standable_host \
    glibc_hub \
    glibc_vrclient \
    glibc_openxr \
    glibc_obs_plugin \
    glibc_spout_bridge; do
    val=$(sed -n "s/^$key=//p" "$RELEASE_INFO")
    [[ "$val" =~ ^[0-9]+\.[0-9]+(\.[0-9]+)?$ ]] \
        || die "release-info: valor inválido para $key='$val'"
    [ "$(printf '%s\n%s\n' "$val" "$MAX_GLIBC" | sort -V | tail -n 1)" = "$MAX_GLIBC" ] \
        || die "release-info: $key=$val supera el límite GLIBC_$MAX_GLIBC"
done

echo "== ejecutar tools/dist/appimage.sh --stage-only"
bash "$SCRIPT_DIR/appimage.sh" --tarball "$TARBALL" --stage-only "$APPDIR"

APP_ID=io.github.stwbzy.snailxr.server
echo "== validar AppDir (AppRun, .desktop, iconos, licencias)"
[ -L "$APPDIR/AppRun" ] || die "AppDir/AppRun no es un enlace simbólico"
[ -x "$APPDIR/AppRun" ] || die "AppDir/AppRun no apunta a un binario ejecutable"
[ "$(readlink "$APPDIR/AppRun")" = "usr/share/snailxr/bin/snailxr-hub" ] \
    || die "AppDir/AppRun apunta a destino inesperado: $(readlink "$APPDIR/AppRun")"

DESKTOP="$APPDIR/$APP_ID.desktop"
[ -f "$DESKTOP" ] || die "falta $DESKTOP"
grep -qx '\[Desktop Entry\]' "$DESKTOP" || die "$DESKTOP sin [Desktop Entry]"
grep -qx 'Type=Application' "$DESKTOP" || die "$DESKTOP sin Type=Application"
grep -qx 'Exec=snailxr-hub' "$DESKTOP" || die "$DESKTOP sin Exec=snailxr-hub"
grep -qx "Icon=$APP_ID" "$DESKTOP" || die "$DESKTOP sin Icon=$APP_ID"
grep -qx "X-AppImage-Version=$VERSION" "$DESKTOP" || die "$DESKTOP sin X-AppImage-Version=$VERSION"
if command -v desktop-file-validate >/dev/null 2>&1; then
    desktop-file-validate "$DESKTOP" || die "desktop-file-validate falló en $DESKTOP"
    desktop-file-validate "$SCRIPT_DIR/snailxr-server.desktop" \
        || die "desktop-file-validate falló en snailxr-server.desktop"
fi

for icon in "$APPDIR/$APP_ID.png" "$APPDIR/.DirIcon"; do
    [ -L "$icon" ] || die "$icon no es un enlace simbólico"
    [ -s "$icon" ] || die "$icon no apunta a un fichero no vacío"
    python3 - "$icon" <<'PY'
import sys
with open(sys.argv[1], "rb") as f:
    sig = f.read(8)
if sig != b"\x89PNG\r\n\x1a\n":
    sys.exit(f"{sys.argv[1]} is not a valid PNG")
PY
done

SVG="$APPDIR/usr/share/snailxr/snailxr-server.svg"
[ -s "$SVG" ] && grep -q '<svg' "$SVG" || die "falta icono SVG válido en $SVG"

LGPL="$APPDIR/usr/share/licenses/snailxr/LGPL-2.1.txt"
[ -s "$LGPL" ] || die "falta $LGPL"

METAINFO="$APPDIR/usr/share/metainfo/$APP_ID.metainfo.xml"
[ -s "$METAINFO" ] || die "falta AppStream metainfo en $METAINFO"
python3 - "$METAINFO" "$APP_ID" <<'PY'
import sys
import xml.etree.ElementTree as ET

path, expected_id = sys.argv[1], sys.argv[2]
root = ET.parse(path).getroot()
if root.tag != "component" or root.attrib.get("type") != "desktop-application":
    sys.exit(f"{path}: unexpected root {root.tag} {root.attrib}")
comp_id = (root.findtext("id") or "").strip()
if comp_id != expected_id:
    sys.exit(f"{path}: expected <id>{expected_id}</id>, got {comp_id!r}")
launchable = root.find("launchable")
if launchable is None or launchable.text != f"{expected_id}.desktop":
    sys.exit(f"{path}: missing or mismatched <launchable>")
proj_lic = (root.findtext("project_license") or "").strip()
if proj_lic != "MIT OR Apache-2.0":
    sys.exit(f"{path}: unexpected project_license {proj_lic!r}")
for tag in ("metadata_license", "releases", "provides", "content_rating"):
    if root.find(tag) is None:
        sys.exit(f"{path}: missing required <{tag}>")
PY
if command -v appstreamcli >/dev/null 2>&1; then
    appstreamcli validate --no-net "$METAINFO" || die "appstreamcli validate falló en $METAINFO"
fi

echo "== validar AppImage update-info (.zsync) y parcheo de .upd_info"
DEFAULT_UPD_INFO=$(bash "$SCRIPT_DIR/appimage.sh" --print-update-info)
case "$DEFAULT_UPD_INFO" in
    "gh-releases-zsync|stwbzy|SnailXR|latest|SnailXR_Server-*-x86_64.AppImage.zsync") ;;
    *) die "update-info por defecto inesperado: '$DEFAULT_UPD_INFO'" ;;
esac
CUSTOM_UPD_INFO=$(SNAILXR_APPIMAGE_UPDATE_INFO="zsync|https://example.invalid/SnailXR.AppImage.zsync" \
    bash "$SCRIPT_DIR/appimage.sh" --print-update-info)
[ "$CUSTOM_UPD_INFO" = "zsync|https://example.invalid/SnailXR.AppImage.zsync" ] \
    || die "SNAILXR_APPIMAGE_UPDATE_INFO override falló: '$CUSTOM_UPD_INFO'"

cat >"$WORK/upd_runtime_stub.c" <<'EOF'
__attribute__((section(".upd_info"), used)) char upd_info[1024] = {0};
int main(void) { return upd_info[0]; }
EOF
"$cc" -std=gnu11 -O2 "$WORK/upd_runtime_stub.c" -o "$WORK/upd_runtime_in"
bash "$SCRIPT_DIR/appimage.sh" --embed-update-info "$WORK/upd_runtime_in" "$WORK/upd_runtime_out"
readelf -p .upd_info "$WORK/upd_runtime_out" | grep -qF "$DEFAULT_UPD_INFO" \
    || die "appimage.sh --embed-update-info no incrustó el string en .upd_info"

echo "== validar helper snailxr-zink"
bash "$SCRIPT_DIR/snailxr-zink" --help >/dev/null
ZINK_ENV=$(SNAILXR_OPENVR_DIR="$APPDIR/usr/share/snailxr/openvr" \
    bash "$SCRIPT_DIR/snailxr-zink" --print-env)
grep -qx 'MESA_LOADER_DRIVER_OVERRIDE=zink' <<<"$ZINK_ENV" || die "snailxr-zink no exporta MESA_LOADER_DRIVER_OVERRIDE=zink"
grep -qx 'GALLIUM_DRIVER=zink' <<<"$ZINK_ENV" || die "snailxr-zink no exporta GALLIUM_DRIVER=zink"
grep -qx "VR_OVERRIDE=$APPDIR/usr/share/snailxr/openvr" <<<"$ZINK_ENV" || die "snailxr-zink no exporta VR_OVERRIDE"
bash "$SCRIPT_DIR/snailxr-zink" --check >/dev/null

[ -x "$APPDIR/usr/share/snailxr/openxr/libsnailxr_openxr.so" ] \
    || die "falta openxr/libsnailxr_openxr.so ejecutable en AppDir"
[ -x "$APPDIR/usr/share/snailxr/obs/snailxr-source.so" ] \
    || die "falta obs/snailxr-source.so ejecutable en AppDir"

if command -v mksquashfs >/dev/null 2>&1; then
    echo "== probar mksquashfs -comp zstd sobre AppDir"
    env -u SOURCE_DATE_EPOCH mksquashfs "$APPDIR" "$WORK/app.squashfs" \
        -root-owned -noappend -no-progress -quiet -no-xattrs \
        -comp zstd -Xcompression-level 19 -b 256K >/dev/null
    [ -s "$WORK/app.squashfs" ] || die "mksquashfs produjo una imagen vacía"
else
    echo "== mksquashfs no instalado; prueba de compresión squashfs omitida"
fi

echo "test_packaging.sh: OK"
