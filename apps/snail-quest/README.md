# snail-quest

Android composition root for the SnailXR Quest client. It starts a native
OpenXR 1.0 application, creates a Vulkan 1.1 session, and presents a bounded
stereo swapchain. The M6 build obtains local head and active
left/right grip poses at the predicted display time, normalizes their validity
and velocities, and retains only bounded diagnostics. M6-3 adds one bounded
network worker and the `INTERNET` permission. M7-0 replaces the clear-only
image with a deterministic checkerboard, moving marker, and visible frame/time
bits while keeping video networking disabled. M8 now hardware-decodes a finite
AVC fixture and validates bounded output retention, flush, and recovery. A
bounded Surface/AImageReader probe also acquires the decoded Quest-native
`AHardwareBuffer` and records its opaque layout and ownership. The
OpenXR-selected Vulkan device identifies external format 506 and the required
YCbCr conversion parameters. The diagnostic path now imports and binds that
external-format image and creates its matching conversion, view, and sampler.
Build 19 also samples one center texel on the GPU, returns foreign ownership,
and supplies an exported release sync fence to Android. Build 20 retains the
reader's full three-image capacity, observes bounded rejection of a fourth
acquisition, then samples and returns all three with zero retained leases.
Build 21 converts the newest local decoded image once into a Vulkan-owned RGBA
texture, returns every Android image before the OpenXR session, and blits that
texture into both swapchain layers without codec work in the frame loop. This
is an explicit copied fallback, not a zero-copy claim. The observed source
still carried no acquire fence. The byte-buffer MediaCodec adapter implements
the portable decoder contract and local copied OpenXR presentation is proven;
Build 22 additionally decodes a finite all-IDR network AVC replay on a dedicated
thread, verifies frame/timestamp correlation and discards all network outputs.
Build 27 consumes the bounded native lease in the live XR renderer, converts
all eight network images asynchronously into owned RGBA textures, and presents
the newest completed generation-matching texture in both eyes. Per-swapchain
fence/revision tracking permits bounded retirement without waiting in the frame
loop; stream stop returns selection to the local startup texture. This remains
a GPU conversion/copy path, not zero-copy. SteamVR integration remains absent;
Build 37 adds the explicit controlled own-provider PCVR profile below, not a
general-game runtime or qualified end-to-end product.

## Build 37: controlled PCVR stereo profile

Append `video=pcvr-avc-sbs` to the app-private `snailxr_m6_endpoints.conf` with
the current `control=` and `realtime=` addresses. This opt-in profile accepts
only AVC side-by-side 640×360 at nominal 30 Hz (two 320×360 eyes). Decoder and
native-reader configuration must succeed before advertising AVC capabilities.
The existing mono profiles and their 320×180 startup probes remain supported.

Each native image keeps the exact frame metadata correlated through codec PTS
and image PTS. The renderer rejects missing/mismatched metadata and uses that
frame's raw Quest head pose, not newer tracking, for both projection views.
Left/right blits select separate 320×360 halves. The declared lab optics are
64 mm eye separation and FOV ±0.7 rad, **not measured Quest optics**. Three
native leases, four correlation slots and bounded GPU retirement remain in
place; this is still a copied conversion path.

The local startup texture is intentionally separate from remote PC frames.
On 2026-10-01 initial reference requests failed the unchanged 2 ms clock guard.
Later runs installed a reference and decoded PC frames, but their BT709
conversion key differed from the BT601 startup fixture. Build 39 exposed the
exact keys. Build 40 selects a fully declared BT709 startup fixture, preserves
strict driver-key validation and presented the first controlled remote SBS
scene; an ADB screenshot corroborates it. Only six frames were sent completely
in that finite run and many expired. Physical alignment, continuous streaming
and general PCVR are not approved (historical internal record: `CAL5_QUEST_STEREO_RESULTS.md`).

Build 38 changes only the explicit PCVR profile's positive receive wait to
250 µs (more CPU wakeups), keeping mono at 1 ms, clock probes at 4 Hz and all
backoff/deadline/queue limits unchanged. This is an experimental finite profile,
not a general low-latency or thermal qualification. Startup logging states the
selected receive/probe intervals. No tracking or frame timestamps are retagged.

Build 39 adds decoder color-aspect and prepared/decoded conversion-key
diagnostics. Build 40 changes only the explicit stereo startup fixture's VUI
color contract; mono startup, fences, metadata correlation and strict key
equality are unchanged. The old partially declared fixture remains as failed
evidence, not the active profile. The live renderer still disables on a genuine
conversion-key mismatch; broader color/resolution renegotiation is separate
future work, not an implicit pipeline rebuild inside XR callbacks.

For the explicit Build 22 sink, append `video=avc-fixture-sink` to the existing
internal `snailxr_m6_endpoints.conf` with current `control=` and `realtime=`
addresses. Omitting the line retains M7 behavior. Decoder configuration must
succeed before AVC is advertised; only Mono 320x180@30 Hz is accepted. Start the
PC source with `snail-server m8-avc-fixture <tcp-bind> <udp-bind> 8 60 none`.
There are two 64 KiB assembly slots, one latest-complete slot and four pending
decoder correlations, with observable immediate drops instead of a retry queue.
Device evidence and remaining gates were recorded in internal note `M8_RESULTS.md` (not included in this repository).

