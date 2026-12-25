#!/usr/bin/env python3
"""Compares body-lab CSVs with the real joints written by bvh2rec.py.

    compare.py REC_DIR RUN_DIR [RUN_DIR...]
"""

import pathlib
import sys

import numpy as np

SIDES = ("left", "right")


def load(path):
    a = np.genfromtxt(path, delimiter=",", names=True, dtype=None, encoding="utf-8")
    return a


def xyz(a, name):
    return np.stack([a[f"{name}_{c}"].astype(float) for c in "xyz"], 1)


def pitch(a, side):
    n = f"{side}_foot_"
    x, y, z, w = (a[n + "q" + c].astype(float) for c in "xyzw")
    return np.degrees(np.arcsin(np.clip(-2 * (y * z - w * x), -1, 1)))


def smooth(v, n):
    k = np.ones(n) / n
    return np.apply_along_axis(lambda c: np.convolve(np.pad(c, n // 2, "edge"), k, "valid")[: len(c)], 0, v)


def speed(p, t):
    return np.gradient(smooth(p, 5), t, axis=0)


def swings(ankle, toe, t):
    """(lift-off, landing) indexes of the real foot: the toe leaves the floor."""
    v = np.linalg.norm(speed(toe, t), axis=1)
    air = v > 0.45
    out, start = [], None
    for i, a in enumerate(air):
        if a and start is None:
            start = i
        if not a and start is not None:
            if t[i] - t[start] > 0.15:
                out.append((start, i))
            start = None
    return out


def report(rec, run):
    print(f"## {run.name}")
    print("clip     cadera(m) horiz/vert  p95   rodilla  tobillo  pasos(real) altura tobillo(real) punta min/max(real) vmax cadera(real)")
    for truth in sorted(rec.glob("*.truth.csv")):
        clip = truth.name.split(".")[0]
        path = run / f"{clip}.csv"
        if not path.exists():
            continue
        a, b = load(path), np.genfromtxt(truth, delimiter=",", names=True)
        n = min(len(a), len(b))
        a, b = a[:n], b[:n]
        t = b["t"]
        ok = t > min(0.8, t[-1] * 0.3)
        hip, real = xyz(a, "waist"), xyz(b, "waist")
        flat = np.hypot(*(hip - real)[:, [0, 2]].T)[ok]
        vert = np.abs(hip[:, 1] - real[:, 1])[ok]
        knee = np.mean([np.linalg.norm(xyz(a, f"{s}_knee") - xyz(b, f"{s}_knee"), axis=1)[ok].mean() for s in SIDES])
        foot = np.mean([np.linalg.norm(xyz(a, f"{s}_foot") - xyz(b, f"{s}_foot"), axis=1)[ok].mean() for s in SIDES])
        steps = reals = 0
        top, rtop, pmin, pmax, rmin, rmax = [], [], [], [], [], []
        for s in SIDES:
            pl = a[f"{s}_foot_planted"].astype(int)
            steps += int(((np.diff(pl) == 1) & ok[1:]).sum())
            real_swings = [w for w in swings(xyz(b, f"{s}_foot"), xyz(b, f"{s}_toe"), t) if ok[w[0]]]
            reals += len(real_swings)
            y, ry = a[f"{s}_foot_y"].astype(float)[ok], b[f"{s}_foot_y"][ok]
            top.append(np.percentile(y, 99) - np.percentile(y, 5))
            rtop.append(np.percentile(ry, 99) - np.percentile(ry, 5))
            p, rp = pitch(a, s)[ok], b[f"{s}_pitch"][ok]
            pmin.append(np.percentile(p, 1)), pmax.append(np.percentile(p, 99))
            rmin.append(np.percentile(rp, 1)), rmax.append(np.percentile(rp, 99))
        vm = np.percentile(np.linalg.norm(speed(hip, t), axis=1)[ok], 99)
        rvm = np.percentile(np.linalg.norm(speed(real, t), axis=1)[ok], 99)
        print(
            f"{clip}  {flat.mean():.3f} / {vert.mean():.3f}  {np.percentile(flat, 95):.3f}/{np.percentile(vert, 95):.3f}"
            f"  {knee:.3f}  {foot:.3f}   {steps:>3} ({reals:>3})   {np.mean(top):.2f} ({np.mean(rtop):.2f})"
            f"   {np.mean(pmin):>4.0f}/{np.mean(pmax):>3.0f} ({np.mean(rmin):>4.0f}/{np.mean(rmax):>3.0f})   {vm:.2f} ({rvm:.2f})"
        )


if __name__ == "__main__":
    for d in sys.argv[2:]:
        report(pathlib.Path(sys.argv[1]), pathlib.Path(d))
