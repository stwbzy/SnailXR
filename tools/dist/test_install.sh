#!/usr/bin/env bash
# Tests of install.sh, uninstall.sh, snailxr-doctor and package.sh in throwaway
# HOMEs. Fake systemctl, sudo, flatpak, setcap... come first in PATH and every
# system directory is redirected: nothing outside the temporary directory is
# touched and nothing runs as root.
#
#   tools/dist/test_install.sh
#   SNAILXR_TEST_BIN_DIR=<release dir> tools/dist/test_install.sh   # also package.sh
#   ... SNAILXR_TEST_RUNTIME=<AppImage runtime>                     # and appimage.sh
#
# SNAILXR_TEST_KEEP=1 keeps the temporary directory.
set -uo pipefail

DIST=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
T=$(mktemp -d "${TMPDIR:-/tmp}/snailxr-test.XXXXXX")
cleanup() {
    if [ "${SNAILXR_TEST_KEEP:-0}" = 1 ]; then
        echo "kept: $T"
    else
        rm -rf "$T"
    fi
}
trap cleanup EXIT

PASSED=0
FAILED=0
SCENARIO=""
scenario() {
    SCENARIO=$1
    echo "== $1"
}
check() {
    local description=$1
    shift
    if "$@" >/dev/null 2>&1; then
        PASSED=$((PASSED + 1))
    else
        FAILED=$((FAILED + 1))
        echo "  FAIL [$SCENARIO] $description"
    fi
}
check_not() {
    local description=$1
    shift
    if "$@" >/dev/null 2>&1; then
        FAILED=$((FAILED + 1))
        echo "  FAIL [$SCENARIO] $description"
    else
        PASSED=$((PASSED + 1))
    fi
}

# --- fake system --------------------------------------------------------------

FAKES=$T/fakes
mkdir -p "$FAKES"
fake() {
    printf '#!/usr/bin/env bash\n' >"$FAKES/$1"
    cat >>"$FAKES/$1"
    chmod 755 "$FAKES/$1"
}
fake systemctl <<'EOF'
echo "systemctl $*" >>"$FAKE_LOG"
unit="${@: -1}"
case "$*" in
    *is-active*)
        state=inactive
        if [ -e "$FAKE_STATE/active.$unit" ] ||
            { [ "$unit" = "snailxr.service" ] && [ -e "$FAKE_STATE/active" ]; }; then
            state=active
        fi
        case "$*" in *--quiet*) ;; *) echo "$state" ;; esac
        [ "$state" = active ]
        exit
        ;;
    *is-enabled*)
        if [ -e "$FAKE_STATE/enabled.$unit" ]; then
            echo enabled
            exit 0
        fi
        echo disabled
        exit 1
        ;;
esac
exit 0
EOF
fake sudo <<'EOF'
echo "sudo $*" >>"$FAKE_LOG"
for argument in "$@"; do
    case "$argument" in
        /etc/* | /usr/*) echo "fake sudo: refusing $argument" >&2; exit 99 ;;
    esac
done
command=$1
shift
case "$command" in
    install)
        arguments=()
        while [ "$#" -gt 0 ]; do
            case "$1" in
                -o | -g) shift 2; continue ;;
            esac
            arguments+=("$1")
            shift
        done
        exec /usr/bin/install "${arguments[@]}"
        ;;
    rm) exec /usr/bin/rm "$@" ;;
    rmdir) exec /usr/bin/rmdir "$@" ;;
    setcap | udevadm | modprobe | */sysctl) exit 0 ;;
    *) echo "fake sudo: unexpected $command" >&2; exit 98 ;;
esac
EOF
fake setcap <<'EOF'
exit 1
EOF
fake getcap <<'EOF'
echo "$1 cap_sys_admin=ep"
EOF
fake udevadm <<'EOF'
exit 1
EOF
fake modprobe <<'EOF'
exit 1
EOF
fake sysctl <<'EOF'
exit 1
EOF
fake flatpak <<'EOF'
echo "flatpak $*" >>"$FAKE_LOG"
overrides=$HOME/.local/share/flatpak/overrides
case "$1" in
    info) exit 1 ;;
    override)
        mkdir -p "$overrides"
        echo "$3" >>"$overrides/${4}"
        ;;
esac
exit 0
EOF
fake getconf <<'EOF'
echo "glibc ${FAKE_GLIBC:-2.99}"
EOF
fake ldd <<'EOF'
if [ -n "${FAKE_LDD_MISSING:-}" ]; then
    if [ -z "${FAKE_LDD_TARGET:-}" ] || [[ "$1" == *"$FAKE_LDD_TARGET" ]]; then
        printf '\t%s => not found\n' "$FAKE_LDD_MISSING"
    fi
fi
EOF
fake pactl <<'EOF'
exit 0
EOF
fake vainfo <<'EOF'
# Same layout as libva-utils: a tab follows the colon.
printf '      VAProfileHEVCMain               :\t%s\n' "${FAKE_VA_ENTRY:-VAEntrypointEncSliceLP}"
EOF
fake ss <<'EOF'
exit 0
EOF
fake firewall-cmd <<'EOF'
exit 1
EOF

# --- payload and sandbox ------------------------------------------------------

make_payload() { # DIR VERSION
    local dir=$1 binary
    rm -rf "$dir"
    mkdir -p "$dir/bin" "$dir/openvr/bin/linux64" "$dir/openxr" "$dir/lib"
    cp "$DIST/install.sh" "$DIST/uninstall.sh" "$DIST/snailxr-doctor" "$DIST/snailxr.service" \
        "$DIST/snailxr-capture.service" "$DIST/INSTALL.md" "$DIST/INSTALL.es.md" \
        "$DIST"/snailxr-server.{desktop,svg,png} "$dir/"
    cp "$DIST/lib/common.sh" "$dir/lib/"
    for binary in bin/snail-server bin/snail-capture bin/snail-standable-host \
        bin/snail-spout-bridge openvr/bin/linux64/vrclient.so openxr/libsnailxr_openxr.so; do
        printf '#!/bin/sh\necho "fake %s %s"\n' "${binary##*/}" "$2" >"$dir/$binary"
        chmod 755 "$dir/$binary"
    done
    # Answers until it is told to quit, as the app's manager does.
    cat >"$dir/bin/snailxr-hub" <<'EOF'
#!/bin/sh
echo "snailxr-hub $*" >>"$FAKE_LOG"
case "$*" in
    "ctl quit") [ -e "$FAKE_STATE/app" ] && rm "$FAKE_STATE/app" ;;
    "ctl status") [ -e "$FAKE_STATE/app" ] ;;
