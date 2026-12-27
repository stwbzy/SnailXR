#!/usr/bin/env python3
"""Recovering from lost frames without a keyframe (E4, docs/plans/INVESTIGACION_2026-12.md).

  cargo build --release -p snail-gpu --example vq_bench
  python3 tools/video_quality/scene.py fast.rgb 40 2.4
  python3 tools/video_quality/recovery_bench.py fast.rgb out --quest

Encodes the clip with the PC encoder, drops a few frames and recovers with a
keyframe and then from the last picture that arrived. Prints what the recovery
frame weighs and checks that what arrives decodes to the same pictures as the
stream without losses: on the PC, and with --quest on the headset's decoder too
(over adb, SnailXR closed; it installs nothing and deletes its files). `out`
keeps the .au streams, which "decode_bench.py run" can time.
"""

import argparse
import os
import statistics
import struct
import subprocess
import sys
import zlib

from decode_bench import PACKAGE, REMOTE, TARGET, adb, build

LOST = [(30, 4), (60, 4), (75, 8), (90, 6)]  # first lost frame, frames until the recovery (8: too late)
FRAMES = 110


def encode(args, name, history):
    raw = os.path.join(args.out, "raw")
    env = os.environ | {"SNAILXR_ENC_REF_HISTORY": str(history), "SNAILXR_CHROMA": "fine",
                        "VQ_LOSE": ",".join(f"{frame}:{delay}" for frame, delay in LOST)}
    count = os.path.getsize(args.clip) // (args.width * args.height * 3)
    command = [os.path.join(TARGET, "release", "examples", "vq_bench"), args.clip, args.width, args.height, count,
               raw, "av1", args.mbps, 72, FRAMES]
    text = subprocess.run([str(part) for part in command], check=True, capture_output=True, text=True, env=env).stdout
    rows = [line.split(",") for line in text.splitlines()[1:]]
    arrived = [i for i in range(FRAMES) if not any(lost <= i < lost + delay for lost, delay in LOST)]
    path = os.path.join(args.out, f"av1_{args.mbps}_{args.width}x{args.height}_{name}.au")
    with open(raw, "rb") as source, open(path, "wb") as out:
        for i in arrived:
            source.read(2)  # the temporal delimiter
            size = int(rows[i][3])
            out.write(struct.pack("<I", size) + source.read(size))
    whole = pictures(raw + ".whole", args)
    same = sum(crc == whole[i] for crc, i in zip(pictures(raw, args), arrived, strict=True))
    os.remove(raw)
    os.remove(raw + ".whole")
    sizes = [int(row[3]) / 1000 for row in rows]
    recovery = [lost + delay for lost, delay in LOST]
    print(f"{name}: p50 {statistics.median(sizes[10:]):.0f} kB, recovery " +
          " ".join(f"{sizes[i]:.0f}{' (key)' if rows[i][2] == '1' else ''}" for i in recovery) +
          f" kB, encoded in {max(float(rows[i][4]) for i in recovery):.1f} ms at most", flush=True)
    print(f"  PC decoder: {same} of {len(arrived)} pictures as without losses", flush=True)
    return path, [whole[i] for i in arrived]


def pictures(stream, args):
    """CRC of every decoded NV12 picture."""
    size = args.width * args.height * 3 // 2
    decoder = subprocess.Popen(["ffmpeg", "-v", "error", "-c:v", "libdav1d", "-i", stream, "-fps_mode", "passthrough",
                                "-f", "rawvideo", "-pix_fmt", "nv12", "-"], stdout=subprocess.PIPE)
    crcs = []
    while picture := decoder.stdout.read(size):
        crcs.append(zlib.crc32(picture))
    if decoder.wait():
        sys.exit("ffmpeg could not decode the stream")
    return crcs


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("clip")
    parser.add_argument("out")
    parser.add_argument("--width", type=int, default=3200)
    parser.add_argument("--height", type=int, default=1792)
    parser.add_argument("--mbps", type=int, default=55)
    parser.add_argument("--quest", action="store_true", help="also on the headset's decoder")
    args = parser.parse_args()
    if args.quest and adb("shell", "pidof", PACKAGE, check=False).strip():
        sys.exit("SnailXR is open on the headset: close it first")
    os.makedirs(args.out, exist_ok=True)
    streams = [encode(args, "keyframe", 0), encode(args, "history", 1)]
    if not args.quest:
        return
    try:
        adb("shell", "mkdir", "-p", REMOTE)
        adb("push", build(args.out), *(path for path, _ in streams), REMOTE)
        for path, wanted in streams:
            name = os.path.basename(path)
            text = adb("shell", "DECODE_CRC=1", f"{REMOTE}/decode_bench", f"{REMOTE}/{name}", "av1", str(args.width),
                       str(args.height), "20", "240")
            seen = [int(line.split(",")[1]) for line in text.splitlines()[1:]]
            print(f"{name}\n  headset decoder: {sum(a == b for a, b in zip(seen, wanted, strict=True))} of {len(wanted)}"
                  f" pictures as on the PC, {seen.count(-1)} never came out")
    finally:
        adb("shell", "rm", "-rf", REMOTE, check=False)


if __name__ == "__main__":
    main()
