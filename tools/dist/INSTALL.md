# Installing SnailXR

*[Versión en español](INSTALL.es.md)*

SnailXR streams PCVR from a Linux PC to a Meta Quest over your local network. There are two parts:
the **PC side** (an AppImage, or this tarball) and the **headset app** (an APK). Neither needs Rust or the source code.

## What has been tested

SnailXR has been tested end-to-end on one reference setup:

| Part | Tested | Experimental (may not work at all) |
| --- | --- | --- |
| Headset | Meta Quest 3S | Quest 3, Quest Pro, Quest 2, other headsets |
| GPU | Intel Arc A750 | other Intel GPUs, AMD (VA-API), NVIDIA (NVENC) |
| Desktop | Hyprland (Wayland), Arch-based distribution | KDE, GNOME, other compositors, X11, other distributions |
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

Use the APK and the PC tarball of the **same release**.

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
| No desktop view in VR | `--with-capture`, then `systemctl --user restart snailxr` |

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
