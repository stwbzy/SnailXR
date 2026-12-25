#!/usr/bin/env python3
"""Turns BVH clips of the CMU motion base (Hahne's conversion) into body-lab
recordings: head and hands as the headset would see them (`x.rec`) and the
real joints next to them (`x.truth.csv`).

    bvh2rec.py OUT_DIR CLIP.bvh...

The clips stay out of the repository; see labs/body-lab/README.md.
"""

import pathlib
import sys

import numpy as np

UNIT_M = 0.056444  # metres per BVH unit
EYE, C1_DOWN, C1_BACK, ANKLE = 0.936, 0.046, 0.040, 0.039  # skeleton.rs


def parse(path):
    joints, stack, frames, step = [], [], [], 1 / 120
    lines = iter(path.read_text().splitlines())
    for line in lines:
        w = line.split()
        if not w:
            continue
        if w[0] in ("ROOT", "JOINT"):
            joints.append([w[1], stack[-1] if stack else -1, None, []])
            stack.append(len(joints) - 1)
        elif w[0] == "End":
            joints.append([joints[stack[-1]][0] + "End", stack[-1], None, []])
            stack.append(len(joints) - 1)
        elif w[0] == "OFFSET":
            joints[stack[-1]][2] = np.array([float(x) for x in w[1:4]])
        elif w[0] == "CHANNELS":
            joints[stack[-1]][3] = w[2:]
        elif w[0] == "}":
            stack.pop()
        elif w[0] == "Frame":
            step = float(w[2])
        elif stack == [] and w[0][0] in "-.0123456789":
            frames.append([float(x) for x in w])
    return joints, np.array(frames), step


def axis_rotation(axis, deg):
    a = np.radians(deg)
    c, s = np.cos(a), np.sin(a)
    m = np.zeros((len(deg), 3, 3))
    i = "XYZ".index(axis)
    j, k = (i + 1) % 3, (i + 2) % 3
    m[:, i, i] = 1
    m[:, j, j] = m[:, k, k] = c
    m[:, k, j], m[:, j, k] = s, -s
    return m


def solve(joints, frames):
    n, pos, rot, at = len(frames), {}, {}, 0
    order = []
    for name, parent, offset, channels in joints:
        p = np.tile(offset, (n, 1))
        r = np.tile(np.eye(3), (n, 1, 1))
        for ch in channels:
            v = frames[:, at]
            at += 1
            if ch.endswith("position"):
                p[:, "XYZ".index(ch[0])] = v
            else:
                r = r @ axis_rotation(ch[0], v)
        if parent >= 0:
            up = order[parent]
            p = pos[up] + np.einsum("nij,nj->ni", rot[up], p)
            r = rot[up] @ r
        pos[name], rot[name] = p, r
        order.append(name)
    # BVH faces +Z, SnailXR -Z: half a turn about Y.
    half = np.diag([-1.0, 1.0, -1.0])
    return (
        {k: v @ half * UNIT_M for k, v in pos.items()},
        {k: half @ v @ half for k, v in rot.items()},
    )


def quat(m):
    q = np.empty((len(m), 4))
    q[:, 3] = np.sqrt(np.maximum(0, 1 + m[:, 0, 0] + m[:, 1, 1] + m[:, 2, 2])) / 2
    for i in range(3):
        j, k = (i + 1) % 3, (i + 2) % 3
        q[:, i] = np.sqrt(np.maximum(0, 1 + m[:, i, i] - m[:, j, j] - m[:, k, k])) / 2
        q[:, i] = np.copysign(q[:, i], m[:, k, j] - m[:, j, k])
    return q / np.linalg.norm(q, axis=1, keepdims=True)


