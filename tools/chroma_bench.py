#!/usr/bin/env python3
"""C5 of docs/plans/COLOR_10BIT_QUALITY_PLAN.md: chroma downsampling variants
of dynamic_sbs_nv12.comp, reproduced in numpy (conversion only, no codec, no
GPU). "gamma adj0" is the default shader, "linear adj1" is SNAILXR_CHROMA=sharp.
The headset sampler's chroma filter is unknown, so both upsamplings are shown.

  python3 tools/chroma_bench.py
"""

import numpy as np

import color_depth_bench as b

W = np.array([0.2126, 0.7152, 0.0722])
M = np.array([W, [-0.114572106, -0.385427894, 0.5], [0.5, -0.454152908, -0.045847092]])
Mi = np.linalg.inv(M)

def q_y(y): return np.clip(np.round(16 + 219 * y), 16, 235)
def q_c(c): return np.clip(np.round(128 + 224 * c), 16, 240)

def up(c, nearest):
    if nearest:
        return np.repeat(np.repeat(c, 2, 0), 2, 1)
    for ax in (0, 1):
        n = c.shape[ax]
        prev = np.take(c, np.r_[0, 0:n - 1], ax); nxt = np.take(c, np.r_[1:n, n - 1], ax)
        a = 0.75 * c + 0.25 * prev; z = 0.75 * c + 0.25 * nxt
        s = list(c.shape); s[ax] = 2 * n
        c = np.stack([a, z], ax + 1).reshape(s)
    return c

def convert(rgb, mean, adjust, nearest):
    h, w, _ = rgb.shape
    blk = rgb.reshape(h // 2, 2, w // 2, 2, 3)
    avg = blk.mean((1, 3)) if mean == 'gamma' else b.srgb_encode(b.srgb_decode(blk).mean((1, 3)))
    uv = (q_c(avg @ M[1:].T) - 128) / 224
    y = rgb @ W
    if adjust:
        own = np.repeat(np.repeat(uv, 2, 0), 2, 1)
        offs = own @ Mi[:, 1:].T
        lin_target = b.srgb_decode(rgb) @ W
        for _ in range(adjust):
            rec = np.clip(y[..., None] + offs, 0, 1)
            err = b.srgb_decode(rec) @ W - lin_target
            d = np.where(rec <= 0.04045, 1 / 12.92, 2.4 / 1.055 * np.power((rec + 0.055) / 1.055, 1.4))
            d = np.where((y[..., None] + offs > 0) & (y[..., None] + offs < 1), d, 0) @ W
            y = np.clip(y - err / np.maximum(d, 0.08), 0, 1)
    yq = (q_y(y) - 16) / 219
    out = np.concatenate([yq[..., None], up(uv, nearest)], -1) @ Mi.T
    return np.clip(out, 0, 1)

scene = b.Scene(800, 896)
src = np.round(scene.frame(0) * 255) / 255
def report(img):
    for nearest in (False, True):
        print(' ' + ('nearest ' if nearest else 'bilinear'))
        for mean in ('gamma', 'linear'):
            for adj in (0, 1, 2):
                o = convert(img[0], mean, adj, nearest)
                m = b.frame_metrics(np.round(img[0]*255).astype(np.uint8), np.round(o*65535).astype(np.uint16), img[1])
                lin = (b.srgb_decode(o) - b.srgb_decode(img[0])) @ W
                txt = img[1].text
                print(f"  {mean:6} adj{adj}: de00_text {m['de00_text']:.3f} de00_smooth {m['de00_smooth']:.3f} dark_db {m['dark_db']:.2f} lum_err_text {np.abs(lin[txt]).mean()*1000:.3f}")
report((src, scene))
