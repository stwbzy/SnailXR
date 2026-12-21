# RFC-0012: Vulkan Video (`VK_KHR_video_encode_*`) Evaluation for Unified Multi-Vendor Encoding

- **Status**: Opt-In Prototype Implemented (`SNAILXR_ENCODER=vkvideo`, Phase 0 + Phase 1) — Deferred Default Replacement
- **Date**: 2026-12-20
- **Scope**: Evaluating `VK_KHR_video_encode_queue`, `VK_KHR_video_encode_h264`, `VK_KHR_video_encode_h265`, and `VK_KHR_video_encode_av1` (plus `VK_KHR_video_encode_intra_refresh` and `VK_KHR_video_encode_quantization_map`) in `crates/snail-gpu` as a medium-term unified multi-vendor hardware encoder backend to retire SnailXR's vendor-specific C FFI backends (`vaapi_dmabuf_enc.c` and `nvenc_cuda_enc.c`).
- **Related**:
  - [ADR-0008](../decisions/ADR-0008-PCVR-PROVIDER-CAPTURE-ENCODE.md)
  - [RFC-0007 (Synchronous SpaceWarp)](RFC-0007-SYNCHRONOUS-SPACEWARP.md)
  - [RFC-0010 (Streamers Clips & OBS Mirror)](RFC-0010-STREAMERS-CLIPS-AND-OBS-MIRROR.md)
  - [RFC-0011 (Native OpenXR Runtime)](RFC-0011-native-openxr-runtime.md)

---

## 1. Motivation & Current Vendor C FFI Inventory

SnailXR's PC host already runs a unified Vulkan compute pipeline (`crates/snail-gpu/src/dmabuf.rs`) for DMA-BUF eye capture, stereo resampling (`Lanczos-2` / `CAS` / `SGSR1` / `HSAA`), foveated warping, and SBS NV12 conversion (`dynamic_sbs_nv12.comp` and fused HSAA → NV12). Yet the moment an encoded bitstream is needed, the pipeline splits into two separate vendor-specific C FFI bridges totaling **3,891 lines of C** and **1,122 lines of Rust FFI glue**:

| Component | Path | LOC | Runtime Dependencies | Build-Time Headers |
| --- | --- | ---: | --- | --- |
| VA-API C encoder | `crates/snail-gpu/c/vaapi_dmabuf_enc.c` | 2,631 | `libva.so.2`, `libva-drm.so.2`, vendor VA driver (`intel-media-driver` / Mesa Gallium VA) | `libva-dev`, `libdrm` (`drm_fourcc.h`) |
| VA-API C header | `crates/snail-gpu/c/vaapi_dmabuf_enc.h` | 146 | — | — |
| VA-API Rust wrapper | `crates/snail-gpu/src/vaapi_encoder.rs` | 663 | — | — |
| NVENC/CUDA C encoder | `crates/snail-gpu/c/nvenc_cuda_enc.c` | 1,017 | `dlopen("libcuda.so.1")`, `dlopen("libnvidia-encode.so.1")` | `nv-codec-headers` (`ffnvcodec` 12.1.14.0) |
| NVENC C header | `crates/snail-gpu/c/nvenc_cuda_enc.h` | 97 | — | — |
| NVENC Rust wrapper | `crates/snail-gpu/src/nvenc_encoder.rs` | 459 | — | — |
| **Total encoder FFI** | | **5,013** | 2 vendor APIs + 4 dynamic libraries | 2 external C header stacks |

### 1.1 Exact Feature Surface Currently Used in Production

Any replacement backend must match or cleanly supersede every production capability already exercised by `snail-server`:

