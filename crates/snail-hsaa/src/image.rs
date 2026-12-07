//! Linear-memory RGB images in `f32` (`0.0..=1.0`, whatever transfer the game
//! used) and the three filters HSAA needs: nearest, bilinear and a clamped
//! Catmull-Rom.
//!
//! Coordinates are continuous pixel coordinates: pixel `(i, j)` covers
//! `[i, i + 1) × [j, j + 1)` and its center is `(i + 0.5, j + 0.5)`.

/// One RGB value.
pub type Rgb = [f32; 3];

/// Errors building an [`Image`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageError {
    /// Zero or larger than [`Image::MAX_DIM`] on some axis.
    InvalidDimensions,
    /// The pixel buffer does not hold `width × height` values.
    WrongLength,
}

impl core::fmt::Display for ImageError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::InvalidDimensions => f.write_str("image dimensions must be 1..=8192"),
            Self::WrongLength => f.write_str("pixel buffer length does not match dimensions"),
        }
    }
}

impl std::error::Error for ImageError {}

/// Row-major RGB image.
#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    width: usize,
    height: usize,
    data: Vec<Rgb>,
}

impl Image {
    /// Largest accepted width or height.
    pub const MAX_DIM: usize = 8_192;

    /// Image filled with `value`.
    pub fn filled(width: usize, height: usize, value: Rgb) -> Result<Self, ImageError> {
        check_dims(width, height)?;
        Ok(Self {
            width,
            height,
            data: vec![value; width * height],
        })
    }

    /// Image whose pixel `(x, y)` is `f(x, y)`.
    pub fn from_fn(
        width: usize,
        height: usize,
        mut f: impl FnMut(usize, usize) -> Rgb,
    ) -> Result<Self, ImageError> {
        check_dims(width, height)?;
        let mut data = Vec::with_capacity(width * height);
        for y in 0..height {
            for x in 0..width {
                data.push(f(x, y));
            }
        }
        Ok(Self {
            width,
            height,
            data,
        })
    }

    /// Wraps an existing row-major buffer.
    pub fn from_vec(width: usize, height: usize, data: Vec<Rgb>) -> Result<Self, ImageError> {
        check_dims(width, height)?;
        if data.len() != width * height {
            return Err(ImageError::WrongLength);
        }
        Ok(Self {
            width,
            height,
            data,
        })
    }

    /// Decodes tightly packed RGBA8 (alpha ignored).
    pub fn from_rgba8(width: usize, height: usize, rgba: &[u8]) -> Result<Self, ImageError> {
        check_dims(width, height)?;
        if rgba.len() != width * height * 4 {
            return Err(ImageError::WrongLength);
        }
        let data = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| [p[0], p[1], p[2]].map(|v| f32::from(v) / 255.0))
            .collect();
        Ok(Self {
            width,
            height,
            data,
        })
    }

    /// Encodes as tightly packed RGBA8 with opaque alpha.
    pub fn to_rgba8(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.data.len() * 4);
        for p in &self.data {
            for v in p {
                out.push(quantize(*v));
            }
            out.push(255);
        }
        out
    }

    /// Width in pixels.
    pub const fn width(&self) -> usize {
        self.width
    }

    /// Height in pixels.
    pub const fn height(&self) -> usize {
        self.height
    }

    /// All pixels, row-major.
    pub fn pixels(&self) -> &[Rgb] {
        &self.data
    }

    /// Mutable pixels, row-major.
    pub fn pixels_mut(&mut self) -> &mut [Rgb] {
        &mut self.data
    }

    /// Pixel at integer coordinates clamped to the image.
    #[inline]
    pub fn texel(&self, x: isize, y: isize) -> Rgb {
        let cx = x.clamp(0, self.width as isize - 1) as usize;
        let cy = y.clamp(0, self.height as isize - 1) as usize;
        self.data[cy * self.width + cx]
    }

    /// Mutable pixel; panics when out of range.
    #[inline]
    pub fn at_mut(&mut self, x: usize, y: usize) -> &mut Rgb {
        &mut self.data[y * self.width + x]
    }

    /// Bilinear sample with clamp-to-edge.
    pub fn bilinear(&self, x: f32, y: f32) -> Rgb {
        let fx = x - 0.5;
        let fy = y - 0.5;
        let x0 = fx.floor();
        let y0 = fy.floor();
        let tx = fx - x0;
        let ty = fy - y0;
        let (x0, y0) = (x0 as isize, y0 as isize);
        let a = self.texel(x0, y0);
        let b = self.texel(x0 + 1, y0);
        let c = self.texel(x0, y0 + 1);
        let d = self.texel(x0 + 1, y0 + 1);
        core::array::from_fn(|i| {
            let top = a[i] + (b[i] - a[i]) * tx;
            let bottom = c[i] + (d[i] - c[i]) * tx;
            top + (bottom - top) * ty
        })
    }

    /// Catmull-Rom (cubic, `a = −0.5`) sample with clamp-to-edge, clamped to
    /// the min/max of the four nearest texels so it never rings.
    pub fn catmull_rom(&self, x: f32, y: f32) -> Rgb {
        snail_hsaa_kernel::catmull_rom::<crate::StdMath, _>(self, x, y).to_array()
    }
}

