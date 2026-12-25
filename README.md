<p align="center">
  <img src="docs/brand/banner.svg" alt="SnailXR — Wireless PC VR from Linux to Meta Quest" width="100%">
</p>

<h1 align="center">SnailXR</h1>

<p align="center">
  <strong>Low-latency wireless PC VR streaming from Linux to Meta Quest — no SteamVR required.</strong>
</p>

<p align="center">
  <a href="https://stwbzy.github.io/SnailXR/">
    <img src="https://img.shields.io/badge/website-stwbzy.github.io%2FSnailXR-0066CC?style=flat-square" alt="SnailXR Website">
  </a>
  <a href="https://github.com/stwbzy/SnailXR/actions/workflows/ci.yml">
    <img src="https://github.com/stwbzy/SnailXR/actions/workflows/ci.yml/badge.svg" alt="CI">
  </a>
  <a href="https://github.com/stwbzy/SnailXR/releases/latest">
    <img src="https://img.shields.io/github/v/release/stwbzy/SnailXR?style=flat-square&label=release&color=0B1418" alt="Latest release">
  </a>
  <img src="https://img.shields.io/badge/platform-Linux%20x86__64%20%E2%86%92%20Meta%20Quest-0B1418?style=flat-square" alt="Linux x86_64 to Meta Quest">
  <a href="LICENSE-MIT">
    <img src="https://img.shields.io/badge/license-MIT%20%2F%20Apache--2.0-0B1418?style=flat-square" alt="License: MIT or Apache-2.0">
  </a>
  <a href="tools/dist/INSTALL.md">
    <img src="https://img.shields.io/badge/install%20guide-EN-0B1418?style=flat-square" alt="Install guide (English)">
  </a>
  <a href="tools/dist/INSTALL.es.md">
    <img src="https://img.shields.io/badge/gu%C3%ADa-ES-0B1418?style=flat-square" alt="Guía de instalación (Español)">
  </a>
</p>

<p align="center">
  <a href="https://stwbzy.github.io/SnailXR/">Website</a> ·
  <a href="#why-snailxr-on-linux">Why SnailXR</a> ·
  <a href="#install-in-minutes">Install</a> ·
  <a href="#status--compatibility">Compatibility</a> ·
  <a href="#meet-lag">Brand</a> ·
  <a href="#workspace-packages">Packages</a> ·
  <a href="#build-from-source">Build</a> ·
  <a href="#architecture--documentation">Docs</a>
</p>

---

> [!NOTE]
> **AI Disclosure — Made with AI:** SnailXR is built with AI assistance. Architecture, direction, real-hardware testing, and releases are handled and reviewed by the maintainer.

**SnailXR** is an end-to-end wireless PC VR streaming stack built natively for **Linux** and **Meta Quest** in Rust. Instead of wrapping SteamVR, SnailXR ships its own standalone OpenVR runtime (`vrclient.so`), zero-copy Vulkan DMA-BUF capture and hardware encoding pipeline, and a native OpenXR/Vulkan headset client — giving Linux VR users a clean, self-contained path from Steam/Proton games straight to the headset over Wi-Fi (or USB via `adb reverse`).

## Why SnailXR on Linux?

