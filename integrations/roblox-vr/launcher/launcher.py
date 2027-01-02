#!/usr/bin/env python3
"""Isolated Roblox VR launcher for SnailXR using Sober's APKs as read-only source."""

import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import time
import urllib.request
import zipfile

import vr_status

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "mocktail-vr"
_INSTALLED_LAYOUT = (
    (ROOT / "bin/mocktail").is_file()
    and (ROOT / "config/roblox_compatibility.json").is_file()
)


def _xdg_dir(env_name, fallback_rel):
    raw = os.environ.get(env_name, "")
    if raw.startswith("/"):
        return Path(raw)
    return Path.home() / fallback_rel


def _default_state_dir():
    override = os.environ.get("SNAILXR_ROBLOX_STATE_DIR", "")
    if override.startswith("/"):
        return Path(override)
    if _INSTALLED_LAYOUT:
        return _xdg_dir("XDG_STATE_HOME", ".local/state") / "snailxr/roblox-vr"
    return ROOT / "build-roblox-launcher-state"


BUILD = (ROOT / "bin") if _INSTALLED_LAYOUT else (ROOT / "build-roblox-launcher")
CONFIG = (ROOT / "config") if _INSTALLED_LAYOUT else (SOURCE / "config")
DEPS = ROOT if _INSTALLED_LAYOUT else (ROOT / "build-roblox-launcher-deps/root/usr")
STATE = _default_state_dir()
REFERENCE_HASH = "4892d8949918db453f72d3db64093bc985f3ed6dba870a6381d9f3be3b7a3338"


def default_snailxr_run_dir():
    return _xdg_dir("XDG_DATA_HOME", ".local/share") / "snailxr/run"


def default_snailxr_runtime():
    override = os.environ.get("SNAILXR_OPENXR_MANIFEST")
    if override:
        return Path(override)
    installed = _xdg_dir("XDG_DATA_HOME", ".local/share") / "snailxr/current/openxr/snailxr_openxr.json"
    if installed.is_file():
        return installed
    for candidate in (
        ROOT.parent / "SnailXR/target/snailxr-openxr/snailxr_openxr.json",
        ROOT.parent.parent / "target/snailxr-openxr/snailxr_openxr.json",
        Path.home() / "Documentos/SnailXR/target/snailxr-openxr/snailxr_openxr.json",
    ):
        if candidate.is_file():
            return candidate
    return installed


SNAILXR_DEFAULT_RUNTIME = default_snailxr_runtime()
WIVRN_DEFAULT_RUNTIME = Path(
    "/var/lib/flatpak/app/io.github.wivrn.wivrn/current/active/files/share/openxr/1/openxr_wivrn.json"
)
SOBER_APK_DIR = (
    Path.home()
    / ".var/app/org.vinegarhq.Sober/data/sober/packages/x86_64/com.roblox.client"
)
SNAILXR_RUN_DIR = default_snailxr_run_dir()
PAYLOAD_ID = re.compile(r"[1-9][0-9]*-[0-9a-f]{40}\Z")


class LauncherError(Exception):
    pass


def regular(path):
    path = Path(path).absolute()
    if path.is_symlink() or not path.is_file():
        raise LauncherError(f"Not a regular file: {path}")
    return path


def document(path):
    path = regular(path)
    if path.stat().st_size > 4 * 1024 * 1024:
        raise LauncherError(f"Metadata too large: {path}")
    with path.open(encoding="utf-8") as stream:
        result = json.load(stream)
    if not isinstance(result, dict):
        raise LauncherError(f"Expected metadata object: {path}")
    return result


def digest(path):
    with regular(path).open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def private_directory(path):
    if path.is_symlink():
        raise LauncherError(f"Private directory cannot be a symlink: {path}")
    path.mkdir(mode=0o700, parents=True, exist_ok=True)
    if not path.is_dir() or path.stat().st_uid != os.getuid():
        raise LauncherError(f"Invalid private directory: {path}")
    path.chmod(0o700)


def resolve_compat_file(explicit=None, state=STATE):
    """Resolve Roblox compatibility catalog with external profile override support."""
    if explicit is not None:
        return regular(explicit)
    env_override = os.environ.get("SNAILXR_ROBLOX_COMPAT_FILE", "")
    if env_override:
        return regular(env_override)
    for candidate in (
        Path(state) / "profiles/roblox_compatibility.json",
        ROOT / "profiles/roblox_compatibility.json",
    ):
        if candidate.exists() or candidate.is_symlink():
            return regular(candidate)
    return CONFIG / "roblox_compatibility.json"


def _extra_compat_binds(compat_file, state=STATE):
    compat = Path(compat_file).resolve()
    for base in (ROOT.resolve(), Path(state).resolve()):
        if compat.is_relative_to(base):
            return []
    return [(compat, compat)]


def resolve_runtime_spec(spec):
    """Resolve runtime alias ('snailxr', 'wivrn') or explicit manifest path."""
    text = str(spec)
    if text == "snailxr":
        return "snailxr", default_snailxr_runtime()
    if text == "wivrn":
        return "wivrn", WIVRN_DEFAULT_RUNTIME
    path = Path(text)
    kind = "snailxr" if "snailxr" in path.name.lower() else "wivrn" if "wivrn" in path.name.lower() else "openxr"
    return kind, path


