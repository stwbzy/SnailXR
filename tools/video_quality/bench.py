#!/usr/bin/env python3
"""Scores the PC encoder on a clip (VQ-0, docs/plans/VIDEO_QUALITY_BITRATE_PLAN.md).

  cargo build --release -p snail-gpu --example vq_bench
  python3 tools/video_quality/scene.py snow.rgb 60 1
  python3 tools/video_quality/bench.py snow.rgb --mbps 61,93
  python3 tools/video_quality/bench.py snow.rgb --mbps 61 --env SNAILXR_ENC_QUALITY=1
  python3 tools/video_quality/bench.py snow.rgb --mbps 61 --schedule 60:90,90:61 --series

The clip is raw RGB24, both eyes side by side. Prints kB per frame, encode time
and PSNR (whole image and saturated colours only) over the second half, where
the rate control has settled. PSNR is not what the eye sees: use it to compare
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


def psnr(error):
    return 10 * np.log10(65025 / max(float(error), 1e-9))


def run(clip, args, mbps):
    size = args.width * args.height * 3
    count = os.path.getsize(clip) // size
    env = dict(os.environ, **dict(pair.split("=", 1) for pair in args.env))
    with tempfile.TemporaryDirectory() as scratch:
        out = os.path.join(scratch, "out.obu" if args.codec == "av1" else "out.hevc")
        command = [BENCH, clip, args.width, args.height, count, out, args.codec, mbps, args.fps, args.frames]
        command += [args.schedule] if args.schedule else []
        text = subprocess.run([str(part) for part in command], env=env, check=True, capture_output=True, text=True).stdout
        rows = np.array([[float(cell) for cell in line.split(",")] for line in text.splitlines()[1:]])
        source = np.memmap(clip, np.uint8, "r")
        decoder = subprocess.Popen(
            ["ffmpeg", "-v", "error", "-nostdin", "-i", out, "-vf", TO_RGB, "-f", "rawvideo", "-"],
            stdout=subprocess.PIPE,
        )
        scores = {}
        for index in range(args.frames):
            frame = decoder.stdout.read(size)
            if len(frame) < size:
                raise SystemExit(f"the decoder stopped at frame {index}")
            if index % args.every:
                continue
            start = int(rows[index, 1]) * size
            wanted = np.asarray(source[start : start + size], np.float32).reshape(-1, 3)
            error = (np.frombuffer(frame, np.uint8).reshape(-1, 3) - wanted) ** 2
            colours = wanted.max(1) - wanted.min(1) > 110
            scores[index] = psnr(error.mean()), psnr(error[colours].mean()) if colours.any() else float("nan")
        decoder.stdout.close()
        decoder.wait()
    return rows, scores


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("clip")
    parser.add_argument("--width", type=int, default=3200)
    parser.add_argument("--height", type=int, default=1792)
    parser.add_argument("--codec", default="av1", choices=["av1", "hevc"])
    parser.add_argument("--mbps", default="61,93,130")
    parser.add_argument("--fps", type=int, default=72)
    parser.add_argument("--frames", type=int, default=120)
    parser.add_argument("--every", type=int, default=6, help="score one frame out of this many")
    parser.add_argument("--env", action="append", default=[], metavar="NAME=VALUE", help="encoder tuning")
    parser.add_argument("--schedule", help="frame:mbps,... changes the rate control bitrate live")
    parser.add_argument("--series", action="store_true", help="also print the size of every frame")
    args = parser.parse_args()
    print("case | kB mean/p95/max | encode ms p50/p95 | PSNR RGB | PSNR colours | keyframes")
    for mbps in args.mbps.split(","):
        rows, scores = run(args.clip, args, mbps)
        half = args.frames // 2
        settled = rows[half:]
        kb = settled[:, 3] / 1000
        late = [score for index, score in scores.items() if index >= half]
        name = " ".join([args.codec, f"{mbps}M", *args.env, args.schedule or ""]).strip()
        print(
            f"{name} | {kb.mean():.0f}/{np.percentile(kb, 95):.0f}/{kb.max():.0f}"
            f" | {np.percentile(settled[:, 4], 50):.1f}/{np.percentile(settled[:, 4], 95):.1f}"
            f" | {np.mean([s[0] for s in late]):.2f} | {np.mean([s[1] for s in late]):.2f}"
            f" | {int(rows[:, 2].sum())}",
            flush=True,
        )
        if args.series:
            print("  kB:", " ".join(f"{size / 1000:.0f}" for size in rows[:, 3]))


if __name__ == "__main__":
    main()