- **No SteamVR required:** Drop-in standalone OpenVR runtime ([`snail-vrclient`](crates/snail-vrclient/README.md) → `vrclient.so`) implementing `IVRSystem`, `IVRCompositor`, `IVRInput`, `IVROverlay`, and Touch Plus render models, compatible with Steam and Proton (`SteamLinuxRuntime_sniper`).
- **End-to-end zero-copy GPU pipeline:** Vulkan DMA-BUF capture, Lanczos-2 with AMD FidelityFX CAS / **HSAA** (Helix Snail Anti-Aliasing temporal upscaler) compute resampling, NV12 conversion, optional foveated encoding, and **H.264 / HEVC / AV1** hardware encoding via Linux **VA-API** (Intel Arc / AMD) or **CUDA/NVENC** (NVIDIA).
- **Smooth wireless pacing & SSW:** Adaptive Bitrate (ABR), closed-loop Auto-DRS, fast shard NACK recovery, optional interleaved XOR video FEC, live resolution and 20–150% render scale switching without restarting games, and **Synchronous SpaceWarp (SSW)** with PC motion-field estimation and Quest mesh-warp frame synthesis.
- **Desktop Hub, system tray & 3-step setup:** The [**SnailXR Server**](apps/snailxr-hub/README.md) desktop app (`AppImage`) lives in your system tray with a solid light/dark **Control** panel (Home, Video, Headsets, PC, Log), runs a user-space install in `~/.local` without `sudo` for core VR streaming, pairs via a 4-digit code, supports optional autostart, and ships `snailxr-doctor` for diagnostics.
- **Complete in-headset experience («Arpa» menu):** Native Quest OpenXR/Vulkan client (`MediaCodec` → `AImageReader` → `AHardwareBuffer`) featuring the **Arpa** spatial dark-glass menu (with live Tracking & Streamers sections, wrist watch, and **Sleep Mode** with dimming, FPS cap, and alarms), gaze recentering, optical OpenXR hand tracking (including left-pinch gestures), direct DRM/KMS Linux desktop view & in-VR desktop overlay/layer, virtual keyboard, remote mouse/keyboard control, and bidirectional PipeWire/PulseAudio ↔ Android `AAudio` sound & mic.
- **Passthrough, room mix & depth wireframe room:** Configurable **passthrough / room mix** with full-room or resizable floating window modes, plus a **wireframe room** built locally from the Quest depth sensor that traces walls, floor, ceiling, and obstacle outlines with see-through dark tiles — **visible even in complete darkness**. Nothing measured leaves the headset.
- **4-in-1 Full-Body Tracking (FBT):** Choose seamlessly between **Meta XR FBT-E** (`XR_FB_body_tracking` / `XR_META_body_tracking_full_body` with per-tracker supervisor and leg-lock modes), **SlimeVR** pose bridge & **SolarXR** in-headset controls, **Standable** host integration ([`snail-standable-host`](apps/snail-standable-host/)), and dependency-free **estimated FBT** (3, 6, or 8 trackers with automatic VRChat T-pose calibration). See [Tracking (EN)](docs/TRACKING.md) · [Seguimiento (ES)](docs/TRACKING.es.md).
- **Built-in Streamer tools & VRChat Spout camera:** In-RAM replay buffer with stabilized `.mp4`/`.mov` clips (H.264 / HEVC / AV1), a zero-copy **OBS Studio** mirror plugin (`spectator.sock`), and **VRChat Spout camera** capture for Linux/Proton via [`snail-spout`](crates/snail-spout/), [`snail-spout-bridge`](apps/snail-spout-bridge/), [`snail-spout-helper`](apps/snail-spout-helper/) (Wine/Direct3D 11), and [`snail-spout-obs`](crates/snail-spout-obs/README.md). See [Streamers (EN)](docs/STREAMERS.md) · [Streamers (ES)](docs/STREAMERS.es.md).
- **Clean open-source Rust architecture:** Dual-licensed MIT / Apache-2.0, workspace-level `#![forbid(unsafe_code)]` outside isolated FFI/system boundaries, and documented wire protocols (`v0.23`), RFCs, and ADRs.

---

## Install in minutes

<img src="docs/brand/icon.svg" alt="SnailXR app icon featuring Lag" width="76" align="left">