def _read_gnu_build_id_from_elf(elf_bytes):
    """Extract NT_GNU_BUILD_ID hex string from a 64-bit little-endian ELF."""
    if len(elf_bytes) < 64 or elf_bytes[:4] != b"\x7fELF" or elf_bytes[4] != 2 or elf_bytes[5] != 1:
        return None
    e_phoff = struct.unpack_from("<Q", elf_bytes, 32)[0]
    e_phentsize, e_phnum = struct.unpack_from("<HH", elf_bytes, 54)
    for idx in range(e_phnum):
        off = e_phoff + idx * e_phentsize
        if off + 56 > len(elf_bytes):
            break
        p_type = struct.unpack_from("<I", elf_bytes, off)[0]
        if p_type != 4:  # PT_NOTE
            continue
        p_offset = struct.unpack_from("<Q", elf_bytes, off + 8)[0]
        p_filesz = struct.unpack_from("<Q", elf_bytes, off + 32)[0]
        end = min(len(elf_bytes), p_offset + p_filesz)
        pos = p_offset
        while pos + 12 <= end:
            namesz, descsz, ntype = struct.unpack_from("<III", elf_bytes, pos)
            pos += 12
            name = elf_bytes[pos : pos + namesz]
            pos += (namesz + 3) & ~3
            desc = elf_bytes[pos : pos + descsz]
            pos += (descsz + 3) & ~3
            if ntype == 3 and name == b"GNU\x00":
                return desc.hex()
    return None


def inspect_sober_apks(sober_dir=SOBER_APK_DIR, compat_path=None):
    """Inspect Sober's installed Roblox APKs read-only (never touches cookies/config)."""
    sober_dir = Path(sober_dir)
    base_apk = sober_dir / "base.apk"
    split_apk = sober_dir / "split_config.x86_64.apk"
    if not base_apk.is_file() or not split_apk.is_file():
        raise LauncherError(
            f"Sober Roblox APKs not found in {sober_dir}. "
            "Launch Sober once so it downloads Roblox, or pass --sober-dir."
        )
    build_id = None
    with zipfile.ZipFile(split_apk, "r") as archive:
        if "lib/x86_64/libroblox.so" not in archive.namelist():
            raise LauncherError("split_config.x86_64.apk does not contain lib/x86_64/libroblox.so")
        # Read first 256 KiB (program headers + PT_NOTE live near the start of the ELF).
        with archive.open("lib/x86_64/libroblox.so", "r") as member:
            head = member.read(262144)
        build_id = _read_gnu_build_id_from_elf(head)
        if not build_id:
            with archive.open("lib/x86_64/libroblox.so", "r") as member:
                build_id = _read_gnu_build_id_from_elf(member.read())

    compat_file = resolve_compat_file(compat_path)
    matched_profile = None
    if compat_file.is_file() and build_id:
        profiles = document(compat_file).get("profiles", [])
        for profile in profiles:
            if profile.get("elf_build_id") == build_id:
                matched_profile = {
                    "version_name": profile.get("version_name"),
                    "version_code": profile.get("version_code"),
                    "status": profile.get("status"),
                    "has_vr_bridge": bool(profile.get("vr_debug_device_bridge")),
                }
                break

    return {
        "sober_dir": str(sober_dir),
        "base_apk": str(base_apk),
        "split_apk": str(split_apk),
        "elf_build_id": build_id,
        "compat_file": str(compat_file),
        "upstream_profile": matched_profile,
        "vr_ready_upstream": bool(matched_profile and matched_profile.get("has_vr_bridge")),
    }


def environment(state=STATE, inherited=None, compat_file=None):
    inherited = os.environ if inherited is None else inherited
    # An allowlist prevents inherited credential, legacy-path and ABI overrides.
    allowed = (
        "DISPLAY", "WAYLAND_DISPLAY", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS",
        "PULSE_SERVER", "PIPEWIRE_REMOTE", "LANG", "LANGUAGE", "LC_ALL", "TZ",
        "USER", "LOGNAME",
    )
    env = {name: inherited[name] for name in allowed if name in inherited}
    env["PATH"] = "/usr/bin:/bin"
    env["HOME"] = str(state / "home")
    env["SNAILXR_ROBLOX_SESSION_RUNTIME"] = inherited.get("XDG_RUNTIME_DIR", f"/run/user/{os.getuid()}")
    env["XDG_RUNTIME_DIR"] = f"/run/user/{os.getuid()}"
    for kind in ("config", "data", "cache", "state"):
        env[f"XDG_{kind.upper()}_HOME"] = str(state / kind)
        env[f"MOCKTAIL_{kind.upper()}_ROOT"] = str(state / kind)
    compat = resolve_compat_file(compat_file, state=state)
    env.update({
        "MOCKTAIL_AUTH_ROOT": str(state / "auth"),
        "MOCKTAIL_PAYLOAD_STORE_ROOT": str(state / "data"),
        "MOCKTAIL_RUNTIME_LIBRARY_DIR": str(BUILD),
        "MOCKTAIL_WORKING_DIRECTORY": str(state / "work"),
        "MOCKTAIL_SKIP_UPDATE_CHECK": "1",
        "MOCKTAIL_VR_ENABLED": "0",
        "MOCKTAIL_USE_REAL_SOBER_PATHS": "0",
        "MOCKTAIL_GRAPHICS_BACKEND": "direct-vulkan",
        "MOCKTAIL_PRELOAD_VULKAN_SHIM": "1",
        "MOCKTAIL_UPDATE_COMPATIBILITY_PATH": str(compat),
        "MOCKTAIL_UPDATE_SIGNING_TRUST_PATH": str(CONFIG / "roblox_signing_certificates.json"),
        "MOCKTAIL_UPDATE_HOST_ABI_REFERENCE": str(CONFIG / "roblox_host_abi_reference.json"),
        "GSETTINGS_BACKEND": "memory",
        "DISABLE_XR_APILAYER_NOV3_xess_upscaler": "1",
    })
    if (DEPS / "lib").is_dir():
        env["LD_LIBRARY_PATH"] = str(DEPS / "lib")
    return env


