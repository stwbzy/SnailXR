#!/usr/bin/env bash
# Minimal OpenVR vrpathreg helper for SnailXR's OpenVR runtime directory.
# Supports `show`, `finddriver`, `adddriver`, `removedriver`, `setruntime`,
# `addruntime`, and `removeruntime` with zero Python or jq dependency (pure
# bash + POSIX awk).
set -euo pipefail

cmd=${1:-show}
arg=${2:-}

vrpath_file() {
    local cfg_home=${XDG_CONFIG_HOME:-"$HOME/.config"}
    printf '%s/openvr/openvrpaths.vrpath' "$cfg_home"
}

default_config_dir() {
    local data_home=${XDG_DATA_HOME:-"$HOME/.local/share"}
    printf '%s/snailxr/openvr-config' "$data_home"
}

resolve_target() {
    local file=$1
    if [ -L "$file" ]; then
        readlink -f -- "$file"
    else
        printf '%s' "$file"
    fi
}

# Lexical normalization (matches Python's os.path.normpath, no symlink follow).
norm_path() {
    local p=$1
    if command -v realpath >/dev/null 2>&1; then
        realpath -ms -- "$p" 2>/dev/null && return 0
    fi
    VRPATH_PATH=$p LC_ALL=C awk '
        BEGIN {
            path = ENVIRON["VRPATH_PATH"]
            abs = (substr(path, 1, 1) == "/")
            n = split(path, parts, "/")
            top = 0
            for (i = 1; i <= n; i++) {
                seg = parts[i]
                if (seg == "" || seg == ".") continue
                if (seg == "..") {
                    if (top > 0 && stack[top] != "..") top--
                    else if (!abs) stack[++top] = ".."
                } else {
                    stack[++top] = seg
                }
            }
            out = abs ? "/" : ""
            for (i = 1; i <= top; i++) {
                if (i > 1) out = out "/"
                out = out stack[i]
            }
            if (out == "") out = abs ? "/" : "."
            print out
        }
    '
}

