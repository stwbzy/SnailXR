# Changelog

All notable changes to SnailXR are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

Protocol: `v0.34`. Older hosts and headsets keep working, without the changes below.

### Added

- **PICO headsets, experimental and not yet tried on a real one** (`snail-openxr-client`, `snail-quest`): the client suggests bindings for the PICO Neo3, PICO 4 and PICO 4 Ultra controllers where the runtime lacks the Meta ones, and `tools/build_quest_apk.sh --release --headset pico` builds an APK with the manifest PICO OS needs. The Quest APK keeps its manifest and bindings. Meta body tracking is not available on PICO, nor is the measured wireframe room on headsets without `XR_META_environment_depth` (only the camera outlines are left).
- **Full body on PICO, tested only on the PC** (`snail-openxr-client`, `snail-quest`): the client reads the PICO Motion Trackers through `XR_BD_body_tracking` and sends them as `META_BODY_V1`, so the supervisor and leg lock of the PC work as on Quest. Without calibrated trackers nothing reaches the game. The menu shows the source as **PICO**, with **Calibrate trackers** in place of the calibration reset.
- **10-bit color as a normal setting** (`ten_bit_color`, setting 55; off by default): a switch in the headset menu (*Image › Advanced*) and in SnailXR Server (*Video*). Both say whether the video being sent really has 10 bits: with H.264, or when the GPU or the headset cannot do it, it stays at 8. `SNAILXR_10BIT=1` still turns it on at start.
- **36 languages (Quest menu and SnailXR Server)**: the language of the headset and of the PC is detected the first time, and **Language** (globe icon) opens a panel that lists every language by its own name. The choice can also stay on **Automatic**. Everything but English and Spanish is an automatic translation: corrections are welcome, see [docs/TRANSLATIONS.md](docs/TRANSLATIONS.md).
- **Reed-Solomon video parity** (`REED_SOLOMON_VIDEO_FEC`, `v0.33`): any parity packet replaces any lost packet of its block, so random packet loss no longer stops the picture. `SNAILXR_REED_SOLOMON=0` keeps XOR.
- **Resend requests of any size** (`VideoNackMap`, `FAST_NACK_V2`, `v0.33`), with a second try. Still off unless `SNAILXR_FAST_NACK=1`.
- **Recovery without a keyframe, AV1** (`FRAME_RECOVERY_V1`, `v0.34`): after a loss the PC sends two light frames built on the last one the headset has, instead of a full picture. Losses older than eight frames still need a keyframe. `SNAILXR_RECOVERY=0` turns it off, and `SNAILXR_ENC_REF_HISTORY=0` the encoder's part.

### Changed

- **Periodic keyframes wait while the emergency brake is on**, when there is no room for them.

### Changed

- **Notifications and media titles** in Greek, Cyrillic, Vietnamese and Central European letters are now shown in the headset instead of being dropped.
- The summary of missed notifications follows the language of the PC.

### Fixed

- Changing only the codec or the foveation no longer shows (and saves) a render scale of 100 % while the game goes on at its manual scale.
- **Emergency brake on a narrow network**: it no longer fills the network again every few seconds, and lets go about 3 s after the network recovers.
- **Muddy sound on a lossy network**: PC audio packets are sent twice while the network loses packets. `SNAILXR_AUDIO_REPEAT=off` turns it off.
- **Long freezes on a narrow network with AV1**: keyframes now stay small enough to arrive while the emergency brake is on.
- **Desktop window on a narrow network**: its video now obeys the emergency brake too, so opening it no longer stops the game.

## [0.4.1] - 2026-12-30

Protocol: `v0.31` (unchanged from `0.4.0`) · Android: `versionCode 48` (up from `47`, `io.github.stwbzy.snailxr`).

> **Note:** This is a Linux host hotfix release. No Quest or protocol changes were made — users already on the `0.4.0` Quest APK do not need to reinstall it. Users who previously installed the privileged desktop capture helper (`/usr/local/libexec/snailxr/snail-capture`) should update it as well (`./install.sh --with-capture` or `tools/install_capture_helper.sh`) so it picks up the DRM master fix.

### Fixed

- **Boot-time black screen / DRM master starvation (`snail-capture`)**: `snail-capture` now calls `DRM_IOCTL_DROP_MASTER` immediately after opening `/dev/dri/cardN` (ignoring non-master `EINVAL`/`EACCES`/`EPERM` while still relying on `CAP_SYS_ADMIN` for `GETFB2`). Previously, starting `snail-capture` before the display manager or compositor took the display could implicitly acquire DRM master and block Xorg/Wayland (`drmSetMaster failed: Device or resource busy`).
- **Systemd autostart ordering & migration (`snailxr-hub`, `install.sh`, `snailxr-doctor`)**: moved `snailxr-hub.service` from `default.target` to `WantedBy=graphical-session.target` / `PartOf=graphical-session.target` with `After=graphical-session.target ... wireplumber.service`, ordered `snailxr-capture.service` `After=graphical-session.target`, and migrated lingering `default.target.wants/` symlinks automatically via `systemctl --user reenable` (with `snailxr-doctor` warning if any legacy `default.target.wants/` link remains). Bare window managers without an active `graphical-session.target` now fall back to manual autostart instead of installing a unit that starts before login under `loginctl enable-linger`.
- **Early-boot Standable crash (`snail-server`)**: `StandableBridge` now starts after `LinuxAudioRuntime` registers `snailxr_audio` (and shuts down before it) and runs a bounded `pactl list short sinks` preflight wait before spawning `snail-standable-host`, preventing `driver_standable.so` from aborting (`SIGABRT` in `pa_channel_map_init_extend`) when PipeWire-Pulse is reachable before any audio sink exists.
- **Security & dependency maintenance (`snailxr-hub`)**: updated `zbus` to `5.19.2` and `zvariant` to `5.15.2` (fixes `RUSTSEC-2026-0740` and `RUSTSEC-2026-0741`).

