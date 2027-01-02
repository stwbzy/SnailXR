//! Game icons as small PNGs for the headset: Steam's 256 px desktop icon, or
//! the one inside the game's `.exe`. Every file is untrusted: reads and image
//! sizes are bounded, and anything odd means «no icon».

use std::fs::File;
use std::io::{BufReader, Cursor};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use super::{Game, LaunchTarget};

/// Side of the icons sent to the headset.
pub const ICON_SIDE: usize = 192;
/// Largest encoded icon.
pub const MAX_ICON_BYTES: usize = 64 * 1024;
/// Smaller ones look blurred on the panel; the headset draws a letter instead.
const MIN_SOURCE_SIDE: usize = 96;
const MAX_SOURCE_SIDE: usize = 1024;
/// A 1024 px icon without compression.
const MAX_SOURCE_BYTES: u32 = 4 * 1024 * 1024 + 256;

/// Straight-alpha RGBA, top row first.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Picture {
    width: usize,
    height: usize,
    rgba: Vec<u8>,
}

/// Files that may hold the icon of `game`, best first.
pub fn icon_sources(game: &Game) -> Vec<PathBuf> {
    let mut sources = Vec::new();
    match &game.target {
        LaunchTarget::Steam(steam) => {
            // `<data>/Steam` sits next to `<data>/icons`, also inside the Flatpak.
            if let Some(data) = steam.path.parent() {
                let icon = data.join(format!(
                    "icons/hicolor/256x256/apps/steam_icon_{}.png",
                    game.app_id
                ));
                if icon.is_file() {
                    sources.push(icon);
                }
            }
            sources.extend(game_exes(&game.install_dir));
        }
        LaunchTarget::RobloxVr { .. } => {
            let icon = game.install_dir.join("icon.png");
            if icon.is_file() {
                sources.push(icon);
            }
        }
    }
    sources
}

/// The game's own `.exe` files, or all of them if none is clearly its own.
fn game_exes(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let folder = dir.file_name().unwrap_or_default();
    let mut exes: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
                && path.is_file()
        })
        .map(|path| {
            let stem = path.file_stem().unwrap_or_default().to_owned();
            let mut unity_data = stem.clone();
            unity_data.push("_Data");
            let own = dir.join(unity_data).is_dir() || stem.eq_ignore_ascii_case(folder);
            let size = path.metadata().map_or(0, |m| m.len());
            (!own, std::cmp::Reverse(size), path)
        })
        .collect();
    exes.sort();
    // The icon of a crash reporter is worse than none.
    if exes.first().is_some_and(|(other, _, _)| !other) {
        exes.retain(|(other, _, _)| !other);
    }
    exes.into_iter().map(|(_, _, path)| path).collect()
}

/// The icon in `source`, ready to send.
pub fn load_icon(source: &Path) -> Option<Vec<u8>> {
    let is_png = source
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("png"));
    let picture = if is_png {
        let file = File::open(source).ok()?;
        if file.metadata().ok()?.len() > u64::from(MAX_SOURCE_BYTES) {
            return None;
        }
        decode_png(BufReader::new(file))?
    } else {
        exe_icon(&File::open(source).ok()?)?
    };
    encode_icon(&picture)
}

fn sides_ok(width: usize, height: usize) -> bool {
    let range = MIN_SOURCE_SIDE..=MAX_SOURCE_SIDE;
    range.contains(&width) && range.contains(&height)
}

fn decode_png(source: impl std::io::BufRead + std::io::Seek) -> Option<Picture> {
    let mut decoder = png::Decoder::new(source);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let (width, height) = (reader.info().width as usize, reader.info().height as usize);
    if !sides_ok(width, height) {
        return None;
    }
    let mut data = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut data).ok()?;
    data.truncate(info.buffer_size());
    let rgba = match info.color_type {
        png::ColorType::Rgba => data,
        png::ColorType::Rgb => data
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        png::ColorType::GrayscaleAlpha => data
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[0], p[0], p[1]])
            .collect(),
        png::ColorType::Grayscale => data.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => return None,
    };
    (rgba.len() == width * height * 4).then_some(Picture {
        width,
        height,
        rgba,
    })
}

/// Reads little-endian fields of a file at absolute offsets.
struct Fields<'a>(&'a File);

impl Fields<'_> {
    fn bytes<const N: usize>(&self, at: u64) -> Option<[u8; N]> {
        let mut buffer = [0; N];
        self.0.read_exact_at(&mut buffer, at).ok()?;
        Some(buffer)
    }

    fn u16(&self, at: u64) -> Option<u16> {
        self.bytes(at).map(u16::from_le_bytes)
    }

    fn u32(&self, at: u64) -> Option<u32> {
        self.bytes(at).map(u32::from_le_bytes)
    }
}