def sandbox(command, env, state=STATE, *, extra_ro_binds=(), extra_rw_binds=()):
    bwrap = shutil.which("bwrap")
    if not bwrap:
        raise LauncherError("bubblewrap is required; refusing an unsandboxed guest launch")
    args = [
        bwrap, "--die-with-parent", "--new-session", "--unshare-pid",
        "--ro-bind", "/", "/", "--proc", "/proc", "--dev-bind", "/dev", "/dev",
        "--tmpfs", "/tmp", "--tmpfs", "/home",
        "--ro-bind", str(ROOT), str(ROOT), "--bind", str(state), str(state),
    ]
    # Keep payloads and derivation inputs immutable even to the guest process.
    for directory in (state / "data/payloads", state / "profiles", state / "reference"):
        if directory.is_dir():
            args += ["--ro-bind", str(directory), str(directory)]
    if (DEPS / "lib").is_dir() and not _INSTALLED_LAYOUT:
        args += ["--overlay-src", "/usr/lib", "--overlay-src", str(DEPS / "lib"),
                 "--ro-overlay", "/usr/lib"]
    runtime = Path(env.get("SNAILXR_ROBLOX_SESSION_RUNTIME", f"/run/user/{os.getuid()}"))
    if not runtime.is_absolute() or not runtime.is_dir() or runtime.stat().st_uid != os.getuid():
        raise LauncherError("Invalid desktop runtime directory")
    destination_runtime = f"/run/user/{os.getuid()}"
    args += ["--bind", str(state / "runtime"), destination_runtime]
    wayland = env.get("WAYLAND_DISPLAY", "")
    names = ["bus", "at-spi", "pipewire-0", "pulse", "wivrn", "snailxr"]
    if wayland:
        if "/" in wayland or wayland in (".", ".."):
            raise LauncherError("WAYLAND_DISPLAY must be a socket name")
        names.append(wayland)
    for name in names:
        if (runtime / name).exists():
            bind_flag = "--bind" if name == "snailxr" else "--ro-bind"
            args += [bind_flag, str(runtime / name), str(Path(destination_runtime) / name)]
    for src, dst in extra_ro_binds:
        if Path(src).exists():
            args += ["--ro-bind", str(src), str(dst)]
    for src, dst in extra_rw_binds:
        if Path(src).exists():
            args += ["--bind", str(src), str(dst)]
    if Path("/tmp/.X11-unix").is_dir():
        args += ["--ro-bind", "/tmp/.X11-unix", "/tmp/.X11-unix"]
    args += ["--chdir", str(state / "work"), "--"]
    return args + [str(part) for part in command]


def execute(command, env, *, isolated=False, capture=False, extra_ro_binds=(), extra_rw_binds=()):
    if isolated:
        command = sandbox(command, env, extra_ro_binds=extra_ro_binds, extra_rw_binds=extra_rw_binds)
    result = subprocess.run([str(part) for part in command], env=env, cwd=STATE / "work",
                            text=True, capture_output=capture)
    if result.returncode:
        if capture and result.stderr:
            print(result.stderr, file=sys.stderr, end="")
        raise LauncherError(f"Command failed with status {result.returncode}")
    return result.stdout.strip() if capture else ""


def payload_path(payload_id, state=STATE):
    if not PAYLOAD_ID.fullmatch(payload_id):
        raise LauncherError("Invalid payload ID")
    path = state / "data/payloads" / payload_id
    if path.is_symlink() or path.resolve() != path.absolute():
        raise LauncherError("Payload cannot escape its private store")
    return path


def active_payload(env):
    payload_id = execute([BUILD / "mocktail_updater", "verify-current"], env, capture=True)
    return payload_id, payload_path(payload_id)


def runtime_binds(runtime_kind, runtime_manifest, state=STATE):
    """Compute minimal Bubblewrap binds for the selected OpenXR runtime."""
    ro_binds = []
    rw_binds = []
    manifest_dir = Path(runtime_manifest).resolve().parent
    ro_binds.append((manifest_dir, manifest_dir))
    manifest_data = document(runtime_manifest)
    lib_path = manifest_data.get("runtime", {}).get("library_path")
    if isinstance(lib_path, str) and lib_path:
        lib_dir = Path(lib_path).resolve().parent
        if lib_dir != manifest_dir:
            ro_binds.append((lib_dir, lib_dir))
    run_dir = default_snailxr_run_dir()
    if runtime_kind == "snailxr" and run_dir.is_dir():
        # Mount SnailXR IPC at a short path under XDG_RUNTIME_DIR so socket paths
        # never exceed Linux's 108-byte sockaddr_un.sun_path limit.
        guest_run_dir = Path(f"/run/user/{os.getuid()}/snailxr-run")
        rw_binds.append((run_dir, guest_run_dir))
    return ro_binds, rw_binds


