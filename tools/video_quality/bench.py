#!/usr/bin/env python3
"""Scores the PC encoder on a clip (VQ-0, docs/plans/VIDEO_QUALITY_BITRATE_PLAN.md).

  cargo build --release -p snail-gpu --example vq_bench
  python3 tools/video_quality/scene.py snow.rgb 60 1
  python3 tools/video_quality/bench.py snow.rgb --mbps 61,93
  python3 tools/video_quality/bench.py snow.rgb --mbps 61 --env SNAILXR_ENC_QUALITY=1
  python3 tools/video_quality/bench.py snow.rgb --mbps 61 --schedule 60:90,90:61 --series

The clip is raw RGB24, both eyes side by side. Prints kB per frame, encode time
and PSNR (whole image and saturated colours only) over the second half, where
the rate control has settled. "lights dL/dC" is the error of lightness and of
colour in and around the saturated colours, in CIELAB (lower is better). PSNR is not what the eye sees: use it to compare
two settings on one clip, not to judge a picture.
"""

import argparse
import os
import subprocess
import tempfile

import numpy as np

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
TARGET = os.environ.get("CARGO_TARGET_DIR", os.path.join(ROOT, "target"))
BENCH = os.path.join(TARGET, "release", "examples", "vq_bench")
TO_RGB = "scale=in_color_matrix=bt709:in_range=tv:flags=bilinear+accurate_rnd+full_chroma_int,format=rgb24"

STEPS = np.arange(256, dtype=np.float32) / 255
LINEAR = np.where(STEPS <= 0.04045, STEPS / 12.92, ((STEPS + 0.055) / 1.055) ** 2.4).astype(np.float32)
# sRGB to XYZ, each row divided by the D65 white.
XYZ = np.array(
    [[0.43395, 0.37622, 0.18983], [0.21267, 0.71516, 0.07217], [0.01776, 0.10949, 0.87276]], np.float32
)


def psnr(error):
    return 10 * np.log10(65025 / max(float(error), 1e-9))


def lab(rgb):
    """CIELAB of an sRGB image (height, width, 3) in 0..255."""
    linear = LINEAR[np.clip(rgb, 0, 255).astype(np.uint8)]
    xyz = linear @ XYZ.T
    curve = np.where(xyz > 0.008856, np.cbrt(xyz), 7.787 * xyz + 16 / 116)
    return np.stack(
        [116 * curve[..., 1] - 16, 500 * (curve[..., 0] - curve[..., 1]), 200 * (curve[..., 1] - curve[..., 2])], -1
    )


def spread(image, radius=1):
    """Sum over a (2 * radius + 1) square around every pixel."""
    for axis in (0, 1):
        image = sum(np.roll(image, step, axis) for step in range(-radius, radius + 1))
    return image


def lights_error(wanted, seen):
    """RMS error in and around saturated colours: lightness pixel by pixel, and
    colour blurred 3x3, because the eye sees less detail in colour."""
    near = spread((wanted.max(2) - wanted.min(2) > 110).astype(np.uint8), 2) > 0
    if not near.any():
        return float("nan"), float("nan")
    error = lab(seen) - lab(wanted)
    colour = spread(error[..., 1:]) / 9
    return np.sqrt((error[..., 0][near] ** 2).mean()), np.sqrt((colour[near] ** 2).sum(-1).mean())


def unwarp(coded, eyes, ratio, shape):
    """What the headset shows of a foveated picture: every pixel of the linear
    eye, bilinear, from where the warp put it (snail-core/foveation.rs)."""

    def places(size, coded_size, centre):
        uv = (np.arange(size) + 0.5) / size
        side = np.where(uv < centre, -centre, 1 - centre)
        u = (uv - centre) / side
        at = (centre + side * u * ((2 - ratio) - (1 - ratio) * u)) * coded_size - 0.5
        at = np.clip(at, 0, coded_size - 1)
        low = np.minimum(at.astype(int), coded_size - 2)
        return low, (at - low).astype(np.float32)

    height, width = shape[0], shape[1] // 2
    out = np.empty(shape, np.float32)
    for eye, (centre_x, centre_y) in enumerate(eyes):
        half = coded.shape[1] // 2
        image = coded[:, eye * half : (eye + 1) * half].astype(np.float32)
        low, part = places(height, coded.shape[0], centre_y)
        image = image[low] * (1 - part)[:, None, None] + image[low + 1] * part[:, None, None]
        low, part = places(width, half, centre_x)
        image = image[:, low] * (1 - part)[None, :, None] + image[:, low + 1] * part[None, :, None]
        out[:, eye * width : (eye + 1) * width] = image
    return out


def middle(shape, part):
    """The middle of each eye: that part of its width and height."""
    height, width = shape[0], shape[1] // 2
    y, x = int(height * (1 - part) / 2), int(width * (1 - part) / 2)
    zone = np.zeros(shape[:2], bool)
    for eye in range(2):
        zone[y : height - y, eye * width + x : (eye + 1) * width - x] = True
    return zone