esac
EOF
    chmod 755 "$dir/bin/snailxr-hub"
    : >"$dir/openvr/bin/version.txt"
    echo "$2" >"$dir/VERSION"
    printf 'version=%s\nglibc_server=2.43\nglibc_capture=2.34\nglibc_hub=2.38\nglibc_standable_host=2.39\nglibc_spout_bridge=2.40\nglibc_vrclient=2.31\nglibc_openxr=2.31\nopenxr=yes\nnvenc=no\n' "$2" \
        >"$dir/release-info"
}
P1=$T/payload1/snailxr-0.1.0-alpha.1
P2=$T/payload2/snailxr-0.1.0-alpha.2
make_payload "$P1" 0.1.0-alpha.1
make_payload "$P2" 0.1.0-alpha.2

new_sandbox() { # NAME [HOMEDIR-NAME]
    BOX=$T/box/$1
    H=$BOX/${2:-home}
    ROOT=$BOX/root
    LOG=$BOX/fake.log
    mkdir -p "$H" "$ROOT/dev/dri" "$ROOT/etc" "$BOX/runtime" "$BOX/state" "$BOX/tmp"
    : >"$ROOT/dev/dri/renderD128"
    : >"$LOG"
    DATA=$H/.local/share/snailxr
    ENTRY=$DATA/current/openvr
    VRPATH=$H/.config/openvr/openvrpaths.vrpath
    UNIT=$H/.config/systemd/user/snailxr.service
    EXTRA=()
}
run() { # COMMAND...
    env -i HOME="$H" PATH="$FAKES:/usr/bin:/bin" TMPDIR="$BOX/tmp" LANG=C.UTF-8 \
        XDG_RUNTIME_DIR="$BOX/runtime" FAKE_LOG="$LOG" FAKE_STATE="$BOX/state" \
        SNAILXR_CAPTURE_PREFIX="$ROOT/libexec/snailxr" SNAILXR_SYSCONF_DIR="$ROOT/etc" \
        SNAILXR_DEV_DIR="$ROOT/dev" SNAILXR_RESERVED_PORTS_FILE="$ROOT/reserved_ports" "${EXTRA[@]}" "$@" </dev/null
}
install_p() { run "$1/install.sh" "${@:2}" >"$BOX/install.out" 2>&1; }
uninstall() { run "$H/.local/bin/snailxr-uninstall" "$@" >"$BOX/uninstall.out" 2>&1; }
doctor() { run "$H/.local/bin/snailxr-doctor" >"$BOX/doctor.out" 2>&1; }
first_runtime() { grep -v '^[[:space:]]*$' "$1" | grep -A1 '"runtime"' | tail -n 1; }
json_ok() { python3 -I -c 'import json,sys; json.load(open(sys.argv[1]))' "$1"; }
runtime_is() { # FILE ENTRY...
    python3 -I -c 'import json,sys
sys.exit(0 if json.load(open(sys.argv[1])).get("runtime") == sys.argv[2:] else 1)' "$@"
}
json_key_is() { # FILE KEY JSON
    python3 -I -c 'import json,sys
sys.exit(0 if json.load(open(sys.argv[1])).get(sys.argv[2]) == json.loads(sys.argv[3]) else 1)' "$@"
}

steamvr_file() { # FILE RUNTIME...
    local file=$1 separator="" runtime
    shift
    mkdir -p "$(dirname "$file")"
    {
        printf '{\n\t"config" : \n\t[\n\t\t"/opt/steam/config"\n\t],\n'
        printf '\t"external_drivers" : null,\n\t"jsonid" : "vrpathreg",\n'
        printf '\t"log" : \n\t[\n\t\t"/opt/steam/logs"\n\t],\n\t"runtime" : \n\t[\n'
        for runtime in "$@"; do
            printf '%s\t\t"%s"' "$separator" "$runtime"
            separator=$',\n'
        done
        printf '\n\t],\n\t"version" : 1\n}\n'
    } >"$file"
}

# --- scenarios ----------------------------------------------------------------

scenario "fresh install, idempotent, uninstall"
new_sandbox fresh
check "install succeeds" install_p "$P1"
check "server installed" test -x "$DATA/versions/0.1.0-alpha.1/bin/snail-server"
check "current link" test "$(readlink "$DATA/current")" = versions/0.1.0-alpha.1
check "vrclient" test -f "$ENTRY/bin/linux64/vrclient.so"
check "version.txt" test -f "$ENTRY/bin/version.txt"
check "command link" test -x "$H/.local/bin/snail-server"
check "doctor link" test -x "$H/.local/bin/snailxr-doctor"
check "unit installed" test -f "$UNIT"
check "unit ExecStart" grep -qF "ExecStart=\"$DATA/current/bin/snail-server\" serve \$SNAILXR_SERVE_ARGS" "$UNIT"
check "unit env file" grep -qF "EnvironmentFile=-$H/.config/snailxr/service.env" "$UNIT"
check "daemon-reload" grep -q 'systemctl --user daemon-reload' "$LOG"
check_not "service not enabled without --enable" grep -q 'enable' "$LOG"
check_not "no sudo without root flags" grep -q '^sudo' "$LOG"
check "openvr file created" runtime_is "$VRPATH" "$ENTRY"
check "absent marker" test -e "$DATA/state/openvr/native/absent"
check_not "capture unit not installed" test -e "$H/.config/systemd/user/snailxr-capture.service"
cp "$VRPATH" "$BOX/first.vrpath"
check "reinstall succeeds" install_p "$P1"
check "reinstall leaves vrpath untouched" cmp "$VRPATH" "$BOX/first.vrpath"
check_not "reinstall keeps no staging dirs" sh -c "ls -A '$DATA/versions' | grep -q '^\\.'"
mkdir -p "$H/.config/snailxr" && echo secret >"$H/.config/snailxr/paired_headsets"
check "uninstall succeeds" uninstall
check_not "data removed" test -e "$DATA"
check_not "unit removed" test -e "$UNIT"
check_not "links removed" test -L "$H/.local/bin/snail-server"
check_not "uninstall link removed" test -L "$H/.local/bin/snailxr-uninstall"
check_not "created vrpath removed" test -e "$VRPATH"
check_not "created openvr dir removed" test -d "$H/.config/openvr"
check "settings kept" test -f "$H/.config/snailxr/paired_headsets"
check "second uninstall from tarball is harmless" run "$P1/uninstall.sh"