def vr_environment(env, payload_id, payload, runtime_spec):
    runtime_kind, runtime = resolve_runtime_spec(runtime_spec)
    runtime = regular(runtime)
    runtime_details = document(runtime).get("runtime")
    if (not isinstance(runtime_details, dict)
            or not isinstance(runtime_details.get("library_path"), str)
            or not runtime_details["library_path"]):
        raise LauncherError("Invalid OpenXR runtime manifest")
    lib_path = Path(runtime_details["library_path"])
    if not lib_path.is_file():
        raise LauncherError(f"OpenXR runtime library missing: {lib_path}")

    session_runtime = Path(env.get("SNAILXR_ROBLOX_SESSION_RUNTIME", f"/run/user/{os.getuid()}"))
    run_dir = default_snailxr_run_dir()
    if runtime_kind == "snailxr":
        pose_ok = (run_dir / "pose.sock").is_socket() or (session_runtime / "snailxr/pose.sock").is_socket()
        frame_ok = (run_dir / "frame.sock").is_socket() or (session_runtime / "snailxr/frame.sock").is_socket()
        if not (pose_ok and frame_ok):
            raise LauncherError(
                "SnailXR server IPC unavailable (missing pose.sock/frame.sock); "
                "start SnailXR Server first."
            )
    elif runtime_kind == "wivrn":
        ipc = session_runtime / "wivrn/comp_ipc"
        if not ipc.is_socket():
            raise LauncherError("WiVRn IPC unavailable; connect the headset first")

    result = dict(env)
    result["XR_RUNTIME_JSON"] = str(runtime)
    result["MOCKTAIL_VR_ENABLED"] = "1"
    # Mocktail only accepts auto|system|wivrn|steamvr|alvr and honors XR_RUNTIME_JSON explicitly.
    result["MOCKTAIL_VR_RUNTIME"] = (
        runtime_kind if runtime_kind in ("auto", "system", "wivrn", "steamvr", "alvr") else "system"
    )
    if runtime_kind == "snailxr" and run_dir.is_dir():
        guest_run_dir = Path(f"/run/user/{os.getuid()}/snailxr-run")
        result["SNAILXR_POSE_SOCKET"] = str(guest_run_dir / "pose.sock")
        result["SNAILXR_FRAME_SOCKET"] = str(guest_run_dir / "frame.sock")
        result["SNAILXR_TEXT_INPUT_SOCKET"] = str(guest_run_dir / "text_input.sock")
    return result, runtime_kind, runtime


def derive(payload_id, reference, env, compat_file=None):
    payload = payload_path(payload_id)
    if digest(reference) != REFERENCE_HASH:
        raise LauncherError("Reference ELF does not match the pinned HostAbi profile")
    output = STATE / "profiles" / payload_id
    if output.is_symlink() or output.resolve().parent != (STATE / "profiles").resolve():
        raise LauncherError("Derivation output escapes the private profile store")
    compat = resolve_compat_file(compat_file)
    execute([BUILD / "mocktail_updater", "derive-host-abi", output, regular(reference),
             CONFIG / "roblox_host_abi_reference.json", payload, compat], env)
    print(f"ABI derived, not approved: {output}")


def vr_health(log):
    path = regular(log)
    if not path.resolve().is_relative_to((STATE / "state").resolve()):
        raise LauncherError("VR evidence log must be inside this launcher's private state directory")
    if path.stat().st_size > 64 * 1024 * 1024:
        raise LauncherError("VR evidence log is too large; rotate it before collecting another sample")
    with path.open(encoding="utf-8", errors="replace") as stream:
        result = vr_status.summarize(stream)
    result["log_age_seconds"] = round(max(0, time.time() - path.stat().st_mtime), 1)
    return result


def _pulse_env(env):
    pulse_env = {
        "PATH": "/usr/bin:/bin",
        "LANG": "C.UTF-8",
        "HOME": env["HOME"],
        "XDG_RUNTIME_DIR": env["SNAILXR_ROBLOX_SESSION_RUNTIME"],
    }
    if "PULSE_SERVER" in env:
        pulse_env["PULSE_SERVER"] = env["PULSE_SERVER"]
    return pulse_env


def _query_pactl_json(kind, pulse_env, label, opt_out_hint):
    try:
        query = subprocess.run(
            ["/usr/bin/pactl", "--format=json", "list", kind],
            capture_output=True, text=True, env=pulse_env, timeout=5,
        )
        items = json.loads(query.stdout) if query.returncode == 0 else []
    except (OSError, ValueError, subprocess.TimeoutExpired) as error:
        raise LauncherError(f"Cannot query {label}; {opt_out_hint}") from error
    return items if isinstance(items, list) else []


def _validate_ui_size(spec):
    match = re.fullmatch(r"([0-9]{3,4})x([0-9]{3,4})", str(spec).strip())
    if not match:
        raise LauncherError(f"Invalid UI size '{spec}' (expected WxH, e.g. 1920x1080)")
    width, height = int(match[1]), int(match[2])
    if not (640 <= width <= 4096 and 360 <= height <= 4096):
        raise LauncherError("UI size must be between 640x360 and 4096x4096")
    return f"{width}x{height}"


def _validate_ui_scale(value):
    try:
        scale = float(value)
    except (TypeError, ValueError) as error:
        raise LauncherError(f"Invalid UI scale '{value}'") from error
    if not (0.5 <= scale <= 3.0):
        raise LauncherError("UI scale must be between 0.5 and 3.0")
    return f"{scale:.2f}"


