#!/usr/bin/env python3
"""C0 of docs/plans/COLOR_10BIT_QUALITY_PLAN.md: how much colour does the
stream lose at 8 bits, and how much does 10 bits give back?

Renders a synthetic side-by-side scene that VR games make hard (dark ramp,
sky gradient, dim room with a soft light, coloured text and a skin ramp),
quantised to 8-bit RGB like a game's eye texture, with a slow pan so the
encoder works on P-frames. Each variant converts it to YUV 4:2:0 BT.709
limited range (NV12 or P010), optionally encodes it, decodes it back to
16-bit RGB and compares it with the source:

  conv8 / conv10        conversion only, no codec (loss P1 of the plan)
  hevc8 / hevc10        VA-API HEVC Main / Main10       (with --encoder vaapi)
  av1-8 / av1-10        VA-API AV1 8 / 10 bit
  (--encoder sw uses libx265 / libsvtav1 instead: no GPU, for dry runs)

Metrics, on the last second, every 8th frame:
  lfe      mean low-frequency error (16x16 box of out-src, 8-bit levels) in
           the smooth regions: banding steps and tint shifts, not grain
  lfe_p99  its 99th percentile: the worst bands
  de00     mean CIEDE2000 in the smooth regions / in the text region
  dark_db  PSNR of luma where the source is darker than 20 %
  mbps     real bitrate; enc_fps encoder speed (wall clock, whole run)

The VA-API run uses the GPU's encoder: do not run it while a SnailXR
stream or VRChat is live unless that is intended.

  python3 tools/color_depth_bench.py --encoder vaapi --bitrates 29 50 \
      --json /tmp/c0.json --crops /tmp/c0_crops
"""

import argparse
import json
import math
import os
import subprocess
import sys
import time

import numpy as np

EYE_W, EYE_H = 1600, 1792
FPS = 72
FRAMES = 144
BOX = 16


# ---------------------------------------------------------------- scene

def srgb_encode(c):
    c = np.clip(c, 0.0, 1.0)
    return np.where(c <= 0.0031308, c * 12.92, 1.055 * np.power(c, 1 / 2.4) - 0.055)


def srgb_decode(s):
    s = np.clip(s, 0.0, 1.0)
    return np.where(s <= 0.04045, s / 12.92, np.power((s + 0.055) / 1.055, 2.4))