def run(clip, args, mbps):
    size = args.width * args.height * 3
    count = os.path.getsize(clip) // size
    env = dict(os.environ, **dict(pair.split("=", 1) for pair in args.env))
    if args.foveate < 1:
        env["VQ_FOVEATE"] = str(args.foveate)
    if args.eye:
        env["VQ_EYE"] = args.eye
    with tempfile.TemporaryDirectory() as scratch:
        out = os.path.join(scratch, "out.obu" if args.codec.startswith("av1") else "out.hevc")
        command = [BENCH, clip, args.width, args.height, count, out, args.codec, mbps, args.fps, args.frames]
        command += [args.schedule] if args.schedule else []
        text = subprocess.run([str(part) for part in command], env=env, check=True, capture_output=True, text=True).stdout
        rows = np.array([[float(cell) for cell in line.split(",")] for line in text.splitlines()[1:]])
        source = np.memmap(clip, np.uint8, "r")
        shape = (args.height, args.width, 3)
        extra = [float(cell) for cell in text.splitlines()[0].split(",")[6:]]
        coded = (int(extra[1]), int(extra[0]) * 2, 3)
        eyes = (extra[2:4], extra[4:6])
        coded_size = coded[0] * coded[1] * 3
        zones = [middle(shape, part) for part in (0.33, 0.5)]
        decoder = subprocess.Popen(
            ["ffmpeg", "-v", "error", "-nostdin", "-i", out, "-vf", TO_RGB, "-f", "rawvideo", "-"],
            stdout=subprocess.PIPE,
        )
        scores = {}
        for index in range(args.frames):
            frame = decoder.stdout.read(coded_size)
            if len(frame) < coded_size:
                raise SystemExit(f"the decoder stopped at frame {index}")
            if index % args.every:
                continue
            start = int(rows[index, 1]) * size
            wanted = np.asarray(source[start : start + size], np.float32).reshape(shape)
            seen = np.frombuffer(frame, np.uint8).reshape(coded)
            seen = seen.astype(np.float32) if coded == shape else unwarp(seen, eyes, args.foveate, shape)
            error = (seen - wanted) ** 2
            colours = wanted.max(2) - wanted.min(2) > 110
            scores[index] = (
                psnr(error.mean()),
                psnr(error[colours].mean()) if colours.any() else float("nan"),
                *(psnr(error[zone].mean()) for zone in zones),
                *lights_error(wanted, seen),
            )
        decoder.stdout.close()
        decoder.wait()
    return rows, scores


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("clip")
    parser.add_argument("--width", type=int, default=3200)
    parser.add_argument("--height", type=int, default=1792)
    parser.add_argument("--codec", default="av1", choices=["av1", "hevc", "av1-10", "hevc-10"])
    parser.add_argument("--mbps", default="61,93,130")
    parser.add_argument("--fps", type=int, default=72)
    parser.add_argument("--frames", type=int, default=120)
    parser.add_argument("--every", type=int, default=6, help="score one frame out of this many")
    parser.add_argument("--env", action="append", default=[], metavar="NAME=VALUE", help="encoder tuning")
    parser.add_argument("--schedule", help="frame:mbps,... changes the rate control bitrate live")
    parser.add_argument("--foveate", type=float, default=1.0, help="edge ratio (0.25-1) of a foveated picture")
    parser.add_argument("--eye", metavar="WxH", help="encoded eye, when it is not that of the clip")
    parser.add_argument("--series", action="store_true", help="also print the size of every frame")
    args = parser.parse_args()
    print("case | kB mean/p95/max | encode ms p50/p95 | compose ms | PSNR RGB | PSNR colours | middle third | middle half"
          " | lights dL | lights dC | keyframes")
    for mbps in args.mbps.split(","):
        rows, scores = run(args.clip, args, mbps)
        half = args.frames // 2
        settled = rows[half:]
        kb = settled[:, 3] / 1000
        late = [score for index, score in scores.items() if index >= half]
        name = " ".join([args.codec, f"{mbps}M", *args.env, args.schedule or "", args.eye or "", f"foveate={args.foveate}" if args.foveate < 1 else ""]).strip()
        print(
            f"{name} | {kb.mean():.0f}/{np.percentile(kb, 95):.0f}/{kb.max():.0f}"
            f" | {np.percentile(settled[:, 4], 50):.1f}/{np.percentile(settled[:, 4], 95):.1f}"
            f" | {np.percentile(settled[:, 5], 50):.2f}"
            f" | {' | '.join(f'{value:.2f}' for value in np.mean(late, 0))}"
            f" | {int(rows[:, 2].sum())}",
            flush=True,
        )
        if args.series:
            print("  kB:", " ".join(f"{size / 1000:.0f}" for size in rows[:, 3]))


if __name__ == "__main__":
    main()
