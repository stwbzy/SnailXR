# Installing SnailXR

*[Versión en español](INSTALL.es.md)* · *[Interactive web guide](https://stwbzy.github.io/SnailXR/guide.html)* · *[Compatibility matrix](https://stwbzy.github.io/SnailXR/compatibility.html)*

SnailXR streams PCVR from a Linux PC to a Meta Quest (or experimental standalone OpenXR headsets) over your local network. There are two parts:
the **PC side** (an AppImage, this tarball, or the NixOS flake) and the **headset app** (an APK). Neither needs Rust or the source code on standard Linux distros.

## What has been tested

SnailXR has been tested end-to-end by the author on Intel Arc A750 + Meta Quest 3S, and community-verified on NVIDIA NVENC + Meta Quest 2:

| Part | Tested / Verified | Experimental (feedback welcome) |
| --- | --- | --- |
| Headset | Meta Quest 3S (author), Meta Quest 2 (community) | Quest 3, Quest Pro, PICO (Neo3 / 4 / 4 Ultra), Samsung Galaxy XR (Android XR), HTC Vive Focus 3 / XR Elite / Vision, Play For Dream MR, Valve Steam Frame (via Lepton), generic OpenXR Android HMDs |
| GPU | Intel Arc A750 (author), NVIDIA NVENC (community) | other Intel GPUs, AMD (VA-API), opt-in Vulkan Video |
| Desktop | Hyprland (Wayland), Arch-based distribution | KDE, GNOME, Cinnamon, Xfce, X11, Fedora, Ubuntu/Debian, Pop!_OS, Linux Mint, Xubuntu, SteamOS/Bazzite, NixOS, Void Linux (glibc) |
| Steam | native package | Flatpak Steam, Steam Snap |

Reports from other setups are welcome; include the output of `snailxr-doctor`.

## Requirements

- x86_64 Linux with glibc (the minimum version is checked by the installer for every bundled binary).
- Standard POSIX/GNU userland tools: `bash`, `awk`, `diffutils` (`cmp`), and coreutils. **No Python or `jq` is required** (including for OpenVR driver/runtime registration via `vrpathreg.sh`).
- A GPU with hardware video encoding and a Vulkan driver.
  - Intel/AMD: `libva` plus the VA-API driver (`intel-media-driver`, or the Mesa VA-API driver).
  - NVIDIA: the proprietary driver, a build that includes NVENC, and `libva` (`snail-server` dynamically links `libva.so.2` and `libva-drm.so.2`).
- PipeWire with `pipewire-pulse`, or PulseAudio, and `pactl` (for audio and microphone).
- Steam with Proton, for OpenVR games. SteamVR is not used (competing runtimes such as SteamVR, ALVR, WiVRn, and Envision are detected by `install.sh` and `snailxr-doctor`).
- PC and headset on the same local network (a wired PC and a 5 GHz or 6 GHz Wi-Fi are strongly recommended), or a USB-C data cable with `adb`.
- Optional: `libcap` / `libcap2-bin` (`setcap`/`getcap` for `--with-capture`), `procps` (`sysctl` for `--with-standable-ports`), `android-tools` / `adb` (APK install and 1-click USB cable connection), `libva-utils` (`vainfo` for encoder checks in `snailxr-doctor`), `vulkan-tools` (`vulkaninfo` for multi-GPU discovery), `notify-send` (shows the pairing code as a notification), `ffmpeg` (clips as `.mp4`).

## 1. Install the PC side

### With a window (AppImage)

Download `SnailXR_Server-<version>-x86_64.AppImage` from the
[releases page](https://github.com/stwbzy/SnailXR/releases), make it executable and open it:

```sh
chmod +x SnailXR_Server-*-x86_64.AppImage
./SnailXR_Server-*-x86_64.AppImage
```

It goes by three steps: install SnailXR for your user, give the missing permissions with one command
that you copy and paste in a terminal, and pair the headset (do section 2 first). The app never asks
for your password nor runs anything as administrator.

It installs the same as the tarball below, without the service, and adds **SnailXR Server** to the
applications menu. The AppImage can be deleted afterwards. To update, open the new one. Closing the
window leaves the server running; *This PC > Quit and stop* ends it.

**Start with the PC.** *This PC > Start with the PC* makes SnailXR Server start (without a window)
every time you log in, and the setting says how it did it: with the autostart of KDE, GNOME, Xfce and
the like (`~/.config/autostart/snailxr-hub.desktop`), or with a systemd user service
(`~/.config/systemd/user/snailxr-hub.service`) on Hyprland, Sway, niri, i3 and other window managers
that start nothing by themselves. If the session has neither, the app shows the line to add to your
window manager's configuration (it never edits those files). It starts at login, not before: the
screen capture and the sound need your session. The same from a terminal:
`snailxr-hub autostart status|enable|disable|fix-conflicts`. If you enabled `snailxr.service`, the
app offers to turn it off, as two servers cannot share the port.

- `Cannot mount AppImage`: install `fuse3`, or add `--appimage-extract-and-run`.
- The window is slow or drawn wrong: start it with `SNAILXR_HUB_RENDERER=cpu`.
- Do not use it together with `snailxr.service`: `systemctl --user disable --now snailxr`.

### With the terminal (tarball)

Download `snailxr-<version>-linux-x86_64.tar.gz` and its `.sha256` from the
[releases page](https://github.com/stwbzy/SnailXR/releases), then:

```sh
sha256sum -c snailxr-<version>-linux-x86_64.tar.gz.sha256
tar -xzf snailxr-<version>-linux-x86_64.tar.gz
cd snailxr-<version>
./install.sh --enable
```

Do **not** use `sudo`. The installer works only inside your home directory:

| What | Where |
| --- | --- |
| Programs and OpenVR runtime | `~/.local/share/snailxr/` |
| Commands `snail-server`, `snailxr-doctor`, `snailxr-zink`, `snailxr-uninstall` | `~/.local/bin/` |
| SnailXR Server in the applications menu | `~/.local/share/applications/`, `~/.local/share/icons/` |
| Service | `~/.config/systemd/user/snailxr.service` |
| OpenVR registration | `~/.config/openvr/openvrpaths.vrpath` (the previous file is saved) |

`--enable` starts the server now and at every login. If SnailXR Server's desktop autostart
(`snailxr-hub.service` or `snailxr-hub.desktop`) is already enabled, `./install.sh --enable` warns
and skips enabling `snailxr.service` so two servers do not fight over ports `39450-39452`. Without
`--enable`, start it when you want to play with `systemctl --user start snailxr`, or run
`snail-server serve` in a terminal (type `quit` or press Ctrl+C to stop). `./install.sh --help`
lists the other options.

While a headset is connected, the server makes its virtual devices the default audio output and
microphone, and restores your previous ones afterwards.

### Optional features that need root

Each one is off unless you ask for it. The installer prints the exact commands before running them
with `sudo`. You can add them later by running `~/.local/share/snailxr/current/install.sh` with the
flag.

- `--with-capture`: optional zero-overhead DRM/KMS monitor capture in VR. Installs a small helper
  in `/usr/local/libexec/snailxr/` with the `cap_sys_admin` capability (a broad capability; the
  helper only reads screen buffers and only accepts programs of your own user). On multi-user
  machines you can restrict execution to a dedicated group (`0750 root:snailxr`) with
  `tools/install_capture_helper.sh --group snailxr` and `sudo usermod -aG snailxr "$USER"`.
  **Without root or `--with-capture`**, `snail-server` automatically falls back to
  `xdg-desktop-portal` + PipeWire (DMA-BUF, with SHM fallback); set
  `SNAILXR_CAPTURE_BACKEND=portal` to force it or `kms` to require the helper.
- `--with-uinput-rule`: control the PC mouse and keyboard from VR. Adds a udev rule so that your
  session can write `/dev/uinput`. Note that any program you run can then inject input too.
- `--with-standable-ports`: recommended if you use Standable FBE. Its driver needs the fixed TCP port
  39741, which Linux may hand to any other program (Steam, for example); the trackers then do not
  start. Reserves 39741-39742 with a file in `/etc/sysctl.d/`.

### On NixOS (flake)

Do **not** install the prebuilt FHS tarball on NixOS (its binaries expect `/lib64/ld-linux-x86-64.so.2` and
the optional root flags expect mutable `/usr/local` and `/etc`). If you want to test the AppImage on NixOS,
run it through `appimage-run` (`programs.appimage.enable = true;`). For a native declarative setup, use
SnailXR's `flake.nix` and `nixosModules.default`:

```nix
# flake.nix
inputs.snailxr.url = "github:stwbzy/SnailXR";

# In your NixOS configuration modules:
inputs.snailxr.nixosModules.default
{
  services.snailxr = {
    enable = true;
    # Opens 39450/udp, 39451/tcp, 39452/udp on all interfaces; on laptops/public
    # networks leave false and open them only on your LAN interface instead.
    openFirewall = true;
    # Optional: install the desktop tray GUI (set enableUserService = false when using it):
    # enableHub = true;
    # Optional: reserve TCP 39741-39742 for Standable FBE:
    # enableStandablePorts = true;
  };
}
```

After `nixos-rebuild switch`, run once as your normal user (not root) to sync `vrclient.so` and the
OpenXR runtime into `~/.local/share/snailxr/current` (so Steam's `pressure-vessel` container can load
them and Nix garbage collection cannot break `~/.config/openvr/openvrpaths.vrpath`):

```sh
snailxr-setup-nixos
snailxr-doctor
```

Re-run `snailxr-setup-nixos` after updating the flake input so your user-local `vrclient.so` stays in sync.

### Distro & desktop notes (Arch, Fedora, Ubuntu/Pop!_OS/Mint/Xubuntu, Void, GNOME)

- **Arch Linux:** Install `libva`, `libva-utils`, `vulkan-icd-loader`, `pipewire-pulse`, `android-tools`,
  `ffmpeg`, plus your GPU driver (`intel-media-driver` + `vulkan-intel`, `mesa` + `vulkan-radeon`, or
  `nvidia-utils`) and `fuse3` if using the AppImage. If `adb devices` shows `no permissions`, install
  `android-udev`. A local `PKGBUILD` also lives in `packaging/aur/` (`makepkg -si`, then `snailxr-setup --enable`).
- **Fedora:** Install `libva`, `libva-utils`, `vulkan-loader`, `pipewire-pulseaudio`, `android-tools`,
  and `fuse3`. For H.264/HEVC VA-API hardware encoding on AMD or Intel GPUs, install the RPM Fusion
  drivers (`mesa-va-drivers-freeworld` or `intel-media-driver`). Open LAN ports via `firewalld`.
- **Ubuntu / Debian / Pop!_OS / Linux Mint / Xubuntu:** Install both `libva2` **and `libva-drm2`**
  (`snail-server` dynamically links `libva-drm.so.2`), plus `libvulkan1`, `vainfo`, `pipewire-pulse`,
  `adb`, `ffmpeg`, and your VA-API driver (`intel-media-va-driver` / `intel-media-va-driver-non-free`
  on Intel, `mesa-va-drivers` on AMD; Pop!_OS NVIDIA ISOs include NVENC out of the box, but `libva2`
  and `libva-drm2` are still required). For the AppImage, install `fuse3` (SnailXR uses the FUSE 3
  Type-2 runtime, not legacy `libfuse2`) or pass `--appimage-extract-and-run`. For USB `adb`
  permissions, install `android-sdk-platform-tools-common`. On **Linux Mint** (Cinnamon) and **Xubuntu**
  (Xfce), the system tray works natively; on X11 sessions, use `--with-capture` for desktop viewing in VR.
- **Void Linux (glibc, non-systemd):** Prebuilt releases require the **glibc** edition of Void Linux
  (Void **musl** users must build from source). Install `libva`, `libva-utils`, `vulkan-loader`,
  `pipewire`, `android-tools`, `fuse3`, `ffmpeg`, and your GPU driver (`intel-media-driver`,
  `mesa-vaapi`, or `nvidia`) via `xbps-install`. Because Void uses `runit` rather than `systemd`,
  either use the AppImage (starts via XDG autostart or WM config) or install the tarball with
  `./install.sh --no-service` and run `snail-server serve` (or wrap it in a user `runit` service).
- **GNOME (Wayland / X11):** Stock GNOME (Fedora, Arch, Debian) does not display StatusNotifierItem
  system-tray icons by default. Install the **AppIndicator and KStatusNotifierItem Support** GNOME Shell
  extension (preinstalled on Ubuntu Desktop) to see the SnailXR Server tray icon; without it, closing
  the window keeps the server running and you can reopen the window anytime from the Applications menu
  or by running `snailxr-hub`. Desktop viewing in VR works **without root** on GNOME Wayland via
  `xdg-desktop-portal-gnome` + PipeWire.

### Check the PC

```sh
snailxr-doctor
```

Every `FAIL` or `WARN` line comes with a suggested fix. (If the command is not found, use
`~/.local/bin/snailxr-doctor`.)

## 2. Install the headset app

1. **Enable developer mode** (once). Create a developer organization at
   <https://developers.meta.com/horizon/> with the Meta account of the headset, then in the Meta
   Horizon phone app open your headset's settings and turn on *Developer mode*.
2. Connect the Quest to the PC with a USB-C data cable, put the headset on and accept
   *Allow USB debugging*.
3. Download `snailxr-<version>-quest.apk` and its `.sha256` from the same release and install it,
   either with **SideQuest** (drag the APK onto the window) or with **adb** (package
   `android-tools` on Arch and Fedora, `adb` on Debian/Ubuntu):

```sh
sha256sum -c snailxr-<version>-quest.apk.sha256
adb devices
adb install -r snailxr-<version>-quest.apk
```

4. In the headset, open the app library and start **SnailXR** (look under *Unknown sources*).

If `adb devices` shows `no permissions` (or `????????????`), install Android udev rules on your PC
(`android-udev` on Arch, `android-sdk-platform-tools-common` on Ubuntu/Debian, or
`services.snailxr.enableQuestUdev = true` on NixOS), replug the USB-C cable, and re-accept the prompt
in the headset.

Use the APK and the PC tarball of the **same release**.

### Other standalone headsets (experimental — untested on real hardware)

Do **not** install `snailxr-<version>-quest.apk` on non-Meta headsets (nor vice versa). Starting with
the next release after `v0.4.1`, GitHub Releases ship two experimental APKs alongside `-quest.apk`:
**`snailxr-<version>-pico.apk`** (PICO) and **`snailxr-<version>-openxr-experimental.apk`** (unified
for Android XR / Galaxy XR, HTC Vive Focus/XR Elite/Vision, Play For Dream MR, Steam Frame via Lepton,
and generic OpenXR HMDs). You can also build any target from source right now:

```sh
tools/build_quest_apk.sh --release --headset <pico|openxr|androidxr|vive|yvr|generic|steamframe>
adb install -r apps/snail-quest/android/app/build/outputs/apk/snailxr-<target>.apk
```

- **PICO (Neo3 / PICO 4 / PICO 4 Pro / PICO 4 Ultra / Project Swan):** `--headset pico`
  (`pvr.app.type=vr`, PICO controllers + `XR_BD_body_tracking` Motion Trackers). Enable Developer Mode
  under *Settings → General → About → tap Software Version 7 times → Developer → USB Debugging*.
- **Android XR (Samsung Galaxy XR & Android XR headsets):** `--headset androidxr`
  (`libopenxr.google.so`, `PROPERTY_XR_ACTIVITY_START_MODE=FULL_SPACE_UNMANAGED`, runtime
  `android.permission.HAND_TRACKING`, Touch + `XR_KHR_generic_controller` + `XR_EXT_hand_tracking`).
- **HTC Vive standalone (Vive Focus 3 / Vive XR Elite / Vive Focus Vision):** `--headset vive`
  (`com.htc.intent.category.VRAPP`, `XR_HTC_vive_focus3_controller_interaction`).
- **Play For Dream MR / YVR 2:** `--headset yvr`
  (`com.yvr.intent.category.VR`, `XR_YVR_controller_interaction`).
- **Valve Steam Frame (via Lepton) & other Khronos OpenXR Android HMDs (Lynx R-1, Magic Leap 2):**
  `--headset steamframe` (alias for `generic`, writes `snailxr-generic.apk` with a clean Khronos
  `IMMERSIVE_HMD` manifest and `XR_KHR_generic_controller`). On Steam Frame, enable Developer Mode,
  open *Lepton Development*, forward ADB (`adb forward tcp:5555 tcp:5555 && adb connect localhost:5555`),
  and install the APK. Note that Steam Frame already ships with native 6 GHz Steam Link; a native
  SteamOS ARM64 Linux client is a separate future path.
- **Wired PCVR headsets (PlayStation VR / PSVR2, Valve Index, Bigscreen Beyond):** Not supported by
  SnailXR's streaming architecture (no standalone OS/decoder; direct DisplayPort/HDMI). On Linux,
  use **Monado** / **Envision** / **PSVR2-DriverKit**.

See `apps/snail-quest/README.md#other-headsets-experimental-apks` for per-headset capabilities and
limitations.

## 3. Connect and pair

The first time, the headset has to be paired with the PC. This stops other devices on your network
from connecting.

1. Start the server on the PC (SnailXR Server does when it opens).
2. In the headset, the SnailXR menu opens by itself when no PC is connected (later: hold the
   **right thumbstick click** for 1 second). Choose your PC under *PCs on your network*, use *Manual IP*, or
   plug in a USB-C data cable (with `adb` installed and USB debugging allowed) and click **Connect
   via USB cable** in SnailXR Server (or pick *USB cable* in the headset).
3. The headset shows *Pair with this PC* and the **PC shows a 4-digit code**: in the
   window of SnailXR Server, as a desktop
   notification, in the terminal where `snail-server serve` runs, or, with the service, in the log:

```sh
journalctl --user -u snailxr -f
```

4. Type the code in the headset. It is valid for 120 seconds and works once. After 3 wrong attempts
   pairing is locked for 60 seconds, and the wait doubles each time (up to 15 minutes).

Next time the headset connects without asking. To manage paired headsets on the PC:

```sh
snail-server pairings list
snail-server pairings forget <client_id or prefix>
snail-server pairings reset
```

**Encryption & limits of pairing:** on SnailXR `0.4.0+` (protocol `v0.31`, `TRANSPORT_AEAD_V1`),
once paired, **ChaCha20-Poly1305 AEAD** with per-session **HKDF-SHA256** keys automatically encrypts
and authenticates both the TCP control channel (`39451/tcp`: settings, desktop mouse/keyboard,
gamepad, game launches) and realtime traffic (`39452/udp` or wired USB TCP: video, audio, mic,
tracking, haptics) with a 256-packet anti-replay window and authenticated UDP roaming. However, the
**initial 4-digit pairing exchange** can still be brute-forced offline if recorded, and older peers
(`<= v0.30`) fall back to unencrypted transport. Pair on a trusted LAN or USB, and never expose
SnailXR's ports to the internet.

The menu language (English or Spanish) is the *Language* option in the menu's settings.

## 4. Firewall

If your PC has a firewall, allow these ports **from your local network only**:

| Port | Use |
| --- | --- |
| 39450/udp | discovery |
| 39451/tcp | control |
| 39452/udp | video, audio, tracking |

Replace `192.168.0.0/24` with your network (see `ip -4 route`).

ufw:

```sh
sudo ufw allow from 192.168.0.0/24 to any port 39450 proto udp
sudo ufw allow from 192.168.0.0/24 to any port 39451 proto tcp
sudo ufw allow from 192.168.0.0/24 to any port 39452 proto udp
```

firewalld (use the zone of your home network):

```sh
sudo firewall-cmd --permanent --zone=home --add-port=39450/udp --add-port=39451/tcp --add-port=39452/udp
sudo firewall-cmd --reload
```

The installer never changes the firewall.

## 5. Play

Start the server, connect the headset, and launch an OpenVR game from Steam (with Proton). Normally
**no Steam launch options are needed**. If something fails:

| Case | Launch options (game > Properties) |
| --- | --- |
| Get a runtime log to report a problem | `SNAILXR_LOG=1 %command%` |
| SteamVR keeps taking the OpenVR registration back | `VR_OVERRIDE="$HOME/.local/share/snailxr/current/openvr" %command%` |
| Legacy native Linux OpenGL VR game (Mesa Zink wrapper / diagnostics) | `snailxr-zink %command%` (or `MESA_LOADER_DRIVER_OVERRIDE=zink %command%`; prefer `-force-vulkan` or Proton/DXVK when available — see `docs/OPENGL_ZINK.md`) |

SteamVR registers itself again when it starts. To give the registration back to SnailXR:

```sh
~/.local/share/snailxr/current/install.sh --register-only
```

**Flatpak Steam** (experimental, untested): the installer also registers the runtime inside
`~/.var/app/com.valvesoftware.Steam/` and runs `flatpak override --user` so that Steam can read the
SnailXR directories. Restart Steam afterwards. `--no-flatpak-steam` skips this.

## Settings

- Server options for the service go in `~/.config/snailxr/service.env`, then
  `systemctl --user restart snailxr`. For example, on a PC with two GPUs:

```sh
SNAILXR_SERVE_ARGS=--render-node /dev/dri/renderD129
```

- Stream settings changed from the headset are stored in `~/.config/snailxr/server.conf`.
- The OBS Studio mirror plugin comes built in `obs/snailxr-source.so`. In SnailXR Server, «This PC» →
  **Install OBS plugin** copies it into native OBS and/or the OBS Flatpak (no root), or from a
  terminal: `~/.local/share/snailxr/current/bin/snailxr-hub obs install`. Restart OBS afterwards.
- The same plugin has the source «VRChat camera (SnailXR)»: VRChat's Spout camera, with no launch
  options. The button also writes the user units `snail-spout.socket` and `snail-spout.service`.
  They start `bin/snail-spout-bridge` only while OBS shows the source, and it exits by itself a
  minute later. Without systemd, run `bin/snail-spout-bridge serve` yourself.

## Troubleshooting

| Symptom | Try |
| --- | --- |
| The headset does not list the PC | same network and subnet, firewall, no "client isolation" on the router; use *Manual IP* |
| The service does not start | `journalctl --user -u snailxr -n 50`; another `snail-server` may already be running |
| `journalctl --user` shows nothing | some systems keep no user journal; run `snail-server serve` in a terminal |
| The game starts on the monitor, not in VR | `snailxr-doctor` (OpenVR runtime section), then restart the game |
| Warning about the send buffer | `sudo sysctl -w net.core.wmem_max=8388608` |
| No desktop view in VR | Verify `xdg-desktop-portal` + PipeWire (`xdg-desktop-portal-gnome`/`kde`/`hyprland`) for rootless capture, or install optional DRM/KMS capture with `--with-capture` and restart the server |

## Update

Unpack the new release and run its `./install.sh` again, then `systemctl --user restart snailxr`.
Install the new APK with `adb install -r`. Your settings and pairings are kept. If you use the capture
helper, add `--with-capture` to update it too.

## Uninstall

```sh
snailxr-uninstall          # keeps settings and paired headsets
snailxr-uninstall --purge  # deletes them too
```

It stops the service, removes what the installer added (asking before using `sudo` for the root
parts) and restores your previous OpenVR runtime. If another program changed `openvrpaths.vrpath`
after the installation, only the SnailXR entry is removed. Firewall rules you added yourself stay.

On the headset: remove SnailXR from the app library, or run
`adb uninstall io.github.stwbzy.snailxr`.
