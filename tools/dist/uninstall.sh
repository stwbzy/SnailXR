#!/usr/bin/env bash
# SnailXR: removes what install.sh put in place and restores OpenVR.
set -euo pipefail

SOURCE_DIR=$(cd "$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")" && pwd)
# shellcheck source=lib/common.sh
. "$SOURCE_DIR/lib/common.sh"

usage() {
    cat <<'EOF'
Usage: snailxr-uninstall [--purge] [--keep-root] [--yes]

Removes the SnailXR installation of the current user and restores the previous
OpenVR runtime. Settings and paired headsets (~/.config/snailxr) are kept.

  --purge       also delete settings, paired headsets and the server identity
  --keep-root   leave what was installed with sudo (capture helper, uinput
                rule, Standable ports)
  --yes         do not ask before running the root commands
EOF
}

PURGE=0
KEEP_ROOT=0
ASSUME_YES=0
INCOMPLETE=0
ROOT_INCOMPLETE=0

parse_arguments() {
    local argument
    for argument in "$@"; do
        case "$argument" in
            --purge) PURGE=1 ;;
            --keep-root) KEEP_ROOT=1 ;;
            --yes | -y) ASSUME_YES=1 ;;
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
}

# SnailXR Server keeps the server running with its window closed.
stop_app() {
    local hub=$SX_DATA/current/bin/snailxr-hub
    [ -x "$hub" ] || return 0
    "$hub" ctl quit >/dev/null 2>&1 || return 0
    for _ in $(seq 1 60); do
        "$hub" ctl status >/dev/null 2>&1 || return 0
        sleep 0.25
    done
    sx_warn "SnailXR Server is still running; close it"
}

remove_desktop() {
    [ -f "$SX_MENU_ENTRY" ] && grep -q "$SX_MARKER" "$SX_MENU_ENTRY" || return 0
    rm -f "$SX_MENU_ENTRY" "$SX_ICON_SVG" "$SX_ICON_PNG"
    sx_info "Removed SnailXR Server from the applications menu"
}

# What SnailXR Server's "Start with the PC" setting wrote: only files that carry the marker.
remove_autostart() {
    if [ -f "$SX_AUTOSTART_ENTRY" ] && grep -q "$SX_MARKER" "$SX_AUTOSTART_ENTRY"; then
        rm -f "$SX_AUTOSTART_ENTRY"
        sx_info "Removed $SX_AUTOSTART_ENTRY"
    fi
}

# The OBS source and the OBS Flatpak's access to the socket directory.
remove_obs_plugin() {
    local dir
    for dir in "$SX_OBS_PLUGIN_NATIVE" "$SX_OBS_PLUGIN_FLATPAK"; do
        [ -d "$dir" ] || continue
        rm -rf "$dir"
        sx_info "Removed the OBS plugin from $dir"
    done
    if [ -f "$SX_OBS_OVERRIDE" ] && grep -Eq "^filesystems=(.*;)?$SX_IPC_DIR(:rw|:create)?;" "$SX_OBS_OVERRIDE" &&
        sx_have flatpak; then
        flatpak override --user "--nofilesystem=$SX_IPC_DIR" "$SX_FLATPAK_OBS" >/dev/null 2>&1 ||
            sx_warn "could not take back the OBS Flatpak's access to $SX_IPC_DIR"
    fi
}

remove_units() {
    local name unit removed=0
    # snail-spout.*: the VRChat camera's bridge, written by the OBS plugin button.
    # The socket goes first so nothing starts the bridge again while it stops.
    for name in snail-spout.socket snail-spout.service snailxr-hub.service \
        snailxr-capture.service snailxr.service; do
        unit=$SX_UNIT_DIR/$name
        [ -f "$unit" ] && grep -q "$SX_MARKER" "$unit" || continue
        # Stopping first lets the server restore the audio defaults.
        if sx_have systemctl; then
            systemctl --user disable --now "$name" >/dev/null 2>&1 ||
                sx_warn "could not stop or disable $name"
        fi
        rm -f "$unit"
        removed=1
        sx_info "Removed $unit"
    done
    if [ "$removed" -eq 1 ] && sx_have systemctl; then
        systemctl --user daemon-reload >/dev/null 2>&1 || true
    fi
}

restore_flatpak_override() {
    local state=$SX_STATE/flatpak-override directory
    [ -d "$state" ] || return 0
    if [ ! -e "$state/diverged" ] && [ -f "$state/written" ] && cmp -s "$SX_FLATPAK_OVERRIDE" "$state/written"; then
        if [ -f "$state/original" ]; then
            cp -p "$state/original" "$SX_FLATPAK_OVERRIDE"
        else
            rm -f "$SX_FLATPAK_OVERRIDE"
        fi
        sx_info "Restored the Flatpak Steam permissions"
    elif sx_have flatpak && [ -f "$state/directories" ]; then
        # Changed since the install: only revoke what we granted.
        while IFS= read -r directory; do
            flatpak override --user "--nofilesystem=$directory" "$SX_FLATPAK_STEAM" ||
                sx_warn "could not revoke Flatpak access to $directory"
        done <"$state/directories"
        sx_info "Revoked the Flatpak Steam access to the SnailXR directories"
    fi
    rm -rf "$state"
}

restore_openvr() {
    local slot
    for slot in native flatpak flatpak-config; do
        [ -d "$SX_STATE/openvr/$slot" ] || continue
        sx_info "OpenVR ($slot):"
        sx_vr_unregister "$slot" || INCOMPLETE=1
    done
}

