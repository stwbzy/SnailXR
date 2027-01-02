# shellcheck shell=bash
# Shared helpers of install.sh, uninstall.sh and snailxr-doctor. Sourced, not run.
#
# Test overrides (never needed on a real system):
#   SNAILXR_CAPTURE_PREFIX  where the capture helper goes (/usr/local/libexec/snailxr)
#   SNAILXR_SYSCONF_DIR     system configuration root (/etc)
#   SNAILXR_DEV_DIR         device root (/dev)

SX_MARKER="Installed by SnailXR"
SX_FLATPAK_STEAM="com.valvesoftware.Steam"
SX_FLATPAK_OBS="com.obsproject.Studio"

sx_info() { printf '%s\n' "$*"; }
sx_warn() { printf 'warning: %s\n' "$*" >&2; }
sx_die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}
sx_have() { command -v "$1" >/dev/null 2>&1; }

sx_init_paths() {
    [ -n "${HOME:-}" ] && [ "${HOME#/}" != "$HOME" ] || sx_die "HOME must be an absolute path"
    case "${XDG_DATA_HOME:-}" in
        /*) SX_XDG_DATA=${XDG_DATA_HOME%/} ;;
        *) SX_XDG_DATA=$HOME/.local/share ;;
    esac
    case "${XDG_CONFIG_HOME:-}" in
        /*) SX_XDG_CONFIG=${XDG_CONFIG_HOME%/} ;;
        *) SX_XDG_CONFIG=$HOME/.config ;;
    esac
    SX_DATA=$SX_XDG_DATA/snailxr
    SX_STATE=$SX_DATA/state
    SX_CONFIG=$SX_XDG_CONFIG/snailxr
    SX_BIN=$HOME/.local/bin
    SX_UNIT_DIR=$SX_XDG_CONFIG/systemd/user
    # Written by SnailXR Server's "Start with the PC" XDG autostart method.
    SX_AUTOSTART_ENTRY=$SX_XDG_CONFIG/autostart/snailxr-hub.desktop
    SX_MENU_ENTRY=$SX_XDG_DATA/applications/io.github.stwbzy.snailxr.server.desktop
    SX_ICON_SVG=$SX_XDG_DATA/icons/hicolor/scalable/apps/io.github.stwbzy.snailxr.server.svg
    SX_ICON_PNG=$SX_XDG_DATA/icons/hicolor/256x256/apps/io.github.stwbzy.snailxr.server.png
    # The path registered in OpenVR does not change between versions.
    SX_RUNTIME_ENTRY=$SX_DATA/current/openvr
    SX_OPENVR_FILE=$SX_XDG_CONFIG/openvr/openvrpaths.vrpath
    # Native OpenXR runtime manifest (per-app via XR_RUNTIME_JSON, optional active_runtime.json).
    SX_OPENXR_DIR=$SX_DATA/current/openxr
    SX_OPENXR_LIB=$SX_OPENXR_DIR/libsnailxr_openxr.so
    SX_OPENXR_MANIFEST=$SX_OPENXR_DIR/snailxr_openxr.json
    SX_OPENXR_ACTIVE=$SX_XDG_CONFIG/openxr/1/active_runtime.json
    # Fixed by the server and vrclient: they do not follow XDG_DATA_HOME.
    SX_IPC_DIR=$HOME/.local/share/snailxr/run
    SX_FLATPAK_HOME=$HOME/.var/app/$SX_FLATPAK_STEAM
    SX_FLATPAK_OVERRIDE=$SX_XDG_DATA/flatpak/overrides/$SX_FLATPAK_STEAM
    # The OBS source that SnailXR Server's "Install OBS plugin" button copies.
    SX_OBS_PLUGIN_NATIVE=$SX_XDG_CONFIG/obs-studio/plugins/snailxr-source
    SX_OBS_PLUGIN_FLATPAK=$HOME/.var/app/$SX_FLATPAK_OBS/config/obs-studio/plugins/snailxr-source
    SX_OBS_OVERRIDE=$SX_XDG_DATA/flatpak/overrides/$SX_FLATPAK_OBS
    SX_CAPTURE_PREFIX=${SNAILXR_CAPTURE_PREFIX:-/usr/local/libexec/snailxr}
    SX_SYSCONF=${SNAILXR_SYSCONF_DIR:-/etc}
    SX_DEV=${SNAILXR_DEV_DIR:-/dev}
    SX_UDEV_RULE=$SX_SYSCONF/udev/rules.d/60-snailxr-uinput.rules
    SX_MODULES_CONF=$SX_SYSCONF/modules-load.d/snailxr-uinput.conf
    SX_PORTS_CONF=$SX_SYSCONF/sysctl.d/99-snailxr-standable.conf
    SX_RESERVED_PORTS=${SNAILXR_RESERVED_PORTS_FILE:-/proc/sys/net/ipv4/ip_local_reserved_ports}
}

# Standable's fixed loopback ports: its driver (39741) and its window (39742).
SX_STANDABLE_PORTS=39741-39742

# Merges, sorts, and deduplicates comma/whitespace-separated port/range specs.
sx_merge_port_ranges() {
    printf '%s\n' "$@" | tr ',[:space:]' '\n' | LC_ALL=C awk '
        /^[0-9]+(-[0-9]+)?$/ {
            n = split($0, p, "-")
            a = p[1] + 0
            b = (n > 1 ? p[2] : p[1]) + 0
            if (a < 1 || b > 65535 || a > b) next
            starts[++cnt] = a
            ends[cnt] = b
        }
        END {
            if (cnt == 0) exit 0
            for (i = 2; i <= cnt; i++) {
                ks = starts[i]; ke = ends[i]
                j = i - 1
                while (j >= 1 && (starts[j] > ks || (starts[j] == ks && ends[j] > ke))) {
                    starts[j + 1] = starts[j]
                    ends[j + 1] = ends[j]
                    j--
                }
                starts[j + 1] = ks
                ends[j + 1] = ke
            }
            ms = starts[1]; me = ends[1]
            out = ""
            for (i = 2; i <= cnt; i++) {
                if (starts[i] <= me + 1) {
                    if (ends[i] > me) me = ends[i]
                } else {
                    seg = (ms == me) ? sprintf("%d", ms) : sprintf("%d-%d", ms, me)
                    out = (out == "" ? seg : out "," seg)
                    ms = starts[i]; me = ends[i]
                }
            }
            seg = (ms == me) ? sprintf("%d", ms) : sprintf("%d-%d", ms, me)
            out = (out == "" ? seg : out "," seg)
            print out
        }
    '
}

# True when the kernel never hands out Standable's ports as ephemeral ports.
sx_standable_ports_reserved() {
    [ -r "$SX_RESERVED_PORTS" ] || return 1
    tr ',' '\n' <"$SX_RESERVED_PORTS" | awk -F- -v wanted="$SX_STANDABLE_PORTS" '
        NF { first = $1 + 0; last = (NF > 1 ? $2 : $1) + 0
             for (port = first; port <= last; port++) reserved[port] = 1 }
        END { split(wanted, range, "-")
              for (port = range[1] + 0; port <= range[2] + 0; port++)
                  if (!(port in reserved)) exit 1 }'
}

# True when systemd user unit $1 is enabled (or enabled-runtime).
sx_systemd_unit_enabled() {
    local state
    sx_have systemctl || return 1
    state=$(systemctl --user is-enabled "$1" 2>/dev/null || true)
    case "$state" in
        enabled | enabled-runtime) return 0 ;;
        *) return 1 ;;
    esac
}

# True when systemd user unit $1 is currently active.
sx_systemd_unit_active() {
    sx_have systemctl || return 1
    systemctl --user is-active --quiet "$1" 2>/dev/null
}

# True when the Hub XDG autostart .desktop file exists and is not disabled.
sx_hub_desktop_autostart_enabled() {
    [ -f "$SX_AUTOSTART_ENTRY" ] || return 1
    ! LC_ALL=C awk '
        {
            line = $0
            sub(/\r$/, "", line)
            sub(/^[[:space:]]+/, "", line)
            sub(/[[:space:]]+$/, "", line)
            if (line == "" || substr(line, 1, 1) == "#" || substr(line, 1, 1) == "[") next
            eq = index(line, "=")
            if (!eq) next
            k = tolower(substr(line, 1, eq - 1))
            v = tolower(substr(line, eq + 1))
            sub(/[[:space:]]+$/, "", k)
            sub(/^[[:space:]]+/, "", v)
            if ((k == "hidden" && v == "true") || (k == "x-gnome-autostart-enabled" && v == "false")) {
                disabled = 1
            }
        }
        END { exit (disabled ? 0 : 1) }
    ' "$SX_AUTOSTART_ENTRY"
}

# Prints enabled/active Hub autostart sources (one per line).
sx_hub_autostart_sources() {
    if { [ -f "$SX_UNIT_DIR/snailxr-hub.service" ] || [ -f "$SX_SYSCONF/systemd/user/snailxr-hub.service" ]; } &&
        { sx_systemd_unit_enabled snailxr-hub.service || sx_systemd_unit_active snailxr-hub.service; }; then
        printf 'snailxr-hub.service\n'
    fi
    if sx_hub_desktop_autostart_enabled; then
        printf 'snailxr-hub.desktop\n'
    fi
}

# True when Steam from Flathub has been used by this user.
sx_flatpak_steam_present() {
    [ -d "$SX_FLATPAK_HOME/.local/share/Steam" ] && return 0
    [ -d "$SX_FLATPAK_HOME/data/Steam" ] && return 0
    sx_have flatpak && flatpak info "$SX_FLATPAK_STEAM" >/dev/null 2>&1
}

# version_ge A B: A >= B
sx_version_ge() {
    [ "$(printf '%s\n%s\n' "$2" "$1" | sort -V | head -n 1)" = "$2" ]
}

sx_host_glibc() {
    getconf GNU_LIBC_VERSION 2>/dev/null | awk '$1 == "glibc" { print $2 }'
}

# sx_release_value FILE KEY
sx_release_value() {
    [ -f "$1" ] || return 0
    awk -F= -v key="$2" '$1 == key { print substr($0, length(key) + 2); exit }' "$1"
}

# Names of shared libraries that the dynamic loader cannot resolve for $1.
sx_missing_libs() {
    sx_have ldd || return 0
    ldd "$1" 2>/dev/null | awk '/not found/ { if ($2 == "=>") print $1; else print }' | sort -u
}

# Finds a tool in PATH first, then /usr/sbin and /sbin (Debian/Ubuntu omit them
# from non-root PATH).
sx_find_sbin() {
    local dir
    if command -v "$1" >/dev/null 2>&1; then
        command -v "$1"
        return 0
    fi
    for dir in ${SNAILXR_SBIN_DIRS-/usr/sbin /sbin}; do
        if [ -x "$dir/$1" ]; then
            printf '%s/%s\n' "$dir" "$1"
            return 0
        fi
    done
    return 1
}

# True when the loader cache knows library $1 (unknown cache counts as present).
sx_has_lib() {
    local ldconfig cache
    ldconfig=$(sx_find_sbin ldconfig || true)
    [ -x "$ldconfig" ] || return 0
    cache=$("$ldconfig" -p 2>/dev/null) || return 0
    [ -n "$cache" ] || return 0
    case "$cache" in
        *"$1 "*) return 0 ;;
        *) return 1 ;;
    esac
}

# --- openvrpaths.vrpath -------------------------------------------------------
#
# Only the top-level "runtime" array is edited; every other byte is preserved.
# No jq or python: a small JSON scanner in awk. Malformed input is an error and
# the file is left alone.

SX_VR_AWK='
function str_end(i,    j, c) {
    j = i + 1
    while (j <= n) {
        c = substr(s, j, 1)
        if (c == "\\") { j += 2; continue }
        if (c == "\"") return j
        j++
    }
    return 0
}
function skip_ws(i) {
    while (i <= n && substr(s, i, 1) ~ /[ \t\r\n]/) i++
    return i
}
function value_end(i,    c, d, j) {
    c = substr(s, i, 1)
    if (c == "\"") return str_end(i)
    if (c == "[" || c == "{") {
        d = 0
        for (j = i; j <= n; j++) {
            c = substr(s, j, 1)
            if (c == "\"") { j = str_end(j); if (!j) return 0; continue }
            if (c == "[" || c == "{") d++
            else if (c == "]" || c == "}") { d--; if (d == 0) return j }
        }
        return 0
    }
    j = i
    while (j <= n && substr(s, j, 1) !~ /[],} \t\r\n]/) j++
    return j - 1
}
function fail() { failed = 1; exit 2 }
{ s = s $0 "\n" }
END {
    if (failed) exit 2
    n = length(s)
    depth = 0
    first = 0
    vstart = 0
    stack = ""
    i = 1
    while (i <= n) {
        c = substr(s, i, 1)
        if (c ~ /[ \t\r\n]/) { i++; continue }
        if (!first) { if (c != "{") fail(); first = i }
        else if (depth == 0) fail()
        if (c == "\"") {
            j = str_end(i)
            if (!j) fail()
            if (depth == 1 && substr(s, i, j - i + 1) == "\"runtime\"") {
                k = skip_ws(j + 1)
                if (substr(s, k, 1) == ":") {
                    if (vstart) fail()
                    vstart = skip_ws(k + 1)
                    vend = value_end(vstart)
                    if (!vend || vend < vstart) fail()
                    i = vend + 1
                    continue
                }
            }
            i = j + 1
            continue
        }
        if (c == "{" || c == "[") { stack = stack c; depth++ }
        else if (c == "}" || c == "]") {
            o = substr(stack, depth, 1)
            if ((c == "}" && o != "{") || (c == "]" && o != "[")) fail()
            stack = substr(stack, 1, depth - 1)
            depth--
        }
        i++
    }
    if (!first || depth != 0) fail()

    if (mode == "list") {
        if (!vstart) exit 0
        value = substr(s, vstart, vend - vstart + 1)
        if (value == "null") exit 0
        if (substr(value, 1, 1) != "[") fail()
        i = skip_ws(vstart + 1)
        count = 0
        while (i < vend) {
            if (substr(s, i, 1) != "\"") fail()
            j = str_end(i)
            items[++count] = substr(s, i, j - i + 1)
            i = skip_ws(j + 1)
            if (substr(s, i, 1) == ",") i = skip_ws(i + 1)
            else if (i != vend) fail()
        }
        for (x = 1; x <= count; x++) print items[x]
        exit 0
    }

    array = ENVIRON["SX_ARRAY"]
    if (vstart) {
        printf "%s%s%s", substr(s, 1, vstart - 1), array, substr(s, vend + 1)
    } else if (substr(s, skip_ws(first + 1), 1) == "}") {
        printf "%s\n\t\"runtime\" : %s\n%s", substr(s, 1, first), array, substr(s, skip_ws(first + 1))
    } else {
        printf "%s\n\t\"runtime\" : %s,%s", substr(s, 1, first), array, substr(s, first + 1)
    }
}
'

# Prints the "runtime" entries of vrpath file $1 as raw JSON string literals.
sx_vr_list() {
    LC_ALL=C awk -v mode=list "$SX_VR_AWK" "$1"
}

sx_json_decode() {
    local text=$1 out="" char next
    text=${text#\"}
    text=${text%\"}
    while [ -n "$text" ]; do
        char=${text:0:1}
        if [ "$char" = "\\" ]; then
            next=${text:1:1}
            case "$next" in
                '/' | '"' | "\\") out+=$next ;;
                *) out+=$char$next ;;
            esac
            text=${text:2}
        else
            out+=$char
            text=${text:1}
        fi
    done
    printf '%s' "$out"
}

sx_json_encode() {
    local text=$1
    text=${text//\\/\\\\}
    text=${text//\"/\\\"}
    printf '"%s"' "$text"
}

# Identifies known OpenVR runtimes from their registered path.
# Prints the runtime name and returns 0 when recognized; returns 1 otherwise.
sx_vr_runtime_name() {
    local path=$1 lower entry
    while [ "$path" != "/" ] && [ "${path%/}" != "$path" ]; do path=${path%/}; done
    if [ -n "${SX_RUNTIME_ENTRY:-}" ]; then
        entry=$SX_RUNTIME_ENTRY
        while [ "$entry" != "/" ] && [ "${entry%/}" != "$entry" ]; do entry=${entry%/}; done
        if [ "$path" = "$entry" ]; then
            printf 'SnailXR'
            return 0
        fi
    fi
    lower=$(printf '%s' "$path" | tr '[:upper:]' '[:lower:]')
    case "$lower" in
        *snailxr-openvr*) printf 'SnailXR (development)' ;;
        *alvr*) printf 'ALVR' ;;
        *envision*) printf 'Envision' ;;
        *wivrn*) printf 'WiVRn' ;;
        *steamvr*) printf 'SteamVR' ;;
        *) return 1 ;;
    esac
}

# sx_vr_same LITERAL PATH: the literal names PATH.
sx_vr_same() {
    local a b
    a=$(sx_json_decode "$1")
    b=$2
    while [ "${a%/}" != "$a" ]; do a=${a%/}; done
    while [ "${b%/}" != "$b" ]; do b=${b%/}; done
    [ "$a" = "$b" ]
}

# JSON array from raw literals.
sx_vr_array() {
    local out="[" separator="" literal
    for literal in "$@"; do
        out+="$separator"$'\n\t\t'"$literal"
        separator=","
    done
    if [ "$#" -gt 0 ]; then
        out+=$'\n\t'
    fi
    printf '%s]' "$out"
}

# Atomically replaces $2 with the content of $1, keeping the mode of $2 if any.
sx_replace_file() {
    local source=$1 target=$2 temporary
    temporary=$(mktemp "$(dirname "$target")/.snailxr.XXXXXX") || return 1
    if ! cat "$source" >"$temporary"; then
        rm -f "$temporary"
        return 1
    fi
    if [ -e "$target" ]; then
        if ! chmod --reference="$target" "$temporary" 2>/dev/null; then
            chmod 0644 "$temporary" || {
                rm -f "$temporary"
                return 1
            }
        fi
    else
        chmod 0644 "$temporary" || {
            rm -f "$temporary"
            return 1
        }
    fi
    mv -f "$temporary" "$target" || {
        rm -f "$temporary"
        return 1
    }
}

# Rewrites the "runtime" array of $1 with the remaining arguments.
sx_vr_set_list() {
    local file=$1 temporary status=0
    shift
    temporary=$(mktemp) || return 1
    SX_ARRAY=$(sx_vr_array "$@") LC_ALL=C awk -v mode=set "$SX_VR_AWK" "$file" >"$temporary" || status=1
    if [ "$status" -eq 0 ]; then
        sx_replace_file "$temporary" "$file" || status=1
    fi
    rm -f "$temporary"
    return "$status"
}

# Symlinked vrpath files (dotfile managers) are edited at their destination.
sx_resolve_link() {
    if [ -L "$1" ]; then
        readlink -f "$1"
    else
        printf '%s' "$1"
    fi
}

# sx_vr_register FILE SLOT ENTRY
# Puts ENTRY first in FILE. Keeps in state/openvr/SLOT the file as it was before
# the first install (never overwritten afterwards) and as we last wrote it.
sx_vr_register() {
    local file=$1 slot=$2 entry=$3 state target literal listing
    local -a all=() others=()
    state=$SX_STATE/openvr/$slot
    target=$(sx_resolve_link "$file")
    if [ -e "$target" ]; then
        listing=$(sx_vr_list "$target") || {
            sx_warn "cannot parse $file; left untouched. Fix or move it and run install.sh --register-only"
            return 1
        }
        if [ -n "$listing" ]; then
            mapfile -t all <<<"$listing"
        fi
    fi
    for literal in "${all[@]}"; do
        sx_vr_same "$literal" "$entry" || others+=("$literal")
    done

    # Callers use "||", which turns errexit off here: every step that protects
    # the original checks its own status.
    mkdir -p "$state" || return 1
    printf '%s\n' "$file" >"$state/path" || return 1
    printf '%s\n' "$entry" >"$state/entry" || return 1

    if [ ! -e "$state/original" ] && [ ! -e "$state/absent" ]; then
        if [ ! -e "$target" ]; then
            : >"$state/absent" || return 1
            [ -d "$(dirname "$target")" ] || : >"$state/made-dir"
        elif [ "${#others[@]}" -lt "${#all[@]}" ]; then
            # Registered by an install whose state is gone: the closest thing to
            # an original is the file without our entry.
            cp "$target" "$state/original" || return 1
            sx_vr_set_list "$state/original" "${others[@]}" || return 1
        else
            cp "$target" "$state/original" || return 1
        fi
    elif [ -e "$state/written" ] && [ -e "$target" ] && [ ! -e "$state/absent" ]; then
        # Someone else changed the file since we wrote it: a later uninstall must
        # not roll that back, only drop our entry.
        if ! cmp -s "$target" "$state/written" && ! cmp -s "$target" "$state/original"; then
            : >"$state/diverged"
        fi
    fi

    local idx=0 decoded rt_name
    for literal in "${all[@]}"; do
        decoded=$(sx_json_decode "$literal")
        if ! sx_vr_same "$literal" "$entry"; then
            case "$decoded" in
                *snailxr-openvr*)
                    sx_info "  note: $file also lists a development SnailXR runtime; it stays as a fallback"
                    ;;
                *)
                    if rt_name=$(sx_vr_runtime_name "$decoded"); then
                        if [ "$idx" -eq 0 ]; then
                            sx_info "  note: $file was using competing VR runtime $rt_name ($decoded); SnailXR now goes first (uninstall restores it)"
                        else
                            sx_info "  note: $file also lists competing VR runtime $rt_name ($decoded); it stays as a fallback"
                        fi
                    elif [ "$idx" -eq 0 ]; then
                        sx_info "  note: $file pointed to '$decoded'; SnailXR now goes first (uninstall restores it)"
                    fi
                    ;;
            esac
        fi
        idx=$((idx + 1))
    done

    if [ "${#all[@]}" -gt 0 ] && sx_vr_same "${all[0]}" "$entry" &&
        [ "$((${#others[@]} + 1))" -eq "${#all[@]}" ]; then
        sx_info "  already registered in $file"
    elif [ -e "$target" ]; then
        sx_vr_set_list "$target" "$(sx_json_encode "$entry")" "${others[@]}" || return 1
        sx_info "  registered in $file"
    else
        mkdir -p "$(dirname "$target")" || return 1
        printf '{\n\t"runtime" : %s,\n\t"version" : 1\n}\n' \
            "$(sx_vr_array "$(sx_json_encode "$entry")")" >"$target" || return 1
        sx_info "  created $file"
    fi
    cp "$target" "$state/written"
}

# sx_vr_unregister SLOT: undoes sx_vr_register. Non-zero keeps the saved state.
sx_vr_unregister() {
    local slot=$1 state file entry target literal listing
    local -a all=() others=() original=()
    state=$SX_STATE/openvr/$slot
    [ -f "$state/path" ] || return 0
    file=$(cat "$state/path")
    entry=$(cat "$state/entry")
    target=$(sx_resolve_link "$file")

    if [ ! -e "$target" ]; then
        sx_info "  $file no longer exists; nothing to restore"
    elif [ ! -e "$state/diverged" ] && cmp -s "$target" "$state/written"; then
        if [ -e "$state/original" ]; then
            sx_replace_file "$state/original" "$target" || return 1
            sx_info "  restored $file exactly as it was"
        else
            rm -f "$target"
            if [ -e "$state/made-dir" ]; then
                rmdir "$(dirname "$target")" 2>/dev/null || true
            fi
            sx_info "  removed $file (it did not exist before SnailXR)"
        fi
    else
        listing=$(sx_vr_list "$target") || {
            sx_warn "cannot parse $file; left untouched (original saved in $state)"
            return 1
        }
        if [ -n "$listing" ]; then
            mapfile -t all <<<"$listing"
        fi
        for literal in "${all[@]}"; do
            sx_vr_same "$literal" "$entry" || others+=("$literal")
        done
        if [ "${#others[@]}" -eq "${#all[@]}" ]; then
            sx_info "  $file no longer lists SnailXR; left as it is"
        else
            if [ "${#others[@]}" -eq 0 ] && [ -e "$state/original" ]; then
                listing=$(sx_vr_list "$state/original") || listing=""
                if [ -n "$listing" ]; then
                    mapfile -t original <<<"$listing"
                fi
                for literal in "${original[@]}"; do
                    sx_vr_same "$literal" "$entry" || others+=("$literal")
                done
            fi
            sx_vr_set_list "$target" "${others[@]}" || return 1
            sx_info "  removed the SnailXR entry from $file (other changes kept)"
        fi
    fi
    rm -rf "$state"
}

# --- OpenXR active_runtime.json -----------------------------------------------

# sx_openxr_write_manifest FILE LIB_PATH
sx_openxr_write_manifest() {
    local file=$1 lib_path=$2 encoded temporary
    encoded=$(sx_json_encode "$lib_path")
    mkdir -p "$(dirname "$file")" || return 1
    temporary=$(mktemp) || return 1
    cat >"$temporary" <<EOF
{
  "file_format_version": "1.0.0",
  "runtime": {
    "name": "SnailXR OpenXR Runtime",
    "library_path": $encoded,
    "functions": {
      "xrNegotiateLoaderRuntimeInterface": "xrNegotiateLoaderRuntimeInterface"
    }
  }
}
EOF
    if ! sx_replace_file "$temporary" "$file"; then
        rm -f "$temporary"
        return 1
    fi
    rm -f "$temporary"
}

# Registers SnailXR as the user's active OpenXR runtime (opt-in via --register-openxr).
# Preserves any existing file or symlink in $SX_STATE/openxr so uninstall restores it.
sx_openxr_register() {
    local manifest=${1:-$SX_OPENXR_MANIFEST} active=$SX_OPENXR_ACTIVE state=$SX_STATE/openxr
    local active_dir
    [ -f "$manifest" ] || {
        sx_warn "OpenXR manifest $manifest is missing; cannot register active runtime"
        return 1
    }
    mkdir -p "$state" || return 1
    printf '%s\n' "$active" >"$state/path" || return 1

    if [ ! -e "$state/original" ] && [ ! -e "$state/symlink" ] && [ ! -e "$state/absent" ]; then
        if [ -L "$active" ]; then
            readlink "$active" >"$state/symlink" || return 1
        elif [ -e "$active" ]; then
            cp "$active" "$state/original" || return 1
        else
            : >"$state/absent" || return 1
            active_dir=$(dirname "$active")
            [ -d "$active_dir" ] || : >"$state/made-dir"
            [ -d "$(dirname "$active_dir")" ] || : >"$state/made-parent-dir"
        fi
    elif [ -e "$state/written" ] && { [ -L "$active" ] || [ -e "$active" ]; }; then
        if [ -L "$active" ] || ! cmp -s "$active" "$state/written"; then
            : >"$state/diverged"
        fi
    fi

    mkdir -p "$(dirname "$active")" || return 1
    # Never write through a symlink (Monado/WiVRn/SteamVR often symlink to /usr/share).
    if [ -L "$active" ]; then
        rm -f "$active" || return 1
    fi
    sx_replace_file "$manifest" "$active" || return 1
    cp "$active" "$state/written" || return 1
    sx_info "  registered OpenXR runtime in $active"
}

# Reverses sx_openxr_register when $SX_OPENXR_ACTIVE still matches what we wrote.
sx_openxr_unregister() {
    local state=$SX_STATE/openxr active active_dir
    [ -f "$state/path" ] || return 0
    active=$(cat "$state/path")

    if [ ! -L "$active" ] && [ ! -e "$active" ]; then
        sx_info "  $active no longer exists; nothing to restore"
    elif [ ! -e "$state/diverged" ] && [ ! -L "$active" ] && [ -f "$state/written" ] &&
        cmp -s "$active" "$state/written"; then
        if [ -f "$state/symlink" ]; then
            rm -f "$active" || return 1
            ln -sfn "$(cat "$state/symlink")" "$active" || return 1
            sx_info "  restored $active symlink"
        elif [ -f "$state/original" ]; then
            sx_replace_file "$state/original" "$active" || return 1
            sx_info "  restored $active exactly as it was"
        else
            rm -f "$active" || return 1
            active_dir=$(dirname "$active")
            if [ -e "$state/made-dir" ]; then
                rmdir "$active_dir" 2>/dev/null || true
            fi
            if [ -e "$state/made-parent-dir" ]; then
                rmdir "$(dirname "$active_dir")" 2>/dev/null || true
            fi
            sx_info "  removed $active (it did not exist before SnailXR)"
        fi
    else
        sx_info "  $active was changed by another runtime; left untouched"
    fi
    rm -rf "$state"
}
