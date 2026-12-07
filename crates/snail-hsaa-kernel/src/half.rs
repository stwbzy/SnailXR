//! Half precision, the format the GPU keeps its output and history in
//! (`rgba16f`).

/// `x` rounded to the nearest half-precision value (ties to even), returned
/// as `f32`. [`reconstruct`](crate::reconstruct) rounds its result with it,
/// so storing that in a half-float image is exact whatever rounding the GPU
/// uses there, and the CPU and GPU accumulate alike. Integer operations
/// only. Past the half range (±65504) the result is infinite.
#[inline]
pub fn half(x: f32) -> f32 {
    let bits = x.to_bits();
    let sign = bits & 0x8000_0000;
    let abs = bits & 0x7fff_ffff;
    let rounded = if abs >= 0x7f80_0000 {
        abs // inf, NaN
    } else if abs >= 0x477f_f000 {
        0x7f80_0000 // rounds past 65504
    } else if abs >= 0x3880_0000 {
        // Normal half: keep 10 of the 23 mantissa bits.
        let odd = (abs >> 13) & 1;
        (abs + 0x0fff + odd) & !0x1fff
    } else if abs <= 0x3300_0000 {
        0 // at most half the smallest subnormal (2⁻²⁵): ties to even, 0
    } else {
        // Subnormal half: m · 2⁻²⁴ with m = round(|x| · 2²⁴) ≤ 1024.
        let exponent = abs >> 23; // 102..=112
        let significand = (abs & 0x7f_ffff) | 0x80_0000;
        let shift = 126 - exponent; // 14..=24
        let m = significand >> shift;
        let rest = significand & ((1 << shift) - 1);
        let tie = 1 << (shift - 1);
        let m = m + u32::from(rest > tie || (rest == tie && m & 1 == 1));
        (m as f32 * f32::from_bits(0x3380_0000)).to_bits()
    };
    f32::from_bits(sign | rounded)
}

#[cfg(test)]
mod tests {
    use super::half;

    #[test]
    fn half_rounds_to_nearest_even() {
        assert_eq!(half(1.0), 1.0);
        assert_eq!(half(0.0), 0.0);
        assert_eq!(half(0.1), 0.099_975_586); // 0x2e66
        let step = 2f32.powi(-10); // half ulp at 1
        assert_eq!(half(1.0 + step * 0.49), 1.0);
        assert_eq!(half(1.0 + step * 0.51), 1.0 + step);
        assert_eq!(half(1.0 + step * 0.5), 1.0, "tie to even");
        assert_eq!(half(1.0 + step * 1.5), 1.0 + 2.0 * step, "tie to even");
        assert_eq!(half(15.3), 15.296_875);
        assert_eq!(half(65_504.0), 65_504.0);
        assert!(half(70_000.0).is_infinite());
        // Subnormal halves are multiples of 2⁻²⁴.
        let q = 2f32.powi(-24);
        assert_eq!(half(-2.5e-7), -4.0 * q);
        assert_eq!(half(2.5 * q), 2.0 * q, "tie to even");
        assert_eq!(half(3.5 * q), 4.0 * q, "tie to even");
        assert_eq!(half(0.5 * q), 0.0, "tie to even");
        assert_eq!(half(0.51 * q), q);
        assert_eq!(half(1023.4 * q), 1023.0 * q);
        assert_eq!(half(1e-9), 0.0);
    }

    /// Every value in [0, 1] keeps within half a step of itself and lands on
    /// a half (re-rounding changes nothing).
    #[test]
    fn half_lands_on_halves() {
        for i in 0..=100_000u32 {
            let x = i as f32 / 100_000.0;
            let h = half(x);
            assert_eq!(half(h), h, "{x}");
            let ulp = if x < 2f32.powi(-14) {
                2f32.powi(-24)
            } else {
                2f32.powi(x.log2().floor() as i32 - 10)
            };
            assert!((h - x).abs() <= ulp * 0.5, "{x} → {h}");
        }
    }
}
