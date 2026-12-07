//! Pre-HSAA GPU scene motion estimator and block-grid pre-dilation (HSAA-4).
//!
//! Pure Rust compiled into `crates/snail-gpu/assets/hsaa.spv` alongside
//! `hsaa_cs`. Runs at reduced render-scale resolution (`l0 = output / scale`)
//! directly inside the compositor's command buffer before HSAA reconstruction,
//! with zero CPU readback and independent of whether SSW is active.

use snail_hsaa_kernel::{rgb_to_ycocg, to_perceptual, Math, MotionFrame, Texels, V3};
use spirv_std::glam::{UVec2, UVec3, Vec2, Vec4};
use spirv_std::spirv;

use crate::{GpuMath, HistorySampledImage, OutputImage, Source, SourceImage};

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
fn clamp_i32(v: i32, lo: i32, hi: i32) -> i32 {
    if v < lo {
        lo
    } else if v > hi {
        hi
    } else {
        v
    }
}

#[inline]
fn read_motion(buf: &[Vec4], bx: i32, by: i32, gw: u32, gh: u32) -> Vec4 {
    let cx = clamp_i32(bx, 0, gw as i32 - 1) as u32;
    let cy = clamp_i32(by, 0, gh as i32 - 1) as u32;
    // SAFETY: `cx < gw` and `cy < gh`, and the host allocates `gw * gh` items.
    unsafe { *buf.get_unchecked((cy * gw + cx) as usize) }
}

/// Bilinear fetch restricted to the eye's `SourceRegion`, so neighbouring eyes
/// in a shared side-by-side texture are never sampled across the seam.
#[inline]
fn bilinear_source(src: &Source<'_>, rx: f32, ry: f32) -> V3 {
    let fx = clamp_f32(rx - 0.5, 0.0, (src.width - 1) as f32);
    let fy = clamp_f32(ry - 0.5, 0.0, (src.height - 1) as f32);
    let x0f = GpuMath::floor(fx);
    let y0f = GpuMath::floor(fy);
    let x0 = x0f as u32;
    let y0 = y0f as u32;
    let x1 = (x0 + 1).min(src.width - 1);
    let y1 = (y0 + 1).min(src.height - 1);
    let tx = fx - x0f;
    let ty = fy - y0f;
    let c00 = src.fetch(x0, y0);
    let c10 = src.fetch(x1, y0);
    let c01 = src.fetch(x0, y1);
    let c11 = src.fetch(x1, y1);
    let top = c00 + (c10 - c00) * tx;
    let bot = c01 + (c11 - c01) * tx;
    top + (bot - top) * ty
}

#[inline(never)]
fn block_cost(
    cur: &HistorySampledImage,
    warp: &HistorySampledImage,
    w_f: f32,
    h_f: f32,
    inv_w: f32,
    inv_h: f32,
    base_x: f32,
    base_y: f32,
    step: f32,
    vx: f32,
    vy: f32,
) -> f32 {
    let mut sum = 0.0f32;
    let mut iy = 0u32;
    while iy < 4 {
        let cy = (base_y + step * (iy as f32)).min(h_f - 0.5);
        let sy = cy - vy;
        let mut ix = 0u32;
        while ix < 4 {
            let cx = (base_x + step * (ix as f32)).min(w_f - 0.5);
            let sx = cx - vx;
            if sx < 0.0 || sy < 0.0 || sx > w_f || sy > h_f {
                sum += 0.25;
            } else {
                let c = cur.sample_by_lod(Vec2::new(cx * inv_w, cy * inv_h), 0.0);
                let p = warp.sample_by_lod(Vec2::new(sx * inv_w, sy * inv_h), 0.0);
                if p.w < 0.5 {
                    sum += 0.25;
                } else {
                    sum += (c.x - p.x).abs() + 0.5 * (c.y - p.y).abs() + 0.5 * (c.z - p.z).abs();
                }
            }
            ix += 1;
        }
        iy += 1;
    }
    sum * (1.0 / 16.0)
}

#[inline]
fn downsample_level(
    x: u32,
    y: u32,
    dst_w: u32,
    dst_h: u32,
    src_w: u32,
    src_h: u32,
    cur_src: &HistorySampledImage,
    warp_src: &HistorySampledImage,
    cur_dst: &OutputImage,
    warp_dst: &OutputImage,
) {
    if x >= dst_w || y >= dst_h {
        return;
    }
    let uv = Vec2::new(
        (2.0 * (x as f32) + 1.0) / (src_w as f32),
        (2.0 * (y as f32) + 1.0) / (src_h as f32),
    );
    let c = cur_src.sample_by_lod(uv, 0.0);
    let w = warp_src.sample_by_lod(uv, 0.0);
    // SAFETY: `(x, y)` is inside the destination image and disjoint per thread.
    unsafe {
        cur_dst.write(UVec2::new(x, y), c);
        warp_dst.write(UVec2::new(x, y), w);
    }
}