Pre-built binaries — **SnailXR Server** (`AppImage`), Linux **tarball**, and **Quest APK** — are published on the [**Releases**](https://github.com/stwbzy/SnailXR/releases) page. Neither Rust nor the source tree is needed to install and play.

Full step-by-step instructions: **[Installation Guide (English)](tools/dist/INSTALL.md)** · **[Guía de instalación (Español)](tools/dist/INSTALL.es.md)**

<br clear="left"/>

### 1. Install on your Linux PC

Ensure your PC has a Vulkan driver and hardware encoding (`libva` + `intel-media-driver` or Mesa VA-API on Intel/AMD; proprietary driver with NVENC + `libva` on NVIDIA), PipeWire (`pipewire-pulse`) or PulseAudio, and Steam with Proton. Keep the PC wired to Ethernet and the Quest on 5 GHz or 6 GHz Wi-Fi on the same local network.

**Option A — Desktop app (`AppImage`, recommended):**

```sh
chmod +x SnailXR_Server-*-x86_64.AppImage
./SnailXR_Server-*-x86_64.AppImage
```

SnailXR Server walks you through 3 steps: user-local install, an optional copy-paste command for extra permissions, and headset pairing. It adds **SnailXR Server** to your application menu and tray; you can delete the AppImage afterwards.

**Option B — Terminal & `systemd` user service (tarball, no `sudo`):**

```sh
sha256sum -c snailxr-*-linux-x86_64.tar.gz.sha256
tar -xzf snailxr-*-linux-x86_64.tar.gz
cd snailxr-*
./install.sh --enable
snailxr-doctor
```

Optional root features (off by default; inspectable before running): `--with-capture` enables viewing your Linux monitor inside VR via DRM/KMS (`cap_sys_admin`), and `--with-uinput-rule` enables controlling your PC mouse/keyboard from VR.

### 2. Install on your Meta Quest

Enable **Developer Mode** on your Meta account and headset once, connect over USB-C with USB debugging allowed, and sideload `snailxr-<version>-quest.apk` from the **same release** using **SideQuest** or `adb`:

```sh
sha256sum -c snailxr-*-quest.apk.sha256
adb install -r snailxr-*-quest.apk
```

### 3. Pair & play

1. Start **SnailXR Server** on Linux (or `systemctl --user start snailxr` / `snail-server serve`).
2. On Quest, open **SnailXR** under *Unknown sources*, select your PC, and enter the **4-digit pairing code** shown on your PC.
3. Launch any OpenVR game from Steam (with Proton) — normally **no launch options are needed**.

> [!NOTE]
> Pairing prevents other devices on your LAN from connecting, **but it does not encrypt the video/audio stream**. Use SnailXR only on trusted local networks and do not expose ports `39450/udp`, `39451/tcp`, or `39452/udp` to the internet. See [`INSTALL.md`](tools/dist/INSTALL.md#4-firewall) for local firewall rules.

---

## Status & compatibility

SnailXR is tested end-to-end by the author on a reference Intel Arc setup and additionally verified by the community on NVIDIA NVENC + Meta Quest 2. Other GPUs, headsets, and Linux compositors are implemented in the codebase and welcome community feedback (please include `snailxr-doctor` output when reporting issues).

| Component | Author Verified | Community Verified | Experimental (feedback welcome) |
| --- | --- | --- | --- |
| **Headset** | Meta Quest 3S | Meta Quest 2 (PR #1: dynamic IPD/FOV optics) | Quest 3, Quest Pro, other OpenXR headsets |
| **GPU & encoder** | Intel Arc A750 (VA-API) | NVIDIA NVENC (PR #1: HEVC 1440×1616/eye, SSW auto) | Other Intel GPUs, AMD (VA-API) |
| **Desktop capture** | Hyprland (Wayland, DRM/KMS) | `nvidia-drm` (PR #1: monotonic timer pacing fallback) | KDE, GNOME, other Wayland compositors, X11 |
| **Distro / Steam** | Arch-based Linux, native Steam | — | Other Linux distros, Flatpak Steam, Steam Snap |

---

## Meet Lag

SnailXR's mascot is **Lag** — a snail wearing a VR headset, always drawn in single-ink monochrome (`#0B1418` / `#F3F3F1`). Official SVG icons (including 16 px / 24 px pixel-tuned variants), state emblems, banner, and social preview assets live in [`docs/brand/`](docs/brand/README.md).

---

## Workspace packages

### Applications

| Package | Purpose |
| --- | --- |
| [snailxr-hub](apps/snailxr-hub/README.md) | **SnailXR Server** desktop app: tray icon and light/dark Control panel (standalone Cargo workspace per ADR-0014) |
| [snail-server](apps/snail-server/README.md) | Linux PCVR host server (`serve`, ABR, Auto-DRS, SSW pacing, desktop/audio/clip/FBT host) |
| [snail-quest](apps/snail-quest/README.md) | Android Meta Quest OpenXR/Vulkan client (`io.github.stwbzy.snailxr`, Arpa menu, room mix & depth wireframe room) |
| [snail-capture](apps/snail-capture/README.md) | Read-only DRM/KMS desktop DMA-BUF capture helper |
| [snail-spout-bridge](apps/snail-spout-bridge/) | Linux Spout bridge serving `spout.sock` and launching the Wine helper beside Proton games |
| [snail-spout-helper](apps/snail-spout-helper/) | Windows (`x86_64-pc-windows-gnu`) read-only Spout2 / Direct3D 11 receiver (standalone workspace) |
| [snail-standable-host](apps/snail-standable-host/) | C++17 host adapter loading Standable's OpenVR driver for 4-in-1 FBT |

### Core crates

| Package | Purpose |
| --- | --- |
| [snail-core](crates/snail-core/README.md) | Runtime-independent shared types and constants |
| [snail-protocol](crates/snail-protocol/README.md) | Wire protocol (`v0.23`), capability negotiation, versioned messages and codec tests |
| [snail-pairing](crates/snail-pairing/README.md) | 4-digit pairing state machine, HMAC authentication, and `0600` secret stores |
| [snail-timing](crates/snail-timing/README.md) | Clock synchronization, mapping, frame timing, and deadline admission |
| [snail-telemetry](crates/snail-telemetry/README.md) | Latency windows and end-to-end telemetry snapshots |
| [snail-transport](crates/snail-transport/README.md) | Bounded TCP control and UDP/wired-TCP realtime delivery |
| [snail-runtime](crates/snail-runtime/README.md) | Tracking boundaries and rigid Quest↔PC calibration |
| [snail-local-ipc](crates/snail-local-ipc/README.md) | Linux Unix-socket & shared-memory / DMA-BUF local IPC |
| [snail-codec](crates/snail-codec/README.md) | Runtime-neutral nonblocking decoder contract & Annex-B framing |
| [snail-gpu](crates/snail-gpu/README.md) | Vulkan compute resampling, SGSR, HSAA, foveation, NV12 staging, VA-API & NVENC encoders |
| [snail-hsaa](crates/snail-hsaa/README.md) | Pure-Rust Helix Snail Anti-Aliasing (HSAA) temporal upscaler & FLIP/PSNR metrics |
| [snail-hsaa-kernel](crates/snail-hsaa-kernel/) | `no_std` per-pixel HSAA kernel shared between CPU reference and GPU shader |
| [snail-sleep](crates/snail-sleep/README.md) | Sleep Mode policy (dimming, VR FPS cap, target resolution, alarms) |
| [snail-vrclient](crates/snail-vrclient/README.md) | Standalone OpenVR `vrclient.so` runtime for Steam / Proton |
| [snail-openxr-client](crates/snail-openxr-client/README.md) | Quest-facing OpenXR / Vulkan swapchain, passthrough, depth wireframe room, and layer integration |
| [snail-openxr-layer](crates/snail-openxr-layer/README.md) | Explicit PC OpenXR API layer |
| [snail-openxr-provider](crates/snail-openxr-provider/README.md) | Experimental PC OpenXR runtime provider |
| [snail-ssw](crates/snail-ssw/README.md) | Synchronous SpaceWarp motion field, wire codec, pacing, and mesh warp |
| [snail-audio](crates/snail-audio/README.md) | Bidirectional audio engine, jitter buffer, Pulse/PipeWire & Android AAudio |
| [snail-body](crates/snail-body/README.md) | Dependency-free estimated FBT (3/6/8 trackers), Meta/SlimeVR/Standable helpers, and posture solver |
| [snail-clip](crates/snail-clip/README.md) | Replay buffer ring and ISO-BMFF (`.mov`/`.mp4`) clip writer |
| [snail-spout](crates/snail-spout/) | Pure-Rust Spout2 layout, helper/bridge channel, and game discovery shared on Linux & Windows |
| [snail-spout-obs](crates/snail-spout-obs/README.md) | «VRChat camera (SnailXR)» OBS source staticlib reading `spout.sock` |
| [snail-ui](crates/snail-ui/README.md) | Dependency-free deterministic CPU/GPU UI toolkit for the Quest «Arpa» menu |
| [snail-hub-core](crates/snail-hub-core/README.md) | Headless system checks, settings, daemon, and supervisor logic for SnailXR Server |

### Integrations & labs

| Package | Purpose |
| --- | --- |
| [obs-snailxr](integrations/obs-snailxr/README.md) | «SnailXR (VR view)» & Spout camera OBS Studio plugin (`spectator.sock` / `spout.sock`) |
| [headset-sim](labs/headset-sim/README.md) | Headless simulated headset client (`discover`, Wi-Fi/loss/FEC/SSW) and Linux `mock-vr` |
| [network-lab](labs/network-lab/README.md) | Isolated network transport, fragmentation, and impairment benchmarks |
| [pcvr-lab](labs/pcvr-lab/README.md) | Layer/provider ABI checks and opt-in GPU encoder checks |
| [pose-ipc-lab](labs/pose-ipc-lab/README.md) | Cross-process latest-pose IPC harness |
| [ssw-lab](labs/ssw-lab/README.md) | Offline SSW frame-synthesis evaluation lab |
| [timing-lab](labs/timing-lab/README.md) | Deterministic clock-sync and timing experiments |
| [body-lab](labs/body-lab/README.md) | Offline estimated FBT evaluation and stability regression lab |
| [hsaa-lab](labs/hsaa-lab/README.md) | HSAA synthetic and real-capture VA-API AV1 evaluation benchmark |
| [spout-lab](labs/spout-lab/README.md) | Spout camera sender/receiver validation lab |
| [openvr-abi-lab](labs/openvr-abi-lab/) | C++ `libopenvr_api` and headless Vulkan DMA-BUF VA-API end-to-end test suite |

---

## Build from source

Requires a current stable Rust toolchain (`rustfmt`, `clippy`). Android APK builds require the Android SDK/NDK and Gradle; Linux GPU/OpenVR checks use Vulkan and VA-API (or CUDA/NVENC) drivers.

```sh
# Check and test all root workspace crates on host
cargo check --workspace
cargo test --workspace

# Check and test the standalone SnailXR Server desktop app
cargo test --manifest-path apps/snailxr-hub/Cargo.toml

# Run headless E2E scenarios without a headset (or --live-gpu for Vulkan/VA-API + mock-vr)
tools/test_without_headset.sh

# Build and activate the standalone OpenVR vrclient.so runtime
tools/build_vrclient_runtime.sh --activate

# Start the PCVR host server (development mode, no pairing — trusted LAN only)
tools/run_pcvr_server.sh

# Build (and optionally install via adb) the Quest APK
tools/build_quest_apk.sh --release
```

> [!IMPORTANT]
> `snail-server serve` requires a paired headset (4-digit code). `tools/run_pcvr_server.sh` runs a development mode (`pcvr-zero-copy`) **without pairing** for trusted local networks only; a previously paired headset refuses unpaired connections unless you choose *Forget this PC* in the headset menu. See [Pairing](apps/snail-server/README.md#pairing).

Optional source integrations:
- **Desktop mode capture:** `tools/install_capture_helper.sh` (installs `snail-capture` with `cap_sys_admin` for DRM/KMS `GETFB2`, removable via `tools/uninstall_capture_helper.sh`).
- **OBS Studio mirror plugin:** `tools/install_obs_plugin.sh`.

---

## Architecture & documentation

- **User guides:** [Installation (EN)](tools/dist/INSTALL.md) · [Instalación (ES)](tools/dist/INSTALL.es.md) · [Tracking & FBT (EN)](docs/TRACKING.md) · [Seguimiento (ES)](docs/TRACKING.es.md) · [Streamers, Clips & OBS (EN)](docs/STREAMERS.md) · [Streamers (ES)](docs/STREAMERS.es.md)
- **Protocol & compatibility:** [WIRE_FORMAT.md](crates/snail-protocol/WIRE_FORMAT.md) (`v0.23`) · [COMPATIBILITY.md](crates/snail-protocol/COMPATIBILITY.md)
- **RFCs:** [docs/rfcs/](docs/rfcs/) (`RFC-0001` through `RFC-0010`)
- **Architecture Decision Records:** [docs/decisions/](docs/decisions/) (`ADR-0001` through `ADR-0014`)
- **Foundation specs:** [SnailXR_PROTOCOL_v0.1.md](docs/SnailXR_PROTOCOL_v0.1.md) · [SnailXR_NETWORKING_v0.1.md](docs/SnailXR_NETWORKING_v0.1.md) · [SnailXR_TIMING_v0.1.md](docs/SnailXR_TIMING_v0.1.md) · [SnailXR_LATENCY_v0.1.md](docs/SnailXR_LATENCY_v0.1.md) · [ARCHITECTURE_PROJECT_STRAWBERRY_v0.1.md](docs/ARCHITECTURE_PROJECT_STRAWBERRY_v0.1.md)
- **Brand assets:** [docs/brand/README.md](docs/brand/README.md)

## Contributors

Thanks to everyone helping build SnailXR:

- **[@Dragnellforce](https://github.com/Dragnellforce)** — Contributor to SnailXR's own **FBT-E** (estimated full-body tracking): opt-in dynamic and hybrid recurrent gait prediction, constrained foot control, and pelvic heading estimation ([`snail-body`](crates/snail-body/README.md), [PR #7](https://github.com/stwbzy/SnailXR/pull/7)).
- **[@Lok-yo](https://github.com/Lok-yo)** — Dynamic OpenXR IPD/FOV optics (`v0.14`) and NVIDIA KMS monotonic timer pacing fallback ([PR #1](https://github.com/stwbzy/SnailXR/pull/1)).

## License

SnailXR is dual-licensed under the [MIT License](LICENSE-MIT) or the [Apache License, Version 2.0](LICENSE-APACHE), at your option.

Third-party components and notices ([THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)):
- Snapdragon Game Super Resolution 1 shader: [crates/snail-gpu/THIRD_PARTY_LICENSES.md](crates/snail-gpu/THIRD_PARTY_LICENSES.md) (BSD-3-Clause)
- Meta Quest Touch Plus controller render models: [assets/rendermodels/touch_plus/LICENSE.md](assets/rendermodels/touch_plus/LICENSE.md) (MIT)
- Embedded UI fonts: [crates/snail-ui/assets/fonts/README.md](crates/snail-ui/assets/fonts/README.md) (SIL OFL 1.1)
