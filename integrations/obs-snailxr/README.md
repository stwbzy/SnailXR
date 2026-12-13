# obs-snailxr: the «SnailXR (VR view)» OBS source

Shows the stable spectator view of a SnailXR headset in OBS (RFC-0010, ADR-0013). Only this
source can see the image: SnailXR opens no window and creates no PipeWire node or camera.

## Install

Releases carry the plugin already built (`obs/snailxr-source.so`, compiled in CI inside the sniper
SDK against Ubuntu's libobs 30 headers, without linking libobs). SnailXR Server installs it:
«This PC» → **Install OBS plugin**, or `snailxr-hub obs install|uninstall|status`
(`crates/snail-hub-core/src/obs_plugin.rs`).

From the source repository:

```sh
tools/install_obs_plugin.sh            # native OBS and/or the OBS Flatpak
tools/install_obs_plugin.sh --uninstall
```

The script builds the plugin (`integrations/obs-snailxr/build.sh`) and installs it for the
current user, without root.
- Native OBS: `~/.config/obs-studio/plugins/snailxr-source/bin/64bit/snailxr-source.so`.
- OBS Flatpak: the same path under `~/.var/app/com.obsproject.Studio/config/`. The script also
  adds `flatpak override --filesystem=~/.local/share/snailxr/run`, so the sandbox can reach the
  socket.

Then restart OBS. Go to Sources → + → **SnailXR (VR view)**, and turn on **OBS mirror** in the
headset's Streamers bubble. The image appears while a game runs. In desktop mode it pauses on
purpose, so the monitor never shows. For audio, add the monitor of the `snailXR (Audio)` sink as
an audio source.

## «VRChat camera (SnailXR)»

The same `.so` carries a second source, written in Rust (`crates/snail-spout-obs`, plan
`docs/plans/SPOUT_CAMERA_OBS_PLAN.md`). It shows the VRChat camera when Spout is on in the
camera's options. No launch options and no PipeWire are needed.

- It reads `~/.local/share/snailxr/run/spout.sock`, served by `snail-spout-bridge`.
  - SnailXR Server's **Install OBS plugin** button (`snailxr-hub obs install`) writes the user
    units `snail-spout.socket` and `snail-spout.service`. systemd starts the bridge when the
    source connects, and the bridge exits a minute after the last connection.
  - From a checkout without the app, run `snail-spout-bridge serve` by hand.
- It connects only while OBS shows it. Hidden for 3 s, it disconnects, and the bridge stops its
  helper next to the game.
- Properties: Spout sender (empty for the VRChat camera), frames per second (default: same as
  OBS), keep transparency, flip horizontally or vertically. A status line says what is missing.
- After `Hello` it sends `Prefs` (SXMR type 7) with the sender, frame rate and alpha choice.
- `build.sh` builds the static library with `cargo` and links it in with
  `-Wl,--exclude-libs,ALL -Wl,--gc-sections`. The plugin still exports only the
  `obs_module_*` symbols and needs no glibc newer than 2.34.
  - It first checks the hand-written libobs FFI against the installed headers
    (`crates/snail-spout-obs/check/obs_abi_check.c`).
  - `SNAILXR_SPOUT=0`, or no `cargo`, builds the VR view alone.

## How it works

- `src/snailxr_mirror.{h,c}`: the client side of `spectator.sock` (libc only).
  - `SOCK_SEQPACKET` in the server's private IPC directory. Fixed 64-byte messages: `Hello`,
    `Config`, `Buffer` (with a DMA-BUF or memfd), `Frame`, `Release` and `Bye`.
  - Same layout as `snail_local_ipc::mirror` on the server.
- `src/snailxr_source.c`: the OBS source.
  - A worker thread connects (it retries every second), receives the buffers and the frame
    notices, and sends `Release`.
  - The graphics thread imports the buffers once per configuration with
    `gs_texture_create_from_dmabuf` (zero copy) or maps the memfds (shared-memory fallback).
  - It always draws the newest frame and gives the previous one back right away.
- `src/snailxr_mirror_probe.c`: `snailxr-mirror-probe [--shm|--dmabuf] [--frames N] [socket]`
  checks the mirror without OBS. It prints the configuration, the frame rate and, in
  shared-memory mode, the centre pixel.
- `compat/simde/x86/sse2.h`: libobs' headers include SIMD Everywhere. When it is not installed,
  this shim maps it to the compiler's SSE2 intrinsics (x86 only).

The plugin is built with `-std=gnu11` and uses no glibc symbol newer than 2.34, so the same `.so`
loads in the OBS Flatpak runtime.

## Tests

`snail-server`'s `c_probe_reads_frames_on_hardware` runs the C client against a real mirror
host, in both modes:

```sh
integrations/obs-snailxr/build.sh
SNAILXR_MIRROR_PROBE=$PWD/integrations/obs-snailxr/build/snailxr-mirror-probe \
  cargo test -p snail-server --lib c_probe_reads -- --nocapture
```
