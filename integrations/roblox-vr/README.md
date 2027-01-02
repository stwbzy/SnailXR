# Roblox VR bridge for SnailXR (`integrations/roblox-vr`)

Optional companion integration that runs **Roblox in native PCVR mode** on Linux over
**SnailXR's native OpenXR runtime** (`libsnailxr_openxr.so`), using Sober's installed
x86-64 Roblox APKs strictly read-only and running the guest inside a Bubblewrap sandbox.

## Key features

- **SnailXR native OpenXR runtime**: uses `~/.local/share/snailxr/current/openxr/snailxr_openxr.json`
  (or `$SNAILXR_OPENXR_MANIFEST`) directly via `pose.sock` and `frame.sock`.
- **Headset audio + microphone (Voice Chat)**: routes output to `snailxr_audio` and
  Quest microphone capture to `snailxr_microphone`, including verified FMOD native input
  capture hooks for Roblox Build `3222` (`a67a91ef...`).
- **Floating in-VR keyboard (`TEXT_INPUT_V1` / `text_input.sock`)**: focusing any Roblox
  TextBox (search, chat, login) automatically pops up SnailXR's standalone 3D floating
  keyboard without opening the desktop monitor, and injects UTF-8 text, Backspace, Enter
  and Escape straight into Roblox without requiring Wayland window focus.
- **SnailXR-friendly Home recenter**: auto-centers on entering Roblox Home and lets you
  recenter manually by holding **Left X + Y** for 1.5 s (avoiding conflicts with
  SnailXR's Left Menu button; Left Menu still works on other OpenXR runtimes).
- **Read-only Sober integration**: inspects and stages signed APKs from
  `~/.var/app/org.vinegarhq.Sober/data/sober/packages/x86_64/com.roblox.client/` without
  ever touching Sober cookies or configuration.
- **External compatibility catalog**: place an updated `roblox_compatibility.json` in
  `~/.local/state/snailxr/roblox-vr/profiles/` or pass `--compat-file` /
  `SNAILXR_ROBLOX_COMPAT_FILE` to adopt new Roblox builds without rebuilding SnailXR.

## Install (one-click in SnailXR Server — recommended)

No Sober installation or terminal commands are required:

1. Open **SnailXR Server → This PC** and click **Install Roblox VR**.
2. SnailXR downloads the matching companion release, verifies its SHA-256 checksum,
   installs into `~/.local/share/snailxr/roblox-vr/`, prepares the SHA-256-pinned
   official Roblox build (or reuses Sober's local APKs read-only if they already match
   a verified build), and approves it inside a Bubblewrap sandbox automatically.

### Manual / CLI install

You can also run the same automated setup from a terminal:

```sh
snailxr-hub-cli roblox setup
```

Or download `snailxr-roblox-vr-<VERSION>-linux-x86_64.tar.gz` from the SnailXR release,
extract it, and run:

```sh
./install.sh
~/.local/share/snailxr/roblox-vr/tools/roblox-vr.sh setup-roblox
```

Once ready, **Roblox VR** appears in **SnailXR Server** and inside the Quest **Isla**
game launcher.

## Build from source

Requires CMake, Ninja, C++17 toolchain, `bubblewrap`, `python3`, `gtest`, and Mocktail's
build dependencies (`SDL3 >= 3.4`, `SDL3_ttf`, `libutf8proc`, `libyaml`, `libelf`,
`minizip`, `capstone`, `fontconfig`, `nlohmann-json`, `libcurl`, `OpenSSL`, `GTK4`,
`libadwaita >= 1.6`, `WebKitGTK 6.0`).

```sh
# 1. Clone pinned Mocktail commit and build with SnailXR CMake overlays
bash integrations/roblox-vr/launcher/build.sh

# 2. Run C++ and Python unit tests
ctest --test-dir integrations/roblox-vr/build-roblox-launcher --output-on-failure
python3 -m unittest discover -s integrations/roblox-vr/launcher -v

# 3. Optional: package the companion tarball
bash integrations/roblox-vr/package.sh --version 0.5.0
```

## CLI usage

```sh
# Check host build, Bubblewrap sandbox, SnailXR OpenXR manifest, and Sober APKs
./tools/roblox-vr.sh doctor

# Inspect Sober's installed APKs (read-only)
./tools/roblox-vr.sh sober-status

# Stage signed APKs from Sober into isolated storage
./tools/roblox-vr.sh import-sober

# Run two desktop canaries and approve a supported payload
./tools/roblox-vr.sh canary <VERSIONCODE-BUILDID>

# Launch Roblox in VR over SnailXR (audio + Quest microphone enabled by default)
./tools/roblox-vr.sh vr --quality balanced

# Override audio or microphone routing
./tools/roblox-vr.sh vr --audio desktop --mic desktop
./tools/roblox-vr.sh vr --mic disabled
```

## Environment variables

| Variable | Default | Effect |
| --- | --- | --- |
| `SNAILXR_OPENXR_MANIFEST` | `~/.local/share/snailxr/current/openxr/snailxr_openxr.json` | Override OpenXR runtime manifest |
| `SNAILXR_ROBLOX_COMPAT_FILE` | `profiles/roblox_compatibility.json` or `config/` | Override Roblox compatibility catalog |
| `SNAILXR_ROBLOX_STATE_DIR` | `~/.local/state/snailxr/roblox-vr` (installed) | Override private isolated state directory |
| `SNAILXR_ROBLOX_LIVE_RESOLUTION` | `1` | Dynamically apply eye resolution updates from SnailXR (~120–240 ms) |
| `SNAILXR_ROBLOX_UI_SIZE` | `1920x1080` | Virtual Roblox HUD/UI viewport decoupled from desktop window/monitor (`--ui-size`) |
| `SNAILXR_ROBLOX_UI_SCALE` | `1.0` | Virtual Roblox Android DPI scale `0.5–3.0` (`--ui-scale`) |
| `SNAILXR_ROBLOX_HIDE_WINDOW` | `1` (unless `--mirror`) | Keep desktop window hidden via `VK_EXT_headless_surface` |
| `SNAILXR_ROBLOX_HOME_OFFSET` | `0,0,0` | Optional Roblox Home camera offset (`x,y,z` m, `--home-offset`) |
| `SNAILXR_ROBLOX_HAND` | `aim` | Align Roblox controller ray to OpenXR `aim` (`grip` reverts) |
| `SNAILXR_ROBLOX_WINDOW` | `1280x720` | Desktop mirror window size (only used with `--mirror`) |
| `SNAILXR_ROBLOX_WEBRTC_AUDIO` | `0` | Diagnostic toggle for `FFlagDebugUseWebRtcAudioDevices` |

See [`THIRD_PARTY.md`](THIRD_PARTY.md) for Mocktail licensing details.
