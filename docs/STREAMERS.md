# Streamers: clips and OBS mirror

*[Español](STREAMERS.es.md)*

User guide ([RFC-0010](rfcs/RFC-0010-STREAMERS-CLIPS-AND-OBS-MIRROR.md)). Everything is **off** until you turn it on.

## Clips (replay buffer)

1. In the headset, open the menu (hold the right thumbstick), select the **Streamers** bubble in the sidebar, and enable **Save clips**.
2. Pick the **length**, from 10 s to 5 min (**30 s** is recommended). Under the label you can see how much PC memory it uses (about 80 MB for 30 s at High quality).
3. You have three ways to save a clip:
   - The **Save clip** button on the same page.
   - The **Clip** drop on the watch, which appears while clips are active.
   - On the PC: `snail-server ctl clip save`, which you can bind to a hotkey (for example in Hyprland: `bind = SUPER, F9, exec, snail-server ctl clip save`).
4. Clips are saved to `~/Videos/SnailXR/SnailXR_YYYY-MM-DD_HH-MM-SS.mp4`: game video plus AAC audio when `ffmpeg` is installed. Without `ffmpeg`, they are saved as `.mov` with PCM audio.

**Options:**
- **Quality:** Normal 12, High 20, or Max 35 Mbps at 1080p60.
- **Codec:** H.264 (broadest compatibility), HEVC, or AV1 (better quality at the same bitrate, so you can use Normal quality for smaller files). Only codecs your GPU can encode are enabled in the headset.
- **Include my voice:** adds the headset microphone as a second audio track.

**What gets recorded:** the game's left eye through the **stable camera**. It smooths head shake and levels the horizon while still following quick turns. In desktop mode it pauses on purpose so your monitor is never recorded. SnailXR menus never appear.

From `snail-server serve` stdin you can also use:
- `clips on|off`
- `mirror on|off`
- `clip 30` (length in seconds)
- `clip save`
- `set clip_codec av1`
- `save` (writes settings to `server.conf`)

## OBS mirror

1. Install the plugin: in SnailXR Server, go to "This PC" → **Install OBS plugin** (or run `snailxr-hub obs install`). It works with both native and Flatpak OBS, with no root or compiler needed: releases ship the prebuilt plugin. From the repository, you can also run `tools/install_obs_plugin.sh` to build it.
2. Restart OBS and add the source: Sources → + → **SnailXR (VR view)** (or **SnailXR (vista VR)** if OBS is in Spanish).
3. In Streamers, **OBS** page, enable **OBS mirror**. Once OBS connects, you will see "OBS connected" and the frame rate on the last row.

Only OBS receives the image: no window is opened, and no camera device or PipeWire node is created. For audio, add the monitor of the `snailXR (Audio)` sink in OBS.

## VRChat camera in OBS

The same plugin provides a second source, **VRChat camera (SnailXR)** (**Cámara de VRChat (SnailXR)** in Spanish). It captures the VRChat camera without launch arguments, without PipeWire, and without the headset: you only need VRChat on Steam (Proton), either native Steam or the Flathub Flatpak.

1. Install the plugin as above. That also sets up the camera bridge: two systemd user units, `snail-spout.socket` and `snail-spout.service`.
2. Restart OBS and add the **VRChat camera (SnailXR)** source.
3. In VRChat, open the camera and enable **Spout** in its options.

Nothing runs unless OBS is actively displaying the source. When you show it, systemd starts `snail-spout-bridge`, which spawns a Spout receiver alongside the game. When you hide it, the source disconnects after 3 s and the receiver exits. A minute later the bridge exits too. The receiver only reads the texture VRChat shares over Spout: it does not open the game process, read its memory, or inject anything.

With Flatpak Steam, the bridge copies the receiver into `~/.var/app/com.valvesoftware.Steam/.cache/snailxr/spout/`, because Flatpak Steam cannot see your home directory. The frame ring lives in the Flatpak's own `/dev/shm`. No extra `flatpak override` permissions are needed.

The source properties let you pick the Spout sender, frame rate, transparency, and vertical flip. Its status line reports what is missing.

- **Check logs:** `journalctl --user -u snail-spout -f`.
- **Without systemd:** run the bridge manually with `~/.local/share/snailxr/current/bin/snail-spout-bridge serve`.
- **Uninstall:** "Remove" in the same place (or `snailxr-hub obs uninstall`) deletes the plugin and units. The SnailXR uninstaller removes them too.

**Diagnostics without OBS** (built by `tools/install_obs_plugin.sh` or `integrations/obs-snailxr/build.sh`):
`integrations/obs-snailxr/build/snailxr-mirror-probe --frames 60` prints the negotiated configuration and frame rate.