def configure_vr(env, quality, mirror, diagnostics, audio, runtime_kind="snailxr", mic="auto",
                 ui_size=None, ui_scale=None, home_offset=None):
    if quality not in ("balanced", "quality", "performance", "legacy"):
        raise LauncherError("Invalid VR quality preset")
    if audio not in ("auto", "desktop"):
        raise LauncherError("Invalid VR audio mode")
    if mic not in ("auto", "desktop", "disabled"):
        raise LauncherError("Invalid VR microphone mode")
    resolved_ui_size = _validate_ui_size(
        ui_size if ui_size is not None else os.environ.get("SNAILXR_ROBLOX_UI_SIZE", "1920x1080")
    )
    resolved_ui_scale = _validate_ui_scale(
        ui_scale if ui_scale is not None else os.environ.get("SNAILXR_ROBLOX_UI_SCALE", "1.0")
    )
    resolved_home_offset = (
        home_offset
        if home_offset is not None
        else os.environ.get("SNAILXR_ROBLOX_HOME_OFFSET", "0,0,0")
    )
    result = dict(env)
    result.update({
        "SNAILXR_ROBLOX_VR_QUALITY": quality,
        "SNAILXR_ROBLOX_LIVE_RESOLUTION": os.environ.get("SNAILXR_ROBLOX_LIVE_RESOLUTION", "1"),
        "SNAILXR_ROBLOX_HAND": os.environ.get("SNAILXR_ROBLOX_HAND", "aim"),
        "SNAILXR_ROBLOX_WINDOW": os.environ.get("SNAILXR_ROBLOX_WINDOW", "1280x720"),
        "SNAILXR_ROBLOX_UI_SIZE": resolved_ui_size,
        "SNAILXR_ROBLOX_UI_SCALE": resolved_ui_scale,
        "SNAILXR_ROBLOX_HIDE_WINDOW": "0" if mirror else os.environ.get("SNAILXR_ROBLOX_HIDE_WINDOW", "1"),
        "SNAILXR_ROBLOX_HEADLESS_SURFACE": "0" if mirror else os.environ.get("SNAILXR_ROBLOX_HEADLESS_SURFACE", "1"),
        "MOCKTAIL_SHOW_WINDOW_ON_FIRST_SWAP": "1" if mirror else "0",
        "SNAILXR_ROBLOX_POINTER": "aim" if runtime_kind == "snailxr" else "native",
        "SNAILXR_ROBLOX_HOME_AUTO_CENTER": "1" if runtime_kind == "snailxr" else "0",
        "SNAILXR_ROBLOX_HOME_OFFSET": resolved_home_offset,
        "MOCKTAIL_VR_DESKTOP_MIRROR": "1" if mirror else "0",
        "MOCKTAIL_FRAME_RATE_LIMIT": "unlimited",
        "MOCKTAIL_VSYNC": "off",
        "MOCKTAIL_VR_PERF": "1" if diagnostics else "0",
    })
    if quality != "legacy":
        result["MOCKTAIL_GRAPHICS_QUALITY"] = "auto"
    if os.environ.get("SNAILXR_ROBLOX_WEBRTC_AUDIO") == "1":
        result["SNAILXR_ROBLOX_WEBRTC_AUDIO"] = "1"

    pulse_env = _pulse_env(env) if (audio == "auto" or mic == "auto") else None

    if audio == "auto":
        expected_sink = "snailxr_audio" if runtime_kind == "snailxr" else "wivrn.sink"
        output_device = "SnailXR" if runtime_kind == "snailxr" else "WiVRn"
        sinks = _query_pactl_json(
            "sinks", pulse_env, f"{output_device} audio",
            "use --audio desktop explicitly to skip it",
        )
        matched_sink = next(
            (s for s in sinks if isinstance(s, dict) and s.get("name") == expected_sink),
            None,
        )
        if matched_sink is None:
            raise LauncherError(f"{output_device} audio sink ({expected_sink}) unavailable; use --audio desktop")
        sink_description = matched_sink.get("description")
        if isinstance(sink_description, str) and sink_description.strip():
            output_device = sink_description.strip()
        result.update({
            "SDL_AUDIO_DRIVER": "pulseaudio",
            "PULSE_SINK": expected_sink,
            "MOCKTAIL_AUDIO_OUTPUT_DEVICE": output_device,
            "SDL_AUDIO_DEVICE_STREAM_NAME": "Roblox VR",
        })

    if mic == "disabled":
        result["MOCKTAIL_AUDIO_INPUT_DEVICE"] = "disabled"
    elif mic == "auto":
        if runtime_kind == "snailxr":
            expected_source = "snailxr_microphone"
            label = "SnailXR microphone"
            sources = _query_pactl_json(
                "sources", pulse_env, label,
                "use --mic desktop or --mic disabled explicitly to skip it",
            )
            matched_source = next(
                (s for s in sources if isinstance(s, dict) and s.get("name") == expected_source),
                None,
            )
            if matched_source is None:
                raise LauncherError(
                    f"{label} source ({expected_source}) unavailable; "
                    "start SnailXR Server or use --mic desktop / --mic disabled"
                )
        elif runtime_kind == "wivrn":
            label = "WiVRn microphone"
            sources = _query_pactl_json(
                "sources", pulse_env, label,
                "use --mic desktop or --mic disabled explicitly to skip it",
            )
            matched_source = next(
                (
                    s for s in sources
                    if isinstance(s, dict)
                    and isinstance(s.get("name"), str)
                    and s["name"].startswith("wivrn")
                    and not s["name"].endswith(".monitor")
                ),
                None,
            )
            if matched_source is None:
                raise LauncherError(
                    f"{label} source unavailable; use --mic desktop / --mic disabled"
                )
        else:
            matched_source = None

        if matched_source is not None:
            source_name = matched_source["name"]
            source_description = matched_source.get("description")
            input_device = (
                source_description.strip()
                if isinstance(source_description, str) and source_description.strip()
                else "default"
            )
            result.update({
                "SDL_AUDIO_DRIVER": "pulseaudio",
                "PULSE_SOURCE": source_name,
                "MOCKTAIL_AUDIO_INPUT_DEVICE": input_device,
                "SDL_AUDIO_DEVICE_STREAM_NAME": "Roblox VR",
            })
    return result


