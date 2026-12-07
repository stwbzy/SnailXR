//! YCoCg: the space the history is rectified in. Luma and the two chroma
//! axes decorrelate well for game content, so an axis-aligned box around the
//! neighbourhood is a tight description of "colours that belong here".

use crate::image::Rgb;
use snail_hsaa_kernel::V3;

/// RGB to YCoCg (`Y` in `0..=1`, `Co`/`Cg` in `−0.5..=0.5`).
#[inline]
pub fn rgb_to_ycocg(c: Rgb) -> [f32; 3] {
    snail_hsaa_kernel::rgb_to_ycocg(V3::from_array(c)).to_array()
}

/// Inverse of [`rgb_to_ycocg`].
#[inline]
pub fn ycocg_to_rgb(c: [f32; 3]) -> Rgb {
    snail_hsaa_kernel::ycocg_to_rgb(V3::from_array(c)).to_array()
}

/// Rec. 709 luma of an RGB value (metrics only).
#[inline]
pub fn luma(c: Rgb) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ycocg_round_trips() {
        for c in [
            [0.0, 0.0, 0.0],
            [1.0, 1.0, 1.0],
            [0.9, 0.1, 0.4],
            [0.2, 0.7, 0.05],
        ] {
            let back = ycocg_to_rgb(rgb_to_ycocg(c));
            for i in 0..3 {
                assert!((back[i] - c[i]).abs() < 1e-6);
            }
        }
        // Greys have no chroma.
        let g = rgb_to_ycocg([0.3, 0.3, 0.3]);
        assert!(g[1].abs() < 1e-7 && g[2].abs() < 1e-7);
    }
}