| Capability | `vaapi_dmabuf_enc.c` (Intel iHD / Mesa AMD) | `nvenc_cuda_enc.c` (NVIDIA CUDA + NVENC) |
| --- | --- | --- |
| **Zero-copy input sharing** | Allocates `VASurfaceID` ring (`<= 4` slots), exports via `vaExportSurfaceHandle(DRM_PRIME_2)`, imports into Vulkan as `R8_UNORM` + `R8G8_UNORM` storage images (`VK_EXT_external_memory_dma_buf`) with DRM modifiers & edge-padding copies (`nv12_plane_padding_copies`). | Allocates Vulkan `OPAQUE_FD` linear NV12 `vk::Buffer` per slot (`<= 4`), runs an extra GPU copy (`nvenc_copy`: `vkCmdCopyImageToBuffer` from optimal Y/UV planes), imports into CUDA via `cuImportExternalMemory` + `nvEncRegisterResource`. |
| **GPU matching** | Explicit DRM render-node discovery (`/dev/dri/renderD*` matched to the selected Vulkan GPU, with `--render-node` override). | Matches 16-byte Vulkan `device_uuid` against `cuDeviceGetUuid` across CUDA ordinals. |
| **Codecs & profiles** | H.264 (`High` → `Main` → `ConstrainedBaseline`, CABAC, 8×8), HEVC (`Main` 8-bit, hardware-queried CTB/CU/TB/AMP/SAO/CU-QP-delta caps), AV1 (`Main` 8-bit 4:2:0, uniform 2×2 multi-tile grid via `VAConfigAttribEncAV1Ext2`). | H.264 (`High`, CABAC), HEVC (`Main` 8-bit). **AV1 is not wired** in `nvenc_cuda_enc.c` (`supports_nvenc_codec` returns `false` for `VaapiCodec::Av1`). |
| **GOP & reference topology** | IPP-only, zero B-frames, 1 reference surface (`recon_surfaces[2]` ping-pong), infinite GOP hint (`0x7fff`) when intra-refresh is active, per-frame `allow_p` and `force_idr`. | IPP-only (`frameIntervalP = 1`), zero B-frames, `maxNumRefFrames = 1`, `NVENC_INFINITE_GOPLENGTH`, per-frame `allow_p` and `force_idr`. |
| **Rate control** | VBR default (CBR opt-in via `SNAIL_VA_RC_CBR`, CQP fallback), `SNAIL_RC_WINDOW_MS = 500`, live bitrate updates (`snail_va_enc_set_bitrate`), optional P-frame size cap (`max_frame_percent`), quality level (`quality_level`). | `NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY`, CBR with live `nvEncReconfigureEncoder` (`snail_nvenc_set_bitrate`), Spatial AQ (`aq_strength` 1–15), presets `P1`–`P7` (default `P2`). |
| **Low-latency error resilience** | Rolling Intra-Refresh (`VA_ENC_INTRA_REFRESH_ROLLING_*`, `rir_frames`), horizontal multi-slice (`1..=4` slices). | Rolling Intra-Refresh (`enableIntraRefresh`, `intraRefreshPeriod = cycle + 1`, `intraRefreshCnt = cycle`, `outputRecoveryPointSEI`), horizontal multi-slice (`sliceMode = 3`, 2–4 slices). |
| **Bitstream header generation** | **~500 LOC of manual Annex-B RBSP bit-writer** (`BitWriter` for H.264 SPS/PPS/slice headers, HEVC VPS/SPS/PPS/slice headers with BT.709 VUI, plus AV1 OBU headers) because Intel iHD requires packed headers. | Driver-generated (`repeatSPSPPS = 1`, `outputAUD = 1`, `fill_vui` for BT.709). |
| **Dynamic reconfiguration** | Full live resolution & codec reconfiguration (`snail_va_enc_reconfigure_with_codec`) for Auto-DRS and in-VR codec switching. | Session teardown/reopen on resolution/codec change; live bitrate reconfigure without teardown. |
| **10-bit P010 support** | Not yet enabled in C bridge (currently 8-bit NV12 `VA_RT_FORMAT_YUV420`, though VA-API supports `VA_RT_FORMAT_YUV420_10` / `VAProfileHEVCMain10`). | Hardcoded 8-bit (`NV_ENC_BIT_DEPTH_8` / `NV_ENC_BUFFER_FORMAT_NV12`), though NVENC hardware supports `NV_ENC_BUFFER_FORMAT_YUV420_10BIT` (P010). |

### 1.2 Pain Points of the Current Architecture