/// `(virtual address, size, file offset)` of a PE section.
type Section = (u32, u32, u32);

fn file_offset(sections: &[Section], address: u32) -> Option<u64> {
    sections.iter().find_map(|&(start, size, offset)| {
        let within = address.checked_sub(start)?;
        (within < size).then_some(u64::from(offset) + u64::from(within))
    })
}

/// The largest icon in the resources of a Windows program.
fn exe_icon(file: &File) -> Option<Picture> {
    const RT_ICON: u32 = 3;
    const SUBDIRECTORY: u32 = 0x8000_0000;
    let f = Fields(file);
    if &f.bytes::<2>(0)? != b"MZ" {
        return None;
    }
    let pe = u64::from(f.u32(0x3c)?);
    if &f.bytes::<4>(pe)? != b"PE\0\0" {
        return None;
    }
    let optional = pe + 24;
    let directories = match f.u16(optional)? {
        0x10b => optional + 96,
        0x20b => optional + 112,
        _ => return None,
    };
    let resources = f.u32(directories + 2 * 8)?;
    let table = optional + u64::from(f.u16(pe + 20)?);
    let sections = (0..u64::from(f.u16(pe + 6)?.min(96)))
        .map(|i| {
            let header = table + i * 40;
            Some((
                f.u32(header + 12)?,
                f.u32(header + 16)?,
                f.u32(header + 20)?,
            ))
        })
        .collect::<Option<Vec<Section>>>()?;
    let base = file_offset(&sections, resources)?;
    let entries = |directory: u64| -> Option<Vec<(u32, u32)>> {
        let count = f.u16(directory + 12)?.checked_add(f.u16(directory + 14)?)?;
        (0..u64::from(count.min(256)))
            .map(|i| {
                let entry = directory + 16 + i * 8;
                Some((f.u32(entry)?, f.u32(entry + 4)?))
            })
            .collect()
    };
    let child = |value: u32| base + u64::from(value & !SUBDIRECTORY);

    // Type → name → language → data. The group resource only repeats the
    // sizes, so the images are looked at directly.
    let icons = entries(base)?.into_iter().find(|(id, _)| *id == RT_ICON)?.1;
    let mut images = Vec::new();
    for (_, name) in entries(child(icons))? {
        for (_, data) in entries(child(name))?.into_iter().take(1) {
            let address = f.u32(child(data))?;
            let size = f.u32(child(data) + 4)?;
            if size <= MAX_SOURCE_BYTES {
                images.push((file_offset(&sections, address)?, size));
            }
        }
    }
    images
        .into_iter()
        .filter_map(|(at, size)| {
            let mut data = vec![0; size as usize];
            file.read_exact_at(&mut data, at).ok()?;
            if data.starts_with(b"\x89PNG") {
                decode_png(Cursor::new(data))
            } else {
                decode_dib(&data)
            }
        })
        // The first of equals: Windows shows the first icon of a program.
        .reduce(|best, p| if p.width > best.width { p } else { best })
}

/// An uncompressed 32-bit icon image: header, BGRA rows from the bottom up and
/// a 1-bit mask that the alpha channel makes redundant.
fn decode_dib(data: &[u8]) -> Option<Picture> {
    let u32_at = |at: usize| Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?));
    let header = u32_at(0)? as usize;
    let width = u32_at(4)? as usize;
    // Counts the mask too.
    let height = u32_at(8)? as usize / 2;
    let bits = u16::from_le_bytes(data.get(14..16)?.try_into().ok()?);
    if !(40..=124).contains(&header) || bits != 32 || u32_at(16)? != 0 || !sides_ok(width, height) {
        return None;
    }
    let pixels = data.get(header..header + width * height * 4)?;
    let rgba = pixels
        .chunks_exact(width * 4)
        .rev()
        .flat_map(|row| row.as_chunks::<4>().0.iter())
        .flat_map(|p| [p[2], p[1], p[0], p[3]])
        .collect();
    Some(Picture {
        width,
        height,
        rgba,
    })
}

/// PNG of at most [`ICON_SIDE`] and [`MAX_ICON_BYTES`]: a busy picture that
/// does not fit is made smaller.
fn encode_icon(picture: &Picture) -> Option<Vec<u8>> {
    [ICON_SIDE, 128, 96].into_iter().find_map(|side| {
        let side = side.min(picture.width.max(picture.height));
        let png = encode_png(side, &shrink(picture, side))?;
        (png.len() <= MAX_ICON_BYTES).then_some(png)
    })
}

