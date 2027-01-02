#!/usr/bin/env bash
# SnailXR: installs the PC side from the release tarball, for the current user.
# Undo with uninstall.sh (installed as snailxr-uninstall).
set -euo pipefail
umask 022

SOURCE_DIR=$(cd "$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")" && pwd)
# shellcheck source=lib/common.sh
. "$SOURCE_DIR/lib/common.sh"

usage() {
    cat <<'EOF'
Usage: ./install.sh [options]

Installs SnailXR for the current user (no root). Safe to run again, and the way
to update: unpack the new release and run its install.sh.

  --enable             start the server now and at every login (systemd --user)
  --no-service         do not install the systemd user unit
  --no-desktop         do not add SnailXR Server to the applications menu
  --no-openvr          do not register the OpenVR runtime
  --no-flatpak-steam   leave Steam from Flathub alone
  --register-openxr    also set SnailXR as the user's active OpenXR runtime
                       (~/.config/openxr/1/active_runtime.json; reversible on
                       uninstall). Without this flag, SnailXR still installs
                       its OpenXR manifest for per-app use via XR_RUNTIME_JSON
  --register-only      only (re)register the OpenVR runtime (and OpenXR with
                       --register-openxr), e.g. after SteamVR took it back

Optional parts that need root (sudo is used only for these, and the exact
commands are shown first):
  --with-capture       desktop capture helper with cap_sys_admin (see the PC
                       monitor inside VR)
  --with-uinput-rule   let your user inject mouse and keyboard through
                       /dev/uinput (control the PC from VR)
  --with-standable-ports
                       reserve the TCP ports of Standable FBE, so that no other
                       program is given them by chance

  --yes                do not ask before running the root commands
  --skip-checks        install even if the system requirement checks fail
  -h, --help
EOF
}

ENABLE=0
SERVICE=1
DESKTOP=1
OPENVR=1
FLATPAK=1
REGISTER_OPENXR=0
REGISTER_ONLY=0
WITH_CAPTURE=0
WITH_UINPUT=0
WITH_STANDABLE_PORTS=0
ASSUME_YES=0
SKIP_CHECKS=0

parse_arguments() {
    local argument
    for argument in "$@"; do
        case "$argument" in
            --enable) ENABLE=1 ;;
            --no-service) SERVICE=0 ;;
            --no-desktop) DESKTOP=0 ;;
            --no-openvr) OPENVR=0 ;;
            --no-flatpak-steam) FLATPAK=0 ;;
            --register-openxr) REGISTER_OPENXR=1 ;;
            --register-only) REGISTER_ONLY=1 ;;
            --with-capture) WITH_CAPTURE=1 ;;
            --with-uinput-rule) WITH_UINPUT=1 ;;
            --with-standable-ports) WITH_STANDABLE_PORTS=1 ;;
            --yes | -y) ASSUME_YES=1 ;;
            --skip-checks) SKIP_CHECKS=1 ;;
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
    if [ "$ENABLE" -eq 1 ] && [ "$SERVICE" -eq 0 ]; then
        sx_die "--enable and --no-service contradict each other"
    fi
}