# Canonical realpath (matches Python's os.path.realpath, even for missing paths).
canon_path() {
    local p=$1
    if command -v realpath >/dev/null 2>&1; then
        realpath -m -- "$p" 2>/dev/null && return 0
    fi
    if [ -e "$p" ] && command -v readlink >/dev/null 2>&1; then
        readlink -f -- "$p" 2>/dev/null && return 0
    fi
    case "$p" in
        /*) norm_path "$p" ;;
        *) norm_path "$PWD/$p" ;;
    esac
}

# Strip trailing slashes (except "/") for logical runtime path comparison.
trim_slashes() {
    local p=$1
    while [ "$p" != "/" ] && [ "${p%/}" != "$p" ]; do
        p=${p%/}
    done
    printf '%s' "$p"
}

# Pure POSIX awk JSON string encoder (input via ENVIRON["VRPATH_STR"]).
json_encode() {
    VRPATH_STR=$1 LC_ALL=C awk '
        BEGIN {
            s = ENVIRON["VRPATH_STR"]
            n = length(s)
            out = "\""
            for (i = 1; i <= n; i++) {
                c = substr(s, i, 1)
                if (c == "\\") out = out "\\\\"
                else if (c == "\"") out = out "\\\""
                else if (c == "\b") out = out "\\b"
                else if (c == "\f") out = out "\\f"
                else if (c == "\n") out = out "\\n"
                else if (c == "\r") out = out "\\r"
                else if (c == "\t") out = out "\\t"
                else out = out c
            }
            printf "%s\"", out
        }
    '
}

# Pure POSIX awk JSON string decoder (input via ENVIRON["VRPATH_LIT"]).
# Emits trailing "x" sentinel so bash command substitution preserves newlines.
json_decode() {
    local raw
    raw=$(VRPATH_LIT=$1 LC_ALL=C awk '
        function hexval(h,    i, ch, v, idx) {
            v = 0
            for (i = 1; i <= length(h); i++) {
                ch = substr(h, i, 1)
                idx = index("0123456789abcdef", tolower(ch))
                if (!idx) return -1
                v = v * 16 + (idx - 1)
            }
            return v
        }
        function utf8(cp) {
            if (cp < 128) return sprintf("%c", cp)
            if (cp < 2048) {
                return sprintf("%c%c", 192 + int(cp / 64), 128 + (cp % 64))
            }
            return sprintf("%c%c%c", 224 + int(cp / 4096), 128 + (int(cp / 64) % 64), 128 + (cp % 64))
        }
        BEGIN {
            s = ENVIRON["VRPATH_LIT"]
            n = length(s)
            if (n < 2 || substr(s, 1, 1) != "\"" || substr(s, n, 1) != "\"") exit 2
            out = ""
            i = 2
            while (i < n) {
                c = substr(s, i, 1)
                if (c == "\\") {
                    i++
                    if (i >= n) exit 2
                    e = substr(s, i, 1)
                    if (e == "\"" || e == "\\" || e == "/") out = out e
                    else if (e == "b") out = out "\b"
                    else if (e == "f") out = out "\f"
                    else if (e == "n") out = out "\n"
                    else if (e == "r") out = out "\r"
                    else if (e == "t") out = out "\t"
                    else if (e == "u") {
                        if (i + 4 >= n) exit 2
                        cp = hexval(substr(s, i + 1, 4))
                        if (cp < 0) exit 2
                        out = out utf8(cp)
                        i += 4
                    } else {
                        exit 2
                    }
                } else {
                    out = out c
                }
                i++
            }
            printf "%sx", out
        }
    ') || return 1
    printf '%s' "${raw%x}"
}

# Pure POSIX awk JSON scanner & surgical top-level field editor.
# Modes:
#   validate   : verify root is a valid JSON object (exit 0 or 2)
#   get_array  : for top-level key `key`:
#                  exit 3 if key missing
#                  exit 4 if value is null
#                  exit 5 if value is not an array
#                  exit 0 and print each JSON string element literal per line
#   get_string : for top-level key `key`, print raw JSON string literal if string
#   set_raw    : replace (or insert) top-level key `key` with ENVIRON["VRPATH_VAL"]
#                preserving every other byte of the JSON document.
VRPATH_AWK='
function str_end(i,    j, c) {
    j = i + 1
    while (j <= n) {
        c = substr(s, j, 1)
        if (c == "\\") {
            if (j + 1 > n) return 0
            j += 2
            continue
        }
        if (c == "\"") return j
        if (c == "\n" || c == "\r") return 0
        j++
    }
    return 0
}
function skip_ws(i) {
    while (i <= n && substr(s, i, 1) ~ /[ \t\r\n]/) i++
    return i
}
function value_end(i,    c, st, d, j, o, tok) {
    if (i > n) return 0
    c = substr(s, i, 1)
    if (c == "\"") return str_end(i)
    if (c == "[" || c == "{") {
        st = ""
        d = 0
        for (j = i; j <= n; j++) {
            c = substr(s, j, 1)
            if (c == "\"") {
                j = str_end(j)
                if (!j) return 0
                continue
            }
            if (c == "[" || c == "{") {
                st = st c
                d++
            } else if (c == "]" || c == "}") {
                if (d == 0) return 0
                o = substr(st, d, 1)
                if ((c == "}" && o != "{") || (c == "]" && o != "[")) return 0
                st = substr(st, 1, d - 1)
                d--
                if (d == 0) return j
            }
        }
        return 0
    }
    j = i
    while (j <= n && substr(s, j, 1) !~ /[],} \t\r\n]/) j++
    if (j == i) return 0
    tok = substr(s, i, j - i)
    if (tok == "true" || tok == "false" || tok == "null") return j - 1
    if (tok ~ /^-?(0|[1-9][0-9]*)(\.[0-9]+)?([eE][+-]?[0-9]+)?$/) return j - 1
    return 0
}
function fail() { failed = 1; exit 2 }
{ s = s $0 "\n" }
END {
    if (failed) exit 2
    n = length(s)
    depth = 0
    first = 0
    vstart = 0
    vend = 0
    stack = ""
    target = "\"" key "\""
    i = 1
    while (i <= n) {
        c = substr(s, i, 1)
        if (c ~ /[ \t\r\n]/) { i++; continue }
        if (!first) {
            if (c != "{") fail()
            first = i
        } else if (depth == 0) {
            fail()
        }
        if (c == "\"") {
            j = str_end(i)
            if (!j) fail()
            if (depth == 1 && key != "" && substr(s, i, j - i + 1) == target) {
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
        if (c == "{" || c == "[") {
            stack = stack c
            depth++
        } else if (c == "}" || c == "]") {
            if (depth == 0) fail()
            o = substr(stack, depth, 1)
            if ((c == "}" && o != "{") || (c == "]" && o != "[")) fail()
            stack = substr(stack, 1, depth - 1)
            depth--
        } else if (c != "," && c != ":") {
            ve = value_end(i)
            if (!ve) fail()
            i = ve + 1
            continue
        }
        i++
    }
    if (!first || depth != 0) fail()

    if (mode == "validate") exit 0

    if (mode == "get_string") {
        if (!vstart) exit 3
        if (substr(s, vstart, 1) != "\"") exit 5
        print substr(s, vstart, vend - vstart + 1)
        exit 0
    }

    if (mode == "get_array") {
        if (!vstart) exit 3
        value = substr(s, vstart, vend - vstart + 1)
        if (value == "null") exit 4
        if (substr(value, 1, 1) != "[") exit 5
        i = skip_ws(vstart + 1)
        count = 0
        while (i < vend) {
            ve = value_end(i)
            if (!ve || ve >= vend) fail()
            if (substr(s, i, 1) == "\"") {
                items[++count] = substr(s, i, ve - i + 1)
            }
            i = skip_ws(ve + 1)
            if (substr(s, i, 1) == ",") i = skip_ws(i + 1)
            else if (i != vend) fail()
        }
        for (x = 1; x <= count; x++) print items[x]
        exit 0
    }

    if (mode == "set_raw") {
        val = ENVIRON["VRPATH_VAL"]
        if (vstart) {
            printf "%s%s%s", substr(s, 1, vstart - 1), val, substr(s, vend + 1)
        } else if (substr(s, skip_ws(first + 1), 1) == "}") {
            printf "%s\n   \"%s\" : %s\n%s", substr(s, 1, first), key, val, substr(s, skip_ws(first + 1))
        } else {
            printf "%s\n   \"%s\" : %s,%s", substr(s, 1, first), key, val, substr(s, first + 1)
        }
        exit 0
    }
    fail()
}
'

format_json_array() {
    local out="[" sep="" lit
    for lit in "$@"; do
        out+="${sep}"$'\n      '"${lit}"
        sep=","
    done
    if [ "$#" -gt 0 ]; then
        out+=$'\n   '
    fi
    printf '%s]' "$out"
}

replace_atomic() {
    local src=$1 dst=$2 parent tmp
    parent=$(dirname "$dst")
    mkdir -p "$parent"
    tmp=$(mktemp "$parent/.vrpathreg.XXXXXX")
    if ! cat "$src" >"$tmp"; then
        rm -f "$tmp"
        return 1
    fi
    if [ -e "$dst" ]; then
        chmod --reference="$dst" "$tmp" 2>/dev/null || chmod 0644 "$tmp"
    else
        chmod 0644 "$tmp"
    fi
    mv -f "$tmp" "$dst"
}

write_default_json() {
    local dst=$1 cfg_lit
    cfg_lit=$(json_encode "$DEFAULT_CFG")
    cat >"$dst" <<EOF
{
   "config" : [
      $cfg_lit
   ],
   "external_drivers" : null,
   "runtime" : [],
   "version" : 1
}
EOF
}

get_array_literals() {
    local file=$1 key=$2
    LC_ALL=C awk -v mode=get_array -v key="$key" "$VRPATH_AWK" "$file"
}

set_key_raw() {
    local file=$1 key=$2 raw_val=$3 tmp
    tmp=$(mktemp "$WORK_DIR/edit.XXXXXX")
    VRPATH_VAL=$raw_val LC_ALL=C awk -v mode=set_raw -v key="$key" "$VRPATH_AWK" "$file" >"$tmp"
    mv -f "$tmp" "$file"
}

ensure_config_files() {
    local cfg_dir=$1 is_default=$2 settings_path chap_path
    if [ "$is_default" -eq 1 ]; then
        mkdir -p "$cfg_dir"
    elif ! mkdir -p "$cfg_dir" 2>/dev/null; then
        return 0
    fi
    [ -w "$cfg_dir" ] || return 0
    settings_path=$cfg_dir/steamvr.vrsettings
    if [ ! -e "$settings_path" ]; then
        printf '{}\n' >"$settings_path"
    fi
    chap_path=$cfg_dir/chaperone_info.vrchap
    if [ ! -s "$chap_path" ]; then
        cat >"$chap_path" <<'EOF'
{
   "universes" : [
      {
         "standing" : {
            "translation" : [ 0.0, 0.0, 0.0 ],
            "yaw" : 0.0
         },
         "universeID" : "1"
      }
   ],
   "version" : 5
}
EOF
    fi
}

driver_matches() {
    local driver_path=$1 query=$2 norm query_norm manifest manifest_lit manifest_name
    norm=$(norm_path "$driver_path")
    query_norm=$(norm_path "$query")
    if [ "$(basename "$norm")" = "$query" ] || [ "$norm" = "$query_norm" ]; then
        return 0
    fi
    manifest=$norm/driver.vrdrivermanifest
    if [ -f "$manifest" ]; then
        if manifest_lit=$(LC_ALL=C awk -v mode=get_string -v key=name "$VRPATH_AWK" "$manifest" 2>/dev/null); then
            manifest_name=$(json_decode "$manifest_lit" 2>/dev/null || true)
            if [ "$manifest_name" = "$query" ]; then
                return 0
            fi
        fi
    fi
    return 1
}

VRPATH_FILE=$(vrpath_file)
VRPATH_TARGET=$(resolve_target "$VRPATH_FILE")
DEFAULT_CFG=$(default_config_dir)

WORK_DIR=$(mktemp -d "${TMPDIR:-/tmp}/vrpathreg.XXXXXX")
trap 'rm -rf "$WORK_DIR"' EXIT
WORK_JSON=$WORK_DIR/openvrpaths.vrpath

FILE_EXISTED=0
CHANGED=0
if [ -e "$VRPATH_TARGET" ]; then
    FILE_EXISTED=1
    if ! LC_ALL=C awk -v mode=validate "$VRPATH_AWK" "$VRPATH_TARGET"; then
        printf 'vrpathreg.sh: invalid JSON in %s\n' "$VRPATH_FILE" >&2
        exit 1
    fi
    cp "$VRPATH_TARGET" "$WORK_JSON"
else
    write_default_json "$WORK_JSON"
fi

# Ensure "config" is a non-empty array and initialize config files.
CFG_LITS=()
cfg_rc=0
cfg_out=$(get_array_literals "$WORK_JSON" config) || cfg_rc=$?
if [ "$cfg_rc" -eq 0 ] && [ -n "$cfg_out" ]; then
    mapfile -t CFG_LITS <<<"$cfg_out"
fi
if [ "${#CFG_LITS[@]}" -eq 0 ]; then
    default_lit=$(json_encode "$DEFAULT_CFG")
    CFG_LITS=("$default_lit")
    set_key_raw "$WORK_JSON" config "$(format_json_array "${CFG_LITS[@]}")"
    CHANGED=1
    ensure_config_files "$DEFAULT_CFG" 1
else
    first_cfg=$(json_decode "${CFG_LITS[0]}")
    if [ "$first_cfg" = "$DEFAULT_CFG" ]; then
        ensure_config_files "$first_cfg" 1
    else
        ensure_config_files "$first_cfg" 0
    fi
fi

save_if_changed() {
    if [ "$CHANGED" -eq 1 ]; then
        replace_atomic "$WORK_JSON" "$VRPATH_TARGET"
    fi
}

case "$cmd" in
    show)
        if [ "$FILE_EXISTED" -eq 1 ]; then
            save_if_changed
        fi
        rt_out=$(get_array_literals "$WORK_JSON" runtime || true)
        ed_out=$(get_array_literals "$WORK_JSON" external_drivers || true)
        rt_str=""
        if [ -n "$rt_out" ]; then
            while IFS= read -r lit; do
                val=$(json_decode "$lit")
                rt_str="${rt_str:+$rt_str, }$val"
            done <<<"$rt_out"
        fi
        cfg_str=""
        for lit in "${CFG_LITS[@]}"; do
            val=$(json_decode "$lit")
            cfg_str="${cfg_str:+$cfg_str, }$val"
        done
        printf 'Runtime path: %s\n' "${rt_str:-<none>}"
        printf 'Config path: %s\n' "${cfg_str:-<none>}"
        printf 'External Drivers:\n'
        if [ -n "$ed_out" ]; then
            while IFS= read -r lit; do
                val=$(json_decode "$lit")
                printf '\t%s\n' "$val"
            done <<<"$ed_out"
        fi
        ;;
    finddriver)
        if [ "$FILE_EXISTED" -eq 1 ]; then
            save_if_changed
        fi
        [ -n "$arg" ] || exit 2
        ed_out=$(get_array_literals "$WORK_JSON" external_drivers || true)
        found=0
        if [ -n "$ed_out" ]; then
            while IFS= read -r lit; do
                val=$(json_decode "$lit")
                if driver_matches "$val" "$arg"; then
                    printf '%s\n' "$val"
                    found=1
                fi
            done <<<"$ed_out"
        fi
        [ "$found" -eq 1 ] || exit 1
        ;;
    adddriver)
        [ -n "$arg" ] || exit 2
        norm=$(canon_path "$arg")
        ed_lits=()
        ed_rc=0
        ed_out=$(get_array_literals "$WORK_JSON" external_drivers) || ed_rc=$?
        if [ "$ed_rc" -eq 0 ] && [ -n "$ed_out" ]; then
            mapfile -t ed_lits <<<"$ed_out"
        fi
        exists=0
        for lit in "${ed_lits[@]}"; do
            val=$(json_decode "$lit")
            if [ "$(canon_path "$val")" = "$norm" ]; then
                exists=1
                break
            fi
        done
        if [ "$exists" -eq 0 ]; then
            ed_lits+=("$(json_encode "$norm")")
            set_key_raw "$WORK_JSON" external_drivers "$(format_json_array "${ed_lits[@]}")"
            CHANGED=1
        elif [ "$ed_rc" -ne 0 ] || [ "$FILE_EXISTED" -eq 0 ]; then
            set_key_raw "$WORK_JSON" external_drivers "$(format_json_array "${ed_lits[@]}")"
            CHANGED=1
        fi
        save_if_changed
        ;;
    removedriver)
        [ -n "$arg" ] || exit 2
        norm=$(canon_path "$arg")
        ed_rc=0
        ed_out=$(get_array_literals "$WORK_JSON" external_drivers) || ed_rc=$?
        if [ "$ed_rc" -eq 0 ] && [ -n "$ed_out" ]; then
            mapfile -t ed_lits <<<"$ed_out"
            new_lits=()
            removed=0
            for lit in "${ed_lits[@]}"; do
                val=$(json_decode "$lit")
                if [ "$(canon_path "$val")" = "$norm" ]; then
                    removed=1
                else
                    new_lits+=("$lit")
                fi
            done
            if [ "$removed" -eq 1 ]; then
                if [ "${#new_lits[@]}" -eq 0 ]; then
                    set_key_raw "$WORK_JSON" external_drivers "null"
                else
                    set_key_raw "$WORK_JSON" external_drivers "$(format_json_array "${new_lits[@]}")"
                fi
                CHANGED=1
            fi
        fi
        if [ "$FILE_EXISTED" -eq 1 ] || [ "$CHANGED" -eq 1 ]; then
            save_if_changed
        fi
        ;;
    setruntime)
        [ -n "$arg" ] || exit 2
        norm=$(trim_slashes "$arg")
        rt_lits=()
        rt_rc=0
        rt_out=$(get_array_literals "$WORK_JSON" runtime) || rt_rc=$?
        if [ "$rt_rc" -eq 0 ] && [ -n "$rt_out" ]; then
            mapfile -t rt_lits <<<"$rt_out"
        fi
        already=0
        if [ "${#rt_lits[@]}" -eq 1 ]; then
            val=$(json_decode "${rt_lits[0]}")
            if [ "$(trim_slashes "$val")" = "$norm" ]; then
                already=1
            fi
        fi
        if [ "$already" -eq 0 ] || [ "$FILE_EXISTED" -eq 0 ]; then
            new_lit=$(json_encode "$norm")
            set_key_raw "$WORK_JSON" runtime "$(format_json_array "$new_lit")"
            CHANGED=1
        fi
        save_if_changed
        ;;
    addruntime)
        [ -n "$arg" ] || exit 2
        norm=$(trim_slashes "$arg")
        rt_lits=()
        rt_rc=0
        rt_out=$(get_array_literals "$WORK_JSON" runtime) || rt_rc=$?
        if [ "$rt_rc" -eq 0 ] && [ -n "$rt_out" ]; then
            mapfile -t rt_lits <<<"$rt_out"
        fi
        others=()
        for lit in "${rt_lits[@]}"; do
            val=$(json_decode "$lit")
            if [ "$(trim_slashes "$val")" != "$norm" ]; then
                others+=("$lit")
            fi
        done
        already=0
        if [ "${#rt_lits[@]}" -gt 0 ]; then
            first_val=$(json_decode "${rt_lits[0]}")
            if [ "$(trim_slashes "$first_val")" = "$norm" ] &&
                [ "$((${#others[@]} + 1))" -eq "${#rt_lits[@]}" ]; then
                already=1
            fi
        fi
        if [ "$already" -eq 0 ] || [ "$FILE_EXISTED" -eq 0 ]; then
            new_lit=$(json_encode "$norm")
            set_key_raw "$WORK_JSON" runtime "$(format_json_array "$new_lit" ${others[@]+"${others[@]}"})"
            CHANGED=1
        fi
        save_if_changed
        ;;
    removeruntime)
        [ -n "$arg" ] || exit 2
        norm=$(trim_slashes "$arg")
        rt_rc=0
        rt_out=$(get_array_literals "$WORK_JSON" runtime) || rt_rc=$?
        if [ "$rt_rc" -eq 0 ] && [ -n "$rt_out" ]; then
            mapfile -t rt_lits <<<"$rt_out"
            new_lits=()
            removed=0
            for lit in "${rt_lits[@]}"; do
                val=$(json_decode "$lit")
                if [ "$(trim_slashes "$val")" = "$norm" ]; then
                    removed=1
                else
                    new_lits+=("$lit")
                fi
            done
            if [ "$removed" -eq 1 ]; then
                set_key_raw "$WORK_JSON" runtime "$(format_json_array ${new_lits[@]+"${new_lits[@]}"})"
                CHANGED=1
            fi
        fi
        if [ "$FILE_EXISTED" -eq 1 ] || [ "$CHANGED" -eq 1 ]; then
            save_if_changed
        fi
        ;;
    *)
        printf "vrpathreg.sh: unsupported command '%s'\n" "$cmd" >&2
        exit 2
        ;;
esac