## [0.4.0] - 2026-12-29

Protocol: `v0.31` (up from `v0.30` in `0.3.0`) · Android: `versionCode 47` (up from `46`, `io.github.stwbzy.snailxr`).

> **Note:** Protocol `v0.31` adds end-to-end AEAD transport encryption (`TRANSPORT_AEAD_V1`), display-side latency telemetry, and rigid VR menu panels for Reflex-2 (`SSW_PANELS_V1`). Install the `0.4.0` Linux host and Quest APK together for full functionality; older peers remain interoperable without `v0.31` features.

### Highlights vs. 0.3.0

- **Reflex-2 low-latency pipeline (opt-in)**: portable OpenXR + Vulkan late-warp pipeline (`ssw-reflex2 on|off`) with V3 watertight depth-cut & 3-tier inpainting, stick-turn yaw prediction, rigid VR menu panel tracking (`SSW_PANELS_V1`), unified hand warping without tearing menus or cutting fingers, and opt-in Phase Sync (`phase_sync`, off by default).
- **Transport security & multi-distro hardening (`v0.31`)**: ChaCha20-Poly1305 AEAD encryption for TCP control and realtime UDP/wired datagrams with HKDF-SHA256 session keys and replay protection (`TRANSPORT_AEAD_V1`), admin socket segregation with `SO_PEERCRED` checks, authenticated UDP roaming, hybrid/multi-GPU Vulkan & VA-API compatibility across AMD/Intel/NVIDIA, and NixOS flake support.
- **Safer out-of-the-box defaults**: SSW, Reflex-2, and optical hand tracking now start disabled by default (`off`), while fine colour chroma (`chroma fine`) is now enabled by default with halo-free automatic sharpening.
- **Lower latency & better congestion control**: Quest low-latency HEVC decoder (`c2.qti.hevc.decoder.low_latency`), full display-side latency telemetry (`wait` and `disp` in `TELEM`/`STAGES`), GPU queueing telemetry (`vk_wall`), and congestion-aware automatic bitrate before packet loss occurs.
- **OBS Studio plugin reliability**: live connection status and updated setup hints inside OBS, a direct **OBS mirror** switch in SnailXR Server, and automatic detection/cleanup of stale VRChat Spout camera systemd units.

### Added

- **Reflex-2 low-latency pipeline** (opt-in, `ssw-reflex2 on|off`, setting 52; off by default):
  - **V3 watertight mesh & 3-tier inpainting**: corner-split stereo depth mesh (`ssw_warp.vert`/`.frag`) with other-eye depth-gated fill, 1/4-resolution ping-pong temporal history fill, and background-only pull.
  - **Rigid VR menu panels** (`SSW_PANELS_V1`, protocol `v0.31`): tracks VR menus (such as the VRChat Quick/Main Menu) as rigid projective planes so neither SSW nor Reflex-2 bends or tears UI text.
  - **Whole-object live hand warp** (`ssw_reflex2_hands`, setting 54): moves held objects together with the hand without cutting fingers, while keeping static menus in place.
  - **Stick-turn late-warp**: online RLS-calibrated smooth-turn yaw prediction with snap-turn and menu-scroll rejection.
  - **Phase Sync** (`phase-sync on|off`, setting 53, `SNAILXR_PHASE_SYNC=0|1`; off by default): VSync-aligned PC frame pacing that adjusts phase gently without costing frame rate.
- **End-to-end transport encryption & security hardening** (`TRANSPORT_AEAD_V1`, protocol `v0.31`, ADR-0015):
  - ChaCha20-Poly1305 AEAD over TCP control and realtime datagrams with HKDF-SHA256 directional session keys and a 256-packet replay window.
  - Admin sockets (`control.sock`, `capture.sock`, `server-events.sock`) segregated out of the Steam-visible run directory with `SO_PEERCRED` and `0600`/`0700` permission enforcement.
  - Active pairing revocation, per-IP discovery rate limiting, fail-closed session IDs, BiDi text sanitization, hardened capture DRM card validation, and authenticated UDP roaming.