Build 23 adds `video=avc-native-sink`: output indices render to a bounded
PRIVATE `AImageReader`, exact image PTS is correlated with the original frame,
and each image is immediately returned without GPU access. Four combined
codec/reader metadata slots and one Surface output awaiting acquisition bound
this diagnostic. It measures admission-to-output/acquisition age and late
completion, validates the decoder's visible crop separately from padded coded
dimensions, and keeps readers alive through their images. Native wrappers are
thread-local, not yet a cross-thread GPU handoff. Both sink modes still display
only the local startup texture.

Build 24 prepares asynchronous local conversion: one submission slot, zero-wait
readiness polls, duplicate admission rejection and completed resource retirement.
The startup probe retains its native image until Ready and returns the GPU
release fence. Exceptional cancellation blocks only outside the frame loop.
This is not yet a transferable network-image handoff: object creation/cache
preparation and fenced live texture retirement still need separate integration.

The Android host is a minimal `SnailActivity` subclass of `NativeActivity`.
Its bounded M8 startup diagnostic uses Java `MediaCodecList` only because the
complete native codec-store capability API requires Android API 36 while Quest
currently reports API 34. Capability types do not cross into Rust contracts.

The Rust package is a `cdylib` loaded by Android `NativeActivity`. Platform and
OpenXR work is delegated to `snail-openxr-client`; this composition root owns
startup, endpoint configuration, the app-local handoff, protocol encoding,
socket coordination, worker lifetime, and diagnostics.

## Build the debug APK

Prerequisites:

- Rust target `aarch64-linux-android`;
- Android SDK platform 34 and build tools 34 or newer;
- Android NDK 29.0.14206865;
- Gradle 8.13 with Android Gradle Plugin 8.13 available.

From `apps/snail-quest/android`, set the SDK path and run:

```sh
export ANDROID_HOME=/path/to/Android
gradle assembleDebug
```

The Gradle build invokes Cargo with the NDK linker, copies
`libsnail_quest.so` into a generated `arm64-v8a` JNI directory, and packages
Khronos OpenXR Loader 1.1.62 from Maven Central. The APK is written below
`android/app/build/outputs/apk/debug/`.

With a Quest in developer mode visible to ADB:

```sh
adb install -r android/app/build/outputs/apk/debug/app-debug.apk
adb shell am force-stop io.github.stwbzy.snailxr
adb shell monkey -p io.github.stwbzy.snailxr 1
adb logcat -s SnailXR
```

### PICO APK

From the root of the repository:

```sh
tools/build_quest_apk.sh --release --headset pico
adb install -r apps/snail-quest/android/app/build/outputs/apk/snailxr-pico.apk
```

`--headset pico` only changes the manifest (`android/app/src/pico/AndroidManifest.xml`,
merged over the main one): `pvr.app.type=vr`, without which PICO OS opens the app
as a flat window, `PICO.swift.feature` for the Motion Trackers, and no Meta
permissions. The native library is the same for both headsets and decides at
run time from the OpenXR extensions it finds. Do not install the Quest APK on a
PICO, nor the other way round.

**Nobody has run it on a real PICO yet.** It was built from the OpenXR registry
and from what other projects measured, and tested on the PC only.