1. **Cross-API interop fragility & extra copy on NVIDIA**: VA-API requires DRM render-node matching and `DRM_PRIME_2` modifier negotiation; NVENC forces an extra `vkCmdCopyImageToBuffer` into linear `OPAQUE_FD` memory plus process-global `libcuda.so.1` caching (`g_nv_api_mu`) because unloading CUDA destabilizes the driver.
2. **Packaging friction**: `snail-server` dynamically links `libva.so.2` and `libva-drm.so.2` even on NVIDIA-only systems, and release CI must fetch pinned `nv-codec-headers` (`12.1.14.0`) inside the Steam Runtime *sniper* container.
3. **Asymmetric codec maintenance**: Adding AV1 on NVIDIA or 10-bit P010 across Intel/AMD/NVIDIA requires writing and testing two divergent C implementations (plus manual Annex-B/OBU header packing for VA-API).
4. **Synchronization boundary**: Both `vaSyncSurface` and `nvEncLockBitstream` stall across an external API boundary rather than participating in Vulkan's native timeline semaphore graph (`VK_KHR_synchronization2`).

---

## 2. How Vulkan Video Changes the Architecture

With `VK_KHR_video_encode_queue` + codec extensions (`VK_KHR_video_encode_h264`, `VK_KHR_video_encode_h265`, `VK_KHR_video_encode_av1`), the hardware encoder becomes just another queue family (`VK_QUEUE_VIDEO_ENCODE_BIT_KHR`) on the **same `VkDevice`** that already runs SnailXR's compute shaders:

```mermaid
flowchart LR
    subgraph Current["Current Split Pipeline (VA-API / NVENC C FFI)"]
        direction LR
        C1["Vulkan Compute\n(dynamic_sbs_nv12 / HSAA)"]
        C2["External Memory Bridge\n(DMA-BUF export OR\nvkCmdCopyImageToBuffer + OPAQUE_FD)"]
        C3["Vendor C FFI\n(libva / libcuda + libnvidia-encode)"]
        C4["CPU Readback\n(vaMapBuffer / nvEncLockBitstream)"]
        C1 --> C2 --> C3 --> C4
    end

    subgraph VkVideo["Proposed Unified Vulkan Video Pipeline (Pure Rust via ash)"]
        direction LR
        V1["Vulkan Compute Queue\n(dynamic_sbs_nv12 / HSAA)\nwrites Y/UV directly"]
        V2["Timeline Semaphore +\nQueue Family Ownership Transfer\n(Zero DMA-BUF / CUDA Re-import)"]
        V3["VK_QUEUE_VIDEO_ENCODE_BIT_KHR\n(vkCmdEncodeVideoKHR)"]
        V4["Mapped Bitstream VkBuffer\n(HOST_VISIBLE | HOST_CACHED)"]
        V1 --> V2 --> V3 --> V4
    end
```

### 2.1 Key Architectural Wins

1. **True zero-copy `VkImage` sharing from compute to encode**:
   - No `DRM_PRIME_2` export/re-import round-trip, no `OPAQUE_FD` CUDA mapping, no `libcuda.so.1` / `libnvidia-encode.so.1` / `libva.so.2` linkage, and no separate DRM render-node discovery for encode.
   - **Important hardware caveat (`STORAGE_BIT` vs `VIDEO_ENCODE_SRC_BIT_KHR`)**: Not every Vulkan implementation supports creating a multi-planar `VK_FORMAT_G8_B8R8_2PLANE_420_UNORM` (NV12) or `VK_FORMAT_G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16` (P010) image with **both** `VK_IMAGE_USAGE_VIDEO_ENCODE_SRC_BIT_KHR` and `VK_IMAGE_USAGE_STORAGE_BIT` (via `VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT | VK_IMAGE_CREATE_EXTENDED_USAGE_BIT` per-plane `R8_UNORM` / `R8G8_UNORM` views). Where the driver advertises both flags on the video profile format list (`vkGetPhysicalDeviceVideoFormatPropertiesKHR`), compute writes directly into the encode source image with zero copies; where a driver forbids `STORAGE_BIT` on `VIDEO_ENCODE_SRC` images, a single device-local `vkCmdCopyImage` on the compute/transfer queue stays entirely inside Vulkan VRAM (still eliminating DMA-BUF/CUDA interop and linear pitch conversion).
