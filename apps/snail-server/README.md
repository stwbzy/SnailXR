# snail-server

`snail-server` is SnailXR's Linux PCVR streaming server and composition root. In production (`serve`), it binds the session control/realtime sockets, discovers headsets on the LAN, pairs them with a 4-digit code, coordinates local OpenVR tracking (`pose.sock`) and Vulkan DMA-BUF frame capture (`frame.sock`), encodes video on the GPU (VA-API on Intel/AMD or CUDA/NVENC on NVIDIA), estimates SSW motion fields, streams bidirectional audio, forwards desktop capture and input, hosts 4-in-1 full-body tracking (Meta XR FBT-E, SlimeVR, Standable, estimated FBT), and serves RAM replay clips and the OBS Studio mirror.

See the [root README](../../README.md) for quick-start instructions, [`COMPATIBILITY.md`](../../crates/snail-protocol/COMPATIBILITY.md) for protocol `v0.31` version negotiation rules, [`WIRE_FORMAT.md`](../../crates/snail-protocol/WIRE_FORMAT.md) for wire layouts, and [`ADR-0015`](../../docs/decisions/ADR-0015-TRANSPORT-AEAD-AND-PAIRING-CRYPTO.md) for transport encryption.

## Long-running server (`serve`)

```sh
cargo run --release -p snail-server -- serve
```

For **Estimated** body tracking, `SNAILXR_GAIT` selects how the feet walk.
For example, run `SNAILXR_GAIT=original snail-server serve`. The server
logs the selected gait when Estimated starts. Restart the server to change it.

| Value | Effect |
| --- | --- |
| `original` | Use the original estimator, with flat feet. |
| `dynamic` | Estimate step timing from head motion, arm swing and calibrated leg length. |
| `dynamic-in-place` | Also lift the feet when stepping rhythmically in place. |
| `hybrid` (default) | Predict each ankle and its next ground contact with a small recurrent model. Combine predictions with measured cadence, tracked hands, available headset velocity and planted-foot constraints. Walks across the gaze use the `dynamic` rules. |

In every mode but `original` the feet roll over heel and toes. The current `.rec` format stores
poses without velocity or tracking quality, so a hybrid replay can differ from
the live session.

Use your physical height and proportions for calibration. Avatar scaling
remains in the game.

`serve` is the product server with defaults tuned for Steam/Proton and the [**SnailXR Server**](../snailxr-hub/README.md) desktop app:

- Listens on `0.0.0.0` TCP `39451` / UDP `39452` (`--bind`, `--control-port`, `--realtime-port`).
- Keeps `pose.sock` and `frame.sock` in `~/.local/share/snailxr/run` (or `$XDG_RUNTIME_DIR/snailxr` without `HOME`), the first place `snail-vrclient` looks, so Steam launch options normally need no socket variables (`--ipc-dir` to override). Proton runs inside `pressure-vessel`, which shares `$HOME` but not `$XDG_RUNTIME_DIR`. A socket left by a killed server is removed; a live one is an error.
- Loads `~/.config/snailxr/server.conf` (override with `--config <path>`), with CLI flags taking precedence. Type `save` on stdin to persist the active configuration.
- Auto-discovers the DRM render node (`/dev/dri/renderD*`) matched to the selected Vulkan GPU (falling back to `/dev/dri/renderD128` if unavailable); override explicitly with `--render-node PATH`.
- Announces itself on the LAN via UDP `39450` beacons every second and replies to headset probes (`--name`, `--discovery-port`, `--no-discovery`). The persistent installation ID lives in `~/.config/snailxr/server_id`.
- Streams the Linux desktop while no VR app is connected by talking to [`snail-capture`](../snail-capture/README.md) on `$XDG_RUNTIME_DIR/snailxr/capture.sock` (`--capture-socket`; `--no-desktop` disables desktop mode). When `vrclient.so` connects to `frame.sock` the stream switches to the game; when it disconnects, back to the desktop.
- Accepts one headset session after another until `quit` on stdin or a termination signal.

### Common flags

Run `snail-server help` for the complete list. Key `serve` flags include:

- **Network & IPC:** `--name NAME`, `--bind IP`, `--control-port N`, `--realtime-port N`, `--discovery-port N`, `--no-discovery`, `--render-node PATH`, `--ipc-dir DIR`, `--capture-socket PATH`, `--no-desktop`, `--allow-unpaired`, `--events-fd N`, `--events-socket PATH`, `--config server.conf`.
- **Video & pacing:** `--codec auto|hevc|avc|av1`, `--bitrate-mbps N`, `--abr|--no-abr`, `--auto-drs|--no-auto-drs`, `--min-scale PCT`, `--max-scale PCT`, `--min-send-lead-ms MS`, `--resample lanczos|hsaa`, `--sharpness PCT`.
- **SSW:** `--ssw off|auto|locked-half|adaptive`, `--ssw-budget-kbps N`.
- **Audio & input:** `--audio|--no-audio`, `--audio-volume PCT`, `--mic|--no-mic`, `--mic-gain PCT`, `--hand-tracking|--no-hand-tracking`.
- **Full-body tracking:** `--fbt off|3|6|8`, `--body-height-cm CM`.
- **Recorders:** `--ssw-record DIR [--ssw-record-seconds N] [--ssw-record-delay S]`, `--hsaa-record DIR [--hsaa-record-seconds N] [--hsaa-record-delay S]`.