- **Latency up to the display** (protocol `v0.31`): the `TELEM` and `STAGES` lines of the server end with `wait` (a decoded frame waiting for a refresh of the headset) and `disp` (from there to the moment it is shown). `e2e` keeps its meaning, so `e2e + disp` is the whole way. Needs the new server and APK; older ones work together without it.
- **Where encoding time goes**: `TELEM` adds `vk_wall`, the composing step seen from the CPU. What it takes over `vk` is waiting for the game's image or for a turn on the GPU. `SNAILXR_GPU_PRIORITY=high` asks the driver to run the server's work first; off by default, and usually refused without `CAP_SYS_NICE`.
- **Opt-in encoder & tracking experiments** (all off by default):
  - **HEVC centre-of-eye quality boost** (`SNAILXR_ENC_CENTER_BOOST=1..12`): finer quantization in the centre third of each eye for HEVC.
  - **AV1 reference-history recovery** (`SNAILXR_ENC_REF_HISTORY=1`): recovers from lost AV1 frames without forcing a full keyframe.
  - **Hands ahead** (`SNAILXR_HAND_PREDICT_MS=28` on the PC): predicts each controller forward to display time; does nothing while SSW is on.
- **Multi-GPU & multi-distro Linux support**:
  - `SNAILXR_GPU_INDEX` and `SNAILXR_GPU_VENDOR` overrides alongside automatic discrete-GPU preference on hybrid laptops, mirrored in `snailxr-doctor` (with `nvidia-drm.modeset=1` check and synthetic regression suite `test_doctor_gpu.sh`).
  - `flake.nix` dev/build definition for NixOS, `pkg-config`/`C_INCLUDE_PATH` GPU build probing, `PATH`-based `nsenter` lookup, KDE `qdbus-qt6`/`qdbus` fallback, smart LAN route selection, persisted Wayland portal `restore_token`, and `graphical-session.target` systemd ordering.
- **OBS mirror toggle & live status**: SnailXR Server now exposes an **OBS mirror** switch directly inside the OBS plugin card, and the OBS plugin shows live connection/setup status in its source properties and warns explicitly when a build lacks the Spout camera bridge.

### Changed

- **Safer default toggles**: SSW (`ssw off`), Reflex-2 (`ssw-reflex2 off`), and optical hand tracking (`hand_tracking off`) now default to disabled on fresh configurations so new setups start with the lowest risk of visual artifacts or unexpected controller/hand switching; all three can be enabled live at any time.
- **HEVC uses the headset's low-latency decoder** (`c2.qti.hevc.decoder.low_latency`), as AV1 already did, and falls back to the default decoder if unavailable. Needs the new APK.
- **Automatic bitrate notices a full network before it loses packets**: lowers the bitrate directly to what fits when frame packets take more than 80 % of the frame interval to arrive. No new APK needed.
- **Fine colour is on by default** (`chroma fine|off`; `SNAILXR_CHROMA=off` at start turns it off): previously opt-in and reset on every restart.
- **Security & dependency maintenance**: updated `zbus` to `5.19.1` in `snailxr-hub` (fixes `RUSTSEC-2026-0724`), updated `serde` to `1.0.230`, and updated `THIRD_PARTY_NOTICES.md` with all `TRANSPORT_AEAD_V1` cryptography crates.

### Fixed

- **Cross-GPU & cross-distro Vulkan/HSAA/SSW/VA-API compatibility**:
  - Enabled `shaderStorageImageExtendedFormats`, `vulkanMemoryModelDeviceScope` (VUID 06265), and `VK_KHR_image_format_list` (required alongside `VK_EXT_image_drm_format_modifier` on Vulkan 1.1) across `snail-gpu`, `snail-vrclient`, and `snail-openxr-provider`.
  - Validated per-format storage image and DRM modifier support before enabling HSAA, SSW motion/depth, fine chroma, and multi-plane VA-API DMA-BUF targets; fixed VA-API surface export/import modifier handling (`DRM_FORMAT_MOD_INVALID` / multi-plane fd cleanup) and Vulkan external-image initial layout transitions (`UNDEFINED` → `GENERAL`, VUID 01443).
  - Expanded Lavapipe Vulkan validation & sync-hazard smoke coverage (`VK_LAYER_KHRONOS_validation`, zero validation errors).
- **OBS Studio plugin (POV mirror & VRChat Spout camera)**:
  - Detected and cleaned up stale/broken `snail-spout.service` / `snail-spout.socket` systemd units pointing to removed binaries, added missing-bridge warnings in SnailXR Server, logged missing `spectator.sock` clearly instead of failing silently, and updated OBS plugin/installer instructions to `Settings → OBS`.