class Scene:
    """One eye, four quadrants; regions masks are fixed (the pan is small)."""

    def __init__(self, w=EYE_W, h=EYE_H):
        self.w, self.h = w, h
        self.hw, self.hh = w // 2, h // 2
        smooth = np.zeros((h, w), bool)
        margin = 24
        smooth[margin:self.hh - margin, margin:self.hw - margin] = True
        smooth[margin:self.hh - margin, self.hw + margin:w - margin] = True
        smooth[self.hh + margin:h - margin, margin:self.hw - margin] = True
        text = np.zeros((h, w), bool)
        text[self.hh + margin:h - margin, self.hw + margin:w - margin] = True
        self.smooth, self.text = smooth, text

    def frame(self, t, shift=0.0):
        """sRGB float image (h, w, 3) for frame t."""
        w, h, hw, hh = self.w, self.h, self.hw, self.hh
        pan = 0.5 * t + shift
        y, x = np.mgrid[0:h, 0:w].astype(np.float64)
        x = x + pan
        img = np.zeros((h, w, 3))

        # Top-left: dark grey ramp 0..20 % (sRGB), a little vertical drift.
        q = (slice(0, hh), slice(0, hw))
        v = 0.20 * ((x[q] % hw) / hw) + 0.01 * (y[q] / hh)
        img[q] = v[..., None]

        # Top-right: sky, deep blue to pale cyan, with a faint sun glow.
        q = (slice(0, hh), slice(hw, w))
        ty = y[q] / hh
        top = np.array([0.08, 0.16, 0.36])
        bottom = np.array([0.66, 0.78, 0.90])
        sky = top + (bottom - top) * ty[..., None]
        dx = (x[q] - (hw + 0.7 * hw)) / hw
        dy = (y[q] - 0.75 * hh) / hh
        glow = 0.10 * np.exp(-(dx * dx + dy * dy) * 6.0)
        img[q] = np.clip(sky + glow[..., None] * np.array([1.0, 0.9, 0.6]), 0, 1)

        # Bottom-left: dim room lit by a soft warm spot (linear light falloff).
        q = (slice(hh, h), slice(0, hw))
        dx = (x[q] - 0.45 * hw) / hw
        dy = (y[q] - 1.4 * hh) / hh
        lin = 0.0008 + 0.09 * np.exp(-(dx * dx + dy * dy) * 3.0)
        img[q] = srgb_encode(lin[..., None] * np.array([1.0, 0.82, 0.62]))

        # Bottom-right: coloured strokes on dark grey + a skin ramp.
        q = (slice(hh, h), slice(hw, w))
        xx, yy = x[q] - hw, y[q] - hh
        base = np.full(xx.shape + (3,), 0.12)
        colours = [(0.9, 0.1, 0.1), (0.15, 0.3, 0.95), (0.1, 0.8, 0.2), (0.95, 0.85, 0.1)]
        for i, col in enumerate(colours):
            band = (yy > 40 + i * 90) & (yy < 110 + i * 90)
            strokes = ((xx.astype(int) // 3) % 9 < 2) & band
            base[strokes] = col
        skin_top, skin_bottom = np.array([0.98, 0.84, 0.74]), np.array([0.55, 0.36, 0.28])
        ramp = (yy > 440) & (yy < hh - 40)
        t_skin = np.clip((xx - 40) / (hw - 80), 0, 1)
        skin = skin_top + (skin_bottom - skin_top) * t_skin[..., None]
        base[ramp] = skin[ramp]
        img[q] = base
        return img

    def sbs_rgb24(self, t):
        left = self.frame(t)
        right = self.frame(t, shift=6.0)
        sbs = np.concatenate([left, right], axis=1)
        return np.round(sbs * 255.0).astype(np.uint8)


# ---------------------------------------------------------------- metrics

def srgb_to_lab(rgb):
    lin = srgb_decode(rgb)
    m = np.array([[0.4124564, 0.3575761, 0.1804375],
                  [0.2126729, 0.7151522, 0.0721750],
                  [0.0193339, 0.1191920, 0.9503041]])
    xyz = lin @ m.T / np.array([0.95047, 1.0, 1.08883])
    f = np.where(xyz > (6 / 29) ** 3, np.cbrt(xyz), xyz / (3 * (6 / 29) ** 2) + 4 / 29)
    return np.stack([116 * f[..., 1] - 16, 500 * (f[..., 0] - f[..., 1]),
                     200 * (f[..., 1] - f[..., 2])], -1)


def ciede2000(lab1, lab2):
    l1, a1, b1 = lab1[..., 0], lab1[..., 1], lab1[..., 2]
    l2, a2, b2 = lab2[..., 0], lab2[..., 1], lab2[..., 2]
    c1, c2 = np.hypot(a1, b1), np.hypot(a2, b2)
    cm = (c1 + c2) / 2
    g = 0.5 * (1 - np.sqrt(cm ** 7 / (cm ** 7 + 25.0 ** 7)))
    a1p, a2p = (1 + g) * a1, (1 + g) * a2
    c1p, c2p = np.hypot(a1p, b1), np.hypot(a2p, b2)
    h1p = np.degrees(np.arctan2(b1, a1p)) % 360
    h2p = np.degrees(np.arctan2(b2, a2p)) % 360
    dlp, dcp = l2 - l1, c2p - c1p
    dh = h2p - h1p
    dh = np.where(dh > 180, dh - 360, np.where(dh < -180, dh + 360, dh))
    dh = np.where(c1p * c2p == 0, 0, dh)
    dhp = 2 * np.sqrt(c1p * c2p) * np.sin(np.radians(dh / 2))
    lpm, cpm = (l1 + l2) / 2, (c1p + c2p) / 2
    hs = h1p + h2p
    hpm = np.where(c1p * c2p == 0, hs,
                   np.where(np.abs(h1p - h2p) <= 180, hs / 2,
                            np.where(hs < 360, (hs + 360) / 2, (hs - 360) / 2)))
    t = (1 - 0.17 * np.cos(np.radians(hpm - 30)) + 0.24 * np.cos(np.radians(2 * hpm))
         + 0.32 * np.cos(np.radians(3 * hpm + 6)) - 0.20 * np.cos(np.radians(4 * hpm - 63)))
    dtheta = 30 * np.exp(-(((hpm - 275) / 25) ** 2))
    rc = 2 * np.sqrt(cpm ** 7 / (cpm ** 7 + 25.0 ** 7))
    sl = 1 + 0.015 * (lpm - 50) ** 2 / np.sqrt(20 + (lpm - 50) ** 2)
    sc, sh = 1 + 0.045 * cpm, 1 + 0.015 * cpm * t
    rt = -np.sin(np.radians(2 * dtheta)) * rc
    return np.sqrt((dlp / sl) ** 2 + (dcp / sc) ** 2 + (dhp / sh) ** 2
                   + rt * (dcp / sc) * (dhp / sh))


def box_mean(img, k=BOX):
    """Mean over non-overlapping k x k blocks (h, w, c) -> (h/k, w/k, c)."""
    h, w = img.shape[0] // k * k, img.shape[1] // k * k
    v = img[:h, :w].reshape(h // k, k, w // k, k, -1)
    return v.mean(axis=(1, 3))


def frame_metrics(src8, out16, scene):
    """src8: uint8 SBS (h, 2w, 3); out16: uint16 SBS. Left eye only."""
    w = scene.w
    src = src8[:, :w].astype(np.float64) / 255.0
    out = out16[:, :w].astype(np.float64) / 65535.0
    smooth = scene.smooth
    err = (out - src) * 255.0
    lf = np.abs(box_mean(err)).max(axis=-1)
    lf_mask = box_mean(smooth[..., None].astype(np.float64))[..., 0] > 0.999
    lfe = lf[lf_mask]
    de = ciede2000(srgb_to_lab(src), srgb_to_lab(out))
    y_src = src @ np.array([0.2126, 0.7152, 0.0722])
    y_out = out @ np.array([0.2126, 0.7152, 0.0722])
    dark = y_src < 0.20
    mse = np.mean((y_out[dark] - y_src[dark]) ** 2)
    return {
        "lfe": float(lfe.mean()),
        "lfe_p99": float(np.percentile(lfe, 99)),
        "de00_smooth": float(de[smooth].mean()),
        "de00_text": float(de[scene.text].mean()),
        "dark_db": float(10 * math.log10(1.0 / max(mse, 1e-12))),
    }


# ---------------------------------------------------------------- pipeline

def to_yuv_filter(bits):
    fmt = "p010le" if bits == 10 else "nv12"
    return f"scale=out_color_matrix=bt709:out_range=tv,format={fmt}"


def from_yuv_filter():
    return "scale=in_color_matrix=bt709:in_range=tv,format=rgb48le"


def variants(encoder, bitrates):
    out = [("conv8", 8, None, None), ("conv10", 10, None, None)]
    for mbps in bitrates:
        for codec in ("hevc", "av1"):
            for bits in (8, 10):
                name = f"{codec}{bits}" if codec == "hevc" else f"av1-{bits}"
                out.append((f"{name}@{mbps}", bits, codec, mbps))
    return out


def encode_args(encoder, codec, bits, mbps, device):
    rate = [f"-b:v", f"{mbps}M", "-maxrate", f"{mbps * 1.25:.1f}M",
            "-bufsize", f"{mbps}M", "-g", "288", "-bf", "0"]
    colour = ["-color_primaries", "bt709", "-color_trc", "bt709",
              "-colorspace", "bt709", "-color_range", "tv"]
    if encoder == "vaapi":
        vf = to_yuv_filter(bits) + ",hwupload"
        pre = ["-vaapi_device", device]
        if codec == "hevc":
            c = ["-c:v", "hevc_vaapi", "-profile:v", "main10" if bits == 10 else "main",
                 "-rc_mode", "VBR", "-low_power", "1"]
        else:
            c = ["-c:v", "av1_vaapi", "-rc_mode", "VBR", "-low_power", "1"]
        return pre, vf, c + rate + colour
    vf = to_yuv_filter(bits).replace("nv12", "yuv420p").replace("p010le", "yuv420p10le")
    if codec == "hevc":
        c = ["-c:v", "libx265", "-preset", "ultrafast", "-tune", "zerolatency",
             "-x265-params", "log-level=error"]
    else:
        c = ["-c:v", "libsvtav1", "-preset", "12"]
    return [], vf, c + rate + colour


def run_variant(scene, frames, name, bits, codec, mbps, encoder, device, workdir):
    h, w2 = EYE_H, 2 * EYE_W
    raw_in = ["-f", "rawvideo", "-pix_fmt", "rgb24", "-s", f"{w2}x{h}", "-r", str(FPS), "-i", "-"]
    started = time.monotonic()
    if codec is None:
        cmd = (["ffmpeg", "-hide_banner", "-loglevel", "error"] + raw_in
               + ["-vf", to_yuv_filter(bits) + "," + from_yuv_filter(),
                  "-f", "rawvideo", "-pix_fmt", "rgb48le", "-"])
        decoded_path = None
    else:
        ext = "hevc" if codec == "hevc" else "ivf"
        decoded_path = os.path.join(workdir, f"{name.replace('@', '_')}.{ext}")
        pre, vf, cargs = encode_args(encoder, codec, bits, mbps, device)
        cmd = (["ffmpeg", "-hide_banner", "-loglevel", "error", "-y"] + pre + raw_in
               + ["-vf", vf] + cargs + [decoded_path])
    proc = subprocess.Popen(cmd, stdin=subprocess.PIPE,
                            stdout=subprocess.PIPE if codec is None else subprocess.DEVNULL)
    sampled = {}
    frame_bytes = h * w2 * 3 * 2
    import threading

    outputs = []

    def reader():
        for i in range(len(frames)):
            buf = proc.stdout.read(frame_bytes)
            if len(buf) < frame_bytes:
                break
            if i in wanted:
                outputs.append((i, np.frombuffer(buf, np.uint16).reshape(h, w2, 3).copy()))

    wanted = set(range(FRAMES - FPS, FRAMES, 8))
    thread = None
    if codec is None:
        thread = threading.Thread(target=reader)
        thread.start()
    for f in frames:
        proc.stdin.write(f.tobytes())
    proc.stdin.close()
    if thread:
        thread.join()
    if proc.wait() != 0:
        raise RuntimeError(f"{name}: ffmpeg failed: {' '.join(cmd)}")
    elapsed = time.monotonic() - started
    result = {"variant": name, "bits": bits, "codec": codec or "none", "target_mbps": mbps}
    if codec is not None:
        size = os.path.getsize(decoded_path)
        result["mbps"] = size * 8 / (len(frames) / FPS) / 1e6
        result["enc_fps"] = len(frames) / elapsed
        dec = subprocess.Popen(
            ["ffmpeg", "-hide_banner", "-loglevel", "error", "-i", decoded_path,
             "-vf", from_yuv_filter(), "-f", "rawvideo", "-pix_fmt", "rgb48le", "-"],
            stdout=subprocess.PIPE)
        for i in range(len(frames)):
            buf = dec.stdout.read(frame_bytes)
            if len(buf) < frame_bytes:
                break
            if i in wanted:
                outputs.append((i, np.frombuffer(buf, np.uint16).reshape(h, w2, 3).copy()))
        dec.stdout.close()
        dec.wait()
    metrics = [frame_metrics(frames[i], out, scene) for i, out in outputs]
    for key in metrics[0]:
        result[key] = float(np.mean([m[key] for m in metrics]))
    result["_last"] = outputs[-1]
    return result


def save_crops(result, frames, crop_dir, scene):
    """PNG crops (16-bit) of the last sampled frame: source and output."""
    os.makedirs(crop_dir, exist_ok=True)
    i, out = result["_last"]
    boxes = {"ramp": (0, 0), "sky": (0, scene.hw), "room": (scene.hh, 0), "text": (scene.hh, scene.hw)}
    for label, (y0, x0) in boxes.items():
        sl = (slice(y0 + 200, y0 + 600), slice(x0 + 150, x0 + 650))
        for kind, img, fmt in (("src", frames[i], "rgb24"), (result["variant"], out, "rgb48le")):
            path = os.path.join(crop_dir, f"{label}_{kind.replace('@', '_')}.png")
            if kind == "src" and os.path.exists(path):
                continue
            crop = np.ascontiguousarray(img[sl])
            subprocess.run(
                ["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-f", "rawvideo",
                 "-pix_fmt", fmt, "-s", f"{crop.shape[1]}x{crop.shape[0]}", "-i", "-",
                 "-frames:v", "1", path],
                input=crop.tobytes(), check=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--encoder", choices=["vaapi", "sw", "none"], default="none",
                        help="none = conversion variants only (no encoder at all)")
    parser.add_argument("--bitrates", type=int, nargs="+", default=[29, 50])
    parser.add_argument("--device", default="/dev/dri/renderD128")
    parser.add_argument("--json")
    parser.add_argument("--crops", help="directory for PNG crops")
    parser.add_argument("--workdir", default=os.environ.get("TMPDIR", "/tmp"))
    parser.add_argument("--only", nargs="*", help="variant names to run (prefix match)")
    args = parser.parse_args()

    scene = Scene()
    print(f"rendering {FRAMES} frames {2 * EYE_W}x{EYE_H}...", file=sys.stderr)
    frames = [scene.sbs_rgb24(t) for t in range(FRAMES)]
    todo = variants(args.encoder, args.bitrates)
    if args.encoder == "none":
        todo = [v for v in todo if v[2] is None]
    if args.only:
        todo = [v for v in todo if any(v[0].startswith(p) for p in args.only)]
    results = []
    for name, bits, codec, mbps in todo:
        print(f"  {name}...", file=sys.stderr)
        r = run_variant(scene, frames, name, bits, codec, mbps, args.encoder, args.device,
                        args.workdir)
        if args.crops:
            save_crops(r, frames, args.crops, scene)
        r.pop("_last")
        results.append(r)

    cols = ["variant", "lfe", "lfe_p99", "de00_smooth", "de00_text", "dark_db", "mbps", "enc_fps"]
    print(" ".join(f"{c:>12}" for c in cols))
    for r in results:
        cells = []
        for c in cols:
            v = r.get(c, "")
            cells.append(f"{v:>12.3f}" if isinstance(v, float) else f"{str(v):>12}")
        print(" ".join(cells))
    if args.json:
        with open(args.json, "w") as f:
            json.dump({"encoder": args.encoder, "eye": [EYE_W, EYE_H], "fps": FPS,
                       "frames": FRAMES, "results": results}, f, indent=2)


if __name__ == "__main__":
    main()
