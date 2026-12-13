//! Pre-HSAA GPU scene motion estimator and block-grid pre-dilation (HSAA-4).
//!
//! Pure Rust compiled into `crates/snail-gpu/assets/hsaa.spv` alongside
//! `hsaa_cs`. Runs at reduced render-scale resolution (`l0 = output / scale`)
//! directly inside the compositor's command buffer before HSAA reconstruction,
//! with zero CPU readback and independent of whether SSW is active.

use snail_hsaa_kernel::{rgb_to_ycocg, to_perceptual, Math, MotionFrame, V3};
use spirv_std::arch::workgroup_memory_barrier_with_group_sync;
use spirv_std::glam::{UVec2, UVec3, Vec2, Vec3, Vec4};
use spirv_std::spirv;

use crate::{GpuMath, HistorySampledImage, OutputImage};

/// Penalty added to non-zero motion candidates so static/flat blocks stay locked
/// at `(0, 0)` instead of chasing sub-texel noise.
const ZERO_BIAS: f32 = 0.008;

#[inline]
fn clamp_f32(v: f32, lo: f32, hi: f32) -> f32 {
    #[allow(clippy::manual_clamp)]
    {
        v.max(lo).min(hi)
    }
}

#[inline]
fn read_motion_opt(buf: &[Vec4], bx: i32, by: i32, gw: i32, gh: i32) -> Vec4 {
    if bx >= 0 && bx < gw && by >= 0 && by < gh {
        // SAFETY: `(bx, by)` is strictly in bounds of `gw * gh`.
        unsafe { *buf.get_unchecked((by * gw + bx) as usize) }
    } else {
        Vec4::ZERO
    }
}

#[inline]
fn read_motion_clamped(buf: &[Vec4], bx: i32, by: i32, gw: u32, gh: u32) -> Vec4 {
    let cx = if bx < 0 {
        0
    } else if bx > gw as i32 - 1 {
        gw as i32 - 1
    } else {
        bx
    } as u32;
    let cy = if by < 0 {
        0
    } else if by > gh as i32 - 1 {
        gh as i32 - 1
    } else {
        by
    } as u32;
    // SAFETY: `cx < gw` and `cy < gh`, and the host allocates `gw * gh` items.
    unsafe { *buf.get_unchecked((cy * gw + cx) as usize) }
}

/// 16 cached samples of the current pyramid level for one motion block.
/// Named fields avoid local indexed arrays (which spill to scratch memory on GPU).
#[derive(Clone, Copy)]
struct CurBlock {
    c00: Vec3,
    c10: Vec3,
    c20: Vec3,
    c30: Vec3,
    c01: Vec3,
    c11: Vec3,
    c21: Vec3,
    c31: Vec3,
    c02: Vec3,
    c12: Vec3,
    c22: Vec3,
    c32: Vec3,
    c03: Vec3,
    c13: Vec3,
    c23: Vec3,
    c33: Vec3,
}

#[inline]
fn block_coords(base: f32, step: f32, limit: f32) -> Vec4 {
    Vec4::new(
        base.min(limit),
        (base + step).min(limit),
        (base + 2.0 * step).min(limit),
        (base + 3.0 * step).min(limit),
    )
}

#[inline]
fn load_cur_row(
    cur: &HistorySampledImage,
    cx: Vec4,
    cy: f32,
    inv_w: f32,
    inv_h: f32,
) -> (Vec3, Vec3, Vec3, Vec3) {
    let v = cy * inv_h;
    (
        cur.sample_by_lod(Vec2::new(cx.x * inv_w, v), 0.0)
            .truncate(),
        cur.sample_by_lod(Vec2::new(cx.y * inv_w, v), 0.0)
            .truncate(),
        cur.sample_by_lod(Vec2::new(cx.z * inv_w, v), 0.0)
            .truncate(),
        cur.sample_by_lod(Vec2::new(cx.w * inv_w, v), 0.0)
            .truncate(),
    )
}

#[inline(never)]
fn load_cur_block(
    cur: &HistorySampledImage,
    cx: Vec4,
    cy: Vec4,
    inv_w: f32,
    inv_h: f32,
) -> CurBlock {
    let (c00, c10, c20, c30) = load_cur_row(cur, cx, cy.x, inv_w, inv_h);
    let (c01, c11, c21, c31) = load_cur_row(cur, cx, cy.y, inv_w, inv_h);
    let (c02, c12, c22, c32) = load_cur_row(cur, cx, cy.z, inv_w, inv_h);
    let (c03, c13, c23, c33) = load_cur_row(cur, cx, cy.w, inv_w, inv_h);
    CurBlock {
        c00,
        c10,
        c20,
        c30,
        c01,
        c11,
        c21,
        c31,
        c02,
        c12,
        c22,
        c32,
        c03,
        c13,
        c23,
        c33,
    }
}