- **Automatic sharpening keeps colours**: with the game below stream resolution (render scale under 100 %) the automatic CAS pass introduced in `0.3.0` drew bright/dark halos and shifted colours; it now adjusts luma only within the neighbour cross range. The «Sharpness» slider works as before.
- **Transport, reconnection & hot-swap stability**: added TCP keepalive/user-timeout, `EINTR` and transient UDP error isolation, wired lane leak/framing fixes, separate realtime RX watchdog on Quest, zombie session preemption, exponential reconnect backoff, and `CLIENT_CAP_PACING` negotiation so older `vrclient.so` instances in running games no longer drop Canal B during server updates.
- **Native in-VR desktop layer recovery after transient stalls**: a first-frame watchdog timeout (for example during a temporary PC GPU/VRAM stall) no longer latches eye-compositing fallback for the rest of the session; closing the in-VR desktop now cancels any unsent fallback or sends `DesktopLayerState::Ready` so the server resets the desktop layer and the next open restores the native 72 Hz OpenXR quad layer (permanent fallback still triggers on real decoder errors or after 3 consecutive frameless timeouts before any frame has rendered).
- **Linux PulseAudio/PipeWire microphone stream pinning**: switched `snail-audio` from `libpulse-simple.so.0` to `libpulse.so.0` with `PA_STREAM_DONT_MOVE`, PipeWire `node.dont-move` / `node.dont-reconnect` / `node.dont-fallback` / `state.restore-target=false` properties, and a moved-device watchdog so WirePlumber/PulseAudio cannot silently reroute `snailXR Microphone Uplink` onto `snailxr_audio` (preventing mic silence and headset self-echo).

## [0.3.0] - 2026-12-25

Protocol: `v0.30` (up from `v0.25` in `0.2.0`) · Android: `versionCode 46` (up from `45`, `io.github.stwbzy.snailxr`).

> **Note:** Protocol `v0.30` adds the VR game launcher and several headset/server features; install the `0.3.0` Linux host and Quest APK together for full functionality.

### Highlights vs. 0.2.0

- **VR game launcher (`v0.30`)**: automatic discovery of your last three Steam VR games (native or Flatpak) with icons, a 20-second quick-launch panel on connect, and in-menu launching under *Connection → PCs*.
- **Video quality & pipeline**: AMD FidelityFX CAS sharpness, percentage foveated video slider (0–80%), per-frame VA-API byte budget, opt-in fine colour chroma (`chroma fine`), opt-in direct single-pass present on Quest, and an opt-in Vulkan Video (`VK_KHR_video_encode_*`) H.264/HEVC encoder prototype.
- **SSW & Full-Body Tracking (`v0.28–v0.29`)**: GPU stereo depth for Synchronous SpaceWarp (SSW), natural walking (hybrid gait by default with heel-to-toe roll), sitting/standing profiles, and lying-down posture handling for estimated FBT.
- **Workspaces, input & watch (`v0.26–v0.27`)**: multi-DE Linux workspace switcher with a visionOS capsule dock beside the in-VR screen, dwell typing, native Gamepad Mode, compact keyboard arrow keys, direct MPRIS D-Bus media controls, and a 4-layout visionOS wrist watch with instant sleep toggle.

### Added

- **VR game list and launcher, PC side** (`ctl games`, `ctl launch <app id>`): the server knows the last three VR games played on Steam, native or Flatpak, with their icons, and opens one straight in VR. It remembers which games connected to it in `~/.local/state/snailxr/vr_games`; nothing leaves the PC. Protocol `v0.30` carries the list, the icons and the order to open one to paired headsets.
- **VR game launcher** (headset): on every connection to a PC showing its desktop, a small panel offers the last three VR games for 20 seconds. Point at one and pull the trigger to open it; the clock stops while you point. It stays still and glides back in front of you when you look away. Needs the new server and APK.
- **VR games in the headset menu** (Connection, PCs): the same last three games sit under the PCs while no VR game is open, and say so when one did not open. *Games on connect* (System, Headset) turns off the panel shown on every connection; it is on by default.
- **Fine colour** (`chroma fine|off`, or `SNAILXR_CHROMA=fine` at start; off by default): colour is prepared for the way the headset interpolates it, and with VA-API it is quantised finer than brightness (AV1 and HEVC). Small coloured lights and coloured edges look closer to the game at the same bitrate, for about 0.5 ms of GPU on an Arc A750. No new APK needed.
- **Direct picture** (headset, Advanced page, `single_pass_present=on`; off by default): the decoder's image is drawn straight onto the display image instead of going through a 64-bit copy that is written and read again. Each image is drawn once and given back to the decoder. Frames keep being converted while the glass blur or SSW need the copy.
- **Multi-DE workspace dock** (protocol `v0.26`): live PC workspace list and switching from the headset with a visionOS capsule dock beside the in-VR screen, resting hairline, and opt-in hover switch.
- **Native Gamepad Mode & dwell typing** (protocol `v0.27`, `GAMEPAD_V1`): lazy `/dev/uinput` virtual Xbox 360 gamepad on Linux, Touch-to-Xbox mapping with thumb-rest modifier and L3+R3 hold toggle, Android Bluetooth/USB gamepad forwarding, dwell typing with progress ring and configurable delay (220 ms default), compact keyboard arrow keys, and keyboard redesign.
- **Wrist watch MPRIS media controls & 4-layout redesign**: direct `gdbus` MPRIS playback fallback when `playerctl` is absent, redesigned collapsed watch layouts (Standard, Music, Recording with Clip button, Compact dial with battery ring), hover-revealed floating music island, instant watch sleep toggle, auto-persistence, and world-anchored toasts.
- **SSW stereo depth on GPU & motion verification** (protocol `v0.28–v0.29`): GPU stereo depth estimation within 1 ms, verified motion-field gating with Catmull-Rom 1:1 synthesis, live controller-following hands, and parallax lab.
- **Natural walking, sitting & lying for estimated FBT**: hybrid recurrent gait prediction by default with heel-to-toe foot roll, standing and seated profiles on a unified Body page, balanced sitting/standing transitions, and lying-down posture handling.
- **Opt-in Vulkan Video encoder prototype** (`VK_KHR_video_encode_*` H.264/HEVC) and **OpenXR Phase 2** composition layers, visibility mask, OpenGL enable, and refresh rate support.
- **Panel colours on the monitor**: with a colour other than «Auto», the headset draws the in-VR monitor itself, so «Panel colors» reaches it too. If it cannot, the monitor is shown as before.

