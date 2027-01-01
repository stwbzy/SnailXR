# Tracking: estimated FBT and physical trackers (SlimeVR) from the headset

*[Español](TRACKING.es.md)*

Guide to **Tracking** in the headset menu (protocol v0.17, `TRACKING_V1`). Body trackers are off by default until you enable them.

## Opening it

Open the menu (hold the right thumbstick) and select **Tracking** in the sidebar. The pages at the top adapt to the active source: Source, Set up (or Resets with SlimeVR), and the body proportions pages.

If the PC runs a `snail-server` older than v0.17, these rows appear disabled and explain why.

## Tracker source

The first row selects **which source provides trackers to the game**:

- **Off:** the game receives no body trackers.
- **Estimated:** SnailXR estimates hip, feet, knees, chest, and elbows from the headset and controllers (see "Estimated FBT").
- **SlimeVR:** physical trackers that SlimeVR has already connected to SnailXR.
- **Standable:** Standable v3.1+ virtual trackers hosted natively on Linux via `snail-standable-host`.
- **Meta XR FBT-E** (protocol v0.23, `META_BODY_V1`): Meta Quest inside-out full-body tracking streamed from the headset (`XR_FB_body_tracking` / `XR_META_body_tracking_full_body`), with stability supervisor, leg lock, and headset calibration reset (**Reset calibration**).
- **PICO FBT-E** (experimental, never tried on a real PICO): the same source on a PICO headset, from its **PICO Motion Trackers** (`XR_BD_body_tracking`). The trackers must be paired, worn and calibrated (**Calibrate trackers** opens the PICO app); without them, use «Estimated». It has the same supervisor and leg lock, and no height setting.

Only the selected source writes tracker poses, so estimated tracking and SlimeVR never overwrite each other. When you switch sources, the game briefly loses the previous trackers and picks up the new ones without restarting.

**Switch to SlimeVR** (enabled by default): when physical trackers appear while the source is Off or Estimated, SnailXR switches automatically to **SlimeVR** and shows a notice. It never turns estimated tracking on by itself: if the physical trackers turn off, it stays on SlimeVR with no trackers. If you manually choose another source while physical trackers are active, your choice is kept until they disconnect and reconnect.

**`--fbt` is no longer required.** Changes made here are saved automatically after 2 s to `~/.config/snailxr/tracking.conf` (next to `server.conf`) and loaded at startup. `--fbt 3|6|8` still works and takes precedence over the file.

## Estimated FBT

- **Trackers:** 3 (hip and feet), 6 (plus knees and chest), or 8 (plus elbows).
- **Calibrate:** 3-second countdown so you can stand straight, look ahead, and let your arms hang. You can also hold both triggers and both grips for 3 s.
- **Set floor:** rest a controller on the floor.
- **Reset feet:** places the feet back under your body.
- **Height** (auto = measured during calibration), **Smoothing**, **Step length**, and **Sitting** (auto, always, never).

### Calibrating the avatar in VRChat (automatic T-pose)

With the source set to **Estimated**, press **Calibrate FBT** in VRChat and look straight ahead. You do not need to hold a T-pose or pull the triggers (designed to work seated as well; headset testing pending):

1. The server detects in VRChat's log that the avatar is waiting for calibration (short haptic pulse).
2. For 1–2 s the trackers hold a generic T-pose with your proportions, anchored under the headset to match the avatar. Headset and controller positions are left untouched.
3. The server presses both triggers for you. Once VRChat confirms calibration, the trackers switch back to estimated tracking (two haptic pulses).

If VRChat does not confirm after three attempts, you feel a long haptic pulse: trigger control returns to you and you can calibrate manually as usual. With **SlimeVR** or **Off**, this feature does nothing and does not read the log.