def sample_health(log, seconds):
    if not 0 <= seconds <= 30:
        raise LauncherError("VR sample interval must be between 0 and 30 seconds")
    before = vr_health(log)
    if not seconds:
        before["projection_advancing"] = None
        return before
    started = time.monotonic()
    time.sleep(seconds)
    after = vr_health(log)
    elapsed = time.monotonic() - started
    delta = after["projection_submissions"] - before["projection_submissions"]
    after["projection_advancing"] = delta > 0
    after["sample_seconds"] = round(elapsed, 2)
    if delta >= 0:
        after["pc_projection_fps_estimate"] = round(delta / elapsed, 1)
        after["fps_estimate_error_bound"] = round(119 / elapsed, 1)
    window = (after.get("perf_window_seconds") or 0) - (before.get("perf_window_seconds") or 0)
    if window > 0:
        for counter, label in (("presents", "pc_present_fps"), ("frames_submitted", "pc_projection_fps")):
            if counter in after["perf_counters"] and counter in before["perf_counters"]:
                diff = after["perf_counters"][counter] - before["perf_counters"][counter]
                if diff >= 0:
                    after[label] = round(diff / window, 1)
    return after


def _stage_apk_pair(base_apk, split_apk, compat_file, env):
    with tempfile.TemporaryDirectory(prefix="apk-import-", dir=STATE / "cache") as workspace:
        output = execute(
            [
                BUILD / "snailxr-roblox-import",
                STATE / "data",
                workspace,
                CONFIG / "roblox_signing_certificates.json",
                compat_file,
                regular(base_apk),
                regular(split_apk),
            ],
            env,
            capture=True,
        )
    lines = [line.strip() for line in output.splitlines() if line.strip()]
    payload_id = lines[-1] if lines else ""
    payload_path(payload_id)
    return payload_id


def _stage_sober_apks(sober_dir, compat_file, env):
    info = inspect_sober_apks(sober_dir, compat_path=compat_file)
    payload_id = _stage_apk_pair(info["base_apk"], info["split_apk"], compat_file, env)
    return info, payload_id


def _pinned_download_source(abi="x86_64", sources_path=None):
    path = Path(sources_path) if sources_path is not None else (CONFIG / "roblox_download_sources.json")
    catalog = document(path)
    for entry in catalog.get("sources", []):
        if entry.get("abi") != abi:
            continue
        archives = {a.get("filename"): a for a in entry.get("archives", []) if isinstance(a, dict)}
        base = archives.get("base.apk")
        split = archives.get(f"split_config.{abi}.apk")
        if base and split:
            return {
                "version_name": str(entry.get("version_name", "")),
                "version_code": int(entry.get("version_code", 0)),
                "elf_build_id": str(entry.get("elf_build_id", "")).lower(),
                "base": base,
                "split": split,
            }
    raise LauncherError(f"No verified Roblox download source configured for ABI {abi}")


def _download_verified_file(url, dest, expected_sha256, expected_size=None):
    if not isinstance(url, str) or not url.startswith("https://"):
        raise LauncherError("Roblox APK download URL must use HTTPS")
    expected_sha256 = str(expected_sha256).strip().lower()
    if len(expected_sha256) != 64 or any(c not in "0123456789abcdef" for c in expected_sha256):
        raise LauncherError("Invalid expected SHA-256 in Roblox download manifest")
    dest = Path(dest)
    curl = shutil.which("curl")
    try:
        if curl:
            result = subprocess.run(
                [
                    curl, "-fsSL",
                    "--proto", "=https",
                    "--tlsv1.2",
                    "--retry", "2",
                    "--connect-timeout", "20",
                    "--max-time", "360",
                    "-o", str(dest),
                    url,
                ],
                check=False,
                capture_output=True,
                text=True,
            )
            if result.returncode != 0:
                detail = (result.stderr or result.stdout or "").strip()
                raise LauncherError(f"Could not download Roblox APK ({detail or f'curl exit {result.returncode}'})")
        else:
            with urllib.request.urlopen(url, timeout=60) as response, dest.open("wb") as out:
                shutil.copyfileobj(response, out, length=1024 * 1024)
        if expected_size is not None and dest.stat().st_size != int(expected_size):
            raise LauncherError(
                f"Downloaded Roblox APK size mismatch for {dest.name}: "
                f"expected {expected_size}, got {dest.stat().st_size}"
            )
        actual_sha256 = digest(dest)
        if actual_sha256 != expected_sha256:
            raise LauncherError(f"Downloaded Roblox APK SHA-256 mismatch for {dest.name}")
    except Exception:
        dest.unlink(missing_ok=True)
        raise


def _stage_pinned_apks(compat_file, env, sources_path=None):
    source = _pinned_download_source("x86_64", sources_path=sources_path)
    print(
        f"[roblox-vr-snailxr] Downloading verified Roblox {source['version_name']}...",
        flush=True,
    )
    with tempfile.TemporaryDirectory(prefix="apk-download-", dir=STATE / "cache") as dl_dir:
        dl_root = Path(dl_dir)
        base_apk = dl_root / "base.apk"
        split_apk = dl_root / "split_config.x86_64.apk"
        _download_verified_file(
            source["base"]["url"],
            base_apk,
            source["base"]["sha256"],
            source["base"].get("size"),
        )
        _download_verified_file(
            source["split"]["url"],
            split_apk,
            source["split"]["sha256"],
            source["split"].get("size"),
        )
        payload_id = _stage_apk_pair(base_apk, split_apk, compat_file, env)
    return source, payload_id


def _run_canary(payload_id, compat_file, env, compat_ro_binds):
    payload_path(payload_id)
    profile = STATE / "profiles" / payload_id
    if not (profile / "host_abi_profile.json").is_file():
        profile = compat_file
    execute(
        [
            BUILD / "snailxr-roblox-canary",
            STATE / "data",
            payload_id,
            profile,
            BUILD / "mocktail",
            STATE,
        ],
        env,
        isolated=True,
        extra_ro_binds=compat_ro_binds,
    )


def _try_exact_sober_match(sober_dir, compat_file):
    try:
        info = inspect_sober_apks(sober_dir, compat_path=compat_file)
    except (LauncherError, OSError, zipfile.BadZipFile):
        return None
    profile = info.get("upstream_profile")
    if isinstance(profile, dict) and profile.get("status") == "supported" and info.get("elf_build_id"):
        return info
    return None


