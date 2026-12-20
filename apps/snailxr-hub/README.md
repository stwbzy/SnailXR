# snailxr-hub (SnailXR Server)

**SnailXR Server** is the Linux desktop companion app for SnailXR ([ADR-0014](../../docs/decisions/ADR-0014-SERVER-APP-WINDOW-TOOLKIT-AND-CAPTURE-PRIVILEGE.md)). It lives in the system tray and opens a solid light or dark **Control** panel beside the bar (or a regular window where no tray is available).

It lives in its **own standalone Cargo workspace** with its own `Cargo.lock` and is intentionally excluded from the root workspace so GUI dependencies (`winit`, `glutin`, `glow`, `softbuffer`, `arboard`, `ksni`, `zbus`, `wayland-client`, `wayland-protocols-plasma`) never enter the dependency-free core crates or the Quest APK. All non-UI supervisor logic, preflight checks, settings persistence, and daemon management live in [`snail-hub-core`](../../crates/snail-hub-core/README.md).

## Features

- **System tray icon (`StatusNotifierItem` via `ksni`):** Shows Lag with a live status dot (waiting, connected, attention needed, failed) and quick Open / Start-Stop / Quit actions.
- **Control panel (5 pages):**
  - **Home** — Server state, Start/Stop, pairing code display, and quick controls (FPS, SSW, bitrate).
  - **Video** — Resolution, codec, bitrate, ABR, Auto-DRS, resampling, and sharpening controls.
  - **Headsets** — Paired headsets management (list, forget, reset).
  - **PC** — Preflight checks (`snail-capture`, permissions, firewall, encoders), theme (Light / Dark / System), and language (EN / ES).
  - **Log** — Live server output and diagnostics.
- **Single-instance panel & background daemon:** Re-launching the app brings up the existing panel over a private Unix socket (`panel-<id>.sock`). Closing the panel keeps `snail-server` running in the background daemon (`snailxr-hub --daemon`).
- **Dual renderer:** Renders with EGL/OpenGL ES (`glutin` + `glow`) when available, with an automatic CPU software fallback (`softbuffer` + `snail-ui` `Canvas`).
- **Plasma-aware positioning:** Anchors beside the tray icon via `org_kde_plasma_shell` on KDE Plasma Wayland; lets the compositor place it on other Wayland desktops or requests placement on X11.

## CLI modes

```sh
# Normal launch: tray icon + Control panel (starts or connects to daemon)
snailxr-hub

# Background supervisor daemon
snailxr-hub --daemon [flags]

# Headless visual self-test (no display required)
snailxr-hub --selftest [--dir DIR] [--gpu]
```

## Build & test

Because `apps/snailxr-hub` is excluded from the root workspace, pass `--manifest-path apps/snailxr-hub/Cargo.toml`:

```sh
cargo check --manifest-path apps/snailxr-hub/Cargo.toml
cargo test --manifest-path apps/snailxr-hub/Cargo.toml
cargo build --release --manifest-path apps/snailxr-hub/Cargo.toml

# Run headless self-test and dump PPM previews of every page (both themes, EN & ES)
cargo run --manifest-path apps/snailxr-hub/Cargo.toml -- --selftest --dir /tmp/hub-selftest
```