- VRChat must write its log file (enabled unless turned off in VRChat's settings). Neither OSC, nor "IK Debug Logging", nor "One Handed Calibration" are required.
- If you rebound the SteamVR button that confirms calibration, confirm it manually.
- `SNAILXR_VRC_AUTO_TPOSE=0` disables it. `SNAILXR_VRC_LOG_DIR` overrides the directory containing `output_log_*.txt` if VRChat is outside a standard Steam library.
- This calibrates the **avatar**. Your height and floor level still come from **Calibrate** in the menu.

**Why the log instead of OSC.** Standable enables two VRChat settings ("IK Debug Logging" and "One Handed Calibration", per the WiVRn port over OSC) and reads the log. VRChat's public OSC does not announce calibration, and `TrackingType` does not change during it (measured by VR Motion Recorder). Neither setting is needed here: the log lines we match are always written, and SnailXR controls both triggers. The detection logic (same avatar reloaded, full-body IK, and no immediate measurement) is documented in `apps/snail-server/src/vrchat_log.rs`; across five real logs it matched all 9 calibrations out of 27 full-body avatar loads with zero false positives.

## SlimeVR

SnailXR communicates with SlimeVR over two channels:

1. **Poses** (`SlimeVRDriver` socket): headset and controller poses go to SlimeVR, and its trackers come back to the game. Running SlimeVR Server is enough.
2. **Control** (SlimeVR UI port, `ws://127.0.0.1:21110`, SolarXR protocol): tracker list, resets, pause, and proportions. Requires the SlimeVR window/server to be open.

The **Trackers** row reports the link state: "Trackers work. Resets need SlimeVR's window open." (poses only), "SlimeVR Server not found on the PC.", or "SlimeVR is switched off on this PC."

- **Trackers:** how many trackers SlimeVR sees. Pointing at the row shows each tracker's placement and battery in the menu footer, with a `!` on trackers that lost signal.
- **Resets:** **Yaw** (quick, orientation only), **Full** (stand straight, look ahead), and **Mounting** (skiing stance, learns strap orientation). **Delay** of 0, 3, or 5 s gives you time to get into pose.
- **Pause tracking:** freezes the SlimeVR skeleton.

PC environment variables: `SNAILXR_SLIMEVR=0` disables the pose bridge, `SNAILXR_SOLARXR=0` disables only the control channel, and `SNAILXR_SOLARXR_PORT` overrides the port.

## Standable (v3.1+ on Linux)

With Standable's `open-beta` branch on Steam (which ships `bin/linux64/driver_standable.so`), selecting **Standable** as the source (`tracking standable`) makes `snail-server` spawn the native `snail-standable-host` on demand to load the Standable driver without SteamVR, feed it headset and controller poses, and forward up to 8 virtual trackers to `snail-vrclient`.

- **Standable UI:** launch Standable normally from Steam; it connects over local TCP (`127.0.0.1`) to the driver hosted by `snail-standable-host`. `openvr/bin/vrpathreg.sh` handles driver registration (`standable_setup`), and `snail-vrclient` exposes `IVRChaperoneSetup_006/007`.
- **Ports:** the driver uses fixed TCP port `39741` and the Standable UI uses `39742`. Both fall inside Linux's ephemeral port range, so another program (such as Steam) may grab one at random. If `39741` is already taken, `snail-server` logs which process holds it and waits until it becomes free. `install.sh --with-standable-ports` reserves them to prevent conflicts; `snailxr-doctor` checks this setting.
- **Environment variables:** `SNAILXR_STANDABLE=0` disables the bridge, `SNAILXR_STANDABLE_DIR` overrides Standable's install directory, and `SNAILXR_STANDABLE_HOST` points to a specific `snail-standable-host` binary.

## Proportions

Pages: **Torso**, **Legs**, and **Arms**, plus **Offsets** and **Hands** with SlimeVR. Each measurement can be dragged or nudged by 0.5 cm with `−` and `+`; holding repeats. Values are sent on release. **Body proportions · Reset all** restores defaults.

- **Estimated:** measurements are derived from height; any value you edit manually stops showing "auto". Head (eye height) and floor define the vertical chain: the legs determine hip height and the **spine** takes the remainder, which is why it is read-only. If a combination cannot fit within your height (for example, legs that are too long), the PC rejects it. Values are stored in `tracking.conf` (`body_proportions=upper_leg:470,...`).
- **SlimeVR:** stored by **SlimeVR**. The headset reads and updates them, and the SlimeVR window shows the same values. Changes made in the SlimeVR window sync back to the headset automatically.

## Server console

- `tracking off|estimated|slimevr|standable`
- `fbt off|3|6|8` (legacy setting: a number enables estimated tracking)
- `set body_auto_real off`
- `body calibrate|floor|reset|status`
- `save` writes `server.conf` and `tracking.conf`

## Compatibility

- v0.16 headset (`BODY_V1` only) with this PC: **Settings › Body** still works and toggles estimated tracking via setting 24.
- v0.17 headset with an older PC: the Tracking section does not appear.
- SolarXR: implemented with no extra dependencies (minimal WebSocket and FlatBuffers). Field indices were verified against the generated code in `SlimeVR/SolarXR-Protocol` (rev `00c38a6`): its verifier accepts our messages and we parse its responses cleanly. If a SlimeVR version does not answer a request, the panel shows "This SlimeVR version does not support that." instead of hanging. The SlimeVR version tested on hardware will be noted here.