scenario "SteamVR registration, upgrade, exact restore"
new_sandbox steamvr
steamvr_file "$VRPATH" /opt/steam/steamapps/common/SteamVR
cp "$VRPATH" "$BOX/original.vrpath"
check "install succeeds" install_p "$P1"
check "SnailXR first, SteamVR kept" runtime_is "$VRPATH" "$ENTRY" /opt/steam/steamapps/common/SteamVR
check "jsonid preserved" json_key_is "$VRPATH" jsonid '"vrpathreg"'
check "config preserved" json_key_is "$VRPATH" config '["/opt/steam/config"]'
check "external_drivers preserved" json_key_is "$VRPATH" external_drivers null
check "original saved" cmp "$DATA/state/openvr/native/original" "$BOX/original.vrpath"
check "upgrade succeeds" install_p "$P2"
check "current moved" test "$(readlink "$DATA/current")" = versions/0.1.0-alpha.2
check_not "old version removed" test -e "$DATA/versions/0.1.0-alpha.1"
check "original not overwritten" cmp "$DATA/state/openvr/native/original" "$BOX/original.vrpath"
check_not "not marked diverged" test -e "$DATA/state/openvr/native/diverged"
check "uninstall succeeds" uninstall
check "restored byte for byte" cmp "$VRPATH" "$BOX/original.vrpath"

scenario "development SnailXR runtime already registered"
new_sandbox dev
mkdir -p "$(dirname "$VRPATH")"
printf '{"runtime":["/src/SnailXR/target/snailxr-openvr"],"version":1}\n' >"$VRPATH"
cp "$VRPATH" "$BOX/original.vrpath"
cp "$VRPATH" "$VRPATH.snailxr-bak"
check "install succeeds" install_p "$P1"
check "release runtime first" runtime_is "$VRPATH" "$ENTRY" /src/SnailXR/target/snailxr-openvr
check "tells about the dev runtime" grep -q 'development SnailXR runtime' "$BOX/install.out"
check "uninstall succeeds" uninstall
check "restored byte for byte" cmp "$VRPATH" "$BOX/original.vrpath"
check "dev backup untouched" cmp "$VRPATH.snailxr-bak" "$BOX/original.vrpath"

scenario "another program edits the file after the install"
new_sandbox edited
steamvr_file "$VRPATH" /opt/old-runtime
check "install succeeds" install_p "$P1"
steamvr_file "$VRPATH" /opt/SteamVR "$ENTRY" /opt/old-runtime /opt/new-runtime
check "uninstall succeeds" uninstall
check "only our entry removed" runtime_is "$VRPATH" /opt/SteamVR /opt/old-runtime /opt/new-runtime

scenario "file replaced without our entry"
new_sandbox replaced
steamvr_file "$VRPATH" /opt/old-runtime
check "install succeeds" install_p "$P1"
steamvr_file "$VRPATH" /opt/SteamVR
cp "$VRPATH" "$BOX/theirs.vrpath"
check "uninstall succeeds" uninstall
check "left as they wrote it" cmp "$VRPATH" "$BOX/theirs.vrpath"

scenario "register-only after SteamVR took the runtime back"
new_sandbox retake
steamvr_file "$VRPATH" /opt/old-runtime
cp "$VRPATH" "$BOX/original.vrpath"
check "install succeeds" install_p "$P1"
steamvr_file "$VRPATH" /opt/SteamVR /opt/old-runtime
doctor
check "doctor reports the lost registration" grep -q '\[FAIL\] Steam/Proton' "$BOX/doctor.out"
check "register-only succeeds" run "$DATA/current/install.sh" --register-only
check "SnailXR first again" runtime_is "$VRPATH" "$ENTRY" /opt/SteamVR /opt/old-runtime
check "original kept" cmp "$DATA/state/openvr/native/original" "$BOX/original.vrpath"
check "uninstall succeeds" uninstall
check "later changes survive uninstall" runtime_is "$VRPATH" /opt/SteamVR /opt/old-runtime

scenario "empty runtime list after removal falls back to the original"
new_sandbox fallback
steamvr_file "$VRPATH" /opt/old-runtime
check "install succeeds" install_p "$P1"
steamvr_file "$VRPATH" "$ENTRY"
check "uninstall succeeds" uninstall
check "original runtime back" runtime_is "$VRPATH" /opt/old-runtime

