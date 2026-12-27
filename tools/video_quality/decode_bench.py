#!/usr/bin/env python3
"""Which codec does the headset decode sooner? (VQ-0, docs/plans/VIDEO_QUALITY_BITRATE_PLAN.md)

  cargo build --release -p snail-gpu --example vq_bench
  python3 tools/video_quality/scene.py snow.rgb 24 1
  python3 tools/video_quality/decode_bench.py encode snow.rgb streams --mbps 40,70,110,150
  python3 tools/video_quality/decode_bench.py run streams --rounds 3

With --eyes, "encode" also makes a stream per eye with half the bitrate, and
"run" plays them on two decoders at once against the single picture (D1,
docs/plans/INVESTIGACION_2026-12.md).

"encode" makes the same frames in every codec with the PC encoder. "run" builds
decode_bench.c, sends it over adb and plays the streams in turns, in one order
and then in the opposite one. The headset must be awake and SnailXR closed: a
second decoder would disturb the game and the times. Nothing is installed; the
files in /data/local/tmp are deleted at the end.
"""

import argparse
import os
import struct
import subprocess
import sys

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
TARGET = os.environ.get("CARGO_TARGET_DIR", os.path.join(ROOT, "target"))
NDK = os.environ.get("ANDROID_NDK_HOME", "/opt/android-ndk")
REMOTE = "/data/local/tmp/snail_decode_bench"
PACKAGE = "io.github.stwbzy.snailxr"
# The decoders each kind of stream is played on (names as in decode_bench.c).
DECODERS = {"av1": ["av1"], "hevc": ["hevc", "hevc-ll"]}
SKIP = 24  # the first frames: the decoder's clocks and the rate control settle


def encode(args):
    os.makedirs(args.streams, exist_ok=True)
    encode_clip(args, args.clip, args.width, "", 1)
    if not args.eyes:
        return
    clip = np.memmap(args.clip, np.uint8, "r").reshape(-1, args.height, args.width, 3)
    half = args.width // 2
    for side, eye in (("left", clip[:, :, :half]), ("right", clip[:, :, half:])):
        path = os.path.join(args.streams, "eye.rgb")
        eye.tofile(path)
        encode_clip(args, path, half, f"_{side}", 2)
        os.remove(path)


def encode_clip(args, clip, width, suffix, share):
    count = os.path.getsize(clip) // (width * args.height * 3)
    for codec in args.codecs.split(","):
        for mbps in args.mbps.split(","):
            raw = os.path.join(args.streams, "raw")
            command = [os.path.join(TARGET, "release", "examples", "vq_bench"), clip, width, args.height,
                       count, raw, codec, float(mbps) / share, 72, args.frames]
            text = subprocess.run([str(part) for part in command], check=True, capture_output=True, text=True).stdout
            sizes = [int(line.split(",")[3]) for line in text.splitlines()[1:]]
            name = f"{codec}_{mbps}_{width}x{args.height}{suffix}.au"
            with open(raw, "rb") as source, open(os.path.join(args.streams, name), "wb") as out:
                for size in sizes:
                    if codec == "av1":
                        source.read(2)  # the temporal delimiter vq_bench adds for ffmpeg
                    out.write(struct.pack("<I", size) + source.read(size))
                if source.read(1):
                    raise SystemExit("the stream is longer than its access units")
            os.remove(raw)
            print(f"{name}: {np.mean(sizes[SKIP:]) / 1000:.0f} kB per frame", flush=True)


def adb(*command, check=True):
    return subprocess.run(["adb", *command], check=check, capture_output=True, text=True).stdout


def build(folder):
    binary = os.path.join(folder, "decode_bench")
    subprocess.run([f"{NDK}/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android32-clang", "-O2", "-Wall",
                    os.path.join(HERE, "decode_bench.c"), "-o", binary, "-lmediandk", "-landroid", "-lnativewindow", "-lz"],
                   check=True)
    return binary


def run(args):
    if adb("shell", "pidof", PACKAGE, check=False).strip() and not args.force:
        sys.exit("SnailXR is open on the headset: close it first (or --force)")
    binary = build(args.streams)
    names = sorted(name for name in os.listdir(args.streams) if name.endswith(".au"))
    names.sort(key=lambda name: int(name.split("_")[1]))
    # The right eye goes with the left one.
    plays = [(decoder, name) for name in names if "_right" not in name for decoder in DECODERS[name.split("_")[0]]]
    results = {play: [] for play in plays}
    decoders = {}
    try:
        adb("shell", "mkdir", "-p", REMOTE)
        adb("push", binary, *(os.path.join(args.streams, name) for name in names), REMOTE)
        adb("shell", "chmod", "755", f"{REMOTE}/decode_bench")
        for turn in range(args.rounds):
            for decoder, name in plays if turn % 2 == 0 else plays[::-1]:
                width, height = name[:-3].split("_")[2].split("x")
                text = adb("shell", f"{REMOTE}/decode_bench", f"{REMOTE}/{name}", decoder, width, height,
                           str(args.fps), str(args.rate),
                           *([f"{REMOTE}/{name.replace('_left', '_right')}"] if "_left" in name else []))
                decoders[decoder], *lines = text.splitlines()
                rows = np.array([[float(cell) for cell in line.split(",")] for line in lines])
                results[decoder, name].append(rows[SKIP:])
    finally:
        adb("shell", "rm", "-rf", REMOTE, check=False)
    print(decoders, f"{args.fps} fps, operating rate {args.rate}")
    print("decoder, stream | kB p50 | decoded ms p50/p95/max | image ms p50/p95 | p50 of each round | lost")
    fits = {}
    for decoder, name in plays:
        rows = np.concatenate(results[decoder, name])
        lost = (rows[:, 2:] < 0).any(1)
        good = rows[~lost]
        rounds = " ".join(f"{np.median(turn[turn[:, 2] >= 0, 2]):.2f}" for turn in results[decoder, name])
        p50, p95 = np.percentile(good[:, 2:], [50, 95], axis=0)
        print(f"{decoder}, {name[:-3]} | {np.median(good[:, 1]) / 1000:.0f} | {p50[0]:.2f}/{p95[0]:.2f}/{good[:, 2].max():.2f}"
              f" | {p50[1]:.2f}/{p95[1]:.2f} | {rounds} | {lost.sum()}")
        fits.setdefault(decoder + (" x2" if "_left" in name else ""), []).append(good)
    for decoder, parts in fits.items():
        rows = np.concatenate(parts)
        slope, base = np.polyfit(rows[:, 1] / 1000, rows[:, 2], 1)
        print(f"{decoder}: decoded = {base:.2f} ms + {slope:.4f} ms x kB")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    make = commands.add_parser("encode")
    make.add_argument("clip")
    make.add_argument("streams")
    make.add_argument("--width", type=int, default=3200)
    make.add_argument("--height", type=int, default=1792)
    make.add_argument("--codecs", default="av1,hevc")
    make.add_argument("--mbps", default="40,70,110,150")
    make.add_argument("--frames", type=int, default=168)
    make.add_argument("--eyes", action="store_true", help="also one stream per eye")
    play = commands.add_parser("run")
    play.add_argument("streams")
    play.add_argument("--rounds", type=int, default=3)
    play.add_argument("--fps", type=float, default=72)
    play.add_argument("--rate", type=int, default=240, help="operating rate asked of the decoder")
    play.add_argument("--force", action="store_true", help="also with SnailXR open")
    args = parser.parse_args()
    encode(args) if args.command == "encode" else run(args)


if __name__ == "__main__":
    main()