/// Converts the current eye's render into `cur_l0` (YCoCg + valid alpha) and
/// pre-warps `prev_l0` by head rotation into `warp_l0`.
#[spirv(compute(threads(8, 8)))]
pub fn hsaa_motion_prep_cs(
    #[spirv(global_invocation_id)] id: UVec3,
    #[spirv(storage_buffer, descriptor_set = 0, binding = 0)] frame: &MotionFrame,
    #[spirv(descriptor_set = 0, binding = 1)] source: &SourceImage,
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
        let render = Source {
            image: source,
            x0: frame.source.x0,
            y0: frame.source.y0,
            step_x: frame.source.step_x,
            step_y: frame.source.step_y,
            width: frame.to_render.to.width as u32,
            height: frame.to_render.to.height as u32,
        };
        let rgb = bilinear_source(&render, r.x, r.y);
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

/// 2×2 box downsample from L0 → L1 using one hardware bilinear fetch.
#[spirv(compute(threads(8, 8)))]
pub fn hsaa_motion_down1_cs(
    #[spirv(global_invocation_id)] id: UVec3,
    #[spirv(storage_buffer, descriptor_set = 0, binding = 0)] frame: &MotionFrame,
    #[spirv(descriptor_set = 0, binding = 1)] cur_l0: &HistorySampledImage,
    #[spirv(descriptor_set = 0, binding = 2)] warp_l0: &HistorySampledImage,
    #[spirv(descriptor_set = 0, binding = 3)] cur_l1: &OutputImage,
    #[spirv(descriptor_set = 0, binding = 4)] warp_l1: &OutputImage,
) {
    downsample_level(
        id.x,
        id.y,
        frame.l1_width,
        frame.l1_height,
        frame.l0_width,
        frame.l0_height,
        cur_l0,
        warp_l0,
        cur_l1,
        warp_l1,
    );
}

/// 2×2 box downsample from L1 → L2 using one hardware bilinear fetch.
#[spirv(compute(threads(8, 8)))]
pub fn hsaa_motion_down2_cs(
    #[spirv(global_invocation_id)] id: UVec3,
    #[spirv(storage_buffer, descriptor_set = 0, binding = 0)] frame: &MotionFrame,
    #[spirv(descriptor_set = 0, binding = 1)] cur_l1: &HistorySampledImage,
    #[spirv(descriptor_set = 0, binding = 2)] warp_l1: &HistorySampledImage,
    #[spirv(descriptor_set = 0, binding = 3)] cur_l2: &OutputImage,
    #[spirv(descriptor_set = 0, binding = 4)] warp_l2: &OutputImage,
) {
    downsample_level(
        id.x,
        id.y,
        frame.l2_width,
        frame.l2_height,
        frame.l1_width,
        frame.l1_height,
        cur_l1,
        warp_l1,
        cur_l2,
        warp_l2,
    );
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
    let base_x = (bx * 2) as f32 + 0.25;
    let base_y = (by * 2) as f32 + 0.25;

    let mut best_vx = 0.0f32;
    let mut best_vy = 0.0f32;
    let mut best_cost = block_cost(
        cur_l2, warp_l2, w_f, h_f, inv_w, inv_h, base_x, base_y, 0.5, 0.0, 0.0,
    );

    if frame.flags & MotionFrame::HAS_TEMPORAL != 0 {
        // SAFETY: `idx < grid_w * grid_h`.
        let pm = unsafe { *prev_motion.get_unchecked(idx) };
        if pm.z > 0.25 {
            let scale_to_l2 = 1.0 / (frame.l0_scale * 4.0);
            let tvx = clamp_f32(pm.x * scale_to_l2, -4.0, 4.0);
            let tvy = clamp_f32(pm.y * scale_to_l2, -4.0, 4.0);
            if tvx.abs() + tvy.abs() > 0.01 {
                let c = block_cost(
                    cur_l2, warp_l2, w_f, h_f, inv_w, inv_h, base_x, base_y, 0.5, tvx, tvy,
                ) + ZERO_BIAS;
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
                let c = block_cost(
                    cur_l2, warp_l2, w_f, h_f, inv_w, inv_h, base_x, base_y, 0.5, vx, vy,
                ) + ZERO_BIAS;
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

    // Also test immediate ±1 L2 neighbours around zero so small motions
    // (~4..16 output px) never depend on jumping through a ±2 step.
    let mut sy = -1i32;
    while sy <= 1 {
        let mut sx = -1i32;
        while sx <= 1 {
            if sx != 0 || sy != 0 {
                let vx = sx as f32;
                let vy = sy as f32;
                let c = block_cost(
                    cur_l2, warp_l2, w_f, h_f, inv_w, inv_h, base_x, base_y, 0.5, vx, vy,
                ) + ZERO_BIAS;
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

    let cx0 = best_vx;
    let cy0 = best_vy;
    let mut oy = -1i32;
    while oy <= 1 {
        let mut ox = -1i32;
        while ox <= 1 {
            if ox != 0 || oy != 0 {
                let vx = cx0 + (ox as f32);
                let vy = cy0 + (oy as f32);
                let c = block_cost(
                    cur_l2, warp_l2, w_f, h_f, inv_w, inv_h, base_x, base_y, 0.5, vx, vy,
                ) + ZERO_BIAS;
                if c < best_cost {
                    best_cost = c;
                    best_vx = vx;
                    best_vy = vy;
                }
            }
            ox += 1;
        }
        oy += 1;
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
    let base_x = (bx * 4) as f32 + 0.5;
    let base_y = (by * 4) as f32 + 0.5;

    let mut best_vx = 0.0f32;
    let mut best_vy = 0.0f32;
    let mut best_cost = block_cost(
        cur_l1, warp_l1, w_f, h_f, inv_w, inv_h, base_x, base_y, 1.0, 0.0, 0.0,
    );

    let bxi = bx as i32;
    let byi = by as i32;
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
        let m = read_motion(src_motion, nx, ny, gw, gh);
        let vx = m.x * 0.5;
        let vy = m.y * 0.5;
        if vx.abs() + vy.abs() > 0.01 {
            let c = block_cost(
                cur_l1, warp_l1, w_f, h_f, inv_w, inv_h, base_x, base_y, 1.0, vx, vy,
            ) + pen;
            if c < best_cost {
                best_cost = c;
                best_vx = vx;
                best_vy = vy;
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
                let c = block_cost(
                    cur_l1, warp_l1, w_f, h_f, inv_w, inv_h, base_x, base_y, 1.0, vx, vy,
                ) + ZERO_BIAS;
                if c < best_cost {
                    best_cost = c;
                    best_vx = vx;
                    best_vy = vy;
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
    let base_x = (bx * 8) as f32 + 1.0;
    let base_y = (by * 8) as f32 + 1.0;

    // Evaluate zero motion and current-block luma texture stddev together.
    let mut sum_y = 0.0f32;
    let mut sum_y2 = 0.0f32;
    let mut zero_sum = 0.0f32;
    let mut iy = 0u32;
    while iy < 4 {
        let cy = (base_y + 2.0 * (iy as f32)).min(h_f - 0.5);
        let mut ix = 0u32;
        while ix < 4 {
            let cx = (base_x + 2.0 * (ix as f32)).min(w_f - 0.5);
            let uv = Vec2::new(cx * inv_w, cy * inv_h);
            let c = cur_l0.sample_by_lod(uv, 0.0);
            let p = warp_l0.sample_by_lod(uv, 0.0);
            sum_y += c.x;
            sum_y2 += c.x * c.x;
            if p.w < 0.5 {
                zero_sum += 0.25;
            } else {
                zero_sum += (c.x - p.x).abs() + 0.5 * (c.y - p.y).abs() + 0.5 * (c.z - p.z).abs();
            }
            ix += 1;
        }
        iy += 1;
    }
    let zero_cost = zero_sum * (1.0 / 16.0);
    let mean_y = sum_y * (1.0 / 16.0);
    let tex_sd = GpuMath::sqrt((sum_y2 * (1.0 / 16.0) - mean_y * mean_y).max(0.0));

    let mut best_vx = 0.0f32;
    let mut best_vy = 0.0f32;
    let mut best_cost = zero_cost;

    let bxi = bx as i32;
    let byi = by as i32;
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
        let m = read_motion(src_motion, nx, ny, gw, gh);
        if m.x.abs() + m.y.abs() > 0.01 {
            let c = block_cost(
                cur_l0, warp_l0, w_f, h_f, inv_w, inv_h, base_x, base_y, 2.0, m.x, m.y,
            ) + pen;
            if c < best_cost {
                best_cost = c;
                best_vx = m.x;
                best_vy = m.y;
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
                let c = block_cost(
                    cur_l0, warp_l0, w_f, h_f, inv_w, inv_h, base_x, base_y, 2.0, vx, vy,
                ) + ZERO_BIAS;
                if c < best_cost {
                    best_cost = c;
                    best_vx = vx;
                    best_vy = vy;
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
            let c = block_cost(
                cur_l0, warp_l0, w_f, h_f, inv_w, inv_h, base_x, base_y, 2.0, vx, vy,
            ) + ZERO_BIAS;
            if c < best_cost {
                best_cost = c;
                best_vx = vx;
                best_vy = vy;
            }
            dir += 1;
        }
        pass += 1;
    }

    if tex_sd < 0.015 || zero_cost <= best_cost + 0.008 {
        best_vx = 0.0;
        best_vy = 0.0;
    }

    // Final unpenalized residual and invalid fraction at `best_v`.
    let mut final_sum = 0.0f32;
    let mut invalid_n = 0.0f32;
    let mut jy = 0u32;
    while jy < 4 {
        let cy = (base_y + 2.0 * (jy as f32)).min(h_f - 0.5);
        let sy = cy - best_vy;
        let mut jx = 0u32;
        while jx < 4 {
            let cx = (base_x + 2.0 * (jx as f32)).min(w_f - 0.5);
            let sx = cx - best_vx;
            if sx < 0.0 || sy < 0.0 || sx > w_f || sy > h_f {
                final_sum += 0.25;
                invalid_n += 1.0;
            } else {
                let c = cur_l0.sample_by_lod(Vec2::new(cx * inv_w, cy * inv_h), 0.0);
                let p = warp_l0.sample_by_lod(Vec2::new(sx * inv_w, sy * inv_h), 0.0);
                if p.w < 0.5 {
                    final_sum += 0.25;
                    invalid_n += 1.0;
                } else {
                    final_sum +=
                        (c.x - p.x).abs() + 0.5 * (c.y - p.y).abs() + 0.5 * (c.z - p.z).abs();
                }
            }
            jx += 1;
        }
        jy += 1;
    }
    let final_cost = final_sum * (1.0 / 16.0);
    let invalid_frac = invalid_n * (1.0 / 16.0);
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

/// 3×3 vector median filtering, flow divergence/shear confidence reduction at
/// motion boundaries, and 3×3 max activity pre-dilation into `.w`.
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

    // SAFETY: `idx < gw * gh`.
    let own = unsafe { *src_motion.get_unchecked(idx) };
    let mut max_mag2 = 0.0f32;
    let mut max_unexplained = 0.0f32;
    let mut max_nb_conf = 0.0f32;
    let mut good_nbs = 0u32;
    let mut best_vx = own.x;
    let mut best_vy = own.y;
    let mut best_sum = 1.0e30f32;

    let mut dy = -1i32;
    while dy <= 1 {
        let ay = byi + dy;
        let mut dx = -1i32;
        while dx <= 1 {
            let ax = bxi + dx;
            if ax >= 0 && ax < gwi && ay >= 0 && ay < ghi {
                // SAFETY: `(ax, ay)` is in bounds.
                let va = unsafe { *src_motion.get_unchecked((ay * gwi + ax) as usize) };
                max_mag2 = max_mag2.max(va.x * va.x + va.y * va.y);
                max_unexplained = max_unexplained.max(va.w);

                if va.z > 0.15 {
                    good_nbs += 1;
                    max_nb_conf = max_nb_conf.max(va.z);
                    let mut sum = 0.0f32;
                    let mut ey = -1i32;
                    while ey <= 1 {
                        let qy = byi + ey;
                        let mut ex = -1i32;
                        while ex <= 1 {
                            let qx = bxi + ex;
                            if qx >= 0 && qx < gwi && qy >= 0 && qy < ghi {
                                // SAFETY: `(qx, qy)` is in bounds.
                                let vb =
                                    unsafe { *src_motion.get_unchecked((qy * gwi + qx) as usize) };
                                if vb.z > 0.15 {
                                    sum += (va.x - vb.x).abs() + (va.y - vb.y).abs();
                                }
                            }
                            ex += 1;
                        }
                        ey += 1;
                    }
                    if sum < best_sum {
                        best_sum = sum;
                        best_vx = va.x;
                        best_vy = va.y;
                    }
                }
            }
            dx += 1;
        }
        dy += 1;
    }

    let (med_vx, med_vy, base_conf) = if good_nbs >= 3 {
        let c = if own.z > 0.15 {
            own.z
        } else {
            max_nb_conf * 0.65
        };
        (best_vx, best_vy, c)
    } else {
        (own.x, own.y, own.z)
    };

    let vl = read_motion(src_motion, bxi - 1, byi, gw, gh);
    let vr = read_motion(src_motion, bxi + 1, byi, gw, gh);
    let vu = read_motion(src_motion, bxi, byi - 1, gw, gh);
    let vd = read_motion(src_motion, bxi, byi + 1, gw, gh);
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