scenario "odd JSON: escaped slashes, no runtime key, symlink"
new_sandbox escaped
mkdir -p "$(dirname "$VRPATH")" "$H/dotfiles"
escaped=${ENTRY//\//\\/}
printf '{"version":1,"runtime":["%s\\/","\\/opt\\/x [1] {y}"]}' "$escaped" >"$VRPATH"
check "install succeeds" install_p "$P1"
check "recognised as already registered" grep -q 'already registered' "$BOX/install.out"
check "uninstall succeeds" uninstall
check "entry removed" runtime_is "$VRPATH" '/opt/x [1] {y}'
printf '{\n  "version" : 1\n}\n' >"$H/dotfiles/vrpath"
rm "$VRPATH"
ln -s "$H/dotfiles/vrpath" "$VRPATH"
cp "$H/dotfiles/vrpath" "$BOX/original.vrpath"
check "install succeeds" install_p "$P1"
check "symlink kept" test -L "$VRPATH"
check "runtime added" runtime_is "$VRPATH" "$ENTRY"
check "uninstall succeeds" uninstall
check "symlink still there" test -L "$VRPATH"
check "restored byte for byte" cmp "$H/dotfiles/vrpath" "$BOX/original.vrpath"
printf '{}\n' >"$H/dotfiles/vrpath"
check "install with empty object" install_p "$P1"
check "valid JSON" json_ok "$VRPATH"
check "runtime added" runtime_is "$VRPATH" "$ENTRY"
check "uninstall succeeds" uninstall

scenario "corrupt openvrpaths is not touched"
new_sandbox corrupt
mkdir -p "$(dirname "$VRPATH")"
for content in '{"runtime":["/a"' 'not json' '{"runtime":"/a"}' '{"runtime":[1]}' ''; do
    printf '%s' "$content" >"$VRPATH"
    cp "$VRPATH" "$BOX/original.vrpath"
    install_p "$P1"
    check "install exits 3 for <$content>" test "$?" -eq 3
    check "untouched <$content>" cmp "$VRPATH" "$BOX/original.vrpath"
    check "uninstall succeeds" uninstall
    check "still untouched <$content>" cmp "$VRPATH" "$BOX/original.vrpath"
done

scenario "HOME with spaces, XDG_DATA_HOME, XDG_CONFIG_HOME"
new_sandbox spaces "home of someone"
check "install succeeds" install_p "$P1"
check "unit quotes the path" grep -qF "ExecStart=\"$DATA/current/bin/snail-server\" serve" "$UNIT"
check "registered" runtime_is "$VRPATH" "$ENTRY"
check "uninstall succeeds" uninstall
check_not "data removed" test -e "$DATA"
new_sandbox xdg
EXTRA=(XDG_DATA_HOME="$H/d" XDG_CONFIG_HOME="$H/c")
check "install succeeds" install_p "$P1"
check "XDG data used" test -x "$H/d/snailxr/current/bin/snail-server"
check "XDG config used" runtime_is "$H/c/openvr/openvrpaths.vrpath" "$H/d/snailxr/current/openvr"
check "XDG unit" test -f "$H/c/systemd/user/snailxr.service"
check "uninstall succeeds" uninstall
check_not "XDG data removed" test -e "$H/d/snailxr"

scenario "--enable and running service"
new_sandbox enable
check "install succeeds" install_p "$P1" --enable
check "enable --now" grep -q 'systemctl --user enable --now snailxr.service' "$LOG"
: >"$BOX/state/active"
check "upgrade succeeds" install_p "$P2"
check "restart hint" grep -q 'systemctl --user restart snailxr' "$BOX/install.out"
check_not "no automatic restart" grep -q 'restart snailxr.service' "$LOG"
check "uninstall succeeds" uninstall
check "disable --now" grep -q 'systemctl --user disable --now snailxr.service' "$LOG"

scenario "foreign files are not overwritten"
new_sandbox foreign
mkdir -p "$H/.local/bin" "$(dirname "$UNIT")" "$DATA/run"
echo mine >"$H/.local/bin/snail-server"
echo "[Service]" >"$UNIT"
check "install succeeds" install_p "$P1"
check "command kept" grep -qx mine "$H/.local/bin/snail-server"
check "unit kept" grep -qxF '[Service]' "$UNIT"
echo live >"$DATA/run/keep"
check "uninstall succeeds" uninstall
check "command still there" grep -qx mine "$H/.local/bin/snail-server"
check "unit still there" grep -qxF '[Service]' "$UNIT"
check "IPC directory content kept" test -f "$DATA/run/keep"

scenario "SnailXR Server in the applications menu"
new_sandbox menu "home of 50% \$ome"
MENU=$H/.local/share/applications/io.github.stwbzy.snailxr.server.desktop
ICON=$H/.local/share/icons/hicolor/scalable/apps/io.github.stwbzy.snailxr.server.svg
check "install as the app does" install_p "$P1" --no-service
check_not "no unit" test -e "$UNIT"
check "app installed" test -x "$DATA/current/bin/snailxr-hub"
check "menu entry runs the installed app" grep -qF 'home of 50%% \\$ome/.local/share/snailxr/current/bin/snailxr-hub"' "$MENU"
check "icon" test -f "$ICON"
if command -v desktop-file-validate >/dev/null; then
    check "valid menu entry" desktop-file-validate "$MENU"
fi
check "upgrade succeeds" install_p "$P2" --no-service
check "menu entry kept" test -f "$MENU"
mkdir -p "$DATA/staging" && : >"$DATA/staging/snail-capture"
: >"$BOX/state/app"
check "uninstall succeeds" uninstall
check "the app was told to quit" grep -qx 'snailxr-hub ctl quit' "$LOG"
check_not "menu entry removed" test -e "$MENU"
check_not "icon removed" test -e "$ICON"
check_not "staging removed" test -e "$DATA"
check "install without the menu" install_p "$P1" --no-service --no-desktop
check_not "no menu entry" test -e "$MENU"
echo mine >"$MENU"
check "install over somebody's entry" install_p "$P1" --no-service
check "theirs kept" grep -qx mine "$MENU"
check "uninstall succeeds" uninstall
check "still there" grep -qx mine "$MENU"

scenario "the app's autostart files are removed, and only ours"
new_sandbox autostart
AUTO_UNIT=$H/.config/systemd/user/snailxr-hub.service
AUTO_ENTRY=$H/.config/autostart/snailxr-hub.desktop
check "install" install_p "$P1" --no-service
mkdir -p "$(dirname "$AUTO_UNIT")" "$(dirname "$AUTO_ENTRY")"
printf '# Installed by SnailXR. Rewritten by the app.\n[Service]\n' >"$AUTO_UNIT"
printf '[Desktop Entry]\n# Installed by SnailXR\nType=Application\n' >"$AUTO_ENTRY"
check "uninstall succeeds" uninstall
check_not "unit removed" test -e "$AUTO_UNIT"
check_not "entry removed" test -e "$AUTO_ENTRY"
check "install again" install_p "$P1" --no-service
mkdir -p "$(dirname "$AUTO_UNIT")" "$(dirname "$AUTO_ENTRY")"
echo mine >"$AUTO_UNIT"
echo mine >"$AUTO_ENTRY"
check "uninstall succeeds" uninstall
check "foreign unit kept" grep -qx mine "$AUTO_UNIT"
check "foreign entry kept" grep -qx mine "$AUTO_ENTRY"

scenario "the OBS plugin the app installed is removed, and only it"
new_sandbox obsplugin
OBS_NATIVE=$H/.config/obs-studio/plugins
OBS_FLATPAK=$H/.var/app/com.obsproject.Studio/config/obs-studio/plugins
OBS_OVERRIDE=$H/.local/share/flatpak/overrides/com.obsproject.Studio
check "install" install_p "$P1" --no-service
mkdir -p "$OBS_NATIVE/snailxr-source/bin/64bit" "$OBS_NATIVE/other/bin/64bit" \
    "$OBS_FLATPAK/snailxr-source/bin/64bit" "$(dirname "$OBS_OVERRIDE")"
: >"$OBS_NATIVE/snailxr-source/bin/64bit/snailxr-source.so"
: >"$OBS_NATIVE/other/bin/64bit/other.so"
: >"$OBS_FLATPAK/snailxr-source/bin/64bit/snailxr-source.so"
printf '[Context]\nfilesystems=%s;\n' "$H/.local/share/snailxr/run" >"$OBS_OVERRIDE"
check "uninstall succeeds" uninstall
check_not "native plugin removed" test -e "$OBS_NATIVE/snailxr-source"
check_not "flatpak plugin removed" test -e "$OBS_FLATPAK/snailxr-source"
check "another plugin kept" test -f "$OBS_NATIVE/other/bin/64bit/other.so"
check "socket access taken back" grep -qF "flatpak override --user --nofilesystem=$H/.local/share/snailxr/run com.obsproject.Studio" "$LOG"

scenario "the VRChat camera units the app wrote are stopped and removed, and only them"
new_sandbox spoutunits
UNITS=$H/.config/systemd/user
check "install" install_p "$P1" --no-service
mkdir -p "$UNITS"
printf '# Installed by SnailXR. Rewritten by the app: do not edit.\n[Socket]\n' >"$UNITS/snail-spout.socket"
printf '[Service]\nExecStart=/bin/true\n' >"$UNITS/snail-spout.service"
check "uninstall succeeds" uninstall
check_not "our socket unit removed" test -e "$UNITS/snail-spout.socket"
check "socket stopped" grep -qF "systemctl --user disable --now snail-spout.socket" "$LOG"
check "foreign service unit kept" test -f "$UNITS/snail-spout.service"
check_not "foreign unit not stopped" grep -qF "disable --now snail-spout.service" "$LOG"

scenario "root parts"
new_sandbox root
check_not "no terminal and no --yes fails" install_p "$P1" --with-capture --with-uinput-rule
check_not "no sudo without confirmation" grep -q '^sudo' "$LOG"
check "commands were shown" grep -qF "sudo setcap cap_sys_admin+ep $ROOT/libexec/snailxr/snail-capture" "$BOX/install.out"
check "install with --yes" install_p "$P1" --with-capture --with-uinput-rule --yes
check "helper installed" test -x "$ROOT/libexec/snailxr/snail-capture"
check "setcap" grep -qF "sudo setcap cap_sys_admin+ep $ROOT/libexec/snailxr/snail-capture" "$LOG"
check "udev rule" grep -q 'TAG+="uaccess"' "$ROOT/etc/udev/rules.d/60-snailxr-uinput.rules"
check "modules-load" grep -qx uinput "$ROOT/etc/modules-load.d/snailxr-uinput.conf"
check "udev reload" grep -q 'sudo udevadm control --reload-rules' "$LOG"
check "capture unit" grep -qF "ExecStart=\"$ROOT/libexec/snailxr/snail-capture\" serve" "$H/.config/systemd/user/snailxr-capture.service"
check "capture unit enabled" grep -q 'enable snailxr-capture.service' "$LOG"
check "reinstall without flags keeps them" install_p "$P2"
check "stale helper note" grep -q 'differs from this release' "$BOX/install.out"
: >"$LOG"
uninstall
check "uninstall without --yes exits 3 when root parts remain" test "$?" -eq 3
check "helper kept without confirmation" test -e "$ROOT/libexec/snailxr/snail-capture"
check "root state preserved" test -f "$DATA/state/root-capture"
check "manual command printed" grep -q 'sudo rm -f' "$BOX/uninstall.out"
check "follow-up uninstall --yes finishes root cleanup" uninstall --yes
check_not "helper removed after follow-up" test -e "$ROOT/libexec/snailxr"
check_not "udev rule removed after follow-up" test -e "$ROOT/etc/udev/rules.d/60-snailxr-uinput.rules"
check "install again" install_p "$P1" --with-capture --with-uinput-rule --yes
mkdir -p "$H/.config/snailxr" && echo secret >"$H/.config/snailxr/paired_headsets"
check "uninstall --purge --yes" uninstall --purge --yes
check_not "helper removed" test -e "$ROOT/libexec/snailxr"
check_not "udev rule removed" test -e "$ROOT/etc/udev/rules.d/60-snailxr-uinput.rules"
check_not "modules conf removed" test -e "$ROOT/etc/modules-load.d/snailxr-uinput.conf"
check_not "settings purged" test -e "$H/.config/snailxr"
check_not "data removed" test -e "$DATA"

scenario "Standable ports"
new_sandbox standable
PORTS_CONF=$ROOT/etc/sysctl.d/99-snailxr-standable.conf
echo 8080,9000-9002 >"$ROOT/reserved_ports"
check_not "no terminal and no --yes fails" install_p "$P1" --with-standable-ports
check_not "no sudo without confirmation" grep -q '^sudo' "$LOG"
check "install with --yes" install_p "$P1" --with-standable-ports --yes
check "existing reservations kept" grep -qx 'net.ipv4.ip_local_reserved_ports = 8080,9000-9002,39741-39742' "$PORTS_CONF"
check "applied now" grep -qF "sysctl -p $PORTS_CONF" "$LOG"
doctor
check_not "doctor silent without Standable" grep -q 'Standable FBE' "$BOX/doctor.out"
STANDABLE_LIB="$H/.local/share/Steam/steamapps/common/Standable Full Body Estimation/bin/linux64"
mkdir -p "$STANDABLE_LIB" "$BOX/bin"
: >"$STANDABLE_LIB/driver_standable.so"
cat >"$BOX/bin/ss" <<'EOF'
#!/bin/sh
echo "LISTEN 0 512 127.0.0.1:39741 0.0.0.0:* users:((\"$FAKE_OWNER\",pid=1988,fd=116))"
EOF
chmod 755 "$BOX/bin/ss"
EXTRA=(PATH="$BOX/bin:$FAKES:/usr/bin:/bin" FAKE_OWNER=steam)
doctor
check "doctor names the program" grep -qF '[FAIL] TCP 39741 is in use by steam (pid 1988)' "$BOX/doctor.out"
check "doctor suggests the flag" grep -q 'install.sh --with-standable-ports' "$BOX/doctor.out"
echo 8080,39740-39741 >"$ROOT/reserved_ports"
doctor
check "partial reservation is not enough" grep -q 'are not reserved' "$BOX/doctor.out"
echo 8080,39741-39742 >"$ROOT/reserved_ports"
EXTRA=(PATH="$BOX/bin:$FAKES:/usr/bin:/bin" FAKE_OWNER=snail-standable)
doctor
check "doctor accepts our host" grep -qF '[ OK ] the Standable driver' "$BOX/doctor.out"
check "doctor accepts the reservation" grep -q '39741-39742 are reserved' "$BOX/doctor.out"
EXTRA=()
: >"$LOG"
check "nothing to do when reserved" install_p "$P1" --with-standable-ports
check_not "no sudo when reserved" grep -q '^sudo' "$LOG"
check "uninstall --yes" uninstall --yes
check_not "ports file removed" test -e "$PORTS_CONF"
# Deduplicates and merges overlapping / unsorted / duplicate port ranges cleanly.
echo "39740-39741, 8080, 8080, 9000-9002" >"$ROOT/reserved_ports"
check "dedup install with --yes" install_p "$P1" --with-standable-ports --yes
check "deduplicated merged ranges" grep -qx 'net.ipv4.ip_local_reserved_ports = 8080,9000-9002,39740-39742' "$PORTS_CONF"
check "uninstall dedup --yes" uninstall --yes

scenario "Flatpak Steam"
new_sandbox flatpak
FSTEAM=$H/.var/app/com.valvesoftware.Steam
mkdir -p "$FSTEAM/.local/share/Steam"
steamvr_file "$FSTEAM/.config/openvr/openvrpaths.vrpath" /opt/SteamVR
cp "$FSTEAM/.config/openvr/openvrpaths.vrpath" "$BOX/flatpak.vrpath"
check "install succeeds" install_p "$P1"
check "native registered" runtime_is "$VRPATH" "$ENTRY"
check "flatpak registered" runtime_is "$FSTEAM/.config/openvr/openvrpaths.vrpath" "$ENTRY" /opt/SteamVR
check "override granted" grep -qF "flatpak override --user --filesystem=$DATA com.valvesoftware.Steam" "$LOG"
# User edits Flatpak overrides after initial install; upgrade + uninstall must not wipe them.
printf '\n# user override\n[Context]\nfilesystems=/games\n' >>"$H/.local/share/flatpak/overrides/com.valvesoftware.Steam"
check "reinstall after user edit succeeds" install_p "$P1"
check "diverged marker recorded" test -f "$DATA/state/flatpak-override/diverged"
check "uninstall succeeds" uninstall
check "flatpak vrpath restored" cmp "$FSTEAM/.config/openvr/openvrpaths.vrpath" "$BOX/flatpak.vrpath"
check "user flatpak override kept" grep -qF 'filesystems=/games' "$H/.local/share/flatpak/overrides/com.valvesoftware.Steam"
rm -f "$H/.local/share/flatpak/overrides/com.valvesoftware.Steam"
: >"$LOG"
check "--no-flatpak-steam" install_p "$P1" --no-flatpak-steam
check_not "flatpak untouched" grep -q 'flatpak override' "$LOG"
check "uninstall succeeds" uninstall

scenario "requirement checks"
new_sandbox checks
EXTRA=(FAKE_GLIBC=2.35)
check_not "old glibc rejected" install_p "$P1"
check "glibc message" grep -q 'needs glibc 2.43' "$BOX/install.out"
check_not "nothing installed" test -e "$DATA"
check_not "openvr untouched" test -e "$VRPATH"
check "--skip-checks installs" install_p "$P1" --skip-checks
check "uninstall succeeds" uninstall
EXTRA=(FAKE_LDD_MISSING=libva.so.2)
check_not "missing libva rejected" install_p "$P1"
check "libva message" grep -q 'install libva' "$BOX/install.out"
check_not "nothing installed" test -e "$DATA"

scenario "doctor"
new_sandbox doctor
check_not "doctor fails when not installed" run "$P1/snailxr-doctor"
check "install succeeds" install_p "$P1" --with-capture --yes
doctor
check "version shown" grep -q 'version 0.1.0-alpha.1' "$BOX/doctor.out"
check "encoder found" grep -q '\[ OK \] VA-API encoders: HEVC' "$BOX/doctor.out"
EXTRA=(FAKE_VA_ENTRY=VAEntrypointVLD)
doctor
check "decode-only driver fails" grep -q 'VA-API has no H.264/HEVC/AV1 encoder' "$BOX/doctor.out"
EXTRA=()
check "openvr ok" grep -q '\[ OK \] Steam/Proton' "$BOX/doctor.out"
check "capability ok" grep -q 'has cap_sys_admin' "$BOX/doctor.out"
check "uinput warning" grep -q 'uinput does not exist' "$BOX/doctor.out"
check "ports listed" grep -q 'UDP 39450' "$BOX/doctor.out"
mkdir -p "$ROOT/etc/ufw" && echo ENABLED=yes >"$ROOT/etc/ufw/ufw.conf"
doctor
check "ufw warning" grep -q 'ufw is enabled' "$BOX/doctor.out"
check "doctor changes nothing" runtime_is "$VRPATH" "$ENTRY"
# Doctor without getcap in PATH warns instead of falsely failing cap_sys_admin.
mkdir -p "$BOX/no-getcap" "$BOX/sbin-only"
for tool in "$FAKES"/*; do
    [ "$(basename "$tool")" = "getcap" ] && continue
    cp "$tool" "$BOX/no-getcap/"
done
for bin in /usr/bin/* /bin/*; do
    [ -e "$bin" ] || continue
    name=${bin##*/}
    [ "$name" = getcap ] && continue
    [ -e "$BOX/no-getcap/$name" ] || ln -s "$bin" "$BOX/no-getcap/$name"