Desktop frames are encoded at the monitor's size when it fits `4096×2160` (one stream pixel per desktop pixel). The compute pass that converts them to NV12 is the explicit, measured copy out of the compositor's buffer ([ADR-0010](../../docs/decisions/ADR-0010-OWN-DESKTOP-CAPTURE-KMS.md)): `gpu_vk_compose` in `TELEM` reports its time. The hardware cursor plane is composited in the same pass.

### Pairing

`serve` only starts a session for a paired headset. Until pairing completes there is no video, audio, desktop, input, settings, or clips, and the PC's default audio output is not touched. The design is specified in [RFC-0006](../../docs/rfcs/RFC-0006-PROTOCOL-NEGOTIATION-SETTINGS-DESKTOP.md) and implemented in [`snail-pairing`](../../crates/snail-pairing/README.md).

A new headset requests a code after an explicit user action. The server prints it on stderr and sends a desktop notification when `notify-send` is available:

```text
SnailXR pairing code:  1234
Type it on the headset "Quest 3S" within 120 seconds.
If you are not pairing a headset, ignore this code.
```

The code is single-use and valid for 120 s. Three wrong codes lock pairing for 60 s (doubling up to 15 min); the ninth disables pairing until the server restarts. Paired headsets continue connecting meanwhile.

Paired headsets are stored in `~/.config/snailxr/paired_headsets` (mode `0600`, up to 16 entries; oldest evicted when full). Manage them at any time with:

```sh
snail-server pairings list
snail-server pairings forget <client-id or prefix>
snail-server pairings reset
```

A damaged file is never overwritten: nobody can pair or authenticate until it is fixed or cleared with `pairings reset`.

`--allow-unpaired` admits only legacy headsets (and `headset-sim`) that do not advertise `PAIRING_V1`, without desktop, pointer, keyboard, desktop overlay/layer, microphone, settings, or streamers capabilities. A headset advertising `PAIRING_V1` must always pair. **Any device on the LAN can impersonate an unpaired legacy headset**, so use `--allow-unpaired` only on trusted networks.

> [!NOTE]
> On protocol `v0.31+` (SnailXR `0.4.0+`), paired sessions automatically negotiate `TRANSPORT_AEAD_V1` ([ADR-0015](../../docs/decisions/ADR-0015-TRANSPORT-AEAD-AND-PAIRING-CRYPTO.md)): **ChaCha20-Poly1305 AEAD** with per-session **HKDF-SHA256** directional keys encrypts and authenticates both the TCP control stream (`39451/tcp`) and realtime video/audio/tracking traffic (`39452/udp` or wired USB TCP lanes) with anti-replay protection and authenticated UDP roaming. Initial 4-digit pairing should still be done on a trusted LAN or USB, and legacy (`<= v0.30`) or `--allow-unpaired` sessions run unencrypted.

### Events & control for apps (`--events-fd`, `--events-socket`, `ctl`)

For supervising apps such as [**SnailXR Server**](../snailxr-hub/README.md), `serve` emits **one JSON object per line** when requested:

```sh
snail-server serve --events-socket "$XDG_RUNTIME_DIR/snailxr/events.sock"
snail-server serve --events-fd 3 3>>events.log
snail-server ctl status --json
snail-server ctl settings --json
snail-server ctl set <name> <value>
snail-server settings [--config FILE] [--json | set <name> <value>]
```

`--events-socket` requires a `0700` parent directory and replays current state (`hello`, `ready`, connected `headset`, `desktop` outputs, active `pairing_code`) to late readers. `--events-fd` takes an open writable descriptor ≥ 3. Slow readers are dropped after 256 queued lines so the server never blocks.

| `event` | Fields |
| --- | --- |
| `hello` | `protocol` (1), `server`, `version`, `pid` |
| `ready` | `control`, `realtime`, `discovery` (port or `null`), `name`, `ip` |
| `headset` | `state` (`connected`/`disconnected`), `name` |
| `pairing_code` | `code`, `headset`, `expires_ms` |
| `pairing_result` | `result` (`paired`, `authenticated`, `wrong_code`, `locked`, `disabled`), `headset`, `attempts_left`, `retry_after_s` |
| `desktop` | `active`, `output`, `outputs` (monitors offered by `snail-capture`) |
| `warning` | `code`, `text` |
| `stopping` | `reason` (`quit` or `signal`) |

`ctl status --json` never includes the pairing code. Network-supplied names are stripped of control characters before serialization.

## Live zero-copy PCVR (`pcvr-zero-copy`)

`pcvr-zero-copy` connects Canal A (`PoseInputIpcService`) and Canal B (`FrameIpcHostService`, Vulkan DMA-BUF compute + VA-API/NVENC) directly to `snail-vrclient` and the Quest client **without pairing** (development mode, trusted LAN only):

