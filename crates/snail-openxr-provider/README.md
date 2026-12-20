# snail-openxr-provider (`libsnailxr_openxr.so`)

SnailXR's standalone Linux OpenXR 1.0/1.1 runtime, backed directly by `snail-server`'s existing local Unix IPC contracts — zero SteamVR and zero Monado required.

See [RFC-0011](../../docs/rfcs/RFC-0011-native-openxr-runtime.md) for the architecture decision, trade-off analysis, and roadmap milestones.

## What Works (Playable Vertical Slice)

- **Khronos OpenXR Loader Integration**: Exports `xrNegotiateLoaderRuntimeInterface` and loads via standard `libopenxr_loader.so.1` using `XR_RUNTIME_JSON` (`snailxr_openxr.json`).
- **Direct `snail-server` IPC (Nonblocking)**:
  - **Canal A (`pose.sock`, v2/v3/v4)**: Live Quest HMD pose, left/right Touch Plus controller poses, buttons, triggers, grips, thumbsticks, and haptic vibration (`xrApplyHapticFeedback` / `xrStopHapticFeedback`).
  - **Canal B (`frame.sock`, `SOCK_SEQPACKET` + `SCM_RIGHTS`)**: Direct zero-copy Vulkan DMA-BUF swapchain submission (`array_size == 1`), VRAM copy/resolve pool for multiview (`array_size == 2`) / MSAA swapchains, plus live Auto-DRS eye resolution, SSW frame pacing (`pace_divisor`), and Quest IPD / asymmetric FOV (`ServerOpticsMsg`).
- **OpenXR Extensions**:
  - `XR_KHR_vulkan_enable`
  - `XR_KHR_vulkan_enable2` (`xrCreateVulkanInstanceKHR`, `xrCreateVulkanDeviceKHR`, `xrGetVulkanGraphicsDevice2KHR`, `xrGetVulkanGraphicsRequirements2KHR`)
  - `XR_META_touch_controller_plus`
  - `XR_KHR_convert_timespec_time`
  - `XR_MND_headless`
- **Reference & Action Spaces**: `VIEW`, `LOCAL`, `STAGE` (with `xrGetReferenceSpaceBoundsRect` 2.0 m × 2.0 m standing bounds), rotated offsets, `XrSpaceVelocity`, and controller `grip/pose` + `aim/pose` action spaces.
- **Interaction Profiles** (priority order):
  1. `/interaction_profiles/meta/touch_controller_plus`
  2. `/interaction_profiles/oculus/touch_controller`
  3. `/interaction_profiles/khr/simple_controller`
- **Swapchain Formats**: `R8G8B8A8_SRGB`, `B8G8R8A8_SRGB`, `R8G8B8A8_UNORM`, `B8G8R8A8_UNORM`, `R16G16B16A16_SFLOAT`, `D32_SFLOAT`, `D24_UNORM_S8_UINT`, `D32_SFLOAT_S8_UINT`.

---

## Building the OpenXR Runtime Bundle

Build `libsnailxr_openxr.so` and generate `snailxr_openxr.json`:

```sh
./tools/build_openxr_runtime.sh
```

This creates:
- `target/snailxr-openxr/libsnailxr_openxr.so`
- `target/snailxr-openxr/snailxr_openxr.json`

To activate SnailXR as your default user OpenXR runtime (`~/.config/openxr/1/active_runtime.json`, backing up any existing config):

```sh
./tools/build_openxr_runtime.sh --activate
# Restore previous runtime later:
./tools/build_openxr_runtime.sh --restore
```

Or keep your system default untouched and pass `XR_RUNTIME_JSON` per game (recommended).

---

## Playing Native OpenXR Games

Start `snail-server` (or SnailXR Hub) and connect your Quest first so `pose.sock` and `frame.sock` are live in `~/.local/share/snailxr/run/`.

### 1. Godot 4 (Native Linux Vulkan OpenXR)

1. In Godot 4 Project Settings, enable **XR -> OpenXR -> Enabled** and **XR -> Shaders -> Enabled** (Forward+ or Mobile Vulkan renderer).
2. Configure action map bindings for **Meta Touch Plus**, **Oculus Touch**, or **Simple Controller**.
3. Launch the editor or exported Linux binary with:

```sh
XR_RUNTIME_JSON="$PWD/target/snailxr-openxr/snailxr_openxr.json" \
  ./my-godot-vr-game.x86_64
```

### 2. Unity (OpenXR Plugin — Native Linux Vulkan or Proton)

1. In Unity **Project Settings -> XR Plug-in Management**, enable **OpenXR** and add the **Meta Quest Touch Plus** or **Oculus Touch Controller Profile** interaction profile.
2. Under **Player Settings -> Graphics APIs**, ensure **Vulkan** is selected.
3. Launch a native Linux Vulkan build with:

```sh
XR_RUNTIME_JSON="$PWD/target/snailxr-openxr/snailxr_openxr.json" \
  ./MyUnityVRGame.x86_64 -force-vulkan
```

### 3. Beat Saber (`-vrmode openxr` via Steam / Proton)

In Steam -> Beat Saber -> **Properties -> Launch Options**:

```sh
XR_RUNTIME_JSON="/absolute/path/to/SnailXR/target/snailxr-openxr/snailxr_openxr.json" \
  %command% -vrmode openxr
```

> **Note on Proton/Wine**: `libsnailxr_openxr.so` automatically detects `PROTON_VR_RUNTIME` / `WINEPREFIX` / `WINELOADERNOEXEC` and trims Linux-only DRM modifier extension names when advertising Vulkan device extensions to `winevulkan.dll`, while discovering sockets in `$HOME/.local/share/snailxr/run/` inside `pressure-vessel`.

---

## Environment Variables & Diagnostics

| Variable | Purpose |
| --- | --- |
| `XR_RUNTIME_JSON` | Path to `snailxr_openxr.json` read by Khronos `libopenxr_loader.so.1`. |
| `SNAILXR_POSE_SOCKET` / `SNAILXR_POSE_V2_SOCKET` | Override Canal A (`pose.sock`) path. |
| `SNAILXR_FRAME_SOCKET` | Override Canal B (`frame.sock`) path. |
| `SNAILXR_EYE_WIDTH` / `SNAILXR_EYE_HEIGHT` | Fallback recommended eye size before `ServerFrameFeedbackMsg` arrives (default `1440×1584`). |
| `SNAILXR_REFRESH_MILLIHZ` | Fallback refresh rate in mHz before feedback arrives (default `90000`). |
| `SNAILXR_OPENXR_SYNTHETIC=1` | Force offline deterministic synthetic tracking (`[0, 1.6, -0.5]`) without connecting to IPC sockets. |
| `SNAILXR_OPENXR_VIRTUAL_SWAPCHAIN=1` | Allow headless `memfd` virtual swapchains for automated CI testing without a Vulkan GPU. |

---

## Testing & Verification

Run the full unit and end-to-end Unix socket integration test suite (exercises `xrNegotiateLoaderRuntimeInterface`, `pose.sock`, `frame.sock`, Touch Plus / Oculus Touch / KHR Simple actions, haptics, `STAGE`/`LOCAL`/`VIEW` spaces, swapchains, `XR_KHR_vulkan_enable`/`enable2`, and synthetic fallback):

```sh
cargo test -p snail-openxr-provider
cargo test -p snail-openxr-layer
cargo clippy -p snail-openxr-provider --all-targets -- -D warnings
```

---

## Calibrated In-Process Lab Input (CAL-4 / RFC-0004)

`CalibrationWorker`, `RemoteInputClaim`, `app_space_binding`, `install_calibration`, `submit_calibrated_tracking`, `calibration_status`, `last_view_tracking`, and `revoke_calibration` remain available for controlled same-process host calibration harnesses (see [RFC-0004](../../docs/rfcs/RFC-0004-CALIBRATED-LOCAL-HANDOFF.md)). Pure `XR_MND_headless` sessions do not auto-connect to `pose.sock`/`frame.sock` unless explicitly configured via `configure_runtime_ipc` or environment variables.