done
cp "$FAKES/getcap" "$BOX/sbin-only/getcap"
EXTRA=(PATH="$BOX/no-getcap" SNAILXR_SBIN_DIRS="")
doctor
check "missing getcap warns" grep -q 'getcap not found' "$BOX/doctor.out"
check_not "missing getcap does not fail cap_sys_admin" grep -q 'lacks cap_sys_admin' "$BOX/doctor.out"
# Doctor finds getcap in sbin even when omitted from non-root PATH.
EXTRA=(PATH="$BOX/no-getcap" SNAILXR_SBIN_DIRS="$BOX/sbin-only")
doctor
check "getcap in sbin passes cap_sys_admin" grep -q 'has cap_sys_admin' "$BOX/doctor.out"
EXTRA=()

scenario "vrpathreg.sh without python3 or jq"
new_sandbox vrpathreg
NOPY_BIN=$BOX/nopy-bin
mkdir -p "$NOPY_BIN"
for tool in bash awk cat chmod cp dirname mkdir mktemp mv rm readlink realpath basename; do
    src=$(command -v "$tool" 2>/dev/null || true)
    [ -n "$src" ] && ln -sf "$src" "$NOPY_BIN/$tool"
done
vrp() {
    env -i HOME="$H" PATH="$NOPY_BIN" TMPDIR="$BOX/tmp" LANG=C.UTF-8 \
        "$DIST/vrpathreg.sh" "$@"
}
check_not "restricted PATH has no python3" env -i PATH="$NOPY_BIN" bash -c 'command -v python3'
check_not "restricted PATH has no jq" env -i PATH="$NOPY_BIN" bash -c 'command -v jq'
out=$(vrp show)
check "show reports <none> on fresh system" test "$(printf '%s\n' "$out" | head -n 1)" = "Runtime path: <none>"
check_not "show does not create vrpath file" test -e "$VRPATH"
check "addruntime SteamVR" vrp addruntime /opt/SteamVR
check "addruntime SnailXR with spaces" vrp addruntime "$H/my snailxr/openvr"
check "vrpath is valid JSON" json_ok "$VRPATH"
check "SnailXR first, SteamVR fallback" runtime_is "$VRPATH" "$H/my snailxr/openvr" /opt/SteamVR
cp "$VRPATH" "$BOX/before-idem"
check "addruntime with trailing slash is idempotent" vrp addruntime "$H/my snailxr/openvr/"
check "idempotent addruntime did not alter file" cmp "$VRPATH" "$BOX/before-idem"
check "setruntime replaces list" vrp setruntime /opt/ALVR/runtime
check "only ALVR listed" runtime_is "$VRPATH" /opt/ALVR/runtime
check "removeruntime empties list" vrp removeruntime /opt/ALVR/runtime
check "runtime list empty" runtime_is "$VRPATH"
DRV="$H/drivers/standable dir"
mkdir -p "$DRV"
printf '{\n   "name" : "standable"\n}\n' >"$DRV/driver.vrdrivermanifest"
check "adddriver works without python3" vrp adddriver "$DRV"
check "finddriver by manifest name" test "$(vrp finddriver standable)" = "$DRV"
check "removedriver resets external_drivers to null" vrp removedriver "$DRV"
check "external_drivers is null" json_key_is "$VRPATH" external_drivers null
check_not "finddriver fails after removal" vrp finddriver standable
# Symlinked openvrpaths.vrpath preserves symlink and edits target.
mv "$VRPATH" "$BOX/real.vrpath"
ln -s "$BOX/real.vrpath" "$VRPATH"
check "addruntime follows symlink" vrp addruntime /opt/WiVRn
check "symlink preserved" test -L "$VRPATH"
check "symlink target updated" runtime_is "$BOX/real.vrpath" /opt/WiVRn
# Corrupt JSON is rejected and untouched.
printf '{broken json\n' >"$BOX/real.vrpath"
cp "$BOX/real.vrpath" "$BOX/broken.orig"
check_not "corrupt JSON rejected" vrp addruntime /opt/SnailXR
check "corrupt JSON untouched" cmp "$BOX/real.vrpath" "$BOX/broken.orig"