### Changed

- **Sharpness is AMD FidelityFX CAS**, applied before encoding like SteamVR's «Sharpen image before encoding». The old slider had almost no effect. 0 % leaves the picture alone, 50 % is AMD's strongest, and from there to 100 % it also sharpens text and outlines, which CAS leaves alone next to black or white. Settings saved at a high value will look much sharper than before.
- **Foveated video is a percentage**, 0 to 80 %, in the headset and in SnailXR Server (new setting 48; 44 is retired). It was four presets that looked alike. Now the picture blurs away from the middle, nearer and more with every step; from 30 % up fewer pixels are encoded, sent and decoded too (half at 80 %). `off`, `subtle`, `balanced` and `aggressive` are still read from `server.conf`, as 0, 30, 50 and 60 %. A new server and an older APK, or the other way round, work together but without this control.
- **Resampling is «Normal» or HSAA**. The bilinear and SGSR options looked the same as Lanczos; `server.conf` files that name them use Lanczos.
- **Advanced page** (headset): «Size 1:1» is always on, «Headset filter» is now an on/off sharpening for games, and «Smooth gradients» is gone. The last one is applied where it costs nothing.
- **Notifications after a break**: with the headset away, at most 5 pending notifications are shown on reconnecting. When there were more, one of them says how many are unread and from which apps.
- **Per-frame video budget** (VA-API): a game running below the refresh rate now gets the bitrate of the frames it does not send, and no frame grows past what the headset decodes in time, so a very high bitrate no longer adds latency. Compare live with `budget on|off`, or start with `SNAILXR_FRAME_BUDGET=off`. The `TELEM` line reports real Mbps, kB per frame and what limits them.
- **Codebase hardening**: eliminated all production `.unwrap()` calls with `clippy::unwrap_used` enforced in CI, modularized large source files, and added an automated `v0.5..v0.26+` protocol compatibility test matrix.

### Fixed

- **Quest video decoder recovery**: rebuilds the `MediaCodec` decoder and requests a keyframe (up to 8 times in 30 s) when a codec flush fails, instead of terminating the session.
- **SnailXR Server tray placement**: opens the panel beside the tray icon even when launched without a click, and keeps the panel open on Hyprland focus loss.
- **In-VR desktop grab & sizing**: stateless head-facing grab stops frame oscillation, and desktop width is capped by head distance.
- **Sleep Mode**: reduced headset workload while asleep, volume buttons restore hands, and the XR loop tracks sleep phase with the menu closed.
- **Desktop layer**: keeps the frame deadline live while tracking is paused.

## [0.2.0] - 2026-12-20

Protocol: `v0.25` (up from `v0.22` in `0.1.1`) · Android: `versionCode 45` (up from `44`, `io.github.stwbzy.snailxr`).

### Highlights vs. 0.1.1

- **Video & streaming (`v0.22 → v0.25`)**: NVENC hardware AV1 encoding alongside VA-API, optional 10-bit P010 HEVC/AV1 Main10 pipeline (`SNAILXR_10BIT=1` with automatic 8-bit NV12 fallback), simultaneous HSAA + Foveated Encoding, AV1 for the in-VR desktop layer, and elimination of the flat-opaque flash when opening the in-VR screen.
- **UI & telemetry**: visionOS dark spatial redesign across Quest and SnailXR Server, 1/8-seed glass blur optimization, Virtual-Desktop-style per-stage latency overlay (render/encode/network/decode + battery), dark-visible depth-sensor wireframe room view, and a single system-tray Control panel (with native Plasma and Hyprland placement).
- **Tracking & runtimes**: Meta XR FBT-E full-body tracking (`META_BODY_V1`) with supervisor recovery and Arpa UI, plus the initial native OpenXR runtime vertical slice (`RFC-0011`).
- **Linux desktop & packaging**: automatic PipeWire / `xdg-desktop-portal` capture fallback (no `CAP_SYS_ADMIN` required), hybrid-GPU DRM render-node auto-discovery, pure-shell `vrpathreg.sh` (no Python), one-click USB connect in SnailXR Hub, Zink OpenGL launch helper, AppImage differential updates (`.zsync`), and SLSA build provenance attestations.

### Added