def convert(path, out):
    joints, frames, step = parse(path)
    pos, rot = solve(joints, frames)
    # Frame 0 is the T-pose: the height comes from it.
    height = (pos["Head"][0, 1] - pos["LeftFoot"][0, 1]) / (EYE - C1_DOWN - ANKLE)
    pos = {k: v[1:] for k, v in pos.items()}
    rot = {k: v[1:] for k, v in rot.items()}
    ankles = np.minimum(pos["LeftFoot"][:, 1], pos["RightFoot"][:, 1])
    floor = np.percentile(ankles, 10) - ANKLE * height
    for v in pos.values():
        v[:, 1] -= floor
    head = rot["Head"]
    upright = pos["Head"][:, 1] > np.percentile(pos["Head"][:, 1], 95) - 0.06
    tilt = np.median(np.arcsin(-head[upright][:, 1, 2]))
    head = head @ axis_rotation("X", np.full(len(head), np.degrees(-0.05 - tilt)))
    eyes = pos["Head"] + head @ np.array([0, C1_DOWN * height, -C1_BACK * height])
    eye_height = np.percentile(eyes[:, 1], 95)
    cal = eye_height / EYE
    grip = axis_rotation("X", np.full(1, -35.0))[0]
    yaw = np.arctan2(head[0, 0, 2], head[0, 2, 2])
    rec = [
        "# snail-body recording v1",
        f"# {path.stem}, CMU motion base",
        f"#! config 8 {cal:.4f} 0.5 1 auto",
        f"#! calibration {cal:.4f} 0 {yaw:.4f} {eyes[0, 0]:.4f} {eyes[0, 1]:.4f} {eyes[0, 2]:.4f}",
    ]
    hands = []
    for side, sign in (("Left", -1.0), ("Right", 1.0)):
        p = pos[side + "Hand"]
        fore = p - pos[side + "ForeArm"]
        fore /= np.linalg.norm(fore, axis=1, keepdims=True)
        # A controller held along the forearm, thumb side up.
        z = -fore
        thumb = pos[side + "Arm"] - pos[side + "ForeArm"]
        x = np.cross(thumb, z)
        x /= np.linalg.norm(x, axis=1, keepdims=True) + 1e-9
        hands.append((p + fore * 0.06, np.stack([x, np.cross(z, x), z], axis=2) @ grip))
    poses = [(eyes, quat(head))] + [(p, quat(r)) for p, r in hands]
    for i in range(len(eyes)):
        cells = [f"{i * step:.5f}"]
        for p, q in poses:
            cells.append(",".join(f"{v:.5f}" for v in (*p[i], *q[i])))
        rec.append(";".join(cells))
    (out / f"{path.stem}.rec").write_text("\n".join(rec) + "\n")
    cols, names = [np.arange(len(eyes)) * step], ["t"]
    truth = {
        "waist": (pos["LeftUpLeg"] + pos["RightUpLeg"]) / 2,
        "neck": pos["Neck"],
        "left_knee": pos["LeftLeg"],
        "right_knee": pos["RightLeg"],
        "left_foot": pos["LeftFoot"],
        "right_foot": pos["RightFoot"],
        "left_toe": pos["LeftToeBase"],
        "right_toe": pos["RightToeBase"],
    }
    for name, p in truth.items():
        cols += [p[:, 0], p[:, 1], p[:, 2]]
        names += [f"{name}_{a}" for a in "xyz"]
    # The direction the feet pointed in the T-pose, flat on the floor.
    for side in ("Left", "Right"):
        f = -(rot[side + "Foot"][:, :, 2])
        cols.append(np.degrees(np.arcsin(np.clip(f[:, 1], -1, 1))))
        names.append(f"{side.lower()}_pitch")
    np.savetxt(
        out / f"{path.stem}.truth.csv",
        np.stack(cols, 1),
        delimiter=",",
        header=",".join(names),
        comments="",
        fmt="%.4f",
    )
    return height, cal, len(eyes) * step


def main():
    out = pathlib.Path(sys.argv[1])
    out.mkdir(parents=True, exist_ok=True)
    for name in sys.argv[2:]:
        height, cal, secs = convert(pathlib.Path(name), out)
        print(f"{pathlib.Path(name).stem}: {height:.2f} m (calibrated {cal:.2f}), {secs:.1f} s")


if __name__ == "__main__":
    main()