def setup_roblox(sober_dir, compat_file, env, compat_ro_binds, sources_path=None):
    """Prepare a verified Roblox payload (reusing exact-supported Sober APKs when available,
    otherwise downloading the SHA-256-pinned official Roblox APK) and approve it via canary."""
    sober_match = _try_exact_sober_match(sober_dir, compat_file)
    pinned = None
    if sober_match is not None:
        desired_build_id = sober_match["elf_build_id"]
        desired_version_code = sober_match["upstream_profile"].get("version_code")
    else:
        pinned = _pinned_download_source("x86_64", sources_path=sources_path)
        desired_build_id = pinned["elf_build_id"]
        desired_version_code = pinned["version_code"]

    if desired_build_id:
        try:
            current_id, _ = active_payload(env)
        except LauncherError:
            current_id = ""
        if current_id.endswith(f"-{desired_build_id}"):
            print(f"[roblox-vr-snailxr] Already ready: {current_id}", flush=True)
            return current_id

    payload_id = None
    if desired_version_code and desired_build_id:
        candidate_id = f"{desired_version_code}-{desired_build_id}"
        candidate_dir = STATE / "data/payloads" / candidate_id
        if (candidate_dir / "libroblox.so").is_file() and (candidate_dir / "roblox_payload.json").is_file():
            payload_id = candidate_id
            print(f"[roblox-vr-snailxr] Reusing staged payload: {payload_id}", flush=True)

    if payload_id is None:
        if sober_match is not None:
            payload_id = _stage_apk_pair(
                sober_match["base_apk"], sober_match["split_apk"], compat_file, env
            )
        else:
            _, payload_id = _stage_pinned_apks(compat_file, env, sources_path=sources_path)
        print(f"[roblox-vr-snailxr] Staged: {payload_id}", flush=True)

    _run_canary(payload_id, compat_file, env, compat_ro_binds)
    print(f"[roblox-vr-snailxr] Ready: {payload_id}", flush=True)
    return payload_id


def setup_sober(sober_dir, compat_file, env, compat_ro_binds):
    """Compatible alias for setup_roblox."""
    return setup_roblox(sober_dir, compat_file, env, compat_ro_binds)


def parser():
    result = argparse.ArgumentParser(description=__doc__)
    sub = result.add_subparsers(dest="command", required=True)
    sub.add_parser("status")
    doc = sub.add_parser("doctor")
    doc.add_argument("--runtime", default="snailxr")
    sober_st = sub.add_parser("sober-status", help="Inspect Sober's installed Roblox APKs read-only")
    sober_st.add_argument("--sober-dir", type=Path, default=SOBER_APK_DIR)
    sober_st.add_argument("--compat-file", type=Path, default=None)
    sober_imp = sub.add_parser("import-sober", help="Stage Roblox APKs directly from Sober's Flatpak data (read-only)")
    sober_imp.add_argument("--sober-dir", type=Path, default=SOBER_APK_DIR)
    sober_imp.add_argument("--compat-file", type=Path, default=None)
    sober_setup = sub.add_parser("setup-sober", help="Prepare verified Roblox APKs and approve them in one step")
    sober_setup.add_argument("--sober-dir", type=Path, default=SOBER_APK_DIR)
    sober_setup.add_argument("--compat-file", type=Path, default=None)
    roblox_setup = sub.add_parser("setup-roblox", help="Prepare verified Roblox APKs (Sober fast-path or verified download) and approve them")
    roblox_setup.add_argument("--sober-dir", type=Path, default=SOBER_APK_DIR)
    roblox_setup.add_argument("--compat-file", type=Path, default=None)
    health = sub.add_parser("vr-status", help="Print only allowlisted VR counters, never raw log lines")
    health.add_argument("--log", type=Path, required=True)
    health.add_argument("--sample-seconds", type=float, default=0)
    imported = sub.add_parser("import-apks", help="Verify and stage only; never activate")
    imported.add_argument("base", type=Path)
    imported.add_argument("split", type=Path)
    imported.add_argument("--compat-file", type=Path, default=None)
    derived = sub.add_parser("derive")
    derived.add_argument("payload_id")
    derived.add_argument("reference", type=Path)
    derived.add_argument("--compat-file", type=Path, default=None)
    canary = sub.add_parser("canary", help="Two desktop canaries, then ABI approval")
    canary.add_argument("payload_id")
    canary.add_argument("--compat-file", type=Path, default=None)
    for name in ("desktop", "vr", "probe"):
        launched = sub.add_parser(name)
        if name != "desktop":
            launched.add_argument("--runtime", default="snailxr",
                                  help="OpenXR runtime: 'snailxr' (default), 'wivrn', or manifest path")
        if name in ("desktop", "vr"):
            launched.add_argument("--compat-file", type=Path, default=None)
        if name == "vr":
            launched.add_argument("--quality", choices=("balanced", "quality", "performance", "legacy"), default="balanced")
            launched.add_argument("--mirror", action="store_true", help="Enable an extra desktop eye copy")
            launched.add_argument("--diagnostics", action="store_true", help="Collect per-stage PC/XR timings")
            launched.add_argument("--audio", choices=("auto", "desktop"), default="auto")
            launched.add_argument("--mic", choices=("auto", "desktop", "disabled"), default="auto",
                                  help="Microphone routing: 'auto' (SnailXR Quest mic), 'desktop', or 'disabled'")
            launched.add_argument("--ui-size", default=None,
                                  help="Virtual Roblox UI viewport (WxH, default 1920x1080, decoupled from desktop)")
            launched.add_argument("--ui-scale", default=None,
                                  help="Virtual Roblox UI DPI scale (0.5-3.0, default 1.0)")
            launched.add_argument("--home-offset", default=None,
                                  help="Roblox Home camera offset x,y,z in metres (default 0,0,0)")
    return result