- **Virtual-Desktop-style per-stage performance overlay** (protocol `v0.24`): adds battery and render/encode/network/decode stage telemetry across `snail-protocol`, `snail-server`, `snailxr-hub` ("Ver detalles" latency breakdown bar), and Quest (`pulse_row` and `vision_watch` pin card).
- **NVENC AV1 and optional 10-bit P010 pipeline** (protocol `v0.25`): enables hardware AV1 encoding with OBU framing on NVENC alongside VA-API, adds `dynamic_sbs_p010` and `ssw_halve_r16` shaders, wires opt-in 10-bit HEVC Main10 / AV1 Main10 (`SNAILXR_10BIT=1`) with automatic 8-bit NV12 fallback, and probes Quest MediaCodec 10-bit profiles.
- **PipeWire / `xdg-desktop-portal` desktop capture fallback**: automatically falls back to portal ScreenCast + PipeWire (DMA-BUF/SHM via runtime `dlopen`, zero new crate dependencies) when `snail-capture` lacks `CAP_SYS_ADMIN` or `capture.sock` is unavailable, adds `--group` hardening to `tools/install_capture_helper.sh`, and surfaces `capture_method` in `ctl status --json` and SnailXR Hub.
- **Native OpenXR runtime vertical slice** (`RFC-0011`): implements session, swapchain, actions, spaces, and frame IPC bridge in `crates/snail-openxr-provider` with `tools/build_openxr_runtime.sh` and socket e2e tests.
- **HSAA + Foveated Encoding and Desktop Layer AV1**: maps HSAA linear motion seeds into foveated space in `ssw_motion.comp` so HSAA and foveated encoding run simultaneously, and enables AV1 across `DesktopLayerStream`, `LayerEncoder`, and Quest `layer_decoder` (preferring `c2.qti.av1.decoder.low_latency`).
- **Meta XR FBT-E body tracking** (`META_BODY_V1`, protocol `v0.23`): integrates `XR_FB_body_tracking`, `XR_META_body_tracking_full_body`, `XR_META_body_tracking_fidelity`, and `XR_META_body_tracking_calibration`, with a per-tracker supervisor (`snail-body::supervisor`) featuring pose hold, smooth recovery, and skeleton/floor validation, head-anchored system-menu fallback (`anchor`/`guess`), calm hold, configurable leg lock (setting 47), and Quest Arpa Tracking UI (`160abbe`).
- **Dark-visible wireframe room view** from the Quest depth sensor: renders straight edges along walls, floor, ceiling, and foreground outlines over see-through black cells with adjustable strength and near-only range. All depth data stays on the headset, and the sensor permission is requested the first time the mode is enabled (`c7fe563`).
- **System tray icon and Control panel** for SnailXR Server: lives in the system tray and opens a single solid light/dark panel beside the Plasma panel or under the Hyprland bar, replacing the separate Rocío, Perla, and Vision windows and bringing the existing panel forward when relaunched (`f07584f`).
- **Standable TCP port handling**: checks port `39741` before starting Standable's host, adds `--with-standable-ports` to `install.sh` to reserve ports `39741–39742`, and reports conflicts or missing reservations in `snailxr-doctor` (`16096a4`).
- **Optional `SNAILXR_OPEN_TRACE` timeline** in `snail-server` for diagnosing in-VR desktop screen opening latency (`63009ea`).
- **Hybrid-GPU DRM render-node discovery**: automatically maps the selected Vulkan GPU to its `/dev/dri/renderD*` device on multi-GPU Linux laptops, with a `--render-node` override and `snailxr-doctor` reporting.
- **Firewalld and UFW diagnostics**: adds `firewalld` active-zone and rich-rule detection and hardens UFW rule parsing in `snail-hub-core` and `snailxr-doctor`.
- **Unified EN/ES localization**: provides English `docs/TRACKING.md` and `docs/STREAMERS.md` alongside Spanish `.es.md` editions, migrates remaining inline Quest UI strings to `TextId`, detects the Android locale on Quest first launch, and localizes the OBS plugin via `obs_get_locale()`.
- **GitHub Pages website and technical deep-dives**: adds static `site/` with product-page layout (headset scroll, highlights gallery, detail tiles, compatibility matrix, guide, and 3 technical articles) and `.github/workflows/pages.yml` (`df8d087`, `3c12f16`, `d2543fe`).
- **OpenGL/Zink diagnostics, AppImage `.zsync` / AppStream, Vulkan Video RFC & dev↔public sync**: adds Zink launch wrapper (`tools/dist/snailxr-zink`) and `docs/OPENGL_ZINK.md`, AppStream metainfo and `.zsync` update metadata in `appimage.sh` and `release.yml`, `docs/rfcs/RFC-0012-vulkan-video-encode.md`, `docs/DEV_PUBLIC_SYNC.md`, and Meta Body Height UI parity.
- **Supply-chain, CI & packaging hardening**: adds Rust CI caching, path-based change detection, Standable C++ compile check, Markdown link checking, changelog-based release notes, `.github/dependabot.yml`, `deny.toml` (`cargo-deny` job), OBS plugin CI build + glibc check, `test_packaging.sh`, Android `lintDebug`, GitHub release build provenance attestations (`environment: release`), expanded `check-notices.sh`, and nightly Mesa Lavapipe GPU compute smoke workflow (`.github/workflows/gpu-lavapipe.yml`).

### Changed