2. **Driver-serialized codec parameter sets (`vkGetEncodedVideoSessionParametersKHR`)**:
   - Although the application still populates Khronos `StdVideoH264*` / `StdVideoH265*` / `StdVideoAV1*` structs and manages the 1-slot DPB (`VkVideoReferenceSlotInfoKHR`), the driver itself serializes SPS/PPS/VPS/AV1 Sequence Header OBU bitstreams via `vkGetEncodedVideoSessionParametersKHR`. This eliminates the ~500 LOC hand-rolled Annex-B RBSP bit-writer in `vaapi_dmabuf_enc.c`.
3. **Asynchronous queue family isolation**:
   - `VK_QUEUE_VIDEO_ENCODE_BIT_KHR` runs on a dedicated hardware video queue family (VCN / Intel VCS / NVENC engine) isolated from 3D/compute shaders. Using `VK_KHR_synchronization2` timeline semaphores, frame `N` can encode on the video queue while frame `N+1` runs HSAA/SSW motion estimation on the compute queue without CPU thread stalls.
4. **Pure Rust implementation via `ash`**:
   - `ash` already exposes `khr::video_queue`, `khr::video_encode_queue`, `khr::video_encode_h264`, `khr::video_encode_h265`, and `khr::video_encode_av1` bindings (`vk::native::StdVideo*`). Zero C compiler or vendor header packages (`ffnvcodec`, `libva-dev`) are needed at build time.
5. **Native foveated encoding alignment (`VK_KHR_video_encode_quantization_map`)**:
   - SnailXR already ships `FOVEATED_ENCODING_V1` (non-linear warp). `VK_KHR_video_encode_quantization_map` allows passing a per-block delta-QP `VkImage` directly alongside the frame so the hardware encoder spends bitrate in the foveal center and saves bits in the periphery without geometric distortion.

---

## 3. Vendor & Driver Feature Parity Matrix (2026 State)

