# Changelog

All notable changes to SnailXR are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.2.0] - 2026-12-20

Protocol: `v0.23` · Android: `versionCode 45` (`io.github.stwbzy.snailxr`).

### Added

- **Meta XR FBT-E body tracking** (`META_BODY_V1`, protocol `v0.23`): integrates `XR_FB_body_tracking`, `XR_META_body_tracking_full_body`, `XR_META_body_tracking_fidelity`, and `XR_META_body_tracking_calibration`, with a per-tracker supervisor (`snail-body::supervisor`) featuring pose hold, smooth recovery, and skeleton/floor validation, head-anchored system-menu fallback (`anchor`/`guess`), calm hold, configurable leg lock (setting 47), and Quest Arpa Tracking UI (`160abbe`).
- **Dark-visible wireframe room view** from the Quest depth sensor: renders straight edges along walls, floor, ceiling, and foreground outlines over see-through black cells with adjustable strength and near-only range. All depth data stays on the headset, and the sensor permission is requested the first time the mode is enabled (`c7fe563`).
- **System tray icon and Control panel** for SnailXR Server: lives in the system tray and opens a single solid light/dark panel beside the Plasma panel, replacing the separate Rocío, Perla, and Vision windows and bringing the existing panel forward when relaunched (`f07584f`).
- **Standable TCP port handling**: checks port `39741` before starting Standable's host, adds `--with-standable-ports` to `install.sh` to reserve ports `39741–39742`, and reports conflicts or missing reservations in `snailxr-doctor` (`16096a4`).
- **Optional `SNAILXR_OPEN_TRACE` timeline** in `snail-server` for diagnosing in-VR desktop screen opening latency (`63009ea`).
- **Hybrid-GPU DRM render-node discovery**: automatically maps the selected Vulkan GPU to its `/dev/dri/renderD*` device on multi-GPU Linux laptops, with a `--render-node` override and `snailxr-doctor` reporting.
- **Firewalld and UFW diagnostics**: adds `firewalld` active-zone and rich-rule detection and hardens UFW rule parsing in `snail-hub-core` and `snailxr-doctor`.
- **Unified EN/ES localization**: provides English `docs/TRACKING.md` and `docs/STREAMERS.md` alongside Spanish `.es.md` editions, migrates remaining inline Quest UI strings to `TextId`, detects the Android locale on Quest first launch, and localizes the OBS plugin via `obs_get_locale()`.
- **CI and packaging automation**: adds Rust CI caching, path-based change detection, a Standable C++ compile check, automated Markdown link checking, and changelog-based release notes.

### Changed

- **visionOS dark spatial UI redesign** across the Quest headset menu and SnailXR Server (`160abbe`).
- **Glass blur optimization** on Quest and `snail-ui`: uses 1/8 seed downsampling, quad atlas batching, a solid fallback, and dithered gradients to reduce GPU cost (`16a8faf`).
- **Documentation and packaging sync**: updates `README.md`, `apps/snailxr-hub/README.md`, `apps/snail-server/README.md`, and protocol `v0.23` documentation; sanitizes internal references; repairs broken Markdown links; and updates AUR `PKGBUILD` and `.SRCINFO`.
- **Dependencies and notices**: adds `ksni`, `zbus`, and `wayland-protocols-plasma` for the tray icon and Control panel, and updates `THIRD_PARTY_NOTICES.md` with new crates, Unicode License v3, and Inter font notices (`f07584f`).

### Fixed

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

[Unreleased]: https://github.com/stwbzy/SnailXR/compare/v0.2.0...HEAD
[0.2.0]: https://github.com/stwbzy/SnailXR/compare/v0.1.1...v0.2.0
[0.1.1]: https://github.com/stwbzy/SnailXR/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/stwbzy/SnailXR/compare/v0.1.0-alpha.1...v0.1.0
[0.1.0-alpha.1]: https://github.com/stwbzy/SnailXR/releases/tag/v0.1.0-alpha.1