- **visionOS dark spatial UI redesign** across the Quest headset menu and SnailXR Server (`160abbe`).
- **Glass blur optimization** on Quest and `snail-ui`: uses 1/8 seed downsampling, quad atlas batching, a solid fallback, and dithered gradients to reduce GPU cost (`16a8faf`).
- **Installer & doctor hygiene**: replaces Python dependency in `vrpathreg.sh` with pure shell, adds systemd/runtime conflict detection, `ldd`/glibc verification on helper binaries, `setcap` pre-checks, Standable port deduplication, and a one-click USB connect button in SnailXR Hub.
- **Modularization & `unsafe_code` scoping**: splits `frame_host/policy.rs`, `dmabuf/padding.rs`, and host-testable `android_math.rs`, removes production `.unwrap()` calls in `snail-server`, and tightens `unsafe_code = "deny"` at crate level across 7 crates (`snail-audio`, `snail-transport`, `snail-local-ipc`, `snail-spout-obs`, `snail-openxr-client`, `snail-gpu`, `snail-quest`) with `#[allow(unsafe_code)]` scoped strictly to FFI modules.
- **Documentation and packaging sync**: updates `README.md`, `apps/snailxr-hub/README.md`, `apps/snail-server/README.md`, and protocol documentation; sanitizes internal references; repairs broken Markdown links; and updates AUR `PKGBUILD` and `.SRCINFO`.
- **Dependencies and notices**: adds `ksni`, `zbus`, and `wayland-protocols-plasma` for the tray icon and Control panel, and updates `THIRD_PARTY_NOTICES.md` with new crates, Unicode License v3, and Inter font notices (`f07584f`).

### Fixed

- **AV1 desktop layer backward-compatibility reconnect loop (`ControlClosed`)**: gates `CodecId::AV1` on `DesktopLayerStream` behind `DESKTOP_LAYER_AV1_MINOR` (`v0.25`, shipped in `0.2.0`), falling back to HEVC/AVC (`CodecPreference::Auto`) for older headsets (`<= v0.24`, e.g. `0.1.1`) instead of sending an AV1 layer config that older clients reject on `decode_message` when switching to immersive VR (e.g. launching VRChat).
- **Silent `ControlClosed` diagnostics in `snail-server`**: logs the negotiated protocol version and layer capabilities on session start (`session started: protocol=vX.Y layer=... layer_av1=...`), logs the first malformed/mismatched control frames, and logs the exact operation and underlying error for every `SessionEndReason::ControlClosed` termination path.
- **Hyprland Control panel border and placement**: removes the transparent window frame on Hyprland (preventing Hyprland from blurring the entire rectangle as a frosted block in the center) and positions the panel at the top right directly under the bar using `hyprctl monitors` reserved areas (`51364ab`).
- **In-VR desktop opening flash**: keeps the desktop layer encoder, surface, and decoder ready while hidden (capturing, encoding, and sending nothing) so opening the screen no longer flashes a flat opaque desktop before switching to the native layer, displaying only frames captured after opening (`a6fe77f`).
- **Standable port `39741` conflict**: reports once which program holds TCP port `39741` when unavailable and starts Standable's host automatically when the port is free (`16096a4`).
- **False preflight warnings in SnailXR Server**: counts NVENC in the encoder check, gives a starting server 6 s before flagging a missing socket, and stops reporting ports used by SnailXR's own server as conflicts (`f07584f`).
- **Quest `MetaReset` button**: wired to `MetaBodyLink::request_reset()`.
- **Formatting and lint cleanliness**: fixes `rustfmt` issues in `snail-ui` (`72779ea`) and across the workspace, and clears Android clippy warnings under `-D warnings`.
- **Repository hygiene**: removes the stray backup file `apps/snail-quest/src/menu/mod.rs.orig` (`2e4497f`).

## [0.1.1] - 2026-12-13

Protocol: `v0.22` · Android: `versionCode 44`.

### Added

- **Wired USB/TCP streaming** (`WIRED_TCP_V1`, protocol `v0.22`) and USB device handling (`snail-hub-core::usb`).
- **Fast video retransmission** (`VideoNack`, `FAST_NACK_V1`, protocol `v0.21`) backed by `nack_ring`.
- **Foveated encoding** (`FOVEATED_ENCODING_V1`, protocol `v0.20`, setting 44) with updated NV12/motion GPU shaders.
- **User presence and Desktop mode** (`USER_PRESENCE_V1`, `PoseFlags::USER_ABSENT`, protocol `v0.19`): a quick right-thumbstick click with the menu closed hides VRChat and shows only the PC screen and keyboard while freezing avatar input as away.
- **Spout2 camera pipeline** (`snail-spout`, `snail-spout-obs`, `snail-spout-bridge`, `snail-spout-helper.exe`) and OBS plugin installation support (`snail-hub-core::obs_plugin`).
- **Standable host integration** (`apps/snail-standable-host` and `apps/snail-server/src/standable.rs`).
- **Quest Zen mode and ambient audio** (`snail-audio::ambient`), `room_mix`, direct finger-touch menu interaction (`finger_touch`), and expanded virtual keyboard presence and layout handling.
- **OpenVR runtime tooling**: `tools/dist/vrpathreg.sh`, hidden-area mesh support, and expanded hand mode/skeleton handling in `snail-vrclient`.