scenario "systemd service vs Hub autostart conflict"
new_sandbox svc_conflict
mkdir -p "$H/.config/autostart"
cat >"$H/.config/autostart/snailxr-hub.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=SnailXR Server
Exec=snailxr-hub
EOF
check "install --enable succeeds with warning" install_p "$P1" --enable
check "install warns about port conflict" grep -q '39450-39452' "$BOX/install.out"
check "install skips enabling snailxr.service" grep -q "skipping 'systemctl --user enable --now snailxr.service'" "$BOX/install.out"
check_not "systemctl enable not invoked on conflict" grep -q 'enable --now snailxr.service' "$LOG"
# Doctor detects conflict when both snailxr.service and Hub desktop autostart are active/enabled.
: >"$BOX/state/enabled.snailxr.service"
doctor
check "doctor warns on service vs desktop conflict" grep -q 'conflict: snailxr.service and SnailXR Server autostart (snailxr-hub.desktop)' "$BOX/doctor.out"
check "doctor mentions ports 39450-39452" grep -q '39450-39452' "$BOX/doctor.out"
# Doctor detects dual Hub autostart (snailxr-hub.service + snailxr-hub.desktop).
mkdir -p "$H/.config/systemd/user"
: >"$H/.config/systemd/user/snailxr-hub.service"
: >"$BOX/state/enabled.snailxr-hub.service"
doctor
check "doctor warns on dual Hub autostart" grep -q 'both snailxr-hub.service and snailxr-hub.desktop are enabled' "$BOX/doctor.out"
# Hidden=true disables XDG desktop autostart so install --enable proceeds when hub service is also off.
rm -f "$BOX/state/enabled.snailxr-hub.service" "$BOX/state/enabled.snailxr.service"
printf 'Hidden=true\n' >>"$H/.config/autostart/snailxr-hub.desktop"
: >"$LOG"
check "install --enable proceeds when desktop autostart is Hidden" install_p "$P1" --enable
check "systemctl enable runs without conflict" grep -q 'enable --now snailxr.service' "$LOG"

