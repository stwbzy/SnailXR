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
  <a href="https://github.com/stwbzy/SnailXR/discussions">
    <img src="https://img.shields.io/github/discussions/stwbzy/SnailXR?style=flat-square&color=0B1418" alt="GitHub Discussions">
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
  <a href="https://stwbzy.github.io/SnailXR/#demo">Demo</a> ·
  <a href="https://github.com/stwbzy/SnailXR/discussions">Discussions</a> ·
  <a href="#why-snailxr-on-linux">Why SnailXR</a> ·
  <a href="#install-in-minutes">Install</a> ·
  <a href="#security--transport-encryption">Security</a> ·
  <a href="#status--compatibility">Compatibility</a> ·
  <a href="#meet-lag">Brand</a> ·
  <a href="#workspace-packages">Packages</a> ·
  <a href="#build-from-source">Build</a> ·
  <a href="#architecture--documentation">Docs</a>
</p>

<p align="center">
  <a href="https://stwbzy.github.io/SnailXR/#demo">
    <img src="docs/brand/demo.jpg" alt="Watch the one-minute SnailXR demo: the wrist watch and control center open over VRChat" width="820">
  </a>
</p>

---

> [!NOTE]
> **AI Disclosure — Made with AI:** SnailXR is built with AI assistance. Architecture, direction, real-hardware testing, and releases are handled and reviewed by the maintainer.

**SnailXR** is an end-to-end wireless and USB PC VR streaming stack built natively for **Linux** and **Meta Quest** in Rust. Instead of wrapping SteamVR, SnailXR ships its own standalone OpenVR runtime (`vrclient.so`), a native OpenXR 1.0/1.1 runtime (`libsnailxr_openxr.so`), a zero-copy Vulkan DMA-BUF capture and hardware encoding pipeline, authenticated `ChaCha20-Poly1305` transport encryption, and a native OpenXR/Vulkan headset client — giving Linux VR users a clean, self-contained path from Steam/Proton games straight to the headset over Wi-Fi or USB (`adb reverse`).

## Why SnailXR on Linux?