### Changed

- **Menu toggle moved to right thumbstick**: hold the right thumbstick click for 1 s (`stick_hold=0.5–3.0`) to open/close the menu instead of holding **B** (3 s), returning **B** to games and alarm dismissal.
- Updated `README.md`, `apps/snail-quest/README.md`, `docs/TRACKING.md`, `docs/STREAMERS.md`, and `tools/dist/INSTALL*.md`.

### Fixed

- Improved VA-API/NVENC encoding, HSAA/SSW motion estimation, SlimeVR bridge behavior, and `snail-quest` networking and decoding stability.

## [0.1.0] - 2026-12-07

First non-alpha release. Protocol: `v0.18` · Android: `versionCode 43`.

### Added

- **«Arpa» in-headset UI**: redesigned Quest menu with four visual themes, streamlined Tracking and Streamers columns, independent 20–150% render scale, and built-in Sleep Mode (display dimming, VR FPS cap, target resolution, and alarms).
- **End-to-end AV1 hardware streaming**: Linux VA-API / NVENC AV1 encoding (2×2 multi-tile, VBR/framerate pacing), low-latency Quest `MediaCodec` decoding, and codec selection in SnailXR Server alongside H.264 and HEVC.
- **HSAA (Helix Snail Anti-Aliasing)**: pure-Rust temporal upscaler (`resample hsaa`) with GPU compute reconstruction, 5-tap bilinear history, edge-directed spatial AA, confidence-modulated CAS, and GPU scene motion estimation.
- **Optical OpenXR hand tracking** (`HAND_TRACKING_V1`, protocol `v0.18`, setting 43): enabled by default, toggleable from the PC, with a left-pinch gesture for desktop interaction.
- **Automatic VRChat T-pose calibration** for estimated FBT (`auto_tpose`, `vrchat_log`) and optional SnailXR Server autostart.
- **Branding**: added the Lag mascot, app icons, banner, and refreshed public `README.md` (`58258b7`).

### Fixed

- Stability and IPC fixes for desktop layer streaming and reconnection.

## [0.1.0-alpha.1] - 2026-12-03

Initial public alpha release. Protocol: `v0.17` · Android: `versionCode 42`.

### Added

- **Zero-copy capture & GPU encoding**: Vulkan DMA-BUF import, Lanczos-2 / CAS / SGSR1 compute resampling, NV12 conversion, and VA-API / NVENC encoding with ABR, Auto-DRS, dynamic scale reconfiguration, and interleaved video FEC (`f707d02`).
- **Standalone OpenVR runtime** (`vrclient.so`): drop-in runtime compatible with Steam and Proton (`SteamLinuxRuntime_sniper`) with Touch Plus render models (`f707d02`).
- **Native Quest OpenXR client**: hardware `MediaCodec` + `AImageReader` → `AHardwareBuffer` decoding, Synchronous SpaceWarp (SSW), native desktop layer streaming, virtual keyboard, Rocío liquid UI toolkit (`snail-ui`), wrist watch, gaze recentering, and bidirectional `AAudio` / PipeWire / PulseAudio audio (`f707d02`).
- **Pairing, optics, SlimeVR & overlays**: pairing handshake (`PAIRING_V1`), live headset IPD and per-eye FOV (`OPTICS_V1`, protocol `v0.14`), extended overlay telemetry (`OVERLAY_EX_V1`: MPRIS media controls, VR toast notifications, VRChat OSC chatbox), native SlimeVR Unix-socket bridge, and OpenVR `GenericTracker` v3 support (`33eee8d`).
- **Estimated FBT & Tracking bubble**: SolarXR-backed Tracking bubble (`TRACKING_V1`, protocol `v0.17`), watch/toolbar/theme redesign, and audio/IPC improvements (`835f110`).
- **Streamers tools**: in-RAM replay buffer with `.mov`/`.mp4` clip recording (`snail-clip`) and OBS Studio mirror plugin (`integrations/obs-snailxr`).
- **Desktop app, packaging & CI**: SnailXR Server (`snailxr-hub`), Linux `install.sh` / `uninstall.sh` / `snailxr-doctor`, AUR packaging, GitHub Actions CI/release workflows, and `THIRD_PARTY_NOTICES.md` (`33eee8d`, `5484aa2`).

### Fixed

- Accepted V2/V3 `apksigner` digest prefixes in `.github/scripts/verify-apk.sh` (`bde06f1`).

[Unreleased]: https://github.com/stwbzy/SnailXR/compare/v0.4.1...HEAD
[0.4.1]: https://github.com/stwbzy/SnailXR/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/stwbzy/SnailXR/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/stwbzy/SnailXR/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/stwbzy/SnailXR/compare/v0.1.1...v0.2.0
[0.1.1]: https://github.com/stwbzy/SnailXR/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/stwbzy/SnailXR/compare/v0.1.0-alpha.1...v0.1.0
[0.1.0-alpha.1]: https://github.com/stwbzy/SnailXR/releases/tag/v0.1.0-alpha.1
