#!/usr/bin/env bash
# Minimal OpenVR vrpathreg helper for SnailXR's OpenVR runtime directory.
# Supports the `show`, `finddriver`, `adddriver`, and `removedriver` actions
# expected by tools such as Standable's `standable_setup`.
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

exec python3 - "$(vrpath_file)" "$(default_config_dir)" "$cmd" "$arg" <<'PY'
import json
import os
import sys
import tempfile

vrpath_file, default_cfg, cmd, arg = sys.argv[1:5]

def load_data():
    if not os.path.exists(vrpath_file):
        return {"config": [default_cfg], "external_drivers": None, "runtime": [], "version": 1}
    with open(vrpath_file, "r", encoding="utf-8") as f:
        data = json.load(f)
    if not isinstance(data, dict):
        raise ValueError("openvrpaths.vrpath root is not a JSON object")
    return data

def ensure_config(data):
    cfgs = data.get("config")
    changed = False
    if not isinstance(cfgs, list) or not cfgs:
        cfgs = [default_cfg]
        data["config"] = cfgs
        changed = True
    cfg_dir = cfgs[0]
    os.makedirs(cfg_dir, exist_ok=True)
    settings_path = os.path.join(cfg_dir, "steamvr.vrsettings")
    if not os.path.exists(settings_path):
        with open(settings_path, "w", encoding="utf-8") as f:
            f.write("{}\n")
    chap_path = os.path.join(cfg_dir, "chaperone_info.vrchap")
    if not os.path.exists(chap_path) or os.path.getsize(chap_path) == 0:
        with open(chap_path, "w", encoding="utf-8") as f:
            f.write(
                '{\n'
                '   "universes" : [\n'
                '      {\n'
                '         "standing" : {\n'
                '            "translation" : [ 0.0, 0.0, 0.0 ],\n'
                '            "yaw" : 0.0\n'
                '         },\n'
                '         "universeID" : "1"\n'
                '      }\n'
                '   ],\n'
                '   "version" : 5\n'
                '}\n'
            )
    return changed

def save_data(data):
    parent = os.path.dirname(vrpath_file)
    os.makedirs(parent, exist_ok=True)
    fd, tmp = tempfile.mkstemp(prefix=".vrpathreg.", dir=parent)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as f:
            json.dump(data, f, indent=3)
            f.write("\n")
        os.replace(tmp, vrpath_file)
    except Exception:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise

def driver_matches(driver_path, query):
    norm = os.path.normpath(driver_path)
    if os.path.basename(norm) == query or norm == os.path.normpath(query):
        return True
    manifest = os.path.join(norm, "driver.vrdrivermanifest")
    try:
        with open(manifest, "r", encoding="utf-8") as f:
            m = json.load(f)
        if m.get("name") == query:
            return True
    except Exception:
        pass
    return False

data = load_data()
changed = ensure_config(data)

if cmd == "show":
    if changed:
        save_data(data)
    rt = data.get("runtime") or []
    cfg = data.get("config") or []
    ed = data.get("external_drivers") or []
    print("Runtime path:", ", ".join(rt) if rt else "<none>")
    print("Config path:", ", ".join(cfg) if cfg else "<none>")
    print("External Drivers:")
    for d in ed:
        print(f"\t{d}")
elif cmd == "finddriver":
    if changed:
        save_data(data)
    if not arg:
        sys.exit(2)
    ed = data.get("external_drivers") or []
    found = [d for d in ed if isinstance(d, str) and driver_matches(d, arg)]
    for d in found:
        print(d)
    if not found:
        sys.exit(1)
elif cmd == "adddriver":
    if not arg:
        sys.exit(2)
    norm = os.path.realpath(arg)
    ed = data.get("external_drivers")
    if not isinstance(ed, list):
        ed = []
    if not any(os.path.realpath(d) == norm for d in ed if isinstance(d, str)):
        ed.append(norm)
        changed = True
    data["external_drivers"] = ed
    if changed:
        save_data(data)
elif cmd == "removedriver":
    if not arg:
        sys.exit(2)
    norm = os.path.realpath(arg)
    ed = data.get("external_drivers")
    if isinstance(ed, list):
        new_ed = [d for d in ed if not (isinstance(d, str) and os.path.realpath(d) == norm)]
        if new_ed != ed:
            data["external_drivers"] = new_ed or None
            changed = True
    if changed:
        save_data(data)
else:
    print(f"vrpathreg.sh: unsupported command '{cmd}'", file=sys.stderr)
    sys.exit(2)
PY