- **No SteamVR required:** Drop-in standalone OpenVR runtime ([`snail-vrclient`](crates/snail-vrclient/README.md) → `vrclient.so`) implementing `IVRSystem`, `IVRCompositor`, `IVRInput`, `IVROverlay`, and Touch Plus render models for Steam and Proton (`SteamLinuxRuntime_sniper`), alongside a native OpenXR 1.0/1.1 runtime ([`snail-openxr-provider`](crates/snail-openxr-provider/README.md) → `libsnailxr_openxr.so`, [RFC-0011](docs/rfcs/RFC-0011-native-openxr-runtime.md)) and a Mesa Zink launch helper (`snailxr-zink`, [OPENGL_ZINK.md](docs/OPENGL_ZINK.md)) for legacy OpenGL VR titles.
- **End-to-end zero-copy GPU pipeline:** Vulkan DMA-BUF capture with automatic discrete-GPU preference on hybrid laptops, **fine colour chroma** (enabled by default), halo-free **AMD FidelityFX CAS** sharpening, Lanczos-2 / **HSAA** (Helix Snail Anti-Aliasing temporal upscaler), percentage **foveated encoding** (0–80%, combinable with HSAA), optional **10-bit color** with HEVC and AV1 (*Image › Advanced* in the headset, *Video* in the PC app), and **H.264 / HEVC / AV1** hardware encoding via Linux **VA-API** (Intel Arc / AMD, with per-frame byte budgeting) or **CUDA/NVENC** (NVIDIA, including AV1), plus an opt-in **Vulkan Video** prototype ([RFC-0012](docs/rfcs/RFC-0012-vulkan-video-encode.md)).
- **Low-latency wireless & USB pacing, SSW & Reflex-2:** Congestion-aware Adaptive Bitrate (ABR) that reacts before packet loss, closed-loop Auto-DRS, fast shard NACK recovery, optional interleaved XOR video FEC, low-latency Quest HEVC & AV1 decoders, live resolution and 20–150% render scale switching without restarting games, **wired USB-C TCP streaming** (up to 500 Mbps via `adb reverse`), and opt-in **Synchronous SpaceWarp (SSW)** & **Reflex-2** late-warp (GPU stereo depth, watertight V3 inpainting, rigid VR menu panels, whole-object hand warp, stick-turn yaw prediction, and opt-in Phase Sync — off by default for artifact-free first runs).
- **Authenticated transport encryption (`v0.31`):** Paired sessions automatically negotiate **ChaCha20-Poly1305 AEAD** (`TRANSPORT_AEAD_V1`, [ADR-0015](docs/decisions/ADR-0015-TRANSPORT-AEAD-AND-PAIRING-CRYPTO.md)) with per-session **HKDF-SHA256** directional keys, encrypting and authenticating **both** the **TCP control stream** (settings, desktop input, gamepad, game launches) and **realtime media/tracking channels** (UDP with anti-replay & authenticated roaming, plus wired USB-TCP lanes).
- **Desktop Hub, system tray & rootless setup:** The [**SnailXR Server**](apps/snailxr-hub/README.md) desktop app (`AppImage`, `.zsync`-updatable) lives in your system tray with a light/dark **Control** panel (Home, Video, Headsets, PC, Log), runs a user-space install in `~/.local` without `sudo` or Python/`jq`, pairs via a 4-digit code, supports **rootless PipeWire / `xdg-desktop-portal`** desktop capture (with optional DRM/KMS helper), one-click USB connect, `graphical-session.target` autostart, a **NixOS flake** ([`flake.nix`](flake.nix)), and `snailxr-doctor` diagnostics.
- **Complete in-headset experience («Arpa» menu):** Native Quest OpenXR/Vulkan client (`MediaCodec` → `AImageReader` → `AHardwareBuffer`) featuring a visionOS-inspired dark spatial menu, per-stage latency overlay (render/encode/network/decode/display wait), **4-layout wrist watch** with MPRIS media controls & instant **Sleep Mode** toggle, **VR Game Launcher** (auto-discovers your last 3 native or Flatpak Steam VR games), **multi-DE Linux workspace dock**, native **Gamepad Mode** (virtual Xbox 360 + Bluetooth/USB forwarding), dwell typing & virtual keyboard, gaze recentering, opt-in optical hand tracking, remote mouse/keyboard control, and pinned PipeWire/PulseAudio ↔ Android `AAudio` bidirectional sound & mic.
- **Passthrough, room mix & depth wireframe room:** Configurable **passthrough / room mix** with full-room or resizable floating window modes, plus a **wireframe room** built locally from the Quest depth sensor that traces walls, floor, ceiling, and obstacle outlines with see-through dark tiles — **visible even in complete darkness**. Nothing measured leaves the headset.
- **4-in-1 Full-Body Tracking (FBT):** Choose seamlessly between **Meta XR FBT-E** (`XR_FB_body_tracking` / `XR_META_body_tracking_full_body` with per-tracker supervisor and leg-lock modes), **SlimeVR** pose bridge & **SolarXR** in-headset controls, **Standable** host integration ([`snail-standable-host`](apps/snail-standable-host/)), and dependency-free **estimated FBT** (3, 6, or 8 trackers with hybrid recurrent gait prediction by default, heel-to-toe foot roll, sitting/standing/lying posture handling, and automatic VRChat T-pose calibration). See [Tracking (EN)](docs/TRACKING.md) · [Seguimiento (ES)](docs/TRACKING.es.md).
- **Built-in Streamer tools & VRChat Spout camera:** In-RAM replay buffer with stabilized `.mp4`/`.mov` clips (H.264 / HEVC / AV1), a zero-copy **OBS Studio** mirror plugin (`spectator.sock`, with live connection status and a direct **OBS mirror** switch in SnailXR Server), and **VRChat Spout camera** capture for Linux/Proton via [`snail-spout`](crates/snail-spout/), [`snail-spout-bridge`](apps/snail-spout-bridge/), [`snail-spout-helper`](apps/snail-spout-helper/) (Wine/Direct3D 11), and [`snail-spout-obs`](crates/snail-spout-obs/README.md). See [Streamers (EN)](docs/STREAMERS.md) · [Streamers (ES)](docs/STREAMERS.es.md).
- **Clean open-source Rust architecture:** Dual-licensed MIT / Apache-2.0, workspace-level `#![forbid(unsafe_code)]` outside isolated FFI/system boundaries, zero production `.unwrap()` (`clippy::unwrap_used`), `cargo-deny` supply-chain checks, and documented wire protocols (`v0.31`, automated `v0.5–v0.31` compatibility matrix), RFCs, and ADRs.

---

## Install in minutes

<img src="docs/brand/icon.svg" alt="SnailXR app icon featuring Lag" width="76" align="left">

