# OpenGL & Mesa Zink Compatibility in `snail-vrclient`

SnailXR's standalone OpenVR runtime (`vrclient.so`, built from `crates/snail-vrclient`) captures submitted eye textures **zero-copy** over Unix `SOCK_SEQPACKET` + `SCM_RIGHTS` (`frame.sock`) using Vulkan DMA-BUF export (`VK_KHR_external_memory_fd` / `VK_EXT_external_memory_dma_buf`).

Because of this architecture, `IVRCompositor::Submit()` accepts **`TextureType_Vulkan` (`eType = 2`)**.

---

## 1. Which Games Already Work Without Extra Steps?

- **Windows VR games via Steam Proton (Direct3D 11 / Direct3D 12)**: DXVK and VKD3D-Proton translate Direct3D rendering to Vulkan, and Proton's `vrclient_x64.dll` automatically submits **`TextureType_Vulkan`** to Linux `vrclient.so`. No Zink or launch options are needed.
- **Native Linux Vulkan OpenVR games**: submit `TextureType_Vulkan` directly.
- **Native OpenXR games** (Godot 4, Unity OpenXR, Beat Saber `-vrmode openxr`): use SnailXR's native OpenXR runtime (`libsnailxr_openxr.so`, see [RFC-0011](rfcs/RFC-0011-native-openxr-runtime.md)) via `XR_RUNTIME_JSON`.

---

## 2. Legacy Native Linux OpenGL VR Games

A small number of older native Linux OpenVR applications (legacy Unity OpenGL builds, LWJGL/Java VR mods, custom OpenGL engines) submit OpenGL texture IDs (`TextureType_OpenGL`, `eType = 1`) to `IVRCompositor::Submit()`.

When `snail-vrclient` receives `TextureType_OpenGL`, it returns `VRCompositorError_TextureUsesUnsupportedFormat` cleanly (without crashing or spamming logs) and prints a **one-time actionable diagnostic** to `stderr` that also detects whether Mesa Zink is active.

### Recommended Order of Workarounds

1. **Enable the game's Vulkan renderer** (best performance & zero-copy):
   - Unity games: add `-force-vulkan` to Steam Launch Options (`%command% -force-vulkan`).
   - Godot / custom engines: select the Vulkan or OpenXR backend.
2. **Run the Windows build under Steam Proton** (DXVK):
   - In Steam: *Game → Properties → Compatibility → Force the use of a specific Steam Play compatibility tool* (Proton). Proton + DXVK converts D3D11/12 to Vulkan and submits `TextureType_Vulkan` transparently.
3. **Launch with Mesa Zink** (OpenGL-on-Vulkan):
   - In Steam Launch Options:
     ```sh
     MESA_LOADER_DRIVER_OVERRIDE=zink %command%
     ```
   - Or using SnailXR's bundled helper wrapper (installed in `~/.local/bin/snailxr-zink`):
     ```sh
     snailxr-zink %command%
     ```
   - `snailxr-zink` exports `MESA_LOADER_DRIVER_OVERRIDE=zink`, `GALLIUM_DRIVER=zink`, and automatically sets `VR_OVERRIDE` to SnailXR's OpenVR runtime (`~/.local/share/snailxr/current/openvr`) if not already set.
   - To inspect your system's Zink & runtime setup before launching a game:
     ```sh
     snailxr-zink --check
     ```

---

## 3. Important Architectural Boundary with Mesa Zink

**Mesa Zink translates OpenGL draw calls onto Vulkan inside the Mesa driver**, which brings OpenGL workloads onto the same Vulkan device stack and enables Vulkan-backed OpenGL extensions (`GL_EXT_memory_object_fd` / EGL DMA-BUF).

**However, enabling Zink alone does not rewrite an application's OpenVR `Submit()` call:** if an application unconditionally passes `Texture_t { eType: TextureType_OpenGL, handle: GLuint }` to `IVRCompositor::Submit()`, `snail-vrclient` still receives `TextureType_OpenGL` (not `VRVulkanTextureData_t`).

When `snail-vrclient` detects that Zink is already active (`MESA_LOADER_DRIVER_OVERRIDE=zink` or `GALLIUM_DRIVER=zink`) and the app still submits `TextureType_OpenGL`, it logs a specific diagnostic noting that Zink is active but the app's OpenVR submission path is still OpenGL, and recommends switching the app to Vulkan (`-force-vulkan`), Proton/DXVK, or OpenXR.

### Future Direct `TextureType_OpenGL` Interop Path

Supporting `TextureType_OpenGL` directly in `snail-vrclient` without copying through CPU RAM requires an explicit GL-to-DMA-BUF export path inside the game's active GL context during `Submit()`:

- **EGL path**: `eglCreateImageKHR(EGL_GL_TEXTURE_2D_KHR)` → `eglExportDMABUFImageQueryMESA` / `eglExportDMABUFImageMESA`, then sending the exported DMA-BUF FD over `frame.sock` just like Vulkan images (works cleanly under Mesa Zink and native Mesa drivers on Wayland/X11).
- **GLX fallback**: `GL_EXT_memory_object_fd` importing a `snail-vrclient`-allocated Vulkan DMA-BUF image into OpenGL and blitting via `glCopyImageSubData` / FBO blit.

This interop bridge is tracked as future work once demand for legacy native Linux OpenGL OpenVR titles justifies adding EGL/GL symbol loading to `vrclient.so`.

---

## 4. Known Quirks & GPU Vendor Notes

| GPU / Environment | Notes & Workarounds |
| --- | --- |
| **Intel (ANV) / AMD (RADV)** | Mesa Zink works out of the box with `MESA_LOADER_DRIVER_OVERRIDE=zink` on Mesa 23.2+. Verify with `snailxr-zink --check`. |
| **NVIDIA Proprietary Driver** | NVIDIA's GLVND OpenGL driver does not use Mesa loaders by default; forcing Zink requires Mesa's GLVND (`__GLX_VENDOR_LIBRARY_NAME=mesa MESA_LOADER_DRIVER_OVERRIDE=zink`), which can fail or drop performance on NVIDIA. Always prefer `-force-vulkan` or Proton/DXVK on NVIDIA. |
| **Steam Flatpak** | Flatpak Steam uses its own runtime Mesa stack; ensure `~/.local/share/snailxr` is exposed (done automatically by `install.sh`) and pass `MESA_LOADER_DRIVER_OVERRIDE=zink %command%` directly in Steam Launch Options if `~/.local/bin` is not in Flatpak's `PATH`. |
| **Performance overhead** | Zink adds a thin OpenGL-to-Vulkan state-tracking layer compared to native Vulkan; expect slightly higher CPU frame-submission time and shader-compilation stutter on first launch. |
| **Diagnostics** | Combine with `SNAILXR_LOG=1` (`SNAILXR_LOG=1 snailxr-zink %command%`) to capture full runtime logs alongside the one-time OpenGL/Zink diagnostic. |

---

See also: [INSTALL.md](../tools/dist/INSTALL.md) · [RFC-0011 (Native OpenXR Runtime)](rfcs/RFC-0011-native-openxr-runtime.md)