What a PICO does not have, from the
[Khronos extension matrix](https://github.khronos.org/OpenXR-Inventory/runtime_extension_support.html):

| Feature on Quest | Needs | Neo3 / PICO 4 | PICO 4 Ultra | On a PICO |
|---|---|---|---|---|
| Wireframe room, measured (walls, squares, «Nearby») | `XR_META_environment_depth` | No | No | «Wireframe» falls back to the outlines the cameras see (`XR_FB_passthrough`), as on a Quest without the sensor. Not checked on a PICO. |
| Meta body tracking | `XR_FB_body_tracking` + `XR_META_body_tracking_full_body` | No | No | Replaced by PICO body tracking, below. |
| Suggested height, high fidelity | `XR_META_body_tracking_calibration` / `_fidelity` | No | No | PICO measures the user in its own calibration app. |

Project Swan does list `XR_META_environment_depth`, so the measured room
could work there. These are limits of the headset: no build option turns them on.

**PICO body tracking (FBT-E)** uses `XR_BD_body_tracking` (`src/body_pico.rs` in
`snail-openxr-client`). The matrix lists it on the PICO 4 Ultra; others have
measured it on a PICO 4 Pro with PICO OS 5.13 too.

- It needs the **PICO Motion Trackers**, paired, worn and calibrated. Without
  them the runtime still returns joints; the client drops them and the game gets
  no trackers. «Estimated» works without trackers, from the headset and
  controllers.
- In the menu: **Tracking → Source → PICO**. «Calibrate trackers» opens the
  calibration app of PICO.
- The 24 joints become the 17 of `META_BODY_V1`, so the PC needs no update and
  the supervisor and the leg lock are the same as on a Quest. The PC app and
  console still call this source `meta`.

Whoever tries it can help with two files: `adb logcat -s SnailXR` (lines that
start with `PICO body:`) and, with `debug=meta_body` in the settings file, the
recording `files/meta_body_probe.txt`.

### Other headsets (experimental APKs)

The same native library (`libsnail_quest.so`) detects OpenXR extensions and
controller profiles at runtime (including `XR_FB_touch_controller_pro`,
`XR_BD_controller_interaction` / `XR_BD_ultra_controller_interaction`,
`XR_HTC_vive_focus3_controller_interaction`, `XR_YVR_controller_interaction`,
and `XR_KHR_generic_controller`). Passing `--headset <target>` to
`tools/build_quest_apk.sh` merges the manifest that target OS requires and
writes `apps/snail-quest/android/app/build/outputs/apk/snailxr-<target>.apk`:

| Target (`--headset`) | Headsets | Manifest & controller profile notes | Tested on hardware? |
| --- | --- | --- | --- |
| `quest` (default, release APK) | Meta Quest 2 / Pro / 3 / 3S | Horizon OS manifest; Touch, Touch Plus, and Touch Pro (`XR_FB_touch_controller_pro`) | Quest 3S (author), Quest 2 (community) |
| `pico` (release APK) | PICO Neo3 / 4 / 4 Pro / 4 Ultra / Project Swan | `pvr.app.type=vr`, `PICO.swift.feature`; PICO controllers + `XR_BD_body_tracking` | Untested |
| `openxr` (release APK: `-openxr-experimental.apk`) | Unified experimental build for Android XR / Galaxy XR, HTC Vive Focus/XR Elite/Vision, Play For Dream MR / YVR 2, Valve Steam Frame (Lepton), and generic OpenXR HMDs | Single merged manifest combining Android XR (`libopenxr.google.so`, `FULL_SPACE_UNMANAGED`, gated `HAND_TRACKING`), Vive (`VRAPP`, 6DoF), YVR (`com.yvr.intent.category.VR`), and Khronos `IMMERSIVE_HMD`, all vendor features marked `required="false"` | Untested |
| `androidxr` | Samsung Galaxy XR & Android XR headsets (isolated manifest) | `libopenxr.google.so`, `PROPERTY_XR_ACTIVITY_START_MODE=FULL_SPACE_UNMANAGED`, runtime `android.permission.HAND_TRACKING`; Touch & `XR_KHR_generic_controller` + `XR_EXT_hand_tracking` | Untested |
| `vive` | HTC Vive Focus 3 / Vive XR Elite / Vive Focus Vision (isolated manifest) | `com.htc.intent.category.VRAPP`, 6DoF Wave metadata; `XR_HTC_vive_focus3_controller_interaction` (no face-button touch paths). No `XR_FB_passthrough`, `XR_FB_display_refresh_rate`, or `XR_KHR_android_surface_swapchain` | Untested |
| `yvr` | Play For Dream MR / YVR 2 (isolated manifest) | `com.yvr.intent.category.VR`; `XR_YVR_controller_interaction` (boolean `squeeze/click` mapped to grip) | Untested |
| `generic` (alias `steamframe`) | Valve Steam Frame (via Lepton Android container), Lynx R-1, Magic Leap 2, other Khronos OpenXR Android HMDs (isolated manifest) | Clean Khronos `IMMERSIVE_HMD` manifest (no vendor tags); `oculus/touch_controller` + `XR_KHR_generic_controller`. On Steam Frame, enable Developer Mode, launch *Lepton Development*, forward ADB (`adb forward tcp:5555 tcp:5555 && adb connect localhost:5555`), and install `snailxr-openxr-experimental.apk` or `snailxr-generic.apk` | Untested |

**Headsets outside the Android APK architecture:**
- **Valve Steam Frame (native SteamOS ARM64):** Steam Frame runs ARM64 SteamOS 3 natively and ships with Valve's own 6 GHz wireless Steam Link dongle. The `generic` / `steamframe` APK above targets Valve's **Lepton** Android OpenXR container; a future native Linux/SteamOS ARM64 client would bypass Lepton completely.
- **Wired PCVR headsets (PlayStation VR / PSVR2, Valve Index, Bigscreen Beyond, Vive Pro):** These headsets have no standalone OS or video decoder and connect directly to the PC GPU over DisplayPort/HDMI. SnailXR is a PC-to-standalone-headset video streaming stack and does not drive wired DisplayPort HMDs; on Linux, use **Monado** / **Envision** / **PSVR2-DriverKit** instead.
- **Apple Vision Pro (visionOS):** Does not run Android or OpenXR/Vulkan; would require a separate native visionOS client.

### Hardware evidence

M5 hardware acceptance passed on a Quest 3S: the Oculus runtime reached a
focused session, presented clear-color stereo frames, survived a power
suspend/resume, and exited without a SnailXR OpenXR/Vulkan error. The exact
bounded report and reproduction notes were recorded in internal note `RESULTS.md` (not included in this repository). A host
or ordinary Android phone cannot reproduce that hardware evidence.

M6 records only transitions, selected first samples, and final counters. It
creates one pose action with left/right subaction spaces, conditionally enables
Meta Touch Plus, retains Oculus Touch plus KHR simple-controller fallbacks, and
locates active controller spaces together with VIEW relative to LOCAL. The
OpenXR thread publishes through a one-slot nonblocking handoff; the worker
performs protocol encoding and a single best-effort UDP admission after
handshake. M6 evidence was recorded separately in internal note `M6_RESULTS.md` (not included in this repository).

M7 evidence was recorded in internal note `M7_RESULTS.md` (not included in this repository). M7-0 drives the
real Vulkan/OpenXR projection layer from a fixed-size local pattern. M7-1 adds
the PC source and M7-2 adds stream readiness, two-slot bounded assembly, and a
single nonblocking newest-complete handoff in the existing worker. M7-3 selects
timely remote identity/time metadata before swapchain acquisition, renders it
through the same fixed Vulkan pattern, explicitly reuses when no newer frame
is available, and returns to the local source after stream stop.

## Settings file (`snailxr_settings.conf`)

The app reads its user settings from the app-private
`files/snailxr_settings.conf` (`src/settings.rs`). Format v1, one `key=value`
per line, `#` comments allowed, at most 4 KiB:

```text
version=1
server=192.0.2.1             # default ports 39451/39452; or control=IP:port + realtime=IP:port
video=pcvr-avc-sbs           # synthetic | avc-fixture-sink | avc-native-sink | pcvr-avc-sbs (default)
optics=headset               # nominal | headset (default)
language=en                  # en (default) | es — used by the in-headset menu
stick_hold=1.0               # seconds the right stick is held (clicked) to open/close the menu, 0.5–3.0
autoconnect=on               # on (default) | off: connect to server= at startup
server_id=00112233445566778899aabbccddeeff  # the PC's beacon id, to follow it to a new IP
refresh=90                   # headset refresh rate in Hz, 60–144 (absent: runtime default)
desktop_distance=1.5         # desktop screen distance in metres, 0.8–4.0
desktop_width=1.8            # desktop screen width in metres, 0.8–5.0
desktop_shape=curved         # curved | flat
watch=gaze                   # gaze (default) | always | off: when the controller watch shows
watch_hand=right             # right (default) | left: controller wearing the watch
clock=24h                    # 24h (default) | 12h: hour format of the watch
menu=arpa                    # arpa (default) | rocio: the menu before it
menu_haptics=on              # on (default) | off: the controller taps while the menu is used
appearance=nacar             # nacar (default) | rocio | azul | rojo | plata; only with menu=rocio: frutiger_aereo | cream_bubbles | pink_bubblegum
debug=probes                 # optional: run the M8 MediaCodec startup probes
```

`version=` is mandatory. Unknown keys and unknown `debug=` flags are ignored
and listed in the startup log, so a file written by a newer app still works
after a downgrade; known keys with invalid values reject the file (networking
then stays on defaults, the reason is logged and the menu does not save).
Without `server=`/`control=`, or with `autoconnect=off`, the app starts with
the network worker idle and opens the menu on the Connect page. Choosing a PC
in the menu writes `server=` and `server_id=`. `tools/build_quest_apk.sh
--install <PC-IP>` also writes this file.

The legacy lab file below **keeps priority** when it exists, with its strict
format unchanged (it additionally accepts `debug=probes`). Menu preferences
(`language=`, `stick_hold=`, `refresh=`, `desktop_*=`, `watch=`, `watch_hand=`,
`clock=`, `appearance=`) still come from
`snailxr_settings.conf`, which is the file the menu writes (atomically, only
if it loaded without errors). A PC chosen in the menu is saved there too, but
the legacy file still wins at the next start.

### PC settings (protocol v0.7)

With a PC that negotiates v0.7 and `SETTINGS_V1`, the network worker asks for
the PC's settings right after the handshake and keeps the latest snapshot in
`RemoteSettingsHandle` (`src/remote_settings.rs`), the state the menu reads.
The menu queues one update at a time on top of the current snapshot; the PC's
`SettingsResult` and the next snapshot replace it. With older PCs the handle
stays unavailable and nothing is sent.

### PCs on the network (UX-6)

The app listens for SnailXR PCs on UDP 39450 (`src/discovery.rs`): it
broadcasts a probe every second and records every beacon it hears, by server
ID, with the address it came from. A PC disappears 3.5 s after its last
beacon. Each PC carries the protocol version a connection would negotiate;
incompatible ones are listed last. The menu's Connect page lists them
(`DiscoveryHandle`); the log also shows `SnailXR discovery: found …` /
`lost …`. Discovery never connects to a new PC by itself. The only automatic
move: when the remembered PC (`server_id=`) answers from another IP while the
app is still trying the old one, the menu follows it and saves the new IP.

### Startup

The M8 MediaCodec probes (`M8 AVC finite decode…`, `M8 VideoDecoderBackend…`,
~85 ms and two extra codec instances before OpenXR on Quest 3S) only run with
`debug=probes`. The native-image startup preparation still runs whenever a
decoded-video profile is configured, because its first sample prepares the
immutable Vulkan conversion program that live decoding requires.

### Connection status

The network worker connects to whatever `ServerTargetHandle` holds
(`src/connection.rs`). The menu changes it: the current session ends cleanly
(the PC gets a `Disconnect`) and the worker connects to the new PC; with no
target it stays Idle. It publishes a `ConnectionStatus`:
Idle, or Connecting → SyncingClock → WaitingForStream → Streaming, or Retrying with a
reason the user can act on (PC refused the connection, PC unreachable, protocol
rejected, connection lost…). Each change is logged once as
`SnailXR connection: …` instead of one line per 250 ms retry; the in-headset
menu reads the same state.

## In-headset menu (UX-8, UX-9)

Hold the **right thumbstick** (click it in) for 1 s (`stick_hold=`, 0.5–3 s) to
open the menu; it appears 1.1 m in front of you. Close it with ✕, the Close
button, a quick stick tap or another long hold. (B no longer opens it: it
belongs to the game again, and still turns off a ringing alarm.)

- While a PC session has the overlay, the right stick click never reaches the
  game, so a tap or a hold does not crouch or do anything else in VRChat. From
  250 ms a progress ring appears above the controller, and the controller
  vibrates when the menu opens.
- **Desktop mode:** a single quick click of the right stick (under 250 ms) with
  the menu closed hides VRChat and shows only the PC screen and the keyboard.
  The PC sees you as away (`USER_ABSENT`, as with the headset off), so the avatar
  stops and keeps its last valid pose and the controllers read neutral. Click
  again to leave: the screen goes back to how it was. Closing the screen by any
  other means (toolbar, Menu button, watch) also leaves the mode. VRChat is
  only hidden once the native desktop layer shows the screen; with the older
  PC-composited screen the mode freezes the avatar but cannot hide the world.
  The right stick no longer middle-clicks on the screen (the left one still
  does).
- The frame the menu opens, the PC receives the stick released and both controllers
  neutral. Nothing is forwarded while it is open. After closing, any button,
  trigger, grip or stick still held stays masked until released. Controller
  poses are not altered.
- Either controller casts the laser. Pull the other trigger to switch hands.
  The trigger clicks and the stick scrolls.
- Without a PC to connect to, the menu opens by itself at startup.
- A short tap on the left **Menu (≡)** button toggles the in-VR desktop monitor
  while a PC session has the overlay (MB-1; it replaced triple-tapping Y, which
  now always reaches the game). Menu itself never reaches the game while the
  overlay is supported, so VRChat does not see ApplicationMenu.

Tabs (UX-9):

| Tab | What it does |
|---|---|
| Connect | PCs found on the LAN (click one to connect), Manual IP with a keypad, Disconnect / Connect to the last PC, "Connect at startup" (`autoconnect=`) |
| Stream | The PC's settings (protocol v0.7): quality preset Low/Medium/High/Ultra (resolution per eye, bitrate, resampling; Custom when changed by hand), bitrate, render scale, adaptive bitrate, dynamic resolution, codec, resampling, CAS sharpness (`0–100%`). Each control shows whether it restarts the stream or waits for a server restart. Edits are sent as one batch when the trigger is released; older PCs show why they cannot be changed |
| Display | Headset refresh rate (`XR_FB_display_refresh_rate`, saved as `refresh=` and also sent to the PC as its stream rate) and optics (applies at the next start) |
| Desktop | The PC's monitors (protocol v0.7 with `DESKTOP_V1`, pick one to show it), screen distance and width, curved or flat, and Recenter. Saved as `desktop_distance=`, `desktop_width=`, `desktop_shape=` |
| Stats | Video size and codec, frames shown per second, pose-to-photon latency p50/p95, late frames, network round trip, protocol |
| Connection | State, address, protocol, attempt number and the reason of the last failure |
| General | Language and hold time |

**Desktop mode (UX-11).** While the PC runs no VR application, `snail-server
serve` streams its monitor (captured by `snail-capture`) as mono frames with
`StreamStart.content = Desktop`. The headset then hides the projection and
shows the frames on a cylinder layer (`XR_KHR_composition_layer_cylinder`, a
flat quad without it or when chosen), anchored level in front of the head when
desktop mode starts or on Recenter. Switching between desktop and VR content
fades in from black (`XR_KHR_composition_layer_color_scale_bias`, when
available). Only new desktop frames are copied into the desktop swapchain; a
still desktop costs nothing.

Presets (per eye, clamped to what the PC accepts): Low 1280×1440 30 Mbps
bilinear + CAS, Medium 1440×1616 50 Mbps, High 1600×1792 70 Mbps (what
`snail-server serve` starts with), Ultra 1824×2048 90 Mbps; all but Low use
Lanczos.

The panel (1280×800), laser, cursor and ring are OpenXR quad layers
(`snail_openxr_client::OverlayClient`). The `snailxr-menu` thread paints the
panel with `snail-ui`; the XR thread only casts rays and builds poses. A
swapchain is uploaded only when its image revision changes, so a still menu
uploads nothing per frame. `UX-8 overlay summary` at shutdown reports the
uploads.

### «Arpa» menu (default)

Plan `docs/plans/ARPA_MENU_PLAN.md`. A column of eight bubbles that never move
(PC, Image, Desktop, Audio, Pulse, Tracking, Streamers, Settings) and, beside
it, up to five rows that are always at the same height. A theme with more
settings has pages; nothing scrolls.

- **Laser and trigger** do everything. The stick axes are ignored, because a
  worn stick drifts. `A` (or `X`) undoes the last change and clicking the left
  stick goes to the next of five colors.
- **One selector per kind of setting**: how much (drop, `−`, `+`), which one
  (pills), yes or no (switch), do it (button that fills while it works) and how
  it goes (the last 45 s drawn on the thread).
- A setting the PC cannot change now stays in its place, unusable, and the foot
  says why.
- **Layers**: three strokes painted once per color (1.22, 1.16 and 1.13 m) and
  the 1376×880 panel at 1.10 m. The stroke of the row in use is a quad that
  moves; no pixels are painted for it. It does not use the «Gota» layer.
- **Repaints by region**: `menu/arpa` compares the scene with the one painted
  and reports what changed (`Panel::set_region_repaint`). The log line
  `SnailXR menu paint` has the cost.
- The controller taps on pointing, pressing and each step of a drag
  (`menu_haptics=off` turns it off). The menu has no sounds.

`SNAIL_ARPA_PREVIEW=dir cargo test --release -p snail-quest --lib arpa_preview`
writes every page over a day or a night world, blended like the headset does.

### Sleep mode and alarms

Plan `docs/plans/SLEEP_MODE_PLAN.md`; logic in `crates/snail-sleep`, the rest in
`src/sleep.rs`. «Settings · Sleep» starts it: the brightness of the world, the
desktop and the keyboard goes down in a minute (to 10 % by default), and when it
is almost dark the PC caps the VR game (30 fps) and lowers its render scale
(30 %). Waking up, there or with an alarm, gives everything back.

- It runs on the menu thread with the headset's clock and needs no PC. The PC is
  asked through settings 41 and 42, which it forgets with the session; the
  headset asks again when it comes back. An older PC only misses that part.
- Up to four alarms, at a time on some weekdays or that long after falling
  asleep (`alarms=on 07:30 12345, off +08:00`). They are edited on a card over
  the menu. **They only ring with sleep mode on and while the app runs**: a
  headset that Android suspended does not ring.
- A ringing alarm opens the menu where the user looks, plays a sound that rises
  for a minute (`snail_audio::AlarmPlayer`, at the volume of the headset) and
  taps both controllers. `A` snoozes it for 9 minutes, `B` turns it off; without
  an answer in five minutes it snoozes itself, three times.

### «Rocío» menu (BUB-6, `menu=rocio`)

When the GPU «Gota» layer is available (`OverlayFrameInput::goo_available`,
BUB-5), the menu is «Rocío» (plan `docs/plans/BUBBLE_MENU_ROCIO_PLAN.md`, §3):
six liquid drops float to the left of a lens, and the active drop is joined to
it by a liquid neck. The drops group the tabs: PC (Connect + Connection),
Image (Stream + Display), Desktop, Audio, Pulse (Stats) and Settings
(General); a drop with two tabs shows them as a segmented control in the lens
header, and each drop reopens on the tab it was left on.

- Point at a drop to grow it (110 %, it stops floating) and show its name;
  pull the trigger to choose it. The chosen drop swaps places with the active
  one along opposite arcs, lands with a jelly bounce and the neck regrows;
  the controller ticks at the start and on landing (`snail_ui::motion`).
- Flick the stick of the pointing hand sideways to step through the drops,
  click it to choose.
- The lens screen is the menu panel: the same 1280×800 image quad, painted by
  the `snailxr-menu` thread with only a 1040×736 plate (the rest is
  transparent), laid over the lens. Quads have no opacity, so instead of the
  plan's cross-fade the screen hides around the middle of the swap and comes
  back with the new page rising 6 px.
- The liquid, the drop icons and the hover labels are one 880×504 «Gota»
  layer (720 px/m, 1.22 m × 0.70 m) drawn by the compute shader from an atlas
  that the menu thread paints once per language. The XR thread only builds
  the uniforms: every frame while something moves, every other frame for the
  idle float (plan §2).
- Without the «Gota» layer (plan B) the menu keeps the UX-9 sidebar panel.

`debug=goo` (BUB-5) also shows the demo scene on a third «Gota» layer, to
measure the GPU time in `BUB-5 goo layer` log lines.

### Controller watch (BUB-7)

A liquid watch floats about 8 cm over the top of the right controller (left
with `watch_hand=left`), upright and turned to the eyes (plan §5): a face with
the local time (24 h, or 12 h with `clock=12h`) and the date `DD/MM/YYYY`, a
separate drop with the headset battery (level ring in the appearance's
accent, amber 15–30 %, coral under 15 %, a bolt while charging) and a Monitor
drop.

- **Showing it** (`watch=gaze`): turn the controller's top face to the eyes
  (grip +Y · direction to the head > 0.75), with the hand raised (< 50 cm from
  the head) and looking at it (within 30°), for 250 ms. It hides 400 ms after
  any of the three stops (0.5, 60 cm, 45°). The plan's facing test alone fires
  with the hands at rest, hence the other two. With the menu open it always
  shows; `watch=always` shows it whenever the controller is tracked and
  `watch=off` never. The three drops bud out with a short bounce and shrink
  away.
- **Using it**: point the other hand's laser at it. Only while that laser is on
  a watch drop is its trigger held back from the game (and kept masked until
  released, `gate::HandGate::Trigger`); a trigger that was already held when
  the laser arrived stays the game's. Pressing Monitor recentres the desktop
  screen and opens the in-VR desktop if it was hidden (the menu closes).
- **Pixels**: a 390×270 «Gota» layer (3000 px/m, 13 × 9 cm) from a 256×224
  atlas painted by the `snailxr-watch` thread when the minute or the battery
  changes. The layer is redrawn only while it pops or a drop grows under the
  laser; following the controller only moves the quad.
- **Data**: the time is bionic `localtime_r` (system time zone). The battery
  is `BatteryManager.getIntProperty(CAPACITY)` and `isCharging()` through JNI
  (`jni-sys`, already built for `ndk-sys`), read every 30 s on the watch thread;
  without a reading the battery drop is not drawn. The grip pose comes from
  `OverlayFrameInput::grip`.
- Without the «Gota» layer there is no watch.

### Appearances and Settings (BUB-8)

The Settings drop (General tab) picks the **appearance** (Nácar, Frutiger
aéreo, Cream & bubbles, Pink bubblegum: each card is a small drop in its own
liquid style) and the watch: when it shows (when I look / always / never),
the hand wearing it and the hour format. Everything applies at once and is
saved to `appearance=`, `watch=`, `watch_hand=` and `clock=`; turning the watch
on starts its thread even if it was `off` at startup.

A new appearance repaints the lens screen, the drop icons, the keyboard, the
stick-hold ring and the watch face in its theme and fonts. On the «Gota» layers
the new liquid then spreads as a **wave** from the lens centre (or the watch
face) outward in 400 ms, starting when the atlas painted in the new
appearance arrives, so icons and liquid agree.

The wave is the scene's `GooWave` (`snail_ui`): the shader shades the old and
the new style only on the soft front and mixes them like the CPU reference.
It is compiled in only for a second pipeline (specialization constant
`WAVE`), used while a wave runs; the usual pipeline stays as fast as before.
Quest 3S, menu layer 880×504: 0.76 ms per redraw without a wave (same as
before), 1.20 ms during one (≈29 redraws), 72/72 FPS.

## M6/M7 debug endpoint (legacy)

Networking is disabled when the app-private file
`files/snailxr_m6_endpoints.conf` is absent and `snailxr_settings.conf` does
not configure a server. The file is capped at 512 bytes and
has no default address:

```text
control=192.0.2.1:39451
realtime=192.0.2.1:39452
```

Both values must be explicit numeric socket addresses with nonzero ports.
Production discovery and hostnames are intentionally deferred. Use
`snail-server m6-tracking` for tracking-only work or `snail-server
m7-synthetic` for the bounded synthetic stream. The historical filename is
retained to preserve existing device configuration. Without any settings
file, the APK logs that no server is configured and continues local OpenXR
tracking.
Build 24 continuation tests ownership-only native token handoff to the XR thread.
Three fixed decoder-owner slots retain images/readers until unique tokens return;
the latest mailbox and return channel are bounded and selection never waits.
Tokens expose no native handles or GPU access. Quest passed 8/8 token roundtrips
and image returns; visual presentation remains the local startup decoded frame.
See `M8_RESULTS.md` and the M8-5 plan for evidence and remaining GPU lease gates.
Build 25 adds typed unread/completed-GPU returns with owned release FDs. The
local startup conversion qualifies a real release SYNC_FD roundtrip through a
finite helper thread, then image-owner retirement. An abandoned in-flight token
never returns an image as unread; it fails closed by retaining the owner slot.
No network buffer/GPU access or live remote presentation is enabled yet.
Build 26 extends each decoder token into a bounded native-buffer lease. It
carries an opaque borrowed AHardwareBuffer address, validated visible/backing
dimensions and an independently owned duplicate acquire FD. `AImage` and its
`Rc` reader stay in the decoder thread until the exact lease returns. Quest
qualified 8/8 leases and image returns; every observed producer had no acquire
fence. XR only inspected descriptors and did not access network pixels.

Build 27 adds one pending live conversion, generation-safe completion and a
fixed eight-slot retired-texture set. The final Quest run converted and returned
8/8 network images, presented 25 remote stereo frames (17 ready-frame reuses),
then fell back to local presentation after stream stop. No normal fence wait is
used. Vulkan import/conversion objects are still created on admission and must
be cached or prepared away from frame cadence; no observed input carried an
acquire fence, so that synchronization branch remains unqualified. Cancellation
and failure injection have no bounded-duration guarantee yet. See
`M8_RESULTS.md` for exact measurements and artifact identity.

Build 28 measures the synchronous live admission call without changing its
ownership policy. Eight Quest admissions took 5.97..7.63 ms each, averaging
6.64 ms, while all eight images still converted, presented and returned. That
average is roughly 59.7% of one 90 Hz frame interval before GPU completion.
Consequently, the path is proven functionally live but not cadence-safe. The
next bounded step is to preserve the startup-created format-keyed immutable
conversion program and then reuse per-frame resource slots; a mismatching
native format must be rejected outside the frame loop rather than triggering an
unbounded rebuild.

Build 29 reuses the startup-created YCbCr conversion program for matching
network images. On Quest, eight measured admissions averaged 0.52 ms, with
8/8 GPU image returns and 25 remote stereo frames presented. Per-frame imports,
RGBA output allocations and synchronization objects still need bounded reuse;
see `M8_RESULTS.md` for the exact artifact and remaining device gates.

Build 30 also reuses one startup-created sample/descriptor/command workspace.
Quest reported eight workspace reuses and 8/8 image returns, with average live
admission of 0.389 ms. The converted RGBA image and external import are still
per-frame resources, so output pooling and renderer-fence retirement are the
next optimization gate.

Build 31 bounds the converted RGBA image/memory pool to ten and recycles only
after renderer fences retire the prior revision. A 32-frame Quest replay used
two allocations and 30 reuses, with 32/32 native image returns. The finite
`avc-qualification` loss/reorder run and a two-session server restart also
passed their bounded resource/lifecycle checks; the first frame after restart
missed its presentation deadline (exact counts recorded in internal note `M8_RESULTS.md`). The AHB import and synchronization objects remain per-frame, and the
observed images still had no acquire fence.

With the same Build 31 APK, a later AVC-lab sender admission guard waited for
clock mapping and adequate conservative target lead. One two-session rerun
decoded and returned 16/16 frames, including both first frames; a separate
96-frame replay decoded and returned 96/96 with two RGBA allocations and 94
reuses. This does not qualify controlled pressure or a long soak.

Later finite runs on the same APK exercised an intentionally late AVC frame,
three sequential server sessions, a 900-frame replay and a separate 20-second
PC→Termux competing flow. Decoder leases were balanced in all four runs; the
competing run still lost frames at the bounded assembly/handoff boundaries.
An active-video suspend attempt retained the Android process and stopped the
OpenXR session, but post-wake video was not observed before source expiry.
That lifecycle gate and the ten-minute M8-6 qualification remain open (see internal note `M8_RESULTS.md`).

Build 32 adds a separate IDR/P finite AVC source and a Quest-side reference
loss gate: after a detected lost reference, complete P frames are suppressed
until a complete IDR arrives. The server restarts the actual bitstream at an
IDR for recovery requests. Build 33 then fixes the sink's all-IDR-only
admission gate. On Quest, a 32-frame no-fault run decoded every IDR/P unit;
a separate reference-P loss recovered with an IDR and decoded 31/31 surviving
frames. A deferred-IDR run suppressed two dependent P frames and resumed at
the IDR. Build 34 also detects a completed AVC frame-ID gap: in a Quest test
with every fragment of reference frame 5 omitted, it suppressed P frame 6,
requested an IDR and decoded/returned 30/30 admitted units from frame 7 on.
Build 36 qualifies one active-video physical recenter with continued new-frame
presentation through frame 900, after fixing a raw-color probe that had
disabled live conversion on ordinary YCbCr gamut overshoot. A later 3,600-frame
single-server-session Quest run retained the app process through sleep/wake
and installed video again after resume. Real encoder, acquire-fence producer,
recovery churn and long-soak behavior remain open (recorded in internal note `M8_RESULTS.md`).

The next diagnostic build retains the 8 ms sender admission default and the
Quest's 2 ms assembly cutoff. Fixed deadline histograms replace the need for
per-fragment log history; per-frame decoder/native/GPU success messages now
sample the first two frames and every 128th frame while still logging late or
cancelled events. The final network report also bins elapsed time from the
first recovery request through completed IDR assembly (`<50`, `50–100`,
`100–250`, `>=250` ms), preserving the original request timestamp across
retries. These are diagnostics, not a new recovery policy.

The completed path deliberately converts the external-format Android image into
an owned RGBA texture before the swapchain blit. It proves remote presentation
and exact GPU-completion return, not zero-copy. Next preprepare/cache conversion
resources, exercise acquire-fence import, and qualify sustained pressure,
restart deadlines, suspend/resume and long-soak behavior.