Pre-built binaries — **SnailXR Server** (`AppImage`), Linux **tarball**, and **Quest APK** — are published on the [**Releases**](https://github.com/stwbzy/SnailXR/releases) page. Neither Rust nor the source tree is needed to install and play.

<br clear="left"/>

> [!TIP]
> **Full documentation & interactive setup guide:** Visit [**stwbzy.github.io/SnailXR/guide.html**](https://stwbzy.github.io/SnailXR/guide.html) for copy-pasteable per-distro instructions (Arch, Fedora, Ubuntu/Debian, SteamOS/Bazzite, NixOS, GNOME, firewall rules, Quest & PICO) and [**Compatibility Matrix**](https://stwbzy.github.io/SnailXR/compatibility.html). Offline guides also ship in-repo: **[INSTALL.md (English)](tools/dist/INSTALL.md)** · **[INSTALL.es.md (Español)](tools/dist/INSTALL.es.md)**.

### 1. Install on your Linux PC

Ensure your PC has a Vulkan driver and hardware encoding (`libva` + `intel-media-driver` or Mesa VA-API on Intel/AMD; proprietary driver with NVENC + `libva` on NVIDIA), PipeWire (`pipewire-pulse`) or PulseAudio, and Steam with Proton (no Python or `jq` required). Keep the PC wired to Ethernet and the headset on 5 GHz or 6 GHz Wi-Fi on the same local network, or connect over USB-C with `adb`.

**Option A — Desktop app (`AppImage`, recommended):**

```sh
chmod +x SnailXR_Server-*-x86_64.AppImage
./SnailXR_Server-*-x86_64.AppImage
```

SnailXR Server walks you through 3 steps: user-local install, an optional copy-paste command for extra permissions, and headset pairing. It adds **SnailXR Server** to your application menu and tray; you can delete the AppImage afterwards. If FUSE 3 is missing, install `fuse3` or pass `--appimage-extract-and-run` (on NixOS, use the flake below or `appimage-run`).

**Option B — Terminal & `systemd` user service (tarball, no `sudo`):**

```sh
sha256sum -c snailxr-*-linux-x86_64.tar.gz.sha256
tar -xzf snailxr-*-linux-x86_64.tar.gz
cd snailxr-*
./install.sh --enable
snailxr-doctor
```

**Option C — NixOS (flake):**

Do **not** use the FHS tarball on NixOS (it expects `/lib64/ld-linux-x86-64.so.2` and mutable `/usr/local`). Instead, add SnailXR's [`flake.nix`](flake.nix) to your system configuration:

```nix
# flake.nix
inputs.snailxr.url = "github:stwbzy/SnailXR";

# In your nixosSystem modules:
inputs.snailxr.nixosModules.default
{
  services.snailxr = {
    enable = true;
    # Open LAN ports (39450/udp, 39451/tcp, 39452/udp); prefer per-interface rules on public networks:
    openFirewall = true;
    # Optional: also install the desktop tray GUI (set enableUserService = false if using the GUI):
    # enableHub = true;
  };
}
```

After `nixos-rebuild switch`, run once as your normal user (not root) to sync the OpenVR/OpenXR runtimes into `~/.local/share/snailxr/current` (where Steam's `pressure-vessel` container can load them) and verify:

```sh
snailxr-setup-nixos
snailxr-doctor
```

**Distro & desktop notes:**
- **Arch Linux:** Pre-built binaries work directly via AppImage/tarball, or build a local package with `cd packaging/aur && makepkg -si` (update `_pkgver` if needed) followed by `snailxr-setup --enable`. Install `libva`, `vulkan-icd-loader`, `pipewire-pulse`, `android-tools`, `android-udev`, `fuse3`, plus your GPU driver (`intel-media-driver` + `vulkan-intel`, `mesa` + `vulkan-radeon`, or `nvidia-utils`).
- **Fedora:** Install `libva`, `libva-utils`, `vulkan-loader`, `pipewire-pulseaudio`, `android-tools`, and `fuse3` (for AMD/Intel VA-API H.264/HEVC encoding, enable RPM Fusion `mesa-va-drivers-freeworld` or `intel-media-driver`). Open LAN ports in `firewalld`.
- **Ubuntu / Debian / Pop!_OS / Linux Mint / Xubuntu:** Install both `libva2` and **`libva-drm2`** (`snail-server` dynamically links `libva-drm.so.2`), plus `libvulkan1`, `pipewire-pulse`, `adb`, `android-sdk-platform-tools-common`, `vainfo`, and your VA-API driver (`intel-media-va-driver` or `mesa-va-drivers`; on Pop!_OS NVIDIA ISOs, NVENC ships out of the box but `libva2` + `libva-drm2` are still required). For the AppImage, install `fuse3` or pass `--appimage-extract-and-run`.
- **Void Linux (glibc, non-systemd):** Pre-built binaries require the **glibc** edition (Void musl must build from source). Install `libva`, `libva-utils`, `vulkan-loader`, `pipewire`, `android-tools`, `fuse3`, and your GPU driver via `xbps-install`. Because Void uses `runit` instead of `systemd`, use the AppImage or install the tarball with `./install.sh --no-service` and launch `snail-server serve` (or a `runit`/WM autostart entry).
- **GNOME:** Stock GNOME (Fedora, Arch, Debian) hides StatusNotifierItem tray icons — install the **AppIndicator and KStatusNotifierItem Support** extension (preinstalled on Ubuntu Desktop; Cinnamon/Xfce on Linux Mint and Xubuntu show tray icons natively) to see the SnailXR Server tray icon, or reopen it anytime from the app menu. Rootless desktop viewing in VR works on GNOME Wayland via `xdg-desktop-portal-gnome` + PipeWire (no root required).
- **Optional root features (tarball/AppImage, all off by default):** Desktop viewing works **without root** via `xdg-desktop-portal` + PipeWire; add `--with-capture` for zero-overhead DRM/KMS capture (`cap_sys_admin`), `--with-uinput-rule` to control your PC mouse/keyboard/virtual gamepad from VR, or `--with-standable-ports` to reserve TCP `39741–39742` for Standable FBE.

### 2. Install on your headset (Meta Quest & experimental OpenXR headsets)

**Meta Quest (Quest 2 / 3 / 3S / Pro):** Enable **Developer Mode** on your Meta account and headset once, connect over USB-C with *Allow USB debugging* accepted, and sideload `snailxr-<version>-quest.apk` from the **same release** using **SideQuest** or `adb`:

```sh
sha256sum -c snailxr-*-quest.apk.sha256
adb devices
adb install -r snailxr-*-quest.apk
```

If `adb devices` prints `no permissions`, install your distro's Android udev rules (`android-udev` on Arch, `android-sdk-platform-tools-common` on Ubuntu/Debian, or `services.snailxr.enableQuestUdev = true` on NixOS) and reconnect the cable.

**Other standalone OpenXR headsets (experimental — untested on real hardware):** Do **not** flash the Meta Quest APK onto non-Meta headsets. Starting with the next release after `v0.4.1`, GitHub Releases ship two additional signed experimental APKs alongside `-quest.apk`: **`snailxr-<version>-pico.apk`** (for PICO) and **`snailxr-<version>-openxr-experimental.apk`** (unified for Android XR / Galaxy XR, HTC Vive Focus/XR Elite/Vision, Play For Dream MR, Steam Frame via Lepton, and generic OpenXR HMDs). You can also build any target from source right now:

```sh
tools/build_quest_apk.sh --release --headset <pico|openxr|androidxr|vive|yvr|generic|steamframe>
adb install -r apps/snail-quest/android/app/build/outputs/apk/snailxr-<target>.apk
```

- **PICO (Neo3 / 4 / 4 Pro / 4 Ultra / Project Swan):** `--headset pico` (`pvr.app.type=vr`, PICO controllers & `XR_BD_body_tracking` Motion Trackers).
- **Android XR (Samsung Galaxy XR & Android XR HMDs):** `--headset androidxr` (`libopenxr.google.so`, `FULL_SPACE_UNMANAGED`, runtime `HAND_TRACKING`, Touch + `XR_KHR_generic_controller`).
- **HTC Vive standalone (Focus 3 / XR Elite / Focus Vision):** `--headset vive` (`com.htc.intent.category.VRAPP`, `XR_HTC_vive_focus3_controller_interaction`).
- **Play For Dream MR / YVR 2:** `--headset yvr` (`com.yvr.intent.category.VR`, `XR_YVR_controller_interaction`).
- **Valve Steam Frame (via Lepton) & other OpenXR Android HMDs (Lynx R-1, Magic Leap 2):** `--headset steamframe` (alias for `generic`, clean Khronos `IMMERSIVE_HMD` manifest + `XR_KHR_generic_controller`). On Steam Frame, enable Developer Mode and install into a running *Lepton Development* container over ADB (`adb connect localhost:5555`); note that Steam Frame also ships with Valve's native 6 GHz wireless streaming, and a native SteamOS ARM64 client is a separate future path.
- **Wired PCVR headsets (PlayStation VR / PSVR2, Valve Index, Bigscreen Beyond):** Not applicable to SnailXR — wired HMDs have no standalone OS/decoder and connect directly to the PC GPU over DisplayPort/HDMI. On Linux, use **Monado** / **Envision** / **PSVR2-DriverKit** instead.

See [Other headsets (experimental APKs)](apps/snail-quest/README.md#other-headsets-experimental-apks) for per-headset OpenXR capabilities and limitations.

### 3. Pair & play

1. Start **SnailXR Server** on Linux (or `systemctl --user start snailxr` / `snail-server serve`).
2. On Quest, open **SnailXR** under *Unknown sources*, select your PC (or click **Connect via USB cable** in SnailXR Server), and enter the **4-digit pairing code** shown on your PC.
3. Launch a recent VR game directly from the in-headset **VR Game Launcher**, or start any OpenVR game from Steam (with Proton) — normally **no launch options are needed**.

> [!NOTE]
> Paired sessions on SnailXR `0.4.0+` (protocol `v0.31`) automatically encrypt and authenticate both TCP control and realtime video/audio/tracking traffic with **ChaCha20-Poly1305 AEAD**. See [Security & transport encryption](#security--transport-encryption) below for details, threat model, and firewall guidance.

---

## Security & transport encryption

Starting with protocol `v0.31` (SnailXR `0.4.0+`, [ADR-0015](docs/decisions/ADR-0015-TRANSPORT-AEAD-AND-PAIRING-CRYPTO.md)), every paired session automatically negotiates **`TRANSPORT_AEAD_V1`** using audited RustCrypto crates (`chacha20poly1305`, `hkdf`, `sha2`, `zeroize`, `subtle`) with zero `unsafe` code in SnailXR crates.

Immediately after pairing authentication (`PAIRING_V1`), both endpoints derive **four directional 256-bit session keys** (`c2s_control`, `s2c_control`, `c2s_realtime`, `s2c_realtime`) and a 4-byte `session_tag` via **HKDF-SHA256** (RFC 5869) bound to the shared secret, `server_id`, `client_id`, `session_id`, and both handshake nonces. Session keys are zeroized in memory on drop.

| Channel | Port / Transport | Encryption & authentication (`v0.31` / `TRANSPORT_AEAD_V1`) |
| --- | --- | --- |
| **TCP control** | `39451/tcp` (Wi-Fi or USB `adb reverse`) | **ChaCha20-Poly1305 AEAD** (RFC 8439) on every frame with an implicit directional 64-bit monotonic counter (16-byte Poly1305 tag, zero wire nonce overhead). Protects settings, desktop mouse/keyboard (`/dev/uinput`), virtual gamepad, game launches, and session control. Any authentication failure closes the connection. |
| **Realtime media & tracking** | `39452/udp` (Wi-Fi) or wired TCP lanes (USB `adb reverse`) | **ChaCha20-Poly1305 AEAD** wrapped in `SNXE` envelopes (`SNXE` + 4-byte `session_tag` + 8-byte counter + ciphertext + 16-byte Poly1305 tag) with a **256-packet anti-replay sliding window**. Protects VR video, desktop layer, audio/mic, tracking, and haptics, and enables **authenticated UDP roaming** across NAT/Wi-Fi rebinds. |
| **LAN discovery** | `39450/udp` | Unencrypted local discovery beacons/probes (`SNXD`) with per-IP rate limiting (carries no credentials or media). |

On the Linux host, local admin IPC sockets (`control.sock`, `capture.sock`, `server-events.sock`) are segregated outside the Steam-visible run directory and guarded with `SO_PEERCRED` peer-UID verification and `0600`/`0700` permissions, and revoking a paired headset disconnects active sessions immediately.

> [!IMPORTANT]
> - **Initial pairing:** The first-time 4-digit pairing exchange wraps the shared secret with a key derived from the 4-digit code, so an active eavesdropper recording that first exchange could brute-force the code offline. Perform initial pairing on a trusted local network or over USB.
> - **Legacy peers & dev mode:** Older peers (`<= v0.30`) and the unpaired development mode (`tools/run_pcvr_server.sh` / `pcvr-zero-copy`) do not negotiate `TRANSPORT_AEAD_V1` and run unencrypted.
> - **Trusted LAN / USB only:** Do **not** expose ports `39450/udp`, `39451/tcp`, or `39452/udp` to the public internet. See [`INSTALL.md`](tools/dist/INSTALL.md#4-firewall) for local `ufw` / `firewalld` rules.

---

## Status & compatibility

SnailXR is tested end-to-end by the author on a reference Intel Arc setup and additionally verified by the community on NVIDIA NVENC + Meta Quest 2. Hybrid/multi-GPU Linux laptops automatically prefer the discrete GPU (overridable with `SNAILXR_GPU_INDEX` / `SNAILXR_GPU_VENDOR`). Other GPUs, headsets, and Linux compositors are implemented in the codebase and welcome community feedback — share working setups in [Discussions](https://github.com/stwbzy/SnailXR/discussions/categories/show-and-tell), ask for help in [Q&A](https://github.com/stwbzy/SnailXR/discussions/categories/q-a), and please include `snailxr-doctor` output when reporting issues.

| Component | Author Verified | Community Verified | Experimental (feedback welcome) |
| --- | --- | --- | --- |
| **Headset** | Meta Quest 3S | Meta Quest 2 (PR #1: dynamic IPD/FOV optics) | Quest 3, Quest Pro (`XR_FB_touch_controller_pro`), PICO (Neo3 / 4 / 4 Ultra), Samsung Galaxy XR (Android XR), HTC Vive Focus 3 / XR Elite / Vision, Play For Dream MR, Valve Steam Frame (via Lepton), generic OpenXR Android HMDs *(wired HMDs like PSVR/PSVR2 use Monado instead)* |
| **GPU & encoder** | Intel Arc A750 (VA-API) | NVIDIA NVENC (PR #1: HEVC 1440×1616/eye, SSW auto) | Other Intel GPUs, AMD (VA-API), opt-in Vulkan Video |
| **Desktop capture** | Hyprland (Wayland, DRM/KMS & PipeWire portal) | `nvidia-drm` (PR #1: monotonic timer pacing fallback) | KDE, GNOME, other Wayland compositors, X11 |
| **Distro / Steam** | Arch-based Linux, native Steam | — | Fedora, Ubuntu/Debian, Pop!_OS, Linux Mint, Xubuntu, SteamOS/Bazzite, NixOS flake, Void Linux (glibc), Flatpak Steam, Steam Snap |

---

## Meet Lag

SnailXR's mascot is **Lag** — a snail wearing a VR headset, always drawn in single-ink monochrome (`#0B1418` / `#F3F3F1`). Official SVG icons (including 16 px / 24 px pixel-tuned variants), state emblems, banner, and social preview assets live in [`docs/brand/`](docs/brand/README.md).

---

## Workspace packages

### Applications

| Package | Purpose |
| --- | --- |
| [snailxr-hub](apps/snailxr-hub/README.md) | **SnailXR Server** desktop app: tray icon and light/dark Control panel (standalone Cargo workspace per ADR-0014) |
| [snail-server](apps/snail-server/README.md) | Linux PCVR host server (`serve`, AEAD transport, ABR, Auto-DRS, SSW/Reflex-2, desktop/workspaces/audio/clips/FBT/game launcher) |
| [snail-quest](apps/snail-quest/README.md) | Android Meta Quest OpenXR/Vulkan client (`io.github.stwbzy.snailxr`, Arpa menu, Reflex-2, room mix & depth wireframe room) |
| [snail-capture](apps/snail-capture/README.md) | Read-only DRM/KMS desktop DMA-BUF capture helper (drops DRM master on open) |
| [snail-spout-bridge](apps/snail-spout-bridge/) | Linux Spout bridge serving `spout.sock` and launching the Wine helper beside Proton games |
| [snail-spout-helper](apps/snail-spout-helper/) | Windows (`x86_64-pc-windows-gnu`) read-only Spout2 / Direct3D 11 receiver (standalone workspace) |
| [snail-standable-host](apps/snail-standable-host/) | C++17 host adapter loading Standable's OpenVR driver for 4-in-1 FBT |

### Core crates

| Package | Purpose |
| --- | --- |
| [snail-core](crates/snail-core/README.md) | Runtime-independent shared types and constants |
| [snail-protocol](crates/snail-protocol/README.md) | Wire protocol (`v0.31`), capability negotiation, versioned messages and `v0.5–v0.31` compatibility matrix |
| [snail-pairing](crates/snail-pairing/README.md) | 4-digit pairing state machine, HMAC-SHA256 authentication, constant-time checks, and `0600` secret stores |
| [snail-timing](crates/snail-timing/README.md) | Clock synchronization, mapping, frame timing, Phase Sync, and deadline admission |
| [snail-telemetry](crates/snail-telemetry/README.md) | Latency windows and end-to-end / display-side telemetry snapshots |
| [snail-transport](crates/snail-transport/README.md) | Bounded TCP control and UDP/wired-TCP realtime delivery with `ChaCha20-Poly1305` AEAD (`TRANSPORT_AEAD_V1`), HKDF-SHA256 keys, and anti-replay |
| [snail-runtime](crates/snail-runtime/README.md) | Tracking boundaries and rigid Quest↔PC calibration |
| [snail-local-ipc](crates/snail-local-ipc/README.md) | Linux Unix-socket (`SO_PEERCRED`), shared-memory / DMA-BUF local IPC, and PipeWire portal capture |
| [snail-codec](crates/snail-codec/README.md) | Runtime-neutral nonblocking decoder contract & Annex-B framing |
| [snail-gpu](crates/snail-gpu/README.md) | Vulkan compute resampling, HSAA, CAS, foveation, fine chroma, 8/10-bit NV12/P010 staging, VA-API, NVENC (incl. AV1), and opt-in Vulkan Video |
| [snail-hsaa](crates/snail-hsaa/README.md) | Pure-Rust Helix Snail Anti-Aliasing (HSAA) temporal upscaler & FLIP/PSNR metrics |
| [snail-hsaa-kernel](crates/snail-hsaa-kernel/) | `no_std` per-pixel HSAA kernel shared between CPU reference and GPU shader |
| [snail-sleep](crates/snail-sleep/README.md) | Sleep Mode policy (dimming, VR FPS cap, target resolution, alarms) |
| [snail-vrclient](crates/snail-vrclient/README.md) | Standalone OpenVR `vrclient.so` runtime for Steam / Proton |
| [snail-openxr-client](crates/snail-openxr-client/README.md) | Quest-facing OpenXR / Vulkan swapchain, passthrough, depth wireframe room, and layer integration |
| [snail-openxr-layer](crates/snail-openxr-layer/README.md) | Explicit PC OpenXR API layer |
| [snail-openxr-provider](crates/snail-openxr-provider/README.md) | Native PC OpenXR 1.0/1.1 runtime (`libsnailxr_openxr.so`, RFC-0011) |
| [snail-ssw](crates/snail-ssw/README.md) | Synchronous SpaceWarp & Reflex-2 motion/depth/hands/panels codec, pacing, and V3 mesh warp |
| [snail-audio](crates/snail-audio/README.md) | Bidirectional audio engine, jitter buffer, pinned Pulse/PipeWire (`libpulse`) & Android AAudio |
| [snail-body](crates/snail-body/README.md) | Dependency-free estimated FBT (3/6/8 trackers, hybrid gait, sitting/lying), Meta/SlimeVR/Standable helpers, and posture solver |
| [snail-clip](crates/snail-clip/README.md) | Replay buffer ring and ISO-BMFF (`.mov`/`.mp4`) clip writer |
| [snail-spout](crates/snail-spout/) | Pure-Rust Spout2 layout, helper/bridge channel, and game discovery shared on Linux & Windows |
| [snail-spout-obs](crates/snail-spout-obs/README.md) | «VRChat camera (SnailXR)» OBS source staticlib reading `spout.sock` |
| [snail-ui](crates/snail-ui/README.md) | Dependency-free deterministic CPU/GPU UI toolkit for the Quest «Arpa» menu |
| [snail-hub-core](crates/snail-hub-core/README.md) | Headless system checks, settings, daemon, USB/OBS helpers, and supervisor logic for SnailXR Server |

### Integrations & labs

| Package | Purpose |
| --- | --- |
| [obs-snailxr](integrations/obs-snailxr/README.md) | «SnailXR (VR view)» & Spout camera OBS Studio plugin (`spectator.sock` / `spout.sock`) |
| [roblox-vr](integrations/roblox-vr/README.md) | Optional isolated Roblox VR bridge over native OpenXR, Quest mic & `TEXT_INPUT_V1` keyboard |
| [headset-sim](labs/headset-sim/README.md) | Headless simulated headset client (`discover`, Wi-Fi/loss/FEC/SSW) and Linux `mock-vr` |
| [network-lab](labs/network-lab/README.md) | Isolated network transport, deterministic impairment, and fragmentation benchmarks |
| [pcvr-lab](labs/pcvr-lab/README.md) | Layer/provider ABI checks and opt-in GPU encoder checks |
| [pose-ipc-lab](labs/pose-ipc-lab/README.md) | Cross-process latest-pose IPC harness |
| [ssw-lab](labs/ssw-lab/README.md) | Offline SSW & Reflex-2 frame-synthesis and rigid-panel evaluation lab |
| [timing-lab](labs/timing-lab/README.md) | Deterministic clock-sync and timing experiments |
| [body-lab](labs/body-lab/README.md) | Offline estimated FBT evaluation and stability regression lab |
| [hsaa-lab](labs/hsaa-lab/README.md) | HSAA synthetic and real-capture VA-API AV1 evaluation benchmark |
| [spout-lab](labs/spout-lab/README.md) | Spout camera sender/receiver validation lab |
| [openvr-abi-lab](labs/openvr-abi-lab/) | C++ `libopenvr_api` and headless Vulkan DMA-BUF VA-API end-to-end test suite |

---

## Build from source

Requires a current stable Rust toolchain (`rustfmt`, `clippy`). Android APK builds require the Android SDK/NDK and Gradle; Linux GPU/OpenVR checks use Vulkan and VA-API (or CUDA/NVENC) drivers. Nix users can build via [`flake.nix`](flake.nix) (`nix build`, `nix build .#snailxr-hub`) or enter a dev shell (`nix develop`).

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

# Build (and optionally activate) the native OpenXR runtime (RFC-0011)
tools/build_openxr_runtime.sh --activate

# Start the PCVR host server (development mode, unpaired & unencrypted — trusted LAN only)
tools/run_pcvr_server.sh

# Build (and optionally install via adb) the Quest APK
tools/build_quest_apk.sh --release
# The same client for PICO headsets (experimental)
tools/build_quest_apk.sh --release --headset pico
```

> [!NOTE]
> **PICO is experimental: no one has run this APK on a real PICO yet.** Two Meta features do not exist there: the **measured wireframe room** (no `XR_META_environment_depth` on the Neo3, PICO 4 and 4 Ultra; only the outlines of the cameras are left) and **Meta body tracking** (`XR_FB_body_tracking`). Full body comes from the PICO Motion Trackers instead. Details in [PICO APK](apps/snail-quest/README.md#pico-apk).

> [!IMPORTANT]
> `snail-server serve` requires a paired headset (4-digit code) and automatically enables `TRANSPORT_AEAD_V1` encryption on `v0.31+`. `tools/run_pcvr_server.sh` runs a development mode (`pcvr-zero-copy`) **without pairing or encryption** for trusted local networks only; a previously paired headset refuses unpaired connections unless you choose *Forget this PC* in the headset menu. See [Pairing](apps/snail-server/README.md#pairing).

Optional source integrations:
- **Desktop mode capture:** Works without root via `xdg-desktop-portal` + PipeWire; for zero-overhead DRM/KMS capture, run `tools/install_capture_helper.sh` (or `--group snailxr` on multi-user systems, removable via `tools/uninstall_capture_helper.sh`).
- **OBS Studio mirror plugin:** `tools/install_obs_plugin.sh`.
- **Roblox VR companion bridge (optional):** [`integrations/roblox-vr/README.md`](integrations/roblox-vr/README.md).

---

## Architecture & documentation

- **Changelog & user guides:** [CHANGELOG.md](CHANGELOG.md) · [Installation (EN)](tools/dist/INSTALL.md) · [Instalación (ES)](tools/dist/INSTALL.es.md) · [Tracking & FBT (EN)](docs/TRACKING.md) · [Seguimiento (ES)](docs/TRACKING.es.md) · [Streamers, Clips & OBS (EN)](docs/STREAMERS.md) · [Streamers (ES)](docs/STREAMERS.es.md) · [OpenGL / Zink (EN)](docs/OPENGL_ZINK.md)
- **Protocol & compatibility:** [COMPATIBILITY.md](crates/snail-protocol/COMPATIBILITY.md) (`v0.5–v0.31`) · [WIRE_FORMAT.md](crates/snail-protocol/WIRE_FORMAT.md)
- **RFCs:** [docs/rfcs/](docs/rfcs/) (`RFC-0001` through `RFC-0012`, including [RFC-0011 Native OpenXR Runtime](docs/rfcs/RFC-0011-native-openxr-runtime.md) and [RFC-0012 Vulkan Video Encode](docs/rfcs/RFC-0012-vulkan-video-encode.md))
- **Architecture Decision Records:** [docs/decisions/](docs/decisions/) (`ADR-0001` through `ADR-0015`, including [ADR-0015 Transport AEAD & Pairing Crypto](docs/decisions/ADR-0015-TRANSPORT-AEAD-AND-PAIRING-CRYPTO.md))
- **Foundation specs:** [SnailXR_PROTOCOL_v0.1.md](docs/SnailXR_PROTOCOL_v0.1.md) · [SnailXR_NETWORKING_v0.1.md](docs/SnailXR_NETWORKING_v0.1.md) · [SnailXR_TIMING_v0.1.md](docs/SnailXR_TIMING_v0.1.md) · [SnailXR_LATENCY_v0.1.md](docs/SnailXR_LATENCY_v0.1.md) · [ARCHITECTURE_PROJECT_STRAWBERRY_v0.1.md](docs/ARCHITECTURE_PROJECT_STRAWBERRY_v0.1.md)
- **Brand assets:** [docs/brand/README.md](docs/brand/README.md)

## Contributors

Thanks to everyone helping build SnailXR:

- **[@Dragnellforce](https://github.com/Dragnellforce)** — Contributor to SnailXR's own **FBT-E** (estimated full-body tracking): dynamic and hybrid recurrent gait prediction (now default), constrained foot control, and pelvic heading estimation ([`snail-body`](crates/snail-body/README.md), [PR #7](https://github.com/stwbzy/SnailXR/pull/7)).
- **[@Lok-yo](https://github.com/Lok-yo)** — Dynamic OpenXR IPD/FOV optics (`v0.14`) and NVIDIA KMS monotonic timer pacing fallback ([PR #1](https://github.com/stwbzy/SnailXR/pull/1)).

## License

SnailXR is dual-licensed under the [MIT License](LICENSE-MIT) or the [Apache License, Version 2.0](LICENSE-APACHE), at your option.

Third-party components and notices ([THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)):
- Snapdragon Game Super Resolution 1 shader: [crates/snail-gpu/THIRD_PARTY_LICENSES.md](crates/snail-gpu/THIRD_PARTY_LICENSES.md) (BSD-3-Clause)
- Meta Quest Touch Plus controller render models: [assets/rendermodels/touch_plus/LICENSE.md](assets/rendermodels/touch_plus/LICENSE.md) (MIT)
- Embedded UI fonts: [crates/snail-ui/assets/fonts/README.md](crates/snail-ui/assets/fonts/README.md) (SIL OFL 1.1)