scenario "systemd default.target migration and capture unit ordering"
new_sandbox svc_migration
check "install with capture writes capture unit" install_p "$P1" --with-capture --yes
check "capture unit orders after graphical-session.target" grep -qx 'After=graphical-session.target' "$H/.config/systemd/user/snailxr-capture.service"
mkdir -p "$H/.config/systemd/user/default.target.wants"
ln -s "../snailxr.service" "$H/.config/systemd/user/default.target.wants/snailxr.service"
ln -s "../snailxr-hub.service" "$H/.config/systemd/user/default.target.wants/snailxr-hub.service"
doctor
check "doctor warns on snailxr.service under default.target" grep -q 'snailxr.service is still enabled under default.target' "$BOX/doctor.out"
check "doctor warns on snailxr-hub.service under default.target" grep -q 'snailxr-hub.service is still enabled under default.target' "$BOX/doctor.out"
: >"$LOG"
check "upgrade migrates snailxr.service off default.target" install_p "$P2"
check "install runs reenable to drop default.target link" grep -q 'systemctl --user reenable snailxr.service' "$LOG"
check "install logs default.target migration" grep -q 'Migrated snailxr.service from default.target to graphical-session.target' "$BOX/install.out"
: >"$LOG"
check "install --enable also migrates via reenable + start" install_p "$P2" --enable
check "install --enable runs reenable" grep -q 'systemctl --user reenable snailxr.service' "$LOG"
check "install --enable starts migrated service" grep -q 'systemctl --user start snailxr.service' "$LOG"