- **Auto-DRS + GPU Resampling / CAS:** Windowed `p95` budget control (`--auto-drs` / `--no-auto-drs`, `--resample lanczos|hsaa`, `--sharpness PCT`, `--min-scale`, `--max-scale`) dynamically scales OpenVR `GetRecommendedRenderTargetSize()` and drives compute resampling + CAS sharpening inside the fixed-canvas encoder pass without restarting the stream. At 1:1 (`src == dst`), upscalers bypass cleanly and `--sharpness` applies CAS-only.
- **Live settings (stdin and headset):** Every change goes through `snail_server::control`. Type `help` for commands; `settings` lists every setting with range and apply mode. Headsets negotiating `SETTINGS_V1` drive the same applier over TCP (`SettingsQuery` / `SettingsSnapshot` / `SettingsUpdate` / `SettingsResult`).

| Command | Setting | Applies |
| --- | --- | --- |
| `r <w> <h> [hz] [bps]` | eye size, refresh, bitrate | new `StreamStart` + IDR |
| `bitrate <mbps>` | target bitrate (ABR steps down from it) | live |
| `abr on\|off` | adaptive bitrate | live |
| `scale <pct>` | manual render scale, 20–150% (pauses Auto-DRS) | live |
| `drs on\|off` | Auto-DRS | live |
| `drs <min%> <max%>` | Auto-DRS bounds, 20–150% | live |
| `resample lanczos\|hsaa` | resampling filter | live |
| `sharpness <0..100>` | FidelityFX CAS strength before encoding (step 5; 0 = off) | live |
| `codec auto\|avc\|hevc\|av1` | preferred codec | new `StreamStart` + IDR (or live if unchanged) |
| `ssw off\|auto\|locked-half\|adaptive` | SSW mode | live |
| `set <name> <value>` | any setting by its `server.conf` name | varies |
| `save` / `status` / `help` | write `server.conf` / telemetry / commands | — |
| `ssw-record <dir> [s] [delay]` / `ssw-record [stop]` | SSW frame recorder | — |
| `quit` | end session cleanly and stop server | — |

### `server.conf` example

```ini
version=1
bitrate_mbps=70
render_scale=100
eye_width=1600
eye_height=1792
refresh_hz=90
codec=auto
abr=on
auto_drs=off
drs_min_scale=70
drs_max_scale=100
resample=lanczos
sharpness=0
```

Unknown keys are preserved when saving; invalid values emit a warning instead of failing startup.

## SSW motion fields (`--ssw`)

On sessions that negotiate `SSW_V1` (`v0.8+`, [RFC-0007](../../docs/rfcs/RFC-0007-SYNCHRONOUS-SPACEWARP.md)), the GPU estimates head-compensated scene motion (`GpuMotionEstimator`) and sends `MotionFieldChunk` datagrams after each real video frame. The headset mesh-warps the latest real frame on refreshes without a new frame.

- **`auto` (default):** Game runs at full rate; headset synthesizes only late or dropped refreshes.
- **`off`:** Stops motion estimation.
- **`locked-half` / `adaptive`:** Paces `snail-vrclient` at half refresh while the headset synthesizes every other frame.
- Budget is controlled via `--ssw-budget-kbps` (`250–8000`, default `2000`).

### SSW frame recorder (`--ssw-record`)

Records ½-res luma frames (recording format v1 for [`labs/ssw-lab`](../../labs/ssw-lab/README.md)) directly from the encoded NV12 surface:

```sh
snail-server serve --no-auto-drs \
  --ssw-record ~/ssw/vrchat-1 --ssw-record-seconds 10 --ssw-record-delay 60
# Inspect offline:
cargo run --release -p ssw-lab -- recording ~/ssw/vrchat-1
```

## Diagnostic & lab subcommands

`snail-server` retains earlier milestone and diagnostic subcommands used by labs and CI harnesses:

- `audio-check` — verify local PipeWire/PulseAudio setup.
- `sampling-tool [width] [height] [scale-mille] [lanczos|bilinear-cas|bilinear] [frames]` — offline resampling check.
- `m6-tracking` / `m9-mock-tracking` / `m9-calibration-observe` / `m9-calibration-ipc` / `m9-ipc-tracking` / `pcvr-pose-fixture` — tracking and IPC diagnostics ([RFC-0004](../../docs/rfcs/RFC-0004-CALIBRATED-LOCAL-HANDOFF.md)).
- `m7-synthetic` / `m8-avc-fixture` / `m8-avc-dependent` — finite deterministic transport and codec-recovery fixtures.

Helper scripts in `tools/`:
- `tools/build_vrclient_runtime.sh [--activate|--restore]`
- `tools/build_quest_apk.sh [--release]`
- `tools/run_pcvr_server.sh`
- `tools/test_without_headset.sh`

## Checks

From the workspace root:

```sh
cargo fmt --all -- --check
cargo clippy -p snail-server --all-targets --all-features -- -D warnings
cargo test -p snail-server
```