restore_openxr() {
    [ -d "$SX_STATE/openxr" ] || return 0
    sx_info "OpenXR:"
    sx_openxr_unregister || INCOMPLETE=1
}

confirm_root() {
    local answer
    [ "$ASSUME_YES" -eq 1 ] && return 0
    [ -t 0 ] || return 1
    printf 'Run these commands? [y/N] '
    read -r answer || return 1
    case "$answer" in
        y | Y | yes) return 0 ;;
        *) return 1 ;;
    esac
}

remove_root_parts() {
    local prefix="" file
    local -a files=()
    if [ -f "$SX_STATE/root-capture" ]; then
        prefix=$(cat "$SX_STATE/root-capture")
    fi
    if [ -f "$SX_STATE/root-uinput" ]; then
        for file in "$SX_UDEV_RULE" "$SX_MODULES_CONF"; do
            if [ -f "$file" ] && grep -q "$SX_MARKER" "$file"; then
                files+=("$file")
            fi
        done
    fi
    if [ -f "$SX_STATE/root-standable-ports" ] && [ -f "$SX_PORTS_CONF" ] &&
        grep -q "$SX_MARKER" "$SX_PORTS_CONF"; then
        files+=("$SX_PORTS_CONF")
    fi
    if [ -n "$prefix" ] && [ -e "$prefix/snail-capture" ]; then
        files+=("$prefix/snail-capture")
    fi
    [ "${#files[@]}" -gt 0 ] || return 0

    if [ "$KEEP_ROOT" -eq 1 ]; then
        sx_info "Kept (--keep-root): ${files[*]}"
        return 0
    fi
    sx_info "These were installed with sudo:"
    sx_info "  sudo rm -f ${files[*]}"
    if [ -n "$prefix" ]; then
        sx_info "  sudo rmdir --ignore-fail-on-non-empty $prefix"
    fi
    if sx_have sudo && confirm_root && sudo rm -f "${files[@]}"; then
        if [ -n "$prefix" ] && [ -d "$prefix" ]; then
            sudo rmdir --ignore-fail-on-non-empty "$prefix" || true
        fi
        if [ -f "$SX_STATE/root-uinput" ]; then
            sudo udevadm control --reload-rules || true
            sudo udevadm trigger --subsystem-match=misc --sysname-match=uinput || true
        fi
        if [ -f "$SX_STATE/root-standable-ports" ]; then
            sx_info "The Standable ports stay reserved until the next reboot."
        fi
        rm -f "$SX_STATE/root-capture" "$SX_STATE/root-uinput" "$SX_STATE/root-standable-ports"
        sx_info "Removed."
    else
        ROOT_INCOMPLETE=1
        sx_warn "not removed; run the commands above yourself (or pass --yes)"
    fi
}

remove_commands() {
    local name link
    for name in snail-server snailxr-doctor snailxr-zink snailxr-uninstall; do
        if [ "$name" = "snailxr-uninstall" ] && { [ "$INCOMPLETE" -ne 0 ] || [ "$ROOT_INCOMPLETE" -ne 0 ]; }; then
            continue
        fi
        link=$SX_BIN/$name
        [ -L "$link" ] || continue
        case "$(readlink "$link")" in
            "$SX_DATA"/*) rm -f "$link" ;;
        esac
    done
}

remove_files() {
    if [ "$INCOMPLETE" -eq 0 ] && [ "$ROOT_INCOMPLETE" -eq 0 ]; then
        rm -rf "$SX_DATA/versions" "$SX_DATA/staging"
        rm -f "$SX_DATA/current"
        rm -rf "$SX_STATE"
    else
        [ "$INCOMPLETE" -ne 0 ] || rm -rf "$SX_STATE/openvr"
    fi
    if [ "$PURGE" -eq 1 ]; then
        rm -rf "$SX_CONFIG" "$SX_DATA/run" "$SX_IPC_DIR"
        sx_info "Deleted settings and paired headsets ($SX_CONFIG)"
    else
        rmdir "$SX_DATA/run" 2>/dev/null || true
        if [ -d "$SX_CONFIG" ]; then
            sx_info "Kept your settings and paired headsets in $SX_CONFIG (delete with --purge)"
        fi
    fi
    rmdir "$SX_DATA" 2>/dev/null || true
}

main() {
    parse_arguments "$@"
    [ "$(id -u)" -ne 0 ] || sx_die "do not run as root or with sudo"
    sx_init_paths
    if [ ! -d "$SX_DATA/versions" ] && [ ! -d "$SX_STATE" ]; then
        sx_info "SnailXR is not installed for this user."
        if [ "$PURGE" -eq 1 ]; then
            rm -rf "$SX_CONFIG"
        fi
        exit 0
    fi
    stop_app
    remove_autostart
    remove_obs_plugin
    remove_units
    remove_desktop
    restore_openvr
    restore_openxr
    restore_flatpak_override
    remove_root_parts
    remove_commands
    remove_files
    if [ "$INCOMPLETE" -ne 0 ] || [ "$ROOT_INCOMPLETE" -ne 0 ]; then
        if [ "$INCOMPLETE" -ne 0 ]; then
            sx_warn "OpenVR could not be restored automatically; the saved originals are in $SX_STATE/openvr"
        fi
        if [ "$ROOT_INCOMPLETE" -ne 0 ]; then
            sx_warn "root-owned files could not be removed; run uninstall again with --yes or remove them manually"
        fi
        exit 3
    fi
    sx_info "SnailXR removed."
}

main "$@"
