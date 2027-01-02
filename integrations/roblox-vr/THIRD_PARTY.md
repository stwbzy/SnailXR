# Third-party notices — SnailXR Roblox VR bridge

The optional companion package `snailxr-roblox-vr-<VERSION>-linux-x86_64.tar.gz`
builds and packages the upstream **Mocktail** Android Roblox compatibility runtime
alongside SnailXR's CMake overlays (`launcher/`), without vendoring Mocktail's source
tree into the SnailXR repository.

## Mocktail

- **Project**: <https://github.com/komaruworld/mocktail>
- **Branch / Pinned commit**: `vr` @ `eaebb866bc04e79562a1e5416dd6aaa7568f36cb`
- **Copyright**: Copyright 2026 Mocktail Project Authors
- **Licence**: Apache License, Version 2.0 (<https://www.apache.org/licenses/LICENSE-2.0>)

Mocktail itself builds against third-party submodules (`libjnivm`, `mcpelauncher-linker`,
`Vulkan-Headers`, OpenXR-SDK loader) and system/bundled shared libraries (`SDL3`,
`SDL3_ttf`, `libutf8proc`, `libyaml`, `libelf`, `minizip`, `capstone`, `libcurl`,
`OpenSSL`, `fontconfig`, `GTK4`, `libadwaita`, `WebKitGTK 6.0`). See Mocktail's
`LICENSE` file and repository for complete upstream dependency notices.

## Sober (not redistributed)

This bridge never redistributes Roblox or Sober binaries, APKs, cookies, or user
configuration. It only reads `base.apk` and `split_config.x86_64.apk` from the user's
local Sober installation (read-only) and verifies APK signatures before staging into an
isolated Bubblewrap directory.
