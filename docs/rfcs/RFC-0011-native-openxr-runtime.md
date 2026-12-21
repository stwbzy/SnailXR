# RFC-0011: Native OpenXR Runtime Strategy & Playable Vertical Slice (`libsnailxr_openxr.so`)

- **Status**: Accepted — Phase 1 (vertical slice) & Phase 2 (composition & extension polish) implemented
- **Date**: 2026-12-20
- **Scope**: Linux native OpenXR 1.0/1.1 runtime (`crates/snail-openxr-provider` -> `libsnailxr_openxr.so` + `XR_RUNTIME_JSON`), backed directly by `snail-server`'s existing `pose.sock` (Canal A v2/v3/v4) and `frame.sock` (Canal B DMA-BUF `SOCK_SEQPACKET`)
- **Related**:
  - [ADR-0007](../decisions/ADR-0007-M9-OPENXR-API-LAYER.md)
  - [ADR-0008](../decisions/ADR-0008-PCVR-PROVIDER-CAPTURE-ENCODE.md)
  - [RFC-0004](RFC-0004-CALIBRATED-LOCAL-HANDOFF.md)
  - [RFC-0005](RFC-0005-CONTROLLED-LIVE-PCVR.md)
  - [RFC-0007](RFC-0007-SYNCHRONOUS-SPACEWARP.md)

---

## 1. Problem Statement

SnailXR already streams SteamVR/OpenVR titles on Linux with zero SteamVR dependency via `crates/snail-vrclient` (`vrclient.so`), which speaks two versioned local Unix IPC contracts directly to `snail-server`:

- **Canal A (`pose.sock`, `AF_UNIX` `SOCK_STREAM`, v2/v3/v4)**: newest-only HMD pose (position, orientation, linear/angular velocity, validity flags, sequence), left/right Touch Plus controller poses/buttons/triggers/grips/thumbsticks, estimated/Meta body trackers (v3), optical hand joints (v4), and nonblocking outgoing `HapticPulseCmd` vibration pulses.
- **Canal B (`frame.sock`, `AF_UNIX` `SOCK_SEQPACKET` + `SCM_RIGHTS`)**: Vulkan DMA-BUF image registration (`RegisterImageMsg` + `dmabuf_fd`), per-eye frame submission (`SubmitEyeMsg` + optional `acquire_sync_fd`), unregistration (`UnregisterImageMsg`), and nonblocking server-to-client feedback (`ServerFrameFeedbackMsg` for live Auto-DRS eye resolution, refresh rate, and SSW pacing divisor; `ServerOpticsMsg` for live headset IPD and asymmetric per-eye OpenXR FOV).

However, the PCVR ecosystem has shifted decisively toward **native OpenXR**:

- **Godot 4** defaults exclusively to OpenXR (`XR_KHR_vulkan_enable` / `XR_KHR_vulkan_enable2`).
- **Unity XR Plugin Management** recommends OpenXR over legacy OpenVR (and newer Unity releases drop OpenVR altogether).
- **Beat Saber** supports `-vrmode openxr`, avoiding OpenVR legacy input quirks.
- **Unreal Engine / UEVR** and flight simulators (**MSFS**, **DCS**, **X-Plane**) target OpenXR as their primary VR API.

Before this RFC, SnailXR had only two experimental OpenXR pieces:

1. `crates/snail-openxr-layer`: an explicit OpenXR API layer that observes metadata or injects poses into a foreign runtime, but cannot provide an `XrSystem`, swapchains, or zero-copy frame capture without an underlying third-party runtime (ADR-0008).
2. `crates/snail-openxr-provider`: a lab-only synthetic provider (`64x64` swapchains, no controllers/actions, no `STAGE` space, no `XR_KHR_vulkan_enable2`, no `pose.sock`/`frame.sock` integration).

This RFC evaluates the architectural options for supporting native OpenXR games cleanly in SnailXR, selects a concrete long-term strategy, and specifies the Phase 1 playable vertical slice.

---

## 2. Options Evaluated

### Option A: Evolve `crates/snail-openxr-provider` into a Standalone Minimal OpenXR 1.0/1.1 Runtime (`libsnailxr_openxr.so`)

Evolve the existing Rust `cdylib` crate into a self-contained OpenXR 1.0/1.1 runtime loaded directly by the standard Khronos `libopenxr_loader.so.1` via `XR_RUNTIME_JSON` (`snailxr_openxr.json`), talking directly to the unmodified `snail-server` over `pose.sock` and `frame.sock`:

```mermaid
flowchart LR
    App["Native OpenXR App\n(Godot / Unity / Beat Saber / WineOpenXR)"]
    Loader["Khronos libopenxr_loader.so.1\n(XR_RUNTIME_JSON)"]
    Runtime["libsnailxr_openxr.so\n(snail-openxr-provider)"]
    PoseSock["pose.sock\n(Canal A v2/v3/v4: HMD + Touch Plus + Haptics)"]
    FrameSock["frame.sock\n(Canal B SEQPACKET + SCM_RIGHTS DMA-BUF)"]
    Server["snail-server\n(Unmodified: Compositor + SSW + VA-API/NVENC)"]
    Quest["Meta Quest\n(snail-quest)"]

    App --> Loader --> Runtime
    Runtime <--> PoseSock <--> Server
    Runtime <--> FrameSock <--> Server
    Server <--> Quest
```

Key properties:
- **Zero changes to `snail-server`**: `libsnailxr_openxr.so` is just another Canal A + Canal B client alongside `vrclient.so`.
- **Zero extra compositor hop**: on `xrEndFrame`, left/right Vulkan swapchain DMA-BUF images go directly to `snail-server`'s `ZeroCopyVideoSession` for SBS composition, SSW motion estimation, and VA-API/NVENC encoding.
- **Direct OpenXR-to-OpenXR mapping**: Quest poses, asymmetric FOVs, Touch Plus button/axis semantics, `STAGE`/`LOCAL` reference spaces, and OpenXR hand tracking (Canal A v4) map natively without double coordinate/input translation.
- **Self-contained Rust `cdylib`**: links only `libc` and dynamically loads `libvulkan.so.1` via `ash::Entry::load()`. No external daemon beyond `snail-server`.

### Option B: Thin Driver / Bridge

Two sub-options exist under a thin bridge architecture:

#### Option B1: Monado Driver / Plugin (`monado-service` + `libopenxr_monado.so`)