scenario "competing VR runtimes detection (ALVR, WiVRn, Envision, SteamVR)"
new_sandbox competing_vr
for pair in "ALVR:/opt/alvr/runtime" "WiVRn:/usr/share/wivrn/openvr" "Envision:/opt/envision/runtime" "SteamVR:/opt/SteamVR"; do
    rt_name=${pair%%:*}
    rt_path=${pair#*:}
    rm -rf "$DATA" "$H/.config/openvr"
    steamvr_file "$VRPATH" "$rt_path"
    check "install over $rt_name succeeds" install_p "$P1"
    check "install notes competing $rt_name" grep -q "competing VR runtime $rt_name" "$BOX/install.out"
    doctor
    check "doctor notes $rt_name fallback" grep -q "competing VR runtime $rt_name is also listed as fallback" "$BOX/doctor.out"
    # Simulate competing runtime reclaiming first spot.
    steamvr_file "$VRPATH" "$rt_path"
    doctor
    check "doctor fails when $rt_name is active" grep -q "competing VR runtime $rt_name is active" "$BOX/doctor.out"
done

scenario "ldd and glibc checks for hub, standable-host, spout-bridge, and openxr"
new_sandbox bin_checks
for bin in bin/snailxr-hub bin/snail-standable-host bin/snail-spout-bridge openxr/libsnailxr_openxr.so; do
    EXTRA=(FAKE_LDD_TARGET="$bin" FAKE_LDD_MISSING="libmissing_test.so.1")
    check_not "install rejects missing lib in $bin" install_p "$P1"
    check "install names $bin on missing lib" grep -q "$bin cannot load: libmissing_test.so.1" "$BOX/install.out"
done
EXTRA=()
check "install healthy payload for doctor bin checks" install_p "$P1"
for bin in bin/snailxr-hub bin/snail-standable-host bin/snail-spout-bridge openxr/libsnailxr_openxr.so; do
    EXTRA=(FAKE_LDD_TARGET="$bin" FAKE_LDD_MISSING="libmissing_test.so.1")
    doctor
    check "doctor fails on missing lib in $bin" grep -q "$bin cannot load: libmissing_test.so.1" "$BOX/doctor.out"
done
# glibc checks for hub (2.38), standable_host (2.39), spout_bridge (2.40).
EXTRA=(FAKE_GLIBC=2.37)
doctor
check "doctor flags hub glibc" grep -q 'hub needs glibc 2.38' "$BOX/doctor.out"
check "doctor flags standable_host glibc" grep -q 'standable_host needs glibc 2.39' "$BOX/doctor.out"
check "doctor flags spout_bridge glibc" grep -q 'spout_bridge needs glibc 2.40' "$BOX/doctor.out"
EXTRA=()

scenario "OpenXR runtime manifest and --register-openxr"
new_sandbox openxr "home of openxr"
OXR_MANIFEST=$DATA/current/openxr/snailxr_openxr.json
OXR_LIB=$DATA/current/openxr/libsnailxr_openxr.so
OXR_ACTIVE=$H/.config/openxr/1/active_runtime.json
check "default install succeeds" install_p "$P1"
check "openxr library installed" test -x "$OXR_LIB"
check "openxr manifest generated" test -f "$OXR_MANIFEST"
check "openxr manifest is valid JSON" json_ok "$OXR_MANIFEST"
check "openxr manifest points to current lib" python3 -I -c 'import json,sys
d = json.load(open(sys.argv[1]))
sys.exit(0 if d["runtime"]["library_path"] == sys.argv[2] else 1)' "$OXR_MANIFEST" "$OXR_LIB"
check_not "default install does not touch active_runtime.json" test -e "$OXR_ACTIVE"
doctor
check "doctor reports openxr manifest ready" grep -q '\[ OK \] OpenXR manifest ready:' "$BOX/doctor.out"
check "uninstall succeeds" uninstall
check_not "data removed" test -e "$DATA"
# Opt-in --register-openxr over an existing symlink preserves target and restores symlink.
mkdir -p "$BOX/sys-openxr" "$(dirname "$OXR_ACTIVE")"
printf '{"runtime":{"name":"OtherXR"}}\n' >"$BOX/sys-openxr/other.json"
cp "$BOX/sys-openxr/other.json" "$BOX/other.orig"
ln -s "$BOX/sys-openxr/other.json" "$OXR_ACTIVE"
check "install --register-openxr succeeds" install_p "$P1" --register-openxr
check "active_runtime is no longer symlink" test ! -L "$OXR_ACTIVE"
check "active_runtime is valid JSON" json_ok "$OXR_ACTIVE"
check "symlink target was not overwritten" cmp "$BOX/sys-openxr/other.json" "$BOX/other.orig"
doctor
check "doctor reports SnailXR active OpenXR" grep -q '\[ OK \] active user OpenXR runtime: SnailXR' "$BOX/doctor.out"
check "uninstall restores symlink" uninstall
check "active_runtime is symlink again" test -L "$OXR_ACTIVE"
check "symlink target matches original" test "$(readlink "$OXR_ACTIVE")" = "$BOX/sys-openxr/other.json"
# If another runtime overwrites active_runtime.json after install, uninstall leaves it alone.
rm -f "$OXR_ACTIVE"
check "install --register-openxr fresh" install_p "$P1" --register-openxr
check "active_runtime created" test -f "$OXR_ACTIVE"
printf '{"runtime":{"name":"WiVRn"}}\n' >"$OXR_ACTIVE"
cp "$OXR_ACTIVE" "$BOX/wivrn.json"
check "uninstall succeeds" uninstall
check "other runtime left untouched" cmp "$OXR_ACTIVE" "$BOX/wivrn.json"

# --- real tarball -------------------------------------------------------------

if [ -n "${SNAILXR_TEST_BIN_DIR:-}" ]; then
    scenario "package.sh with real binaries"
    new_sandbox package
    for out in a b; do
        check "package $out" "$DIST/package.sh" --version 0.1.0-alpha.1 \
            --bin-dir "$SNAILXR_TEST_BIN_DIR" --out "$BOX/$out" --allow-missing-notices
    done
    tarball=snailxr-0.1.0-alpha.1-linux-x86_64.tar.gz
    check "reproducible" cmp "$BOX/a/$tarball" "$BOX/b/$tarball"
    check "checksum verifies" sh -c "cd '$BOX/a' && sha256sum -c '$tarball.sha256'"
    check_not "version with v rejected" "$DIST/package.sh" --version v1.0.0 \
        --bin-dir "$SNAILXR_TEST_BIN_DIR" --out "$BOX/c" --allow-missing-notices
    mkdir -p "$BOX/x"
    check "extracts" tar -xzf "$BOX/a/$tarball" -C "$BOX/x"
    root=$BOX/x/snailxr-0.1.0-alpha.1
    for item in bin/snail-server bin/snail-capture bin/snail-standable-host bin/snailxr-hub \
        snailxr-server.desktop snailxr-server.svg snailxr-server.png \
        openvr/bin/linux64/vrclient.so openvr/bin/vrpathreg.sh \
        openvr/bin/version.txt install.sh uninstall.sh snailxr-doctor lib/common.sh \
        snailxr.service snailxr-capture.service LICENSE-MIT LICENSE-APACHE INSTALL.md \
        INSTALL.es.md VERSION release-info; do
        check "tarball has $item" test -f "$root/$item"
    done
    check "only one root" test "$(tar -tzf "$BOX/a/$tarball" | cut -d/ -f1 | sort -u)" = snailxr-0.1.0-alpha.1
    # Real ldd and glibc for the real binaries.
    mkdir -p "$BOX/fakes"
    cp "$FAKES"/{systemctl,sudo,flatpak,pactl} "$BOX/fakes/"
    EXTRA=(PATH="$BOX/fakes:/usr/bin:/bin")
    check "real install" install_p "$root"
    check "real helper runs" run "$DATA/current/bin/snail-capture" help
    check "real doctor runs" sh -c "[ -x '$H/.local/bin/snailxr-doctor' ]"
    doctor
    check "doctor sees the registration" grep -q '\[ OK \] Steam/Proton' "$BOX/doctor.out"
    check "real uninstall" uninstall
    check_not "data removed" test -e "$DATA"

    if [ -n "${SNAILXR_TEST_RUNTIME:-}" ]; then
        scenario "appimage.sh with real binaries"
        new_sandbox appimage
        for out in a b; do
            check "appimage $out" "$DIST/appimage.sh" --runtime "$SNAILXR_TEST_RUNTIME" \
                --tarball "$T/box/package/a/$tarball" --out "$BOX/$out"
        done
        image=SnailXR_Server-0.1.0-alpha.1-x86_64.AppImage
        check "reproducible" cmp "$BOX/a/$image" "$BOX/b/$image"
        check "checksum verifies" sh -c "cd '$BOX/a' && sha256sum -c '$image.sha256'"
        check "opens" run "$BOX/a/$image" --appimage-extract-and-run --help
        check_not "another runtime rejected" "$DIST/appimage.sh" --runtime /bin/true \
            --tarball "$T/box/package/a/$tarball" --out "$BOX/c"
    fi
fi

echo
echo "$PASSED checks passed, $FAILED failed"
[ "$FAILED" -eq 0 ]