def main(argv=None):
    options = parser().parse_args(argv)
    os.umask(0o077)
    for path in (STATE, *(STATE / name for name in (
            "home", "config", "data", "cache", "state", "auth", "work", "profiles", "runtime"))):
        private_directory(path)
    lock = os.open(STATE / "launcher.lock", os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
    if options.command not in ("status", "doctor", "vr-status", "sober-status"):
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as error:
            os.close(lock)
            raise LauncherError("Another isolated launcher operation is running") from error
    try:
        compat_override = getattr(options, "compat_file", None)
        compat_file = resolve_compat_file(compat_override)
        env = environment(compat_file=compat_override)
        compat_ro_binds = _extra_compat_binds(compat_file)
        if options.command == "doctor":
            required = [BUILD / name for name in (
                "mocktail", "mocktail_updater", "snailxr-roblox-canary", "snailxr-roblox-import")]
            for path in required:
                regular(path)
            runtime_kind, runtime_path = resolve_runtime_spec(options.runtime)
            regular(runtime_path)
            ro_binds, rw_binds = runtime_binds(runtime_kind, runtime_path)
            execute(["/usr/bin/true"], env, isolated=True,
                    extra_ro_binds=ro_binds, extra_rw_binds=rw_binds)
            print(f"Host built; filesystem sandbox operational; runtime={runtime_kind} ({runtime_path})")
            print(f"Private state: {STATE}")
            print(f"Compatibility catalog: {compat_file}")
            if SOBER_APK_DIR.is_dir():
                info = inspect_sober_apks(compat_path=compat_override)
                print(f"Sober APKs detected: build_id={info['elf_build_id']} "
                      f"vr_ready_upstream={info['vr_ready_upstream']}")
        elif options.command == "sober-status":
            print(json.dumps(inspect_sober_apks(options.sober_dir, compat_path=compat_override), indent=2))
        elif options.command == "import-sober":
            info, payload_id = _stage_sober_apks(options.sober_dir, compat_file, env)
            print(payload_id)
            print(f"Sober signed payload staged (build_id={info['elf_build_id']}); activation unchanged.")
        elif options.command in ("setup-sober", "setup-roblox"):
            setup_roblox(options.sober_dir, compat_file, env, compat_ro_binds)
        elif options.command == "status":
            print(execute([BUILD / "mocktail_updater", "status"], env, capture=True))
        elif options.command == "vr-status":
            print(json.dumps(sample_health(options.log, options.sample_seconds), indent=2))
        elif options.command == "import-apks":
            with tempfile.TemporaryDirectory(prefix="apk-import-", dir=STATE / "cache") as workspace:
                print(execute([BUILD / "snailxr-roblox-import", STATE / "data", workspace,
                               CONFIG / "roblox_signing_certificates.json",
                               compat_file,
                               regular(options.base), regular(options.split)], env, capture=True))
            print("Signed payload staged; activation unchanged.")
        elif options.command == "derive":
            derive(options.payload_id, options.reference, env, compat_file=compat_override)
        elif options.command == "canary":
            _run_canary(options.payload_id, compat_file, env, compat_ro_binds)
        elif options.command == "probe":
            runtime_kind, runtime_path = resolve_runtime_spec(options.runtime)
            env["XR_RUNTIME_JSON"] = str(regular(runtime_path))
            ro_binds, rw_binds = runtime_binds(runtime_kind, runtime_path)
            execute([BUILD / "mocktail-vr-probe", "--scene", "--frames", "120"],
                    env, isolated=True, extra_ro_binds=ro_binds, extra_rw_binds=rw_binds)
        else:
            payload_id, payload = active_payload(env)
            ro_binds, rw_binds = list(compat_ro_binds), []
            if options.command == "vr":
                env, runtime_kind, runtime_path = vr_environment(env, payload_id, payload, options.runtime)
                rt_ro, rw_binds = runtime_binds(runtime_kind, runtime_path)
                ro_binds.extend(rt_ro)
                env = configure_vr(env, options.quality, options.mirror, options.diagnostics, options.audio,
                                   runtime_kind=runtime_kind, mic=options.mic,
                                   ui_size=options.ui_size, ui_scale=options.ui_scale,
                                   home_offset=options.home_offset)
                print(
                    f"[roblox-vr-snailxr] runtime={runtime_kind} quality={options.quality} "
                    f"ui={env['SNAILXR_ROBLOX_UI_SIZE']}@{env['SNAILXR_ROBLOX_UI_SCALE']}x "
                    f"window={'mirror' if options.mirror else 'hidden'} "
                    f"home_offset={env['SNAILXR_ROBLOX_HOME_OFFSET']} "
                    f"pointer={env.get('SNAILXR_ROBLOX_POINTER', 'native')} "
                    f"audio={options.audio} ({env.get('MOCKTAIL_AUDIO_OUTPUT_DEVICE', 'default')}) "
                    f"mic={options.mic} ({env.get('MOCKTAIL_AUDIO_INPUT_DEVICE', 'default')})",
                    flush=True,
                )
            execute([BUILD / "mocktail", "--windowed",
                     "--vr" if options.command == "vr" else "--no-vr"],
                    env, isolated=True, extra_ro_binds=ro_binds, extra_rw_binds=rw_binds)
    finally:
        os.close(lock)
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (LauncherError, OSError, ValueError) as error:
        print(f"[roblox-vr-snailxr] {error}", file=sys.stderr)
        sys.exit(2)
    except KeyboardInterrupt:
        sys.exit(130)