Implement a SnailXR HMD/controller/compositor driver inside Monado (similar to WiVRn's fork of Monado or an out-of-tree Monado driver talking to `pose.sock`/`frame.sock`).

- Pros: Inherits Monado's broad OpenXR extension coverage (`XR_KHR_opengl_enable`, `XR_EXT_hand_tracking`, `XR_KHR_composition_layer_quad`, CTS compliance, multi-client IPC compositor).
- Cons:
  - **Violates SnailXR's zero-Monado / zero-SteamVR architecture**: requires shipping, building, or tracking upstream Monado's C/C++ internal driver ABI (which is explicitly unstable across releases; WiVRn itself maintains a pinned Monado fork rather than using distro Monado).
  - **Double-daemon & compositor overhead**: introduces `monado-service` in addition to `snail-server`, adding an extra Vulkan composition pass, IPC hop, and frame-pacing scheduler fighting `snail-server`'s Auto-DRS, SSW pacing (`pace_divisor`), and `min_send_lead_ms` pipeline.
  - **Linux distro packaging friction**: distro Monado packages vary wildly across Arch, Fedora, Ubuntu, SteamOS, and Flatpak, and out-of-tree binary drivers break on every Monado update.

#### Option B2: OpenXR-to-OpenVR Shim (OpenComposite-style over `snail-vrclient`)

Write or bundle a shim translating OpenXR calls into OpenVR `IVRSystem`/`IVRCompositor`/`IVRInput` calls backed by SnailXR's `vrclient.so`.

- Pros: Reuses `snail-vrclient`'s existing Vulkan export and action/overlay plumbing immediately.
- Cons:
  - **Lossy double translation**: Quest (OpenXR) -> `snail-server` -> OpenVR (`vrclient.so`, converting Touch Plus grip to OpenVR `/pose/raw`, synthesizing SteamVR action manifests, mapping FOV to OpenVR tangents) -> OpenXR shim (converting back to OpenXR spaces, actions, and views!).
  - **Extra latency and ABI fragility**: `IVRCompositor::Submit` always copies into `VulkanExportBridge` slots, whereas a native OpenXR runtime owns the swapchain `VkImage`s directly and can allocate them DMA-BUF-exportable from the start (zero extra VRAM copy for `array_size=1` swapchains!).
  - **Poor fit for modern OpenXR extensions**: OpenXR 1.1, `XR_KHR_vulkan_enable2`, asymmetric multiview swapchains, native OpenXR action profiles (`/interaction_profiles/meta/touch_controller_plus`), and future `XR_EXT_hand_tracking` / `XR_KHR_composition_layer_depth` do not map cleanly through OpenVR's frozen C++ ABI.

---

## 3. Concrete Trade-Off Matrix

| Criterion | Option A: Standalone `libsnailxr_openxr.so` (`snail-openxr-provider`) | Option B1: Monado Driver / Plugin | Option B2: OpenXR-to-OpenVR Shim over `vrclient.so` |
| --- | --- | --- | --- |
| **End-to-end latency** | **Lowest**: 0 extra compositor passes; direct `xrEndFrame` -> `frame.sock` -> `snail-server` encode. Pacing directly driven by `ServerFrameFeedbackMsg` (`refresh_millihz`, `pace_divisor`). | **Medium-High**: Extra `monado-service` IPC hop + Monado compositor/pacer competing with `snail-server` SSW pacing (+2–6 ms jitter risk). | **Medium**: Extra OpenXR->OpenVR translation + mandatory VRAM copy in `VulkanExportBridge` (+1–3 ms). |
| **Zero-SteamVR / zero-Monado philosophy** | **100% aligned**: Single Rust workspace, zero third-party VR daemon, consistent with `snail-vrclient` and ADR-0008. | **Violates**: Requires `monado-service` or a vendored C/C++ Monado fork (large maintenance burden). | **Partially aligned**: No SteamVR/Monado, but permanently couples OpenXR evolution to OpenVR's deprecated ABI. |
| **Linux distro dependencies** | **Minimal**: Pure Rust `cdylib` (`libc` + dynamic `libvulkan.so.1` + standard system `libopenxr_loader.so.1`). Works identically on Arch, Fedora, Ubuntu, SteamOS, NixOS. | **Heavy**: C/C++ Monado build or pinned fork, libdrm/udev/xrt/glslang/eigen/OpenCV-adjacent deps, unstable internal driver ABI. | **Minimal**: Pure Rust/C++, same deps as `vrclient.so`, plus OpenXR->OpenVR shim maintenance. |
| **Vulkan DMA-BUF zero-copy sharing** | **Optimal**: Runtime allocates swapchain `VkImage`s directly with `VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT` + DRM modifiers for `array_size=1` (true zero-copy), with GPU copy/resolve pool only for `array_size=2` multiview or MSAA. | **Good** (when forked/customized), but Monado's default compositor renders an intermediate surface unless bypassed with a custom target driver. | **Suboptimal**: OpenVR `Submit` receives app-owned images not guaranteed exportable, forcing an extra VRAM copy every frame. |
| **Proton / Wine / OpenXR loader compatibility** | **Clean**: Standard Khronos `XR_RUNTIME_JSON` + `xrNegotiateLoaderRuntimeInterface`; works directly with `libopenxr_loader.so.1` and Wine/Proton `wineopenxr.dll` (using Proton-safe Vulkan device extensions `VK_KHR_external_memory_fd` + `VK_KHR_external_semaphore_fd` and `$HOME/.local/share/snailxr/run/` inside `pressure-vessel`). | **Good**: `wineopenxr.dll` already targets Monado via `XR_RUNTIME_JSON`, though `pressure-vessel` socket mounting for `monado_comp_ipc` adds setup complexity. | **Fragile**: Wine/Proton expects either native OpenXR (`wineopenxr`) or OpenVR (`vrclient`); stacking shims inside `pressure-vessel` causes loader/extension conflicts. |
| **Godot 4 OpenXR** | **Direct fit**: Needs `XR_KHR_vulkan_enable`/`2`, `PRIMARY_STEREO`, `STAGE`/`LOCAL`, Touch Plus / Oculus Touch profiles — all covered in Phase 1. | Works out of the box once driver exists. | Works with quirks (action manifest synthesis needed for every Godot project). |
| **Unity OpenXR** | **Direct fit**: Uses `XR_KHR_vulkan_enable`/`2`, `xrCreateVulkanInstanceKHR`/`DeviceKHR`, `STAGE` bounds, `xrEnumerateBoundSourcesForAction`, Touch Plus / Oculus Touch, `R8G8B8A8_SRGB` swapchains — all covered in Phase 1. | Works out of the box once driver exists. | Often breaks on Unity OpenXR input subaction/profile queries and `vulkan_enable2`. |
| **Beat Saber (OpenXR mode)** | **Direct fit**: Unity OpenXR (native or Proton `wineopenxr`), 90/120 Hz pacing, low-latency Touch Plus haptics & poses, `STAGE` floor origin — Phase 1 + Phase 2 Proton verification. | Works, but extra Monado pacing hop hurts rhythm-game latency consistency. | Redundant since Beat Saber also supports OpenVR, and double-translation adds input jitter. |
| **UEVR / Unreal Engine OpenXR** | **Strong roadmap path**: Phase 1 delivers `XR_KHR_vulkan_enable2`, multi-format swapchains, Touch Plus bindings; Phase 2 verifies `wineopenxr` D3D11/12-over-Vulkan + depth composition layers. | Strongest immediate extension breadth (D3D via `wineopenxr`, depth layers), at high maintenance cost. | Poor: UEVR specifically relies on OpenXR native APIs and frequently fails on OpenComposite-style shims. |
| **MSFS & Heavy OpenXR Sims** | **Strong roadmap path**: Phase 1 handles stereo views/optics/actions/Vulkan; Phase 2 adds `XR_KHR_composition_layer_depth` (feeding SSW), visibility mask, dynamic resolution, and `wineopenxr` D3D12 interop. | Strong initial extension breadth, but lacks native integration with SnailXR's SSW and Auto-DRS control loops. | Unsuitable: MSFS requires native OpenXR depth/reprojection and modern extensions unavailable in OpenVR. |
| **Engineering effort to maintain** | **Low-Medium, bounded**: ~2–4k LOC of clean, testable Rust in `snail-openxr-provider` covering the real subset games use, reusing `snail-local-ipc`, `snail-core`, `snail-runtime`, and `snail-gpu`. | **High**: Maintaining a Monado fork or chasing internal `xrt` ABI breaks across releases. | **Medium-High, dead-end**: Fighting OpenVR impedance mismatches forever without gaining native OpenXR features. |

---

## 4. Decision & Recommendation

**Adopt Option A**: evolve `crates/snail-openxr-provider` into SnailXR's standalone OpenXR 1.0/1.1 runtime (`libsnailxr_openxr.so` + `snailxr_openxr.json`), speaking `snail-server`'s existing `pose.sock` and `frame.sock` protocols directly.

Rationale:
1. **Unmodified `snail-server`**: Both OpenVR (`vrclient.so`) and native OpenXR (`libsnailxr_openxr.so`) share the exact same Canal A + Canal B server contract, so Auto-DRS, live Quest optics (IPD + asymmetric FOV), SSW pacing, Touch Plus haptics, audio, OBS mirror, and clips work automatically for OpenXR games.
2. **Minimum latency & true zero-copy**: Direct DMA-BUF swapchain allocation eliminates redundant VRAM copies and avoids fighting a second compositor daemon (`monado-service`).
3. **Zero external runtime dependencies**: Matches SnailXR's core philosophy — users install SnailXR, launch `snail-server`, and run any OpenXR game with `XR_RUNTIME_JSON=/path/to/snailxr_openxr.json` (or optional `~/.config/openxr/1/active_runtime.json` activation).
4. **Incremental, testable scope**: Real OpenXR games overwhelmingly depend on a compact, well-defined core (~45 OpenXR commands + 5 extensions). Implementing this core cleanly in Rust with real Unix socket integration tests gives deterministic reliability without inheriting a 200k-LOC C++ compositor.

---

## 5. Runtime Design (Vertical Slice Architecture)

### 5.1 IPC Wiring & Nonblocking Callback Invariant

Consistent with `snail-vrclient` and `snail-openxr-layer`, **no OpenXR frame or input callback ever performs blocking socket I/O or waits on IPC**:

- **Socket discovery**: Mirrors `snail-vrclient` exactly (`SNAILXR_POSE_V2_SOCKET` / `SNAILXR_POSE_SOCKET` and `SNAILXR_FRAME_SOCKET`, falling back for graphical sessions to `$HOME/.local/share/snailxr/run/{pose,frame}.sock` for Proton `pressure-vessel` compatibility, then `$XDG_RUNTIME_DIR/snailxr/{pose,frame}.sock`). Pure `XR_MND_headless` sessions do not auto-connect to `frame.sock` so lab harnesses and headless tools never disrupt `snail-server`'s desktop stream.
- **Pose Worker (Canal A)**: Background thread polling `PoseV2Client` (negotiating v4 -> v3 -> v2 automatically), updating an atomic/locked newest snapshot of HMD pose, sequence number, and left/right `TouchPlusControllerState`, while draining a bounded nonblocking `mpsc::SyncSender<HapticPulseCmd>` queue (`xrApplyHapticFeedback` / `xrStopHapticFeedback`).
- **Frame Worker (Canal B)**: Background thread owning `FrameIpcClient` (`SOCK_SEQPACKET` + `SCM_RIGHTS`), draining a strict FIFO queue of `RegisterImage`, `UnregisterImage`, and `SubmitEye` (replaying active image registrations on server reconnect), and pumping incoming `ServerFrameFeedbackMsg` (eye resolution, refresh rate, `pace_divisor`) and `ServerOpticsMsg` (live IPD and per-eye FOV) into atomics read lock-free by `xrEnumerateViewConfigurationViews`, `xrWaitFrame`, and `xrLocateViews`.

### 5.2 Coordinate Spaces & Optics

- `pose.sock` delivers Quest poses in floor-centered **`STAGE`** space (`+Y` up, `-Z` forward, right-handed metres, floor at `y = 0`).
- **`STAGE`**: Identity origin at `[0, 0, 0]` (floor); standing eye height is directly the Quest HMD height (`~1.6 m`). `xrGetReferenceSpaceBoundsRect` reports a 2.0 m × 2.0 m standing boundary.
- **`LOCAL`**: Gravity-aligned seated/head-centered origin at `[0, 1.60, 0]` in `STAGE` during live IPC sessions (matching `snail-vrclient`'s `SEATED_TO_STANDING_Y_METERS = 1.60`), while retaining `[0, 0, 0]` in synthetic/CAL-4 lab sessions for backward compatibility with `pcvr-lab`.
- **`VIEW`**: Tracks the live HMD pose.
- **Action Spaces (`grip/pose` and `aim/pose`)**: `grip/pose` uses `TouchPlusControllerState.sample` directly (Quest OpenXR grip pose); `aim/pose` composes `grip * aim_in_grip` using the measured Quest 3S Touch Plus offset (`Rx(-60°)`, `[0, -67.3, -73.5] mm`, matching `snail-vrclient/src/touch_geometry.rs`).
- **Stereo Views (`xrLocateViews`)**: Composes live HMD pose with `±IPD/2` eye offset and reports live asymmetric FOV angles from `ServerOpticsMsg` (defaulting to `HeadsetOptics::QUEST_3S_DEFAULT` in live sessions).

### 5.3 Vulkan Graphics & Swapchains (`XR_KHR_vulkan_enable` + `XR_KHR_vulkan_enable2`)

- **Extensions advertised**:
  - Instance: `VK_KHR_get_physical_device_properties2 VK_KHR_external_memory_capabilities VK_KHR_external_semaphore_capabilities`
  - Device (native Linux): `VK_KHR_external_memory_fd VK_EXT_external_memory_dma_buf VK_EXT_image_drm_format_modifier VK_KHR_external_semaphore_fd`
  - Device (Proton/Wine detected): `VK_KHR_external_memory_fd VK_KHR_external_semaphore_fd` (avoids `winevulkan.dll` failure on Linux-only DRM modifier extension names)
- **`XR_KHR_vulkan_enable2`**: `xrCreateVulkanInstanceKHR` and `xrCreateVulkanDeviceKHR` merge required runtime extensions into the application's Vulkan create infos cleanly before calling the app's `pfnGetInstanceProcAddr`, filtering optional device extensions against `vkEnumerateDeviceExtensionProperties`.
- **Swapchain allocation paths**:
  1. **Direct DMA-BUF Zero-Copy (`array_size == 1`, color format, `vkGetMemoryFdKHR` available)**: Allocates 3 `VkImage`s directly with `VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT` (preferring single-plane DRM modifiers, falling back to `OPTIMAL`), exports their DMA-BUF FDs once, and registers them with `frame.sock`. On `xrEndFrame`, transitions/signals an exportable `SYNC_FD` semaphore and emits `SubmitEyeMsg` with zero VRAM copy.
  2. **Multiview / MSAA GPU Copy Pool (`array_size == 2` or `sample_count > 1`, `vkGetMemoryFdKHR` available)**: Allocates standard swapchain images for the app and copies/resolves each eye layer in VRAM into single-layer DMA-BUF export slots before submitting `SubmitEyeMsg` + `acquire_sync_fd`.
  3. **Lab Borrowed Fallback (`vkGetMemoryFdKHR` absent)**: Retains `snail_gpu::GpuDevice` + `CapturePool` for `pcvr-lab -- gpu-check` backward compatibility.
  4. **Virtual Software Swapchain (headless testing)**: Allocates lightweight swapchain slots backed by `memfd` descriptors so end-to-end automated tests exercise the real `xrCreateSwapchain` -> `Acquire/Wait/Release` -> `xrEndFrame` -> `frame.sock` `RegisterImage` + `SubmitEye` pipeline in CI without requiring a physical GPU.

### 5.4 Input Action System & Touch Plus Profiles

Supports the full core OpenXR action pipeline (`xrStringToPath`/`xrPathToString`, `xrCreateActionSet`, `xrCreateAction`, `xrSuggestInteractionProfileBindings`, `xrAttachSessionActionSets`, `xrGetCurrentInteractionProfile`, `xrSyncActions`, `xrGetActionStateBoolean`/`Float`/`Vector2f`/`Pose`, `xrCreateActionSpace`, `xrEnumerateBoundSourcesForAction`, `xrGetInputSourceLocalizedName`, `xrApplyHapticFeedback`, `xrStopHapticFeedback`) with priority profile resolution:

1. `/interaction_profiles/meta/touch_controller_plus` (`XR_META_touch_controller_plus`)
2. `/interaction_profiles/oculus/touch_controller`
3. `/interaction_profiles/khr/simple_controller`

---

## 6. Phased Milestones

| Phase | Scope | Exit Criteria |
| --- | --- | --- |
| **Phase 0 (Done)** | Lab synthetic provider (`ADR-0008`, `RFC-0004`, `RFC-0005`) | `pcvr-lab` `provider-check`, `calibration-check`, `calibration-ipc-check`, `loader-check`, `gpu-check`. |
| **Phase 1 (P2-03 — This Milestone)** | **Playable Native OpenXR Vertical Slice** in `crates/snail-openxr-provider`: live `pose.sock`/`frame.sock` workers, `XR_KHR_vulkan_enable` + `XR_KHR_vulkan_enable2`, DMA-BUF + virtual swapchains, `LOCAL`/`STAGE`/`VIEW` + action spaces, Touch Plus / Oculus Touch / KHR Simple action system + haptics, real `xrEndFrame` submission to `frame.sock`, `tools/build_openxr_runtime.sh` + manifest. | Full lifecycle integration tests over real `pose.sock` & `frame.sock` sockets, Khronos `libopenxr_loader.so.1` verification, all existing `snail-openxr-provider` / `snail-openxr-layer` / `pcvr-lab` tests green, zero clippy warnings. |
| **Phase 2 (Proton & Composition Polish — Implemented)** | `XR_KHR_composition_layer_quad` mapped to Canal B `OverlayLayerMsg` (with slot clear & reconnect replay), `XR_KHR_composition_layer_depth` validation on projection views, `XR_KHR_visibility_mask` (hidden/visible/line-loop meshes), `XR_KHR_opengl_enable` (Xlib/XCB/Wayland bindings + GL swapchains), `XR_FB_display_refresh_rate` (query/request/change events), Proton `VK_EXT_external_memory_dma_buf` detection + `VulkanStandard` fallback, and Auto-DRS dynamic swapchain resize. | End-to-end integration tests covering quad overlays, depth chains, visibility masks, OpenGL sessions, refresh rate events, and dynamic swapchain resize; ready for live Proton (`wineopenxr`) verification on Beat Saber & Unity/Unreal titles. |
| **Phase 3 (Extended XR & Conformance)** | `XR_EXT_hand_tracking` directly backed by Canal A v4 optical hand joints, `XR_META_body_tracking_full_body` backed by Canal A v3 body trackers, `XR_FB_display_refresh_rate`, Khronos OpenXR CTS core subset run in CI. | CTS core subset passing; hand/body tracking active in native OpenXR apps without extra server protocol work. |