check_payload() {
    local path
    for path in VERSION bin/snail-server bin/snail-capture openvr/bin/linux64/vrclient.so \
        openvr/bin/version.txt uninstall.sh snailxr-doctor lib/common.sh \
        snailxr.service snailxr-capture.service; do
        [ -e "$SOURCE_DIR/$path" ] ||
            sx_die "$SOURCE_DIR/$path is missing: run install.sh from the unpacked release tarball"
    done
    VERSION=$(head -n 1 "$SOURCE_DIR/VERSION")
    case "$VERSION" in
        "" | .* | */* | *[[:space:]]*) sx_die "invalid VERSION file: '$VERSION'" ;;
    esac
}

check_system() {
    local failed=0 glibc needed key binary missing
    [ "$(uname -m)" = x86_64 ] || {
        sx_warn "only x86_64 is supported (this is $(uname -m))"
        failed=1
    }

    glibc=$(sx_host_glibc)
    if [ -z "$glibc" ]; then
        sx_warn "cannot detect glibc (musl distributions are not supported)"
        failed=1
    else
        for key in glibc_server glibc_capture glibc_hub glibc_standable_host glibc_spout_bridge glibc_vrclient glibc_openxr; do
            needed=$(sx_release_value "$SOURCE_DIR/release-info" "$key")
            [ -n "$needed" ] || continue
            if ! sx_version_ge "$glibc" "$needed"; then
                sx_warn "this build needs glibc $needed or newer (${key#glibc_}); this system has $glibc"
                failed=1
            fi
        done
    fi

    for binary in bin/snail-server bin/snail-capture bin/snailxr-hub \
        bin/snail-standable-host bin/snail-spout-bridge openvr/bin/linux64/vrclient.so \
        openxr/libsnailxr_openxr.so; do
        [ -e "$SOURCE_DIR/$binary" ] || continue
        missing=$(sx_missing_libs "$SOURCE_DIR/$binary")
        if [ -n "$missing" ]; then
            sx_warn "$binary cannot load: $(printf '%s' "$missing" | tr '\n' ' ')"
            case "$missing" in
                *libva*)
                    sx_info "  install libva: Arch 'libva', Debian/Ubuntu 'libva2 libva-drm2', Fedora 'libva'" >&2
                    ;;
            esac
            failed=1
        fi
    done

    sx_has_lib libvulkan.so.1 ||
        sx_warn "libvulkan.so.1 not found: install the Vulkan loader and your GPU's Vulkan driver"
    sx_have pactl ||
        sx_warn "pactl not found: no audio or microphone (Arch 'libpulse', Debian/Ubuntu 'pulseaudio-utils', Fedora 'pulseaudio-utils')"
    sx_has_lib libpulse-simple.so.0 ||
        sx_warn "libpulse-simple.so.0 not found: no audio or microphone (Debian/Ubuntu 'libpulse0')"
    compgen -G "$SX_DEV/dri/renderD*" >/dev/null ||
        sx_warn "no $SX_DEV/dri/renderD* device: there is no usable GPU for video encoding"

    if [ "$failed" -ne 0 ]; then
        [ "$SKIP_CHECKS" -eq 1 ] || sx_die "system requirements not met (use --skip-checks to install anyway)"
        sx_warn "continuing because of --skip-checks"
    fi
}

install_version() {
    local versions=$SX_DATA/versions stage item old
    stage=$versions/.staging.$$
    mkdir -p "$versions" "$SX_STATE"
    rm -rf "$stage"
    mkdir -p "$stage"
    for item in bin openvr openxr lib obs install.sh uninstall.sh snailxr-doctor snailxr-zink snailxr.service \
        snailxr-capture.service snailxr-server.desktop snailxr-server.svg snailxr-server.png \
        VERSION release-info LICENSE-MIT LICENSE-APACHE \
        THIRD_PARTY_NOTICES.md INSTALL.md INSTALL.es.md; do
        if [ -e "$SOURCE_DIR/$item" ]; then
            cp -RL "$SOURCE_DIR/$item" "$stage/"
        fi
    done
    chmod 0755 "$stage/bin/snail-server" "$stage/bin/snail-capture" \
        "$stage/openvr/bin/linux64/vrclient.so" "$stage/install.sh" "$stage/uninstall.sh" \
        "$stage/snailxr-doctor"
    # Releases before the app did not have it.
    [ ! -e "$stage/snailxr-zink" ] || chmod 0755 "$stage/snailxr-zink"
    [ ! -e "$stage/bin/snailxr-hub" ] || chmod 0755 "$stage/bin/snailxr-hub"
    [ ! -e "$stage/bin/snail-standable-host" ] || chmod 0755 "$stage/bin/snail-standable-host"
    [ ! -e "$stage/openvr/bin/vrpathreg.sh" ] || chmod 0755 "$stage/openvr/bin/vrpathreg.sh"
    [ ! -e "$stage/bin/snail-spout-bridge" ] || chmod 0755 "$stage/bin/snail-spout-bridge"
    if [ -e "$stage/openxr/libsnailxr_openxr.so" ]; then
        chmod 0755 "$stage/openxr/libsnailxr_openxr.so"
        sx_openxr_write_manifest "$stage/openxr/snailxr_openxr.json" "$SX_OPENXR_LIB" ||
            sx_die "could not generate $stage/openxr/snailxr_openxr.json"
    fi

    # A running server or game keeps the old files open; only names change.
    if [ -e "$versions/$VERSION" ]; then
        mv "$versions/$VERSION" "$versions/.old.$$"
    fi
    mv "$stage" "$versions/$VERSION"
    rm -rf "$versions/.old.$$"
    ln -sfn "versions/$VERSION" "$SX_DATA/.current.$$"
    mv -Tf "$SX_DATA/.current.$$" "$SX_DATA/current"
    for old in "$versions"/*; do
        [ "$old" = "$versions/$VERSION" ] && continue
        [ -d "$old" ] && rm -rf "$old"
    done
    sx_info "Installed SnailXR $VERSION in $SX_DATA/versions/$VERSION"
}

link_command() {
    local name=$1 target=$2 link=$SX_BIN/$1
    if [ -L "$link" ]; then
        case "$(readlink "$link")" in
            "$SX_DATA"/*) ;;
            *)
                sx_warn "$link points elsewhere; not replaced (use $target)"
                return 0
                ;;
        esac
    elif [ -e "$link" ]; then
        sx_warn "$link already exists; not replaced (use $target)"
        return 0
    fi
    ln -sfn "$target" "$link"
}

install_commands() {
    mkdir -p "$SX_BIN"
    link_command snail-server "$SX_DATA/current/bin/snail-server"
    link_command snailxr-doctor "$SX_DATA/current/snailxr-doctor"
    if [ -x "$SX_DATA/current/snailxr-zink" ]; then
        link_command snailxr-zink "$SX_DATA/current/snailxr-zink"
    fi
    link_command snailxr-uninstall "$SX_DATA/current/uninstall.sh"
    case ":${PATH}:" in
        *":$SX_BIN:"*) ;;
        *) sx_info "note: $SX_BIN is not in PATH; use full paths or add it to your shell profile" ;;
    esac
}

# The entry of SnailXR Server in the applications menu, and its icon.
install_desktop() {
    local hub=$SX_DATA/current/bin/snailxr-hub line temporary quoted
    [ -x "$hub" ] && [ -f "$SOURCE_DIR/snailxr-server.desktop" ] || return 0
    if [ -e "$SX_MENU_ENTRY" ] && ! grep -q "$SX_MARKER" "$SX_MENU_ENTRY"; then
        sx_warn "$SX_MENU_ENTRY was not written by this installer; not replaced"
        return 0
    fi
    quoted=${hub//%/%%}
    quoted=${quoted//\`/\\\\\`}
    quoted=${quoted//\$/\\\\\$}
    temporary=$(mktemp)
    while IFS= read -r line || [ -n "$line" ]; do
        case "$line" in
            Exec=*) printf 'Exec="%s"\n' "$quoted" ;;
            *) printf '%s\n' "$line" ;;
        esac
    done <"$SOURCE_DIR/snailxr-server.desktop" >"$temporary"
    printf '# %s\n' "$SX_MARKER" >>"$temporary"
    if mkdir -p "$(dirname "$SX_MENU_ENTRY")" "$(dirname "$SX_ICON_SVG")" "$(dirname "$SX_ICON_PNG")" &&
        cp -f "$SOURCE_DIR/snailxr-server.svg" "$SX_ICON_SVG" &&
        cp -f "$SOURCE_DIR/snailxr-server.png" "$SX_ICON_PNG" &&
        sx_replace_file "$temporary" "$SX_MENU_ENTRY"; then
        sx_info "SnailXR Server is in the applications menu ($hub)"
    else
        sx_warn "could not add SnailXR Server to the applications menu"
    fi
    rm -f "$temporary"
}

# Quoting for a path inside ExecStart= / EnvironmentFile=.
systemd_escape() {
    local text=$1
    text=${text//%/%%}
    printf '%s' "$text"
}

# write_unit NAME EXEC_PATH
write_unit() {
    local name=$1 exec_path=$2 unit=$SX_UNIT_DIR/$1 line temporary arguments quoted
    if [ -e "$unit" ] && ! grep -q "$SX_MARKER" "$unit"; then
        sx_warn "$unit was not written by this installer; not replaced"
        return 1
    fi
    mkdir -p "$SX_UNIT_DIR" || return 1
    quoted=$(systemd_escape "$exec_path")
    quoted=${quoted//\$/\$\$}
    temporary=$(mktemp)
    while IFS= read -r line || [ -n "$line" ]; do
        case "$line" in
            ExecStart=*)
                arguments=${line#*\" }
                printf 'ExecStart="%s" %s\n' "$quoted" "$arguments"
                ;;
            EnvironmentFile=*)
                printf 'EnvironmentFile=-%s/service.env\n' "$(systemd_escape "$SX_CONFIG")"
                ;;
            *) printf '%s\n' "$line" ;;
        esac
    done <"$SOURCE_DIR/$name" >"$temporary"
    sx_replace_file "$temporary" "$unit" || {
        rm -f "$temporary"
        return 1
    }
    rm -f "$temporary"
}

systemd_user() {
    sx_have systemctl && systemctl --user "$@"
}

reload_units() {
    systemd_user daemon-reload >/dev/null 2>&1 ||
        sx_warn "systemctl --user is not available here; run the server with: $SX_DATA/current/bin/snail-server serve"
}

install_service() {
    local hub_sources hub_list had_default_wants=0
    if [ -L "$SX_UNIT_DIR/default.target.wants/snailxr.service" ]; then
        had_default_wants=1
    fi
    write_unit snailxr.service "$SX_DATA/current/bin/snail-server" || return 0
    reload_units
    sx_info "Installed the user unit snailxr.service"
    hub_sources=$(sx_hub_autostart_sources || true)
    hub_list=$(printf '%s\n' "$hub_sources" | awk 'NF { out = (out == "" ? $0 : out ", " $0) } END { print out }')
    if [ "$ENABLE" -eq 1 ]; then
        if [ -n "$hub_list" ]; then
            sx_warn "conflict: SnailXR Server autostart ($hub_list) is already configured and would fight with snailxr.service over UDP/TCP ports 39450-39452"
            sx_warn "skipping 'systemctl --user enable --now snailxr.service' so both are not enabled at once"
            sx_info "  for headless snailxr.service: disable Hub autostart ($SX_DATA/current/bin/snailxr-hub autostart disable), then run: systemctl --user enable --now snailxr.service"
            sx_info "  for desktop SnailXR Server: keep snailxr.service disabled"
        elif [ "$had_default_wants" -eq 1 ] || sx_systemd_unit_enabled snailxr.service; then
            if systemd_user reenable snailxr.service && systemd_user start snailxr.service; then
                sx_info "Server enabled and started (logs: journalctl --user -u snailxr -f)"
            else
                sx_warn "could not enable snailxr.service"
            fi
        elif systemd_user enable --now snailxr.service; then
            sx_info "Server enabled and started (logs: journalctl --user -u snailxr -f)"
        else
            sx_warn "could not enable snailxr.service"
        fi
    else
        if [ "$had_default_wants" -eq 1 ]; then
            # Older releases installed snailxr.service under default.target;
            # reenable drops that symlink so linger never starts it before the
            # display manager.
            if systemd_user reenable snailxr.service >/dev/null 2>&1; then
                sx_info "Migrated snailxr.service from default.target to graphical-session.target"
            else
                sx_warn "could not migrate snailxr.service off default.target; run: systemctl --user reenable snailxr.service"
            fi
        fi
        if [ -n "$hub_list" ] && { sx_systemd_unit_enabled snailxr.service || sx_systemd_unit_active snailxr.service; }; then
            sx_warn "conflict: both snailxr.service and SnailXR Server autostart ($hub_list) are enabled/active and will fight over UDP/TCP ports 39450-39452"
            sx_info "  for desktop SnailXR Server: systemctl --user disable --now snailxr.service   (or: $SX_DATA/current/bin/snailxr-hub autostart fix-conflicts)"
            sx_info "  for headless snailxr.service: $SX_DATA/current/bin/snailxr-hub autostart disable"
        fi
    fi
    if systemd_user is-active --quiet snailxr.service 2>/dev/null; then
        sx_info "If the server was already running, restart it to use this version: systemctl --user restart snailxr"
    fi
}

setup_flatpak_steam() {
    local state=$SX_STATE/flatpak-override directory
    local -a directories=("$SX_DATA")
    [ "$SX_IPC_DIR" = "$SX_DATA/run" ] || directories+=("$SX_IPC_DIR")

    sx_info "Steam from Flathub detected (experimental, never tested with SnailXR):"
    sx_vr_register "$SX_FLATPAK_HOME/.config/openvr/openvrpaths.vrpath" flatpak "$SX_RUNTIME_ENTRY" || true
    if [ -f "$SX_FLATPAK_HOME/config/openvr/openvrpaths.vrpath" ]; then
        sx_vr_register "$SX_FLATPAK_HOME/config/openvr/openvrpaths.vrpath" flatpak-config "$SX_RUNTIME_ENTRY" || true
    fi

    if ! sx_have flatpak; then
        sx_warn "flatpak command not found; Flatpak Steam cannot see $SX_DATA"
        return 0
    fi
    mkdir -p "$state"
    if [ ! -e "$state/original" ] && [ ! -e "$state/absent" ]; then
        if [ -f "$SX_FLATPAK_OVERRIDE" ]; then
            cp "$SX_FLATPAK_OVERRIDE" "$state/original"
        else
            : >"$state/absent"
        fi
    elif [ -e "$state/written" ] && [ -f "$SX_FLATPAK_OVERRIDE" ]; then
        if ! cmp -s "$SX_FLATPAK_OVERRIDE" "$state/written" &&
            { [ ! -f "$state/original" ] || ! cmp -s "$SX_FLATPAK_OVERRIDE" "$state/original"; }; then
            : >"$state/diverged"
        fi
    fi
    : >"$state/directories"
    mkdir -p "$SX_IPC_DIR"
    chmod 0700 "$SX_IPC_DIR"
    for directory in "${directories[@]}"; do
        if flatpak override --user "--filesystem=$directory" "$SX_FLATPAK_STEAM"; then
            printf '%s\n' "$directory" >>"$state/directories"
            sx_info "  allowed Flatpak Steam to access $directory"
        else
            sx_warn "flatpak override failed for $directory"
        fi
    done
    if [ -f "$SX_FLATPAK_OVERRIDE" ]; then
        cp "$SX_FLATPAK_OVERRIDE" "$state/written"
    fi
    sx_info "  restart Steam for this to take effect"
}

register_openvr() {
    sx_info "OpenVR runtime: $SX_RUNTIME_ENTRY"
    sx_vr_register "$SX_OPENVR_FILE" native "$SX_RUNTIME_ENTRY" || OPENVR_FAILED=1
    if [ "$FLATPAK" -eq 1 ] && sx_flatpak_steam_present; then
        setup_flatpak_steam
    fi
}

register_openxr() {
    if [ ! -f "$SX_OPENXR_MANIFEST" ]; then
        sx_warn "OpenXR runtime manifest is not present in this installation ($SX_OPENXR_MANIFEST)"
        OPENVR_FAILED=1
        return 0
    fi
    sx_info "OpenXR runtime: $SX_OPENXR_MANIFEST"
    sx_openxr_register "$SX_OPENXR_MANIFEST" || OPENVR_FAILED=1
}

# confirm_root DESCRIPTION: the commands were just printed.
confirm_root() {
    local answer
    [ "$ASSUME_YES" -eq 1 ] && return 0
    if [ ! -t 0 ]; then
        sx_warn "not a terminal: pass --yes to $1 without asking"
        return 1
    fi
    printf 'Run these commands? [y/N] '
    read -r answer || return 1
    case "$answer" in
        y | Y | yes) return 0 ;;
        *) return 1 ;;
    esac
}

run_shown() {
    local command
    for command in "$@"; do
        printf '  %s\n' "$command"
    done
}

install_capture() {
    local prefix=$SX_CAPTURE_PREFIX source=$SX_DATA/current/bin/snail-capture setcap_cmd
    if ! sx_have sudo; then
        sx_warn "'sudo' not found; capture helper not installed"
        return 1
    fi
    if sx_have setcap; then
        setcap_cmd=setcap
    elif ! setcap_cmd=$(sx_find_sbin setcap); then
        sx_warn "'setcap' not found (setcap comes with libcap / libcap2-bin); capture helper not installed"
        return 1
    fi
    sx_info ""
    sx_info "Desktop capture helper. It gets cap_sys_admin, which is a broad capability:"
    sx_info "it only reads scanout buffers and only accepts processes of your own user."
    sx_info "Commands:"
    run_shown \
        "sudo install -d -o root -g root -m 0755 $prefix" \
        "sudo install -o root -g root -m 0755 $source $prefix/snail-capture" \
        "sudo $setcap_cmd cap_sys_admin+ep $prefix/snail-capture"
    confirm_root "install the capture helper" || {
        sx_info "Capture helper skipped."
        return 1
    }
    sudo install -d -o root -g root -m 0755 "$prefix" || return 1
    # Recorded before the file exists, so an interrupted install can be undone.
    printf '%s\n' "$prefix" >"$SX_STATE/root-capture"
    sudo install -o root -g root -m 0755 "$source" "$prefix/snail-capture" || return 1
    sudo "$setcap_cmd" cap_sys_admin+ep "$prefix/snail-capture" || return 1
    sx_info "Capture helper installed in $prefix/snail-capture"

    if [ "$SERVICE" -eq 1 ] && write_unit snailxr-capture.service "$prefix/snail-capture"; then
        reload_units
        # Enabled as a dependency of snailxr.service: it starts and stops with it.
        systemd_user enable snailxr-capture.service >/dev/null 2>&1 ||
            sx_warn "could not enable snailxr-capture.service"
        if systemd_user is-active --quiet snailxr.service 2>/dev/null; then
            systemd_user restart snailxr-capture.service ||
                sx_warn "could not start snailxr-capture.service"
        fi
    else
        sx_info "Run it next to the server with: $prefix/snail-capture serve"
    fi
}

install_uinput_rule() {
    local temporary status=0
    if ! sx_have sudo; then
        sx_warn "'sudo' not found; uinput rule not installed"
        return 1
    fi
    if [ -w "$SX_DEV/uinput" ] && [ ! -e "$SX_UDEV_RULE" ]; then
        sx_info "note: your user can already write $SX_DEV/uinput; the rule may be unnecessary"
    fi
    temporary=$(mktemp -d)
    cat >"$temporary/rule" <<EOF
# $SX_MARKER: lets the user of the active session create virtual input devices.
KERNEL=="uinput", SUBSYSTEM=="misc", TAG+="uaccess", OPTIONS+="static_node=uinput"
EOF
    cat >"$temporary/modules" <<EOF
# $SX_MARKER
uinput
EOF
    chmod 0644 "$temporary/rule" "$temporary/modules"
    sx_info ""
    sx_info "uinput access. Afterwards ANY program of the logged-in user can inject"
    sx_info "keyboard and mouse input. Rule:"
    sed 's/^/    /' "$temporary/rule"
    sx_info "Commands:"
    run_shown \
        "sudo install -D -m 0644 <rule above> $SX_UDEV_RULE" \
        "sudo install -D -m 0644 <'uinput'> $SX_MODULES_CONF" \
        "sudo modprobe uinput" \
        "sudo udevadm control --reload-rules" \
        "sudo udevadm trigger --subsystem-match=misc --sysname-match=uinput"
    if confirm_root "install the uinput rule"; then
        : >"$SX_STATE/root-uinput"
        sudo install -D -m 0644 "$temporary/rule" "$SX_UDEV_RULE" &&
            sudo install -D -m 0644 "$temporary/modules" "$SX_MODULES_CONF" || status=1
        if [ "$status" -eq 0 ]; then
            sudo modprobe uinput || sx_warn "modprobe uinput failed (it may be built into the kernel)"
            sudo udevadm control --reload-rules &&
                sudo udevadm trigger --subsystem-match=misc --sysname-match=uinput ||
                sx_warn "udev did not reload; reboot to apply the rule"
            sx_info "uinput rule installed (log out and in if the doctor still cannot write /dev/uinput)"
        fi
    else
        sx_info "uinput rule skipped."
        status=1
    fi
    rm -rf "$temporary"
    return "$status"
}

install_standable_ports() {
    local temporary reserved sysctl_cmd status=0
    if sx_standable_ports_reserved; then
        sx_info "Standable ports $SX_STANDABLE_PORTS are already reserved."
        return 0
    fi
    if ! sx_have sudo; then
        sx_warn "'sudo' not found; Standable ports not reserved"
        return 1
    fi
    if ! sysctl_cmd=$(sx_find_sbin sysctl); then
        sx_warn "'sysctl' not found (it comes with procps); Standable ports not reserved"
        return 1
    fi
    # The setting is one list for the whole system: merge and deduplicate with what is already there.
    reserved=$(sx_merge_port_ranges "$(cat "$SX_RESERVED_PORTS" 2>/dev/null || true)" "$SX_STANDABLE_PORTS")
    temporary=$(mktemp -d)
    cat >"$temporary/ports" <<EOF
# $SX_MARKER: keeps Standable FBE's fixed ports out of the ephemeral range.
net.ipv4.ip_local_reserved_ports = $reserved
EOF
    chmod 0644 "$temporary/ports"
    sx_info ""
    sx_info "Standable ports. Programs that ask for a specific port are not affected. File:"
    sed 's/^/    /' "$temporary/ports"
    sx_info "Commands:"
    run_shown \
        "sudo install -D -m 0644 <file above> $SX_PORTS_CONF" \
        "sudo $sysctl_cmd -p $SX_PORTS_CONF"
    if confirm_root "reserve the Standable ports"; then
        : >"$SX_STATE/root-standable-ports"
        if sudo install -D -m 0644 "$temporary/ports" "$SX_PORTS_CONF" &&
            sudo "$sysctl_cmd" -p "$SX_PORTS_CONF" >/dev/null; then
            sx_info "Standable ports reserved (a program already using one keeps it until it restarts)"
        else
            sx_warn "could not reserve the Standable ports"
            status=1
        fi
    else
        sx_info "Standable ports skipped."
        status=1
    fi
    rm -rf "$temporary"
    return "$status"
}

report_stale_helper() {
    local helper=$SX_CAPTURE_PREFIX/snail-capture
    [ "$WITH_CAPTURE" -eq 0 ] && [ -f "$helper" ] || return 0
    if ! cmp -s "$helper" "$SX_DATA/current/bin/snail-capture"; then
        sx_info "note: the capture helper in $helper differs from this release; update it with --with-capture"
    fi
}

main() {
    parse_arguments "$@"
    [ "$(id -u)" -ne 0 ] ||
        sx_die "do not run as root or with sudo: this installs for your user and asks for sudo only where needed"
    sx_init_paths
    case "$SX_DATA" in
        *$'\n'* | *\"* | *\\*) sx_die "unsupported characters in the data directory: $SX_DATA" ;;
    esac
    OPENVR_FAILED=0
    ROOT_FAILED=0

    if [ "$REGISTER_ONLY" -eq 1 ]; then
        [ -e "$SX_RUNTIME_ENTRY/bin/linux64/vrclient.so" ] ||
            sx_die "SnailXR is not installed for this user; run install.sh first"
        if [ "$OPENVR" -eq 1 ]; then
            register_openvr
        fi
        if [ "$REGISTER_OPENXR" -eq 1 ]; then
            register_openxr
        fi
        [ "$OPENVR_FAILED" -eq 0 ] || exit 1
        exit 0
    fi

    check_payload
    check_system
    case "$SX_DATA" in
        "$HOME"/*) ;;
        *) sx_warn "$SX_DATA is outside HOME: Proton games (pressure-vessel) may not see it" ;;
    esac
    install_version
    install_commands
    if [ "$DESKTOP" -eq 1 ]; then
        install_desktop
    fi
    if [ "$SERVICE" -eq 1 ]; then
        install_service
    fi
    if [ "$OPENVR" -eq 1 ]; then
        register_openvr
    fi
    if [ "$REGISTER_OPENXR" -eq 1 ]; then
        register_openxr
    elif [ -f "$SX_OPENXR_MANIFEST" ]; then
        sx_info "OpenXR manifest: $SX_OPENXR_MANIFEST (per-app via XR_RUNTIME_JSON; pass --register-openxr to set as default)"
    fi
    if [ "$WITH_CAPTURE" -eq 1 ]; then
        install_capture || ROOT_FAILED=1
    fi
    if [ "$WITH_UINPUT" -eq 1 ]; then
        install_uinput_rule || ROOT_FAILED=1
    fi
    if [ "$WITH_STANDABLE_PORTS" -eq 1 ]; then
        install_standable_ports || ROOT_FAILED=1
    fi
    report_stale_helper

    sx_info ""
    sx_info "Done."
    if [ "$SERVICE" -eq 1 ] && [ "$ENABLE" -eq 0 ]; then
        sx_info "  start the server:      systemctl --user start snailxr   (always: enable --now)"
    fi
    sx_info "  pairing code and logs: journalctl --user -u snailxr -f"
    sx_info "  check this PC:         $SX_BIN/snailxr-doctor"
    sx_info "  uninstall:             $SX_BIN/snailxr-uninstall"
    if [ "$OPENVR_FAILED" -ne 0 ] || [ "$ROOT_FAILED" -ne 0 ]; then
        sx_warn "some optional steps did not complete (see above)"
        exit 3
    fi
}

main "$@"