fn encode_png(side: usize, rgba: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, side as u32, side as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::High);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(rgba).ok()?;
    writer.finish().ok()?;
    Some(out)
}

/// Averages the area under each pixel of a `side` square, with the picture
/// centred in it. Colours are weighted by alpha, or the edges turn dark.
fn shrink(picture: &Picture, side: usize) -> Vec<u8> {
    let (width, height) = (picture.width as f32, picture.height as f32);
    let scale = width.max(height) / side as f32;
    let (left, top) = (
        (width - side as f32 * scale) / 2.0,
        (height - side as f32 * scale) / 2.0,
    );
    // Source pixels under a target one, and how much of each.
    let spans = |origin: f32, limit: usize| -> Vec<Vec<(usize, f32)>> {
        (0..side)
            .map(|i| {
                let from = origin + i as f32 * scale;
                let to = from + scale;
                let last = (to.ceil().max(0.0) as usize).min(limit);
                (from.max(0.0) as usize..last)
                    .map(|s| (s, to.min(s as f32 + 1.0) - from.max(s as f32)))
                    .filter(|(_, weight)| *weight > 0.0)
                    .collect()
            })
            .collect()
    };
    let columns = spans(left, picture.width);
    let mut out = Vec::with_capacity(side * side * 4);
    for rows in spans(top, picture.height) {
        for columns in &columns {
            let mut sum = [0.0_f32; 4];
            for &(y, wy) in &rows {
                for &(x, wx) in columns {
                    let at = (y * picture.width + x) * 4;
                    let p = &picture.rgba[at..at + 4];
                    let alpha = f32::from(p[3]) * wx * wy;
                    for (total, &channel) in sum.iter_mut().zip(&p[..3]) {
                        *total += f32::from(channel) * alpha;
                    }
                    sum[3] += alpha;
                }
            }
            if sum[3] > 0.0 {
                out.extend(sum[..3].iter().map(|c| (c / sum[3]).round() as u8));
                out.push((sum[3] / (scale * scale)).round() as u8);
            } else {
                out.extend([0; 4]);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::games::tests::TempHome;

    fn plain(width: usize, height: usize, pixel: [u8; 4]) -> Picture {
        Picture {
            width,
            height,
            rgba: pixel.repeat(width * height),
        }
    }

    fn dib(side: u32, rgba_rows: impl Fn(u32) -> [u8; 4]) -> Vec<u8> {
        let mut data = Vec::new();
        for value in [40, side, side * 2, 1 | 32 << 16, 0, 0, 0, 0, 0, 0] {
            data.extend(u32::to_le_bytes(value));
        }
        for y in (0..side).rev() {
            let [r, g, b, a] = rgba_rows(y);
            data.extend([b, g, r, a].repeat(side as usize));
        }
        data
    }

    /// A PE32+ with one section holding `images` as RT_ICON resources.
    fn exe(images: &[Vec<u8>]) -> Vec<u8> {
        const VA: u32 = 0x1000;
        let n = images.len() as u32;
        let names = 24;
        let langs = names + 16 + 8 * n;
        let leaves = langs + 24 * n;
        let mut at = leaves + 16 * n;
        let dir = |count: u32| [0, 0, 0, count << 16];
        let mut words: Vec<u32> = Vec::new();
        words.extend(dir(1));
        words.extend([3, names | 0x8000_0000]);
        words.extend(dir(n));
        for i in 0..n {
            words.extend([i + 1, (langs + 24 * i) | 0x8000_0000]);
        }
        for i in 0..n {
            words.extend(dir(1));
            words.extend([1033, leaves + 16 * i]);
        }
        for image in images {
            words.extend([VA + at, image.len() as u32, 0, 0]);
            at += image.len() as u32;
        }
        let mut section: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        images.iter().for_each(|i| section.extend(i));

        let mut out = vec![0_u8; 0x200];
        let mut put = |at: usize, bytes: &[u8]| out[at..at + bytes.len()].copy_from_slice(bytes);
        put(0, b"MZ");
        put(0x3c, &0x40_u32.to_le_bytes());
        put(0x40, b"PE\0\0");
        put(0x46, &1_u16.to_le_bytes());
        put(0x54, &240_u16.to_le_bytes());
        put(0x58, &0x20b_u16.to_le_bytes());
        put(0x58 + 112 + 16, &VA.to_le_bytes());
        let header = 0x58 + 240;
        put(header + 12, &VA.to_le_bytes());
        put(header + 16, &(section.len() as u32).to_le_bytes());
        put(header + 20, &0x200_u32.to_le_bytes());
        out.extend(section);
        out
    }

    fn decoded(png: &[u8]) -> Picture {
        decode_png(Cursor::new(png.to_vec())).unwrap()
    }

    #[test]
    fn takes_the_largest_icon_of_a_program() {
        let home = TempHome::new("exe");
        let path = home.path().join("Game.exe");
        let small = dib(96, |_| [255, 0, 0, 255]);
        let big = dib(256, |y| {
            if y < 128 {
                [0, 200, 0, 255]
            } else {
                [0, 0, 200, 255]
            }
        });
        std::fs::write(&path, exe(&[small, big])).unwrap();
        let icon = decoded(&load_icon(&path).unwrap());
        assert_eq!((icon.width, icon.height), (ICON_SIDE, ICON_SIDE));
        assert_eq!(icon.rgba[..4], [0, 200, 0, 255], "top row first");
        assert_eq!(icon.rgba[icon.rgba.len() - 4..], [0, 0, 200, 255]);
    }

    #[test]
    fn png_icons_inside_a_program_work_too() {
        let home = TempHome::new("exepng");
        let path = home.path().join("Game.exe");
        let png = encode_png(128, &plain(128, 128, [9, 8, 7, 255]).rgba).unwrap();
        std::fs::write(&path, exe(&[png])).unwrap();
        let icon = decoded(&load_icon(&path).unwrap());
        assert_eq!((icon.width, &icon.rgba[..4]), (128, &[9, 8, 7, 255][..]));
    }

    #[test]
    fn broken_or_small_files_give_no_icon() {
        let home = TempHome::new("broken");
        let path = home.path().join("Game.exe");
        let whole = exe(&[dib(128, |_| [1, 2, 3, 255])]);
        // Cut anywhere and with any byte of the headers changed: never a panic.
        for cut in (0..whole.len()).step_by(97) {
            std::fs::write(&path, &whole[..cut]).unwrap();
            assert_eq!(load_icon(&path), None, "cut at {cut}");
        }
        for at in 0..0x2a0 {
            let mut damaged = whole.clone();
            damaged[at] = 0xff;
            std::fs::write(&path, &damaged).unwrap();
            let _ = load_icon(&path);
        }
        std::fs::write(&path, exe(&[dib(48, |_| [1, 2, 3, 255])])).unwrap();
        assert_eq!(load_icon(&path), None);
    }

    #[test]
    fn transparent_pixels_do_not_darken_the_edge() {
        let mut picture = plain(256, 256, [0, 0, 0, 0]);
        for row in picture.rgba.as_chunks_mut::<{ 256 * 4 }>().0 {
            row[..128 * 4 + 4].copy_from_slice(&[250, 100, 50, 255].repeat(129));
        }
        let small = shrink(&picture, 192);
        for p in small.as_chunks::<4>().0.iter().filter(|p| p[3] > 0) {
            assert_eq!(p[..3], [250, 100, 50]);
        }
    }

    #[test]
    fn wide_pictures_are_centred() {
        let small = shrink(&plain(256, 128, [1, 2, 3, 255]), 128);
        let alpha = |x: usize, y: usize| small[(y * 128 + x) * 4 + 3];
        assert_eq!((alpha(64, 10), alpha(64, 64), alpha(0, 64)), (0, 255, 255));
    }

    #[test]
    fn noisy_pictures_still_fit() {
        let mut seed = 1_u32;
        let mut noise = plain(256, 256, [0, 0, 0, 255]);
        for byte in &mut noise.rgba {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *byte = (seed >> 24) as u8;
        }
        let png = encode_icon(&noise).unwrap();
        assert!(png.len() <= MAX_ICON_BYTES);
        assert!(decoded(&png).width >= 96);
    }

    #[test]
    fn the_games_own_program_goes_first() {
        let home = TempHome::new("exes");
        let dir = home.path().join("VRChat");
        std::fs::create_dir_all(dir.join("Basis Unity_Data")).unwrap();
        for (name, size) in [
            ("UnityCrashHandler64.exe", 900),
            ("launch.exe", 5),
            ("VRChat.exe", 50),
            ("Basis Unity.exe", 40),
            ("notes.txt", 1000),
        ] {
            std::fs::write(dir.join(name), vec![0; size]).unwrap();
        }
        let names: Vec<_> = game_exes(&dir)
            .into_iter()
            .map(|p| p.file_name().unwrap().to_str().unwrap().to_owned())
            .collect();
        assert_eq!(names, ["VRChat.exe", "Basis Unity.exe"]);
    }
}