The decisive question for SnailXR is **real-world Linux driver maturity** across AMD (Mesa RADV), Intel (Mesa ANV — notably **Intel Arc A750**, SnailXR's primary tested reference GPU), and NVIDIA proprietary drivers:

| Feature / Extension | Mesa RADV (AMD VCN 2/3/4) | Mesa ANV (Intel Xe / Arc Alchemist & Battlemage) | NVIDIA Proprietary (Linux 555 / 565 / 570+) | SnailXR Requirement |
| --- | --- | --- | --- | --- |
| **`VK_KHR_video_encode_queue`** | Supported (Mesa 24.1+, mature in 24.3/25.x) | Experimental / partial (`ANV_DEBUG=video-encode`, maturing across Mesa 25.x; **lags `intel-media-driver` iHD**) | Supported & mature (555+ stable) | **Mandatory** |
| **`VK_KHR_video_encode_h264`** | Supported (VCN 2+, mature) | Partial / WIP on Alchemist & Battlemage in Mesa 25.x | Supported & mature (Turing+) | **Mandatory** |
| **`VK_KHR_video_encode_h265`** | Supported (VCN 2+, mature) | Partial / WIP in Mesa 25.x | Supported & mature (Turing+) | **Mandatory** |
| **`VK_KHR_video_encode_av1`** | Supported on VCN 4+ (RDNA 3 / RX 7000+, Mesa 25.0+) | Early / incomplete on Arc Alchemist/Battlemage (iHD VA-API AV1 works today) | Supported on Ada Lovelace+ (RTX 4000+, driver 570+) | **High** (already ships on VA-API; solves NVIDIA AV1 gap) |
| **CBR / VBR Rate Control & live updates** | Supported (`CBR`/`VBR`/`DISABLED`, `averageBitrate`, `maxBitrate`, `virtualBufferSizeInMs`), quality historically lagged AMF/VA-API slightly on early VCN firmware but improved in Mesa 25.x | Basic RC implemented; VBV stability and low-latency CBR tuning still lag iHD VA-API | Mature (`CBR`/`VBR`, `LOW_LATENCY` tuning mode, `QUALITY`/`SPEED` usage hints) | **Mandatory** (ABR live bitrate + low VBV jitter) |
| **Low-latency tuning & `maxFrameSize` cap** | `VK_VIDEO_ENCODE_TUNING_MODE_ULTRA_LOW_LATENCY_KHR` supported; frame-size capping varies by VCN gen | Limited tuning-mode differentiation compared to iHD `VAEncMiscParameterTypeMaxFrameSize` | `ULTRA_LOW_LATENCY_KHR` + `LOW_LATENCY_KHR` map cleanly to NVENC ULL presets | **Mandatory** (90/120 Hz Wi-Fi pacing) |
| **Rolling Intra-Refresh (`VK_KHR_video_encode_intra_refresh`)** | Early/staged adoption (extension ratified 2025; Mesa support rolling out in 25.2+/26.x) | Not yet at parity with iHD `VAEncMiscParameterTypeRIR` | Driver adoption rolling out post-ratification (NVENC native API already supports it) | **High** (eliminates IDR Wi-Fi latency spikes) |
| **10-bit P010 (`G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16`)** | Supported on HEVC Main 10 / AV1 10-bit (VCN 3/4) | WIP alongside HEVC/AV1 encode enablement | Supported on HEVC Main 10 & AV1 10-bit | **Medium-High** (reduces VR sky/gradient banding) |
| **Multi-slice / AV1 2×2 tiling** | Supported (`sliceCount`, AV1 uniform tile grid) | In progress | Supported | **Medium** (Quest MediaCodec parallel decode) |
| **Dedicated `VK_QUEUE_VIDEO_ENCODE_BIT_KHR` isolation** | Yes (dedicated VCN encode queue family) | Yes (Intel VCS queue family on Xe/i915 KMD) | Yes (dedicated NVENC queue family) | **Mandatory** |
| **Zero-copy `VkImage` (`STORAGE` + `VIDEO_ENCODE_SRC`)** | Supported via `MUTABLE_FORMAT` + `EXTENDED_USAGE` on RADV (verify per-modifier tiling) | Tiling/CCS compression constraints may require explicit layout transition or on-device `vkCmdCopyImage` | Supported on optimal multi-planar images; fallback `vkCmdCopyImage` stays 100% VRAM-local | **Mandatory** (zero CPU/DMA-BUF round-trip) |
| **`VK_KHR_video_encode_quantization_map`** | Supported in Mesa 25.x (VCN 3/4) | Pending full encode maturity | Supported (driver 570+) | **Bonus** (future foveated QP steering) |

### 3.1 Critical Risk Findings

1. **Intel Arc A750 (`ANV`) is currently the primary blocker**: SnailXR's reference test GPU is an Intel Arc A750, where `intel-media-driver` (iHD VA-API) already delivers rock-solid H.264, HEVC, and 2×2 multi-tile AV1 with rolling intra-refresh and P-frame capping. Mesa ANV's Vulkan Video encode stack is still maturing across distros and does not yet match iHD's stability, AV1 performance, or rate-control predictability.
2. **Rolling Intra-Refresh gap**: `VK_KHR_video_encode_intra_refresh` was only recently ratified and is not yet universally available across distro-shipped Mesa/NVIDIA stacks. Dropping intra-refresh would reintroduce periodic IDR frame spikes over Wi-Fi.
3. **Distro driver baseline lag**: Even once Mesa 25.2+/26.x and NVIDIA 570+ ship full parity, Debian/Ubuntu LTS and SteamOS stable images lag upstream Mesa by 6–18 months. Removing VA-API/NVENC prematurely would break users on older Mesa/NVIDIA drivers.

---

## 4. Recommendation & Phased Adoption Plan

### Decision: **NO-GO for Immediate Replacement · GO for Phased Opt-In Prototype**

- **Do NOT retire `vaapi_dmabuf_enc.c` or `nvenc_cuda_enc.c` in the short term.** Both remain the default production encoders until Intel ANV, AMD RADV, and NVIDIA all meet quantitative parity gates on mainstream Linux distributions.
- **DO adopt Vulkan Video incrementally** behind an explicit opt-in backend (`SNAILXR_ENCODER=vkvideo`) so SnailXR can gain NVIDIA AV1, 10-bit P010, and zero-copy `VkImage` encode early on RADV and NVIDIA while letting ANV mature.

### Phased Roadmap

| Phase | Target Deliverable | Scope |
| --- | --- | --- |
| **Phase 0: Encoder Selection & Queue Boundary (Implemented)** | Added `EncodeBackendKind::VkVideo`, `EncoderPreference` (`SNAILXR_ENCODER=vkvideo\|vaapi\|nvenc\|auto`), and optional `VK_QUEUE_VIDEO_ENCODE_BIT_KHR` + `VK_KHR_synchronization2` + `VK_KHR_video_encode_*` discovery in `GpuDevice`. | Decouples `ZeroCopyVideoSession` selection without changing default VA-API/NVENC behavior. |
| **Phase 1: Opt-In Prototype (`SNAILXR_ENCODER=vkvideo` — Implemented)** | Pure-Rust `crates/snail-gpu/src/vk_video_encoder.rs` using `ash::khr::video_{queue,encode_queue,encode_h264,encode_h265}`. Supports IPP zero-B-frame, 2-slot DPB ping-pong, live CBR/VBR bitrate updates, BT.709 VUI, driver-serialized SPS/PPS/VPS via `vkGetEncodedVideoSessionParametersKHR`, and VRAM-local `vkCmdCopyImage` NV12 plane handoff. | Opt-in via `SNAILXR_ENCODER=vkvideo` (and `ANV_DEBUG=video-encode` on Intel Mesa ANV); smoke-tested with real H.264/HEVC IDR + P-frame + live bitrate updates. |
| **Phase 2: AV1, P010, Intra-Refresh & Quantization Maps** | Add `VK_KHR_video_encode_av1` (unlocking hardware AV1 on NVIDIA RTX 4000+ without touching `nvenc_cuda_enc.c`!), 10-bit P010 (`HEVC Main 10` / `AV1 10-bit`), `VK_KHR_video_encode_intra_refresh`, and optional `VK_KHR_video_encode_quantization_map` for foveated QP maps. | Closes feature parity with VA-API/NVENC and surpasses them on NVIDIA AV1 + foveated QP. |
| **Phase 3: Per-Vendor Default Promotion & FFI Retirement** | Enable `vkvideo` by default per GPU vendor once that vendor passes all Go/No-Go criteria on stable distro packages; keep VA-API/NVENC as fallback for one release cycle before retiring the 3,648 LOC C FFI bridges. | Retires `vaapi_dmabuf_enc.c`, `nvenc_cuda_enc.c`, `libva` linkage on NVIDIA, and `ffnvcodec` build headers. |

---

## 5. Quantitative Go / No-Go Criteria (Before Making Default or Retiring C FFI)

A vendor (AMD RADV, Intel ANV, or NVIDIA) is only promoted from opt-in `SNAILXR_ENCODER=vkvideo` to default when **all** of the following pass on real Quest hardware:

1. **Encode Latency Parity**: p50 and p99 `encode_ms` (measured via P1-05 per-stage telemetry) at 90 Hz and 120 Hz must be within **≤ +0.3 ms** of the current VA-API / NVENC backend at identical resolution, codec, and bitrate.
2. **Rate-Control Stability (CBR/VBR)**: Over a 30-minute VRChat / Beat Saber session with ABR bitrate transitions (30 → 120 → 50 Mbps), 1-second rolling bitrate overshoot must stay **< 15%** and single-frame P-frame spikes must not trigger Quest decode stalls (`dropped_frames` delta ≤ baseline).
3. **Auto-DRS & Codec Switching**: 50 consecutive live resolution changes (Auto-DRS scale steps) and H.264 ↔ HEVC ↔ AV1 switches complete with **0 Vulkan validation errors**, **0 leaked `VkDeviceMemory` allocations**, and **< 150 ms** recovery to the next IDR.
4. **Codec & Resilience Parity**:
   - H.264 + HEVC verified on all three vendors.
   - AV1 2×2 multi-tile verified on Arc (ANV), RDNA 3+ (RADV), and Ada+ (NVIDIA).
   - Rolling intra-refresh (`VK_KHR_video_encode_intra_refresh`) active without IDR packet-burst regressions on Wi-Fi.
5. **Driver Baseline Availability**: Required Mesa and NVIDIA driver versions are available in current Arch, Fedora, Ubuntu LTS (or official graphics PPA), and SteamOS stable repositories.

Until all five criteria are satisfied on **all three vendors**, VA-API (`vaapi_dmabuf_enc.c`) and NVENC (`nvenc_cuda_enc.c`) remain first-class supported backends in `crates/snail-gpu`.