#[inline]
fn tap_cost(
    warp: &HistorySampledImage,
    c: Vec3,
    sx: f32,
    v_uv: f32,
    w_f: f32,
    inv_w: f32,
) -> (f32, f32) {
    if sx < 0.0 || sx > w_f {
        (0.25, 1.0)
    } else {
        let p = warp.sample_by_lod(Vec2::new(sx * inv_w, v_uv), 0.0);
        if p.w < 0.5 {
            (0.25, 1.0)
        } else {
            (
                (c.x - p.x).abs() + 0.5 * (c.y - p.y).abs() + 0.5 * (c.z - p.z).abs(),
                0.0,
            )
        }
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn row_cost(
    warp: &HistorySampledImage,
    c0: Vec3,
    c1: Vec3,
    c2: Vec3,
    c3: Vec3,
    cx: Vec4,
    cy: f32,
    w_f: f32,
    h_f: f32,
    inv_w: f32,
    inv_h: f32,
    vx: f32,
    vy: f32,
) -> (f32, f32) {
    let sy = cy - vy;
    if sy < 0.0 || sy > h_f {
        return (1.0, 4.0);
    }
    let v_uv = sy * inv_h;
    let (s0, i0) = tap_cost(warp, c0, cx.x - vx, v_uv, w_f, inv_w);
    let (s1, i1) = tap_cost(warp, c1, cx.y - vx, v_uv, w_f, inv_w);
    let (s2, i2) = tap_cost(warp, c2, cx.z - vx, v_uv, w_f, inv_w);
    let (s3, i3) = tap_cost(warp, c3, cx.w - vx, v_uv, w_f, inv_w);
    (s0 + s1 + s2 + s3, i0 + i1 + i2 + i3)
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn block_cost_and_invalid_cached(
    cur: &CurBlock,
    warp: &HistorySampledImage,
    cx: Vec4,
    cy: Vec4,
    w_f: f32,
    h_f: f32,
    inv_w: f32,
    inv_h: f32,
    vx: f32,
    vy: f32,
) -> (f32, f32) {
    let (s0, i0) = row_cost(
        warp, cur.c00, cur.c10, cur.c20, cur.c30, cx, cy.x, w_f, h_f, inv_w, inv_h, vx, vy,
    );
    let (s1, i1) = row_cost(
        warp, cur.c01, cur.c11, cur.c21, cur.c31, cx, cy.y, w_f, h_f, inv_w, inv_h, vx, vy,
    );
    let (s2, i2) = row_cost(
        warp, cur.c02, cur.c12, cur.c22, cur.c32, cx, cy.z, w_f, h_f, inv_w, inv_h, vx, vy,
    );
    let (s3, i3) = row_cost(
        warp, cur.c03, cur.c13, cur.c23, cur.c33, cx, cy.w, w_f, h_f, inv_w, inv_h, vx, vy,
    );
    (
        (s0 + s1 + s2 + s3) * (1.0 / 16.0),
        (i0 + i1 + i2 + i3) * (1.0 / 16.0),
    )
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn block_cost_cached(
    cur: &CurBlock,
    warp: &HistorySampledImage,
    cx: Vec4,
    cy: Vec4,
    w_f: f32,
    h_f: f32,
    inv_w: f32,
    inv_h: f32,
    vx: f32,
    vy: f32,
) -> f32 {
    block_cost_and_invalid_cached(cur, warp, cx, cy, w_f, h_f, inv_w, inv_h, vx, vy).0
}

#[inline]
fn same_vec2(a: Vec2, b: Vec2) -> bool {
    (a.x - b.x).abs() + (a.y - b.y).abs() < 0.01
}

/// Converts the current eye's render into `cur_l0` (YCoCg + valid alpha)
/// using a single hardware bilinear fetch clamped inside `SourceRegion`, and
/// pre-warps `prev_l0` by head rotation into `warp_l0`.
#[spirv(compute(threads(8, 8)))]
pub fn hsaa_motion_prep_cs(
    #[spirv(global_invocation_id)] id: UVec3,
    #[spirv(storage_buffer, descriptor_set = 0, binding = 0)] frame: &MotionFrame,
    #[spirv(descriptor_set = 0, binding = 1)] source: &HistorySampledImage,
    #[spirv(descriptor_set = 0, binding = 2)] prev_l0: &HistorySampledImage,
    #[spirv(descriptor_set = 0, binding = 3)] cur_l0_out: &OutputImage,
    #[spirv(descriptor_set = 0, binding = 4)] warp_l0_out: &OutputImage,
) {
    let x = id.x;
    let y = id.y;
    if x >= frame.l0_width || y >= frame.l0_height {
        return;
    }
    let px = (x as f32 + 0.5) * frame.l0_scale;
    let py = (y as f32 + 0.5) * frame.l0_scale;
    let r = frame.to_render.map(px, py);
    let cur_ycc = if r.valid {
        let rw_f = frame.to_render.to.width;
        let rh_f = frame.to_render.to.height;
        let crx = clamp_f32(r.x, 0.5, rw_f - 0.5);
        let cry = clamp_f32(r.y, 0.5, rh_f - 0.5);
        let u0 = if frame.source.step_x > 0 {
            frame.source.x0 as f32
        } else {
            (frame.source.x0 + 1) as f32
        };
        let v0 = if frame.source.step_y > 0 {
            frame.source.y0 as f32
        } else {
            (frame.source.y0 + 1) as f32
        };
        let u = (u0 + (frame.source.step_x as f32) * crx) * frame.source_inv_w;
        let v = (v0 + (frame.source.step_y as f32) * cry) * frame.source_inv_h;
        let raw = source.sample_by_lod(Vec2::new(u, v), 0.0);
        let rgb = V3::new(raw.x, raw.y, raw.z);
        let working = if frame.flags & MotionFrame::LINEAR_INPUT != 0 {
            to_perceptual::<GpuMath>(rgb)
        } else {
            rgb
        };
        let ycc = rgb_to_ycocg(working);
        Vec4::new(ycc.x, ycc.y, ycc.z, 1.0)
    } else {
        Vec4::ZERO
    };

    let mut warp_ycc = Vec4::new(cur_ycc.x, cur_ycc.y, cur_ycc.z, 0.0);
    if (frame.flags & MotionFrame::HAS_PREV != 0) && r.valid {
        let prev = frame.to_previous.map(px, py);
        if prev.valid
            && prev.x >= 0.0
            && prev.y >= 0.0
            && prev.x < frame.output_width as f32
            && prev.y < frame.output_height as f32
        {
            let inv_lw = 1.0 / (frame.l0_width as f32);
            let inv_lh = 1.0 / (frame.l0_height as f32);
            let uv = Vec2::new(
                (prev.x / frame.l0_scale) * inv_lw,
                (prev.y / frame.l0_scale) * inv_lh,
            );
            let s = prev_l0.sample_by_lod(uv, 0.0);
            if s.w >= 0.5 {
                warp_ycc = Vec4::new(s.x, s.y, s.z, 1.0);
            }
        }
    }

    // SAFETY: `(x, y)` is inside both `l0` images and unique to this thread.
    unsafe {
        cur_l0_out.write(UVec2::new(x, y), cur_ycc);
        warp_l0_out.write(UVec2::new(x, y), warp_ycc);
    }
}

/// Fused L0 → L1 → L2 2×2 box downsample using workgroup shared memory.
#[spirv(compute(threads(8, 8)))]
#[allow(clippy::too_many_arguments)]
pub fn hsaa_motion_down_cs(
    #[spirv(global_invocation_id)] id: UVec3,
    #[spirv(local_invocation_id)] lid: UVec3,
    #[spirv(storage_buffer, descriptor_set = 0, binding = 0)] frame: &MotionFrame,
    #[spirv(descriptor_set = 0, binding = 1)] cur_l0: &HistorySampledImage,
    #[spirv(descriptor_set = 0, binding = 2)] warp_l0: &HistorySampledImage,
    #[spirv(descriptor_set = 0, binding = 3)] cur_l1: &OutputImage,
    #[spirv(descriptor_set = 0, binding = 4)] warp_l1: &OutputImage,
    #[spirv(descriptor_set = 0, binding = 5)] cur_l2: &OutputImage,
    #[spirv(descriptor_set = 0, binding = 6)] warp_l2: &OutputImage,
    #[spirv(workgroup)] s_cur: &mut [Vec4; 64],
    #[spirv(workgroup)] s_warp: &mut [Vec4; 64],
) {
    let x1 = id.x;
    let y1 = id.y;
    let lidx = lid.x;
    let lidy = lid.y;
    let s_idx = (lidy * 8 + lidx) as usize & 63;

    let in_l1 = x1 < frame.l1_width && y1 < frame.l1_height;
    let (c, w) = if in_l1 {
        let uv = Vec2::new(
            (2.0 * (x1 as f32) + 1.0) / (frame.l0_width as f32),
            (2.0 * (y1 as f32) + 1.0) / (frame.l0_height as f32),
        );
        (
            cur_l0.sample_by_lod(uv, 0.0),
            warp_l0.sample_by_lod(uv, 0.0),
        )
    } else {
        (Vec4::ZERO, Vec4::ZERO)
    };
    s_cur[s_idx] = c;
    s_warp[s_idx] = w;
    if in_l1 {
        // SAFETY: `(x1, y1)` is inside both `l1` images and disjoint per thread.
        unsafe {
            cur_l1.write(UVec2::new(x1, y1), c);
            warp_l1.write(UVec2::new(x1, y1), w);
        }
    }

    workgroup_memory_barrier_with_group_sync();

    if (lidx & 1) == 0 && (lidy & 1) == 0 && in_l1 {
        let x2 = x1 >> 1;
        let y2 = y1 >> 1;
        if x2 < frame.l2_width && y2 < frame.l2_height {
            let lx1 = if x1 + 1 < frame.l1_width {
                lidx + 1
            } else {
                lidx
            };
            let ly1 = if y1 + 1 < frame.l1_height {
                lidy + 1
            } else {
                lidy
            };
            let i00 = s_idx;
            let i10 = (lidy * 8 + lx1) as usize & 63;
            let i01 = (ly1 * 8 + lidx) as usize & 63;
            let i11 = (ly1 * 8 + lx1) as usize & 63;
            let c2 = (s_cur[i00] + s_cur[i10] + s_cur[i01] + s_cur[i11]) * 0.25;
            let w2 = (s_warp[i00] + s_warp[i10] + s_warp[i01] + s_warp[i11]) * 0.25;
            // SAFETY: `(x2, y2)` is inside `l2` and unique to this even thread.
            unsafe {
                cur_l2.write(UVec2::new(x2, y2), c2);
                warp_l2.write(UVec2::new(x2, y2), w2);
            }
        }
    }
}

/// Coarse block search on level 2 (covering `±4` L2 px = `±16` L0 px).
#[spirv(compute(threads(8, 8)))]
pub fn hsaa_motion_coarse_cs(
    #[spirv(global_invocation_id)] id: UVec3,
    #[spirv(storage_buffer, descriptor_set = 0, binding = 0)] frame: &MotionFrame,
    #[spirv(descriptor_set = 0, binding = 1)] cur_l2: &HistorySampledImage,
    #[spirv(descriptor_set = 0, binding = 2)] warp_l2: &HistorySampledImage,
    #[spirv(storage_buffer, descriptor_set = 0, binding = 3)] prev_motion: &[Vec4],
    #[spirv(storage_buffer, descriptor_set = 0, binding = 4)] dst_motion: &mut [Vec4],
) {
    let bx = id.x;
    let by = id.y;
    if bx >= frame.grid_w || by >= frame.grid_h {
        return;
    }
    let idx = (by * frame.grid_w + bx) as usize;
    let w_f = frame.l2_width as f32;
    let h_f = frame.l2_height as f32;
    let inv_w = 1.0 / w_f;
    let inv_h = 1.0 / h_f;
    let cx = block_coords((bx * 2) as f32 + 0.25, 0.5, w_f - 0.5);
    let cy = block_coords((by * 2) as f32 + 0.25, 0.5, h_f - 0.5);

    let cur = load_cur_block(cur_l2, cx, cy, inv_w, inv_h);
    let zero_cost = block_cost_cached(&cur, warp_l2, cx, cy, w_f, h_f, inv_w, inv_h, 0.0, 0.0);
    if zero_cost <= ZERO_BIAS {
        // SAFETY: `idx` belongs uniquely to this thread inside the sized buffer.
        unsafe {
            *dst_motion.get_unchecked_mut(idx) = Vec4::new(0.0, 0.0, zero_cost, 0.0);
        }
        return;
    }

    let mut best_vx = 0.0f32;
    let mut best_vy = 0.0f32;
    let mut best_cost = zero_cost;

    if frame.flags & MotionFrame::HAS_TEMPORAL != 0 {
        // SAFETY: `idx < grid_w * grid_h`.
        let pm = unsafe { *prev_motion.get_unchecked(idx) };
        if pm.z > 0.25 {
            let scale_to_l2 = 1.0 / (frame.l0_scale * 4.0);
            let tvx = clamp_f32(pm.x * scale_to_l2, -4.0, 4.0);
            let tvy = clamp_f32(pm.y * scale_to_l2, -4.0, 4.0);
            if tvx.abs() + tvy.abs() > 0.01 {
                let c = block_cost_cached(&cur, warp_l2, cx, cy, w_f, h_f, inv_w, inv_h, tvx, tvy)
                    + ZERO_BIAS;
                if c < best_cost {
                    best_cost = c;
                    best_vx = tvx;
                    best_vy = tvy;
                }
            }
        }
    }

    let mut dy = -4i32;
    while dy <= 4 {
        let mut dx = -4i32;
        while dx <= 4 {
            if dx != 0 || dy != 0 {
                let vx = dx as f32;
                let vy = dy as f32;
                let c = block_cost_cached(&cur, warp_l2, cx, cy, w_f, h_f, inv_w, inv_h, vx, vy)
                    + ZERO_BIAS;
                if c < best_cost {
                    best_cost = c;
                    best_vx = vx;
                    best_vy = vy;
                }
            }
            dx += 2;
        }
        dy += 2;
    }

    // Immediate ±1 L2 neighbours around zero for ~4..16 output px motions.
    let mut sy = -1i32;
    while sy <= 1 {
        let mut sx = -1i32;
        while sx <= 1 {
            if sx != 0 || sy != 0 {
                let vx = sx as f32;
                let vy = sy as f32;
                let c = block_cost_cached(&cur, warp_l2, cx, cy, w_f, h_f, inv_w, inv_h, vx, vy)
                    + ZERO_BIAS;
                if c < best_cost {
                    best_cost = c;
                    best_vx = vx;
                    best_vy = vy;
                }
            }
            sx += 1;
        }
        sy += 1;
    }

    if best_vx != 0.0 || best_vy != 0.0 {
        let cx0 = best_vx;
        let cy0 = best_vy;
        let mut oy = -1i32;
        while oy <= 1 {
            let mut ox = -1i32;
            while ox <= 1 {
                if ox != 0 || oy != 0 {
                    let vx = cx0 + (ox as f32);
                    let vy = cy0 + (oy as f32);
                    if vx != 0.0 || vy != 0.0 {
                        let c = block_cost_cached(
                            &cur, warp_l2, cx, cy, w_f, h_f, inv_w, inv_h, vx, vy,
                        ) + ZERO_BIAS;
                        if c < best_cost {
                            best_cost = c;
                            best_vx = vx;
                            best_vy = vy;
                        }
                    }
                }
                ox += 1;
            }
            oy += 1;
        }
    }

    // SAFETY: `idx` belongs uniquely to this thread inside the sized buffer.
    unsafe {
        *dst_motion.get_unchecked_mut(idx) =
            Vec4::new(best_vx * 4.0, best_vy * 4.0, best_cost, 0.0);
    }
}

/// Spatial propagation + local `±1` refinement on level 1.
#[spirv(compute(threads(8, 8)))]
pub fn hsaa_motion_l1_cs(
    #[spirv(global_invocation_id)] id: UVec3,
    #[spirv(storage_buffer, descriptor_set = 0, binding = 0)] frame: &MotionFrame,
    #[spirv(descriptor_set = 0, binding = 1)] cur_l1: &HistorySampledImage,
    #[spirv(descriptor_set = 0, binding = 2)] warp_l1: &HistorySampledImage,
    #[spirv(storage_buffer, descriptor_set = 0, binding = 3)] src_motion: &[Vec4],
    #[spirv(storage_buffer, descriptor_set = 0, binding = 4)] dst_motion: &mut [Vec4],
) {
    let bx = id.x;
    let by = id.y;
    let gw = frame.grid_w;
    let gh = frame.grid_h;
    if bx >= gw || by >= gh {
        return;
    }
    let idx = (by * gw + bx) as usize;
    let w_f = frame.l1_width as f32;
    let h_f = frame.l1_height as f32;
    let inv_w = 1.0 / w_f;
    let inv_h = 1.0 / h_f;
    let cx = block_coords((bx * 4) as f32 + 0.5, 1.0, w_f - 0.5);
    let cy = block_coords((by * 4) as f32 + 0.5, 1.0, h_f - 0.5);

    let cur = load_cur_block(cur_l1, cx, cy, inv_w, inv_h);
    let zero_cost = block_cost_cached(&cur, warp_l1, cx, cy, w_f, h_f, inv_w, inv_h, 0.0, 0.0);
    if zero_cost <= ZERO_BIAS {
        // SAFETY: `idx` belongs uniquely to this thread.
        unsafe {
            *dst_motion.get_unchecked_mut(idx) = Vec4::new(0.0, 0.0, zero_cost, 0.0);
        }
        return;
    }

    let mut best_vx = 0.0f32;
    let mut best_vy = 0.0f32;
    let mut best_cost = zero_cost;

    let bxi = bx as i32;
    let byi = by as i32;
    let mut c0 = Vec2::ZERO;
    let mut c1 = Vec2::ZERO;
    let mut c2 = Vec2::ZERO;
    let mut c3 = Vec2::ZERO;
    let mut k = 0u32;
    while k < 5 {
        let (nx, ny, pen) = if k == 0 {
            (bxi, byi, ZERO_BIAS)
        } else if k == 1 {
            (bxi - 1, byi, ZERO_BIAS + 0.002)
        } else if k == 2 {
            (bxi + 1, byi, ZERO_BIAS + 0.002)
        } else if k == 3 {
            (bxi, byi - 1, ZERO_BIAS + 0.002)
        } else {
            (bxi, byi + 1, ZERO_BIAS + 0.002)
        };
        let m = read_motion_clamped(src_motion, nx, ny, gw, gh);
        let cand = Vec2::new(m.x * 0.5, m.y * 0.5);
        let dup = cand.x.abs() + cand.y.abs() <= 0.01
            || (k >= 1 && same_vec2(cand, c0))
            || (k >= 2 && same_vec2(cand, c1))
            || (k >= 3 && same_vec2(cand, c2))
            || (k >= 4 && same_vec2(cand, c3));
        if k == 0 {
            c0 = cand;
        } else if k == 1 {
            c1 = cand;
        } else if k == 2 {
            c2 = cand;
        } else if k == 3 {
            c3 = cand;
        }
        if !dup {
            let c = block_cost_cached(
                &cur, warp_l1, cx, cy, w_f, h_f, inv_w, inv_h, cand.x, cand.y,
            ) + pen;
            if c < best_cost {
                best_cost = c;
                best_vx = cand.x;
                best_vy = cand.y;
            }
        }
        k += 1;
    }

    let cx0 = best_vx;
    let cy0 = best_vy;
    let mut oy = -1i32;
    while oy <= 1 {
        let mut ox = -1i32;
        while ox <= 1 {
            if ox != 0 || oy != 0 {
                let vx = cx0 + (ox as f32);
                let vy = cy0 + (oy as f32);
                if vx != 0.0 || vy != 0.0 {
                    let c =
                        block_cost_cached(&cur, warp_l1, cx, cy, w_f, h_f, inv_w, inv_h, vx, vy)
                            + ZERO_BIAS;
                    if c < best_cost {
                        best_cost = c;
                        best_vx = vx;
                        best_vy = vy;
                    }
                }
            }
            ox += 1;
        }
        oy += 1;
    }

    // SAFETY: `idx` belongs uniquely to this thread.
    unsafe {
        *dst_motion.get_unchecked_mut(idx) =
            Vec4::new(best_vx * 2.0, best_vy * 2.0, best_cost, 0.0);
    }
}

/// Level-0 spatial propagation, quarter-texel refinement, confidence, and
/// unexplained residual scoring (for UI flashes and partial-block disocclusions).
#[spirv(compute(threads(8, 8)))]
pub fn hsaa_motion_l0_cs(
    #[spirv(global_invocation_id)] id: UVec3,
    #[spirv(storage_buffer, descriptor_set = 0, binding = 0)] frame: &MotionFrame,
    #[spirv(descriptor_set = 0, binding = 1)] cur_l0: &HistorySampledImage,
    #[spirv(descriptor_set = 0, binding = 2)] warp_l0: &HistorySampledImage,
    #[spirv(storage_buffer, descriptor_set = 0, binding = 3)] src_motion: &[Vec4],
    #[spirv(storage_buffer, descriptor_set = 0, binding = 4)] dst_motion: &mut [Vec4],
) {
    let bx = id.x;
    let by = id.y;
    let gw = frame.grid_w;
    let gh = frame.grid_h;
    if bx >= gw || by >= gh {
        return;
    }
    let idx = (by * gw + bx) as usize;
    let w_f = frame.l0_width as f32;
    let h_f = frame.l0_height as f32;
    let inv_w = 1.0 / w_f;
    let inv_h = 1.0 / h_f;
    let cx = block_coords((bx * 8) as f32 + 1.0, 2.0, w_f - 0.5);
    let cy = block_coords((by * 8) as f32 + 1.0, 2.0, h_f - 0.5);

    let cur = load_cur_block(cur_l0, cx, cy, inv_w, inv_h);
    let sum_y = cur.c00.x
        + cur.c10.x
        + cur.c20.x
        + cur.c30.x
        + cur.c01.x
        + cur.c11.x
        + cur.c21.x
        + cur.c31.x
        + cur.c02.x
        + cur.c12.x
        + cur.c22.x
        + cur.c32.x
        + cur.c03.x
        + cur.c13.x
        + cur.c23.x
        + cur.c33.x;
    let sum_y2 = cur.c00.x * cur.c00.x
        + cur.c10.x * cur.c10.x
        + cur.c20.x * cur.c20.x
        + cur.c30.x * cur.c30.x
        + cur.c01.x * cur.c01.x
        + cur.c11.x * cur.c11.x
        + cur.c21.x * cur.c21.x
        + cur.c31.x * cur.c31.x
        + cur.c02.x * cur.c02.x
        + cur.c12.x * cur.c12.x
        + cur.c22.x * cur.c22.x
        + cur.c32.x * cur.c32.x
        + cur.c03.x * cur.c03.x
        + cur.c13.x * cur.c13.x
        + cur.c23.x * cur.c23.x
        + cur.c33.x * cur.c33.x;
    let mean_y = sum_y * (1.0 / 16.0);
    let tex_sd = GpuMath::sqrt((sum_y2 * (1.0 / 16.0) - mean_y * mean_y).max(0.0));

    let (zero_cost, zero_invalid_frac) =
        block_cost_and_invalid_cached(&cur, warp_l0, cx, cy, w_f, h_f, inv_w, inv_h, 0.0, 0.0);

    let mut best_vx = 0.0f32;
    let mut best_vy = 0.0f32;
    let mut best_cost = zero_cost;

    // Flat or already-static blocks are forced to `(0, 0)` cleanly, so skip all
    // search passes when `tex_sd < 0.015` or `zero_cost <= ZERO_BIAS * 2.0`.
    if tex_sd >= 0.015 && zero_cost > ZERO_BIAS * 2.0 {
        let bxi = bx as i32;
        let byi = by as i32;
        let mut c0 = Vec2::ZERO;
        let mut c1 = Vec2::ZERO;
        let mut c2 = Vec2::ZERO;
        let mut c3 = Vec2::ZERO;
        let mut k = 0u32;
        while k < 5 {
            let (nx, ny, pen) = if k == 0 {
                (bxi, byi, ZERO_BIAS)
            } else if k == 1 {
                (bxi - 1, byi, ZERO_BIAS + 0.002)
            } else if k == 2 {
                (bxi + 1, byi, ZERO_BIAS + 0.002)
            } else if k == 3 {
                (bxi, byi - 1, ZERO_BIAS + 0.002)
            } else {
                (bxi, byi + 1, ZERO_BIAS + 0.002)
            };
            let m = read_motion_clamped(src_motion, nx, ny, gw, gh);
            let cand = Vec2::new(m.x, m.y);
            let dup = cand.x.abs() + cand.y.abs() <= 0.01
                || (k >= 1 && same_vec2(cand, c0))
                || (k >= 2 && same_vec2(cand, c1))
                || (k >= 3 && same_vec2(cand, c2))
                || (k >= 4 && same_vec2(cand, c3));
            if k == 0 {
                c0 = cand;
            } else if k == 1 {
                c1 = cand;
            } else if k == 2 {
                c2 = cand;
            } else if k == 3 {
                c3 = cand;
            }
            if !dup {
                let c = block_cost_cached(
                    &cur, warp_l0, cx, cy, w_f, h_f, inv_w, inv_h, cand.x, cand.y,
                ) + pen;
                if c < best_cost {
                    best_cost = c;
                    best_vx = cand.x;
                    best_vy = cand.y;
                }
            }
            k += 1;
        }

        let cx0 = best_vx;
        let cy0 = best_vy;
        let mut oy = -1i32;
        while oy <= 1 {
            let mut ox = -1i32;
            while ox <= 1 {
                if ox != 0 || oy != 0 {
                    let vx = cx0 + (ox as f32);
                    let vy = cy0 + (oy as f32);
                    if vx != 0.0 || vy != 0.0 {
                        let c = block_cost_cached(
                            &cur, warp_l0, cx, cy, w_f, h_f, inv_w, inv_h, vx, vy,
                        ) + ZERO_BIAS;
                        if c < best_cost {
                            best_cost = c;
                            best_vx = vx;
                            best_vy = vy;
                        }
                    }
                }
                ox += 1;
            }
            oy += 1;
        }

        let mut pass = 0u32;
        while pass < 2 {
            let step = if pass == 0 { 0.5 } else { 0.25 };
            let cx1 = best_vx;
            let cy1 = best_vy;
            let mut dir = 0u32;
            while dir < 4 {
                let (ox, oy) = if dir == 0 {
                    (-1.0f32, 0.0f32)
                } else if dir == 1 {
                    (1.0f32, 0.0f32)
                } else if dir == 2 {
                    (0.0f32, -1.0f32)
                } else {
                    (0.0f32, 1.0f32)
                };
                let vx = cx1 + ox * step;
                let vy = cy1 + oy * step;
                if vx != 0.0 || vy != 0.0 {
                    let c =
                        block_cost_cached(&cur, warp_l0, cx, cy, w_f, h_f, inv_w, inv_h, vx, vy)
                            + ZERO_BIAS;
                    if c < best_cost {
                        best_cost = c;
                        best_vx = vx;
                        best_vy = vy;
                    }
                }
                dir += 1;
            }
            pass += 1;
        }

        if zero_cost <= best_cost + 0.008 {
            best_vx = 0.0;
            best_vy = 0.0;
        }
    }

    let (final_cost, invalid_frac) = if best_vx == 0.0 && best_vy == 0.0 {
        (zero_cost, zero_invalid_frac)
    } else {
        block_cost_and_invalid_cached(
            &cur, warp_l0, cx, cy, w_f, h_f, inv_w, inv_h, best_vx, best_vy,
        )
    };

    let denom = (tex_sd * 1.5).max(0.06);
    let mut conf = clamp_f32(1.25 - final_cost / denom, 0.0, 1.0);
    conf *= clamp_f32(1.0 - invalid_frac * 2.0, 0.0, 1.0);
    if final_cost > 0.25 {
        conf = 0.0;
    }
    let unexplained = (final_cost - 0.055).max(0.0) * 16.0;

    // SAFETY: `idx` belongs uniquely to this thread.
    unsafe {
        *dst_motion.get_unchecked_mut(idx) = Vec4::new(
            best_vx * frame.l0_scale,
            best_vy * frame.l0_scale,
            conf,
            unexplained,
        );
    }
}

#[inline]
fn accum_nb(
    v: Vec4,
    max_mag2: &mut f32,
    max_unexplained: &mut f32,
    max_nb_conf: &mut f32,
    good_nbs: &mut u32,
) {
    *max_mag2 = (*max_mag2).max(v.x * v.x + v.y * v.y);
    *max_unexplained = (*max_unexplained).max(v.w);
    if v.z > 0.15 {
        *good_nbs += 1;
        *max_nb_conf = (*max_nb_conf).max(v.z);
    }
}

#[inline]
fn l1_if_good(va: Vec4, vb: Vec4) -> f32 {
    if vb.z > 0.15 {
        (va.x - vb.x).abs() + (va.y - vb.y).abs()
    } else {
        0.0
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn median_cand(
    va: Vec4,
    v00: Vec4,
    v10: Vec4,
    v20: Vec4,
    v01: Vec4,
    v11: Vec4,
    v21: Vec4,
    v02: Vec4,
    v12: Vec4,
    v22: Vec4,
    best_sum: &mut f32,
    best_vx: &mut f32,
    best_vy: &mut f32,
) {
    if va.z <= 0.15 {
        return;
    }
    let sum = l1_if_good(va, v00)
        + l1_if_good(va, v10)
        + l1_if_good(va, v20)
        + l1_if_good(va, v01)
        + l1_if_good(va, v11)
        + l1_if_good(va, v21)
        + l1_if_good(va, v02)
        + l1_if_good(va, v12)
        + l1_if_good(va, v22);
    if sum < *best_sum {
        *best_sum = sum;
        *best_vx = va.x;
        *best_vy = va.y;
    }
}

/// 3×3 vector median filtering, flow divergence/shear confidence reduction at
/// motion boundaries, and 3×3 max activity pre-dilation into `.w`, reading all
/// 9 neighbouring blocks once into registers.
#[spirv(compute(threads(8, 8)))]
pub fn hsaa_motion_dilate_cs(
    #[spirv(global_invocation_id)] id: UVec3,
    #[spirv(storage_buffer, descriptor_set = 0, binding = 0)] frame: &MotionFrame,
    #[spirv(storage_buffer, descriptor_set = 0, binding = 1)] src_motion: &[Vec4],
    #[spirv(storage_buffer, descriptor_set = 0, binding = 2)] dst_motion: &mut [Vec4],
) {
    let bx = id.x;
    let by = id.y;
    let gw = frame.grid_w;
    let gh = frame.grid_h;
    if bx >= gw || by >= gh {
        return;
    }
    let idx = (by * gw + bx) as usize;
    let bxi = bx as i32;
    let byi = by as i32;
    let gwi = gw as i32;
    let ghi = gh as i32;

    let v00 = read_motion_opt(src_motion, bxi - 1, byi - 1, gwi, ghi);
    let v10 = read_motion_opt(src_motion, bxi, byi - 1, gwi, ghi);
    let v20 = read_motion_opt(src_motion, bxi + 1, byi - 1, gwi, ghi);
    let v01 = read_motion_opt(src_motion, bxi - 1, byi, gwi, ghi);
    // SAFETY: `(bxi, byi)` is strictly inside `gw × gh`.
    let v11 = unsafe { *src_motion.get_unchecked(idx) };
    let v21 = read_motion_opt(src_motion, bxi + 1, byi, gwi, ghi);
    let v02 = read_motion_opt(src_motion, bxi - 1, byi + 1, gwi, ghi);
    let v12 = read_motion_opt(src_motion, bxi, byi + 1, gwi, ghi);
    let v22 = read_motion_opt(src_motion, bxi + 1, byi + 1, gwi, ghi);

    let mut max_mag2 = 0.0f32;
    let mut max_unexplained = 0.0f32;
    let mut max_nb_conf = 0.0f32;
    let mut good_nbs = 0u32;

    accum_nb(
        v00,
        &mut max_mag2,
        &mut max_unexplained,
        &mut max_nb_conf,
        &mut good_nbs,
    );
    accum_nb(
        v10,
        &mut max_mag2,
        &mut max_unexplained,
        &mut max_nb_conf,
        &mut good_nbs,
    );
    accum_nb(
        v20,
        &mut max_mag2,
        &mut max_unexplained,
        &mut max_nb_conf,
        &mut good_nbs,
    );
    accum_nb(
        v01,
        &mut max_mag2,
        &mut max_unexplained,
        &mut max_nb_conf,
        &mut good_nbs,
    );
    accum_nb(
        v11,
        &mut max_mag2,
        &mut max_unexplained,
        &mut max_nb_conf,
        &mut good_nbs,
    );
    accum_nb(
        v21,
        &mut max_mag2,
        &mut max_unexplained,
        &mut max_nb_conf,
        &mut good_nbs,
    );
    accum_nb(
        v02,
        &mut max_mag2,
        &mut max_unexplained,
        &mut max_nb_conf,
        &mut good_nbs,
    );
    accum_nb(
        v12,
        &mut max_mag2,
        &mut max_unexplained,
        &mut max_nb_conf,
        &mut good_nbs,
    );
    accum_nb(
        v22,
        &mut max_mag2,
        &mut max_unexplained,
        &mut max_nb_conf,
        &mut good_nbs,
    );

    let base_conf = if good_nbs >= 3 {
        if v11.z > 0.15 {
            v11.z
        } else {
            max_nb_conf * 0.65
        }
    } else {
        v11.z
    };

    if max_mag2 == 0.0 {
        // SAFETY: `idx` belongs uniquely to this thread.
        unsafe {
            *dst_motion.get_unchecked_mut(idx) = Vec4::new(0.0, 0.0, base_conf, max_unexplained);
        }
        return;
    }

    let (med_vx, med_vy) = if good_nbs >= 3 {
        let mut best_vx = v11.x;
        let mut best_vy = v11.y;
        let mut best_sum = 1.0e30f32;
        median_cand(
            v00,
            v00,
            v10,
            v20,
            v01,
            v11,
            v21,
            v02,
            v12,
            v22,
            &mut best_sum,
            &mut best_vx,
            &mut best_vy,
        );
        median_cand(
            v10,
            v00,
            v10,
            v20,
            v01,
            v11,
            v21,
            v02,
            v12,
            v22,
            &mut best_sum,
            &mut best_vx,
            &mut best_vy,
        );
        median_cand(
            v20,
            v00,
            v10,
            v20,
            v01,
            v11,
            v21,
            v02,
            v12,
            v22,
            &mut best_sum,
            &mut best_vx,
            &mut best_vy,
        );
        median_cand(
            v01,
            v00,
            v10,
            v20,
            v01,
            v11,
            v21,
            v02,
            v12,
            v22,
            &mut best_sum,
            &mut best_vx,
            &mut best_vy,
        );
        median_cand(
            v11,
            v00,
            v10,
            v20,
            v01,
            v11,
            v21,
            v02,
            v12,
            v22,
            &mut best_sum,
            &mut best_vx,
            &mut best_vy,
        );
        median_cand(
            v21,
            v00,
            v10,
            v20,
            v01,
            v11,
            v21,
            v02,
            v12,
            v22,
            &mut best_sum,
            &mut best_vx,
            &mut best_vy,
        );
        median_cand(
            v02,
            v00,
            v10,
            v20,
            v01,
            v11,
            v21,
            v02,
            v12,
            v22,
            &mut best_sum,
            &mut best_vx,
            &mut best_vy,
        );
        median_cand(
            v12,
            v00,
            v10,
            v20,
            v01,
            v11,
            v21,
            v02,
            v12,
            v22,
            &mut best_sum,
            &mut best_vx,
            &mut best_vy,
        );
        median_cand(
            v22,
            v00,
            v10,
            v20,
            v01,
            v11,
            v21,
            v02,
            v12,
            v22,
            &mut best_sum,
            &mut best_vx,
            &mut best_vy,
        );
        (best_vx, best_vy)
    } else {
        (v11.x, v11.y)
    };

    let vl = if bxi > 0 { v01 } else { v11 };
    let vr = if bxi + 1 < gwi { v21 } else { v11 };
    let vu = if byi > 0 { v10 } else { v11 };
    let vd = if byi + 1 < ghi { v12 } else { v11 };
    let dx_vx = vr.x - vl.x;
    let dx_vy = vr.y - vl.y;
    let dy_vx = vd.x - vu.x;
    let dy_vy = vd.y - vu.y;
    let div = 0.5 * (dx_vx + dy_vy);
    let shear2 = (dx_vx * dx_vx + dx_vy * dx_vy).max(dy_vx * dy_vx + dy_vy * dy_vy);
    let shear = GpuMath::sqrt(shear2);
    let boundary_penalty = clamp_f32(
        (div - 3.0).max(0.0) * 0.10 + (shear - 6.0).max(0.0) * 0.04,
        0.0,
        0.50,
    );
    let final_conf = base_conf * (1.0 - boundary_penalty);
    let dilated_activity = GpuMath::sqrt(max_mag2).max(max_unexplained);

    // SAFETY: `idx` belongs uniquely to this thread.
    unsafe {
        *dst_motion.get_unchecked_mut(idx) =
            Vec4::new(med_vx, med_vy, final_conf, dilated_activity);
    }
}