impl snail_hsaa_kernel::Texels for Image {
    #[inline]
    fn width(&self) -> u32 {
        self.width as u32
    }
    #[inline]
    fn height(&self) -> u32 {
        self.height as u32
    }
    #[inline]
    fn fetch(&self, x: u32, y: u32) -> snail_hsaa_kernel::V3 {
        snail_hsaa_kernel::V3::from_array(self.data[y as usize * self.width + x as usize])
    }
}

/// Catmull-Rom weights for the four taps around a fractional offset `t`.
fn check_dims(width: usize, height: usize) -> Result<(), ImageError> {
    if width == 0 || height == 0 || width > Image::MAX_DIM || height > Image::MAX_DIM {
        return Err(ImageError::InvalidDimensions);
    }
    Ok(())
}

/// `0.0..=1.0` to `0..=255`, rounded.
pub fn quantize(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_bad_dimensions_and_lengths() {
        assert_eq!(
            Image::filled(0, 4, [0.0; 3]),
            Err(ImageError::InvalidDimensions)
        );
        assert_eq!(
            Image::from_vec(2, 2, vec![[0.0; 3]; 3]),
            Err(ImageError::WrongLength)
        );
        assert_eq!(
            Image::from_rgba8(2, 1, &[0; 7]),
            Err(ImageError::WrongLength)
        );
    }

    #[test]
    fn rgba8_round_trips() {
        let bytes: Vec<u8> = (0..16u8).map(|v| v * 13).collect();
        let mut expected = bytes.clone();
        for a in expected.iter_mut().skip(3).step_by(4) {
            *a = 255;
        }
        let img = Image::from_rgba8(2, 2, &bytes).unwrap();
        assert_eq!(img.to_rgba8(), expected);
    }

    #[test]
    fn filters_hit_texel_centers_exactly() {
        let img = Image::from_fn(5, 4, |x, y| [x as f32 / 4.0, y as f32 / 3.0, 0.5]).unwrap();
        for (x, y) in [(0usize, 0usize), (2, 1), (4, 3)] {
            let c = (x as f32 + 0.5, y as f32 + 0.5);
            let want = img.texel(x as isize, y as isize);
            for got in [img.bilinear(c.0, c.1), img.catmull_rom(c.0, c.1)] {
                for k in 0..3 {
                    assert!((got[k] - want[k]).abs() < 1e-5, "{got:?} vs {want:?}");
                }
            }
        }
        // Halfway between two texels a linear ramp stays linear.
        let mid = img.catmull_rom(2.0, 1.5);
        assert!((mid[0] - 0.375).abs() < 1e-5);
    }

    #[test]
    fn catmull_rom_never_overshoots_a_step() {
        let img = Image::from_fn(8, 1, |x, _| if x < 4 { [0.0; 3] } else { [1.0; 3] }).unwrap();
        for i in 0..80 {
            let v = img.catmull_rom(i as f32 / 10.0, 0.5)[0];
            assert!((0.0..=1.0).contains(&v), "{v}");
        }
    }
}
