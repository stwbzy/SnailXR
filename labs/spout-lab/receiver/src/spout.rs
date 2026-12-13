//! The Spout2 shared-memory layout and the pure helpers of the receiver: no
//! Windows calls, so this module builds and is tested on Linux too.
//!
//! Layout written from the public Spout2 SDK description (BSD-2):
//! - `SpoutSenderNames`: a list of fixed 256-byte slots, each a NUL-terminated
//!   sender name; the list ends at the first empty slot.
//! - `ActiveSenderName`: one 256-byte slot.
//! - `<sender name>`: a 280-byte `SharedTextureInfo`, little-endian:
//!   `shareHandle u32, width u32, height u32, format u32, usage u32,
//!   description [u8; 256], partnerId u32`.

pub const NAME_SLOT: usize = 256;
pub const SENDER_NAMES_MAP: &str = "SpoutSenderNames";
pub const ACTIVE_SENDER_MAP: &str = "ActiveSenderName";
pub const SHARED_INFO_LEN: usize = 280;

/// The NUL-terminated text at the start of `bytes` (ANSI; non-ASCII bytes are
/// replaced, which only affects how a name is printed).
pub fn c_string(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

/// Sender names in a `SpoutSenderNames` buffer, in slot order.
pub fn sender_names(buf: &[u8]) -> Vec<String> {
    buf.as_chunks::<NAME_SLOT>()
        .0
        .iter()
        .take_while(|slot| slot[0] != 0)
        .map(|slot| c_string(slot))
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedTextureInfo {
    pub share_handle: u32,
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub usage: u32,
    pub description: String,
    pub partner_id: u32,
}

fn u32_at(buf: &[u8; SHARED_INFO_LEN], at: usize) -> u32 {
    u32::from_le_bytes([buf[at], buf[at + 1], buf[at + 2], buf[at + 3]])
}

impl SharedTextureInfo {
    pub fn parse(buf: &[u8; SHARED_INFO_LEN]) -> Self {
        Self {
            share_handle: u32_at(buf, 0),
            width: u32_at(buf, 4),
            height: u32_at(buf, 8),
            format: u32_at(buf, 12),
            usage: u32_at(buf, 16),
            description: description(&buf[20..276]),
            partner_id: u32_at(buf, 276),
        }
    }

    /// The handle as Windows expects it: Spout stores the 32-bit value of a
    /// legacy shared handle, which 64-bit code sign-extends (`LongToHandle`).
    pub fn handle_value(&self) -> isize {
        self.share_handle as i32 as isize
    }
}

/// Older senders write the description as UTF-16, newer ones as bytes.
fn description(bytes: &[u8]) -> String {
    let looks_utf16 = bytes.len() >= 4 && bytes[0] != 0 && bytes[1] == 0 && bytes[3] == 0;
    if looks_utf16 {
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .take_while(|&u| u != 0)
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        c_string(bytes)
    }
}

/// DXGI format numbers a Spout sender is likely to use.
pub fn format_name(format: u32) -> &'static str {
    match format {
        0 => "UNKNOWN (sender default, BGRA8)",
        9 => "R16G16B16A16_TYPELESS",
        10 => "R16G16B16A16_FLOAT",
        23 => "R10G10B10A2_TYPELESS",
        24 => "R10G10B10A2_UNORM",
        27 => "R8G8B8A8_TYPELESS",
        28 => "R8G8B8A8_UNORM",
        29 => "R8G8B8A8_UNORM_SRGB",
        87 => "B8G8R8A8_UNORM",
        88 => "B8G8R8X8_UNORM",
        90 => "B8G8R8A8_TYPELESS",
        91 => "B8G8R8A8_UNORM_SRGB",
        _ => "other",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Order {
    Rgba,
    Bgra,
}

fn byte_order(format: u32) -> Option<Order> {
    match format {
        27..=29 => Some(Order::Rgba),
        87 | 88 | 90 | 91 => Some(Order::Bgra),
        _ => None,
    }
}

/// Bytes per pixel of the formats the receiver can copy out.
pub fn bytes_per_pixel(format: u32) -> Option<usize> {
    match format {
        9 | 10 => Some(8),
        23 | 24 | 27..=29 | 87 | 88 | 90 | 91 => Some(4),
        _ => None,
    }
}

/// A 32-bit top-down BMP of a mapped 8-bit RGBA/BGRA image, or `None` for a
/// format it cannot show. `pixels` holds `height` rows of `row_pitch` bytes.
pub fn bmp(
    width: u32,
    height: u32,
    row_pitch: usize,
    pixels: &[u8],
    format: u32,
) -> Option<Vec<u8>> {
    let order = byte_order(format)?;
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || row_pitch < w * 4 || pixels.len() < row_pitch * (h - 1) + w * 4 {
        return None;
    }
    let image_len = w * h * 4;
    let mut out = Vec::with_capacity(54 + image_len);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&((54 + image_len) as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(width as i32).to_le_bytes());
    out.extend_from_slice(&(-(height as i32)).to_le_bytes()); // top-down
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&(image_len as u32).to_le_bytes());
    out.extend_from_slice(&2835u32.to_le_bytes());
    out.extend_from_slice(&2835u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for row in 0..h {
        let line = &pixels[row * row_pitch..row * row_pitch + w * 4];
        for px in line.as_chunks::<4>().0 {
            match order {
                Order::Bgra => out.extend_from_slice(&[px[0], px[1], px[2], 255]),
                Order::Rgba => out.extend_from_slice(&[px[2], px[1], px[0], 255]),
            }
        }
    }
    Some(out)
}

/// A cheap fingerprint of a frame (FNV-1a over a sparse grid of pixels), to
/// count how many distinct frames were received.
pub fn fingerprint(width: u32, height: u32, row_pitch: usize, pixels: &[u8], bpp: usize) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let (w, h) = (width as usize, height as usize);
    for gy in 0..16 {
        for gx in 0..16 {
            let x = (gx * 2 + 1) * w / 32;
            let y = (gy * 2 + 1) * h / 32;
            let at = y * row_pitch + x * bpp;
            for &b in pixels.get(at..at + bpp).unwrap_or(&[]) {
                hash ^= u64::from(b);
                hash = hash.wrapping_mul(0x0100_0000_01b3);
            }
        }
    }
    hash
}

/// Summary of a list of durations in milliseconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Summary {
    pub count: usize,
    pub mean: f64,
    pub p50: f64,
    pub p95: f64,
    pub max: f64,
}

pub fn summarize(samples: &[f64]) -> Option<Summary> {
    if samples.is_empty() {
        return None;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    let pick = |q: f64| sorted[((sorted.len() - 1) as f64 * q).round() as usize];
    Some(Summary {
        count: sorted.len(),
        mean: sorted.iter().sum::<f64>() / sorted.len() as f64,
        p50: pick(0.50),
        p95: pick(0.95),
        max: sorted[sorted.len() - 1],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(name: &str) -> [u8; NAME_SLOT] {
        let mut s = [0u8; NAME_SLOT];
        s[..name.len()].copy_from_slice(name.as_bytes());
        s
    }

    #[test]
    fn names_stop_at_first_empty_slot() {
        let mut buf = Vec::new();
        buf.extend_from_slice(&slot("VRCSender1"));
        buf.extend_from_slice(&slot("Other"));
        buf.extend_from_slice(&[0u8; NAME_SLOT]);
        buf.extend_from_slice(&slot("Stale"));
        assert_eq!(sender_names(&buf), ["VRCSender1", "Other"]);
        assert!(sender_names(&[0u8; NAME_SLOT * 4]).is_empty());
    }

    #[test]
    fn shared_info_fields_and_handle_sign_extension() {
        let mut buf = [0u8; SHARED_INFO_LEN];
        buf[0..4].copy_from_slice(&0xC000_1234u32.to_le_bytes());
        buf[4..8].copy_from_slice(&1920u32.to_le_bytes());
        buf[8..12].copy_from_slice(&1080u32.to_le_bytes());
        buf[12..16].copy_from_slice(&87u32.to_le_bytes());
        buf[16..20].copy_from_slice(&0u32.to_le_bytes());
        buf[20..29].copy_from_slice(b"VRChat.ex");
        buf[276..280].copy_from_slice(&7u32.to_le_bytes());
        let info = SharedTextureInfo::parse(&buf);
        assert_eq!(
            (info.width, info.height, info.format, info.partner_id),
            (1920, 1080, 87, 7)
        );
        assert_eq!(info.description, "VRChat.ex");
        assert_eq!(info.handle_value(), 0xC000_1234u32 as i32 as isize);
        assert!(info.handle_value() < 0);
    }

    #[test]
    fn utf16_description() {
        let mut buf = [0u8; SHARED_INFO_LEN];
        for (i, c) in "Unity".encode_utf16().enumerate() {
            buf[20 + i * 2..22 + i * 2].copy_from_slice(&c.to_le_bytes());
        }
        assert_eq!(SharedTextureInfo::parse(&buf).description, "Unity");
    }

    #[test]
    fn bmp_swaps_rgba_and_honours_pitch() {
        // 2x2 RGBA with an 12-byte pitch (4 bytes of padding per row).
        let px = [
            10, 20, 30, 40, 11, 21, 31, 41, 0, 0, 0, 0, //
            12, 22, 32, 42, 13, 23, 33, 43, 0, 0, 0, 0,
        ];
        let out = bmp(2, 2, 12, &px, 28).unwrap();
        assert_eq!(&out[..2], b"BM");
        assert_eq!(out.len(), 54 + 16);
        assert_eq!(i32::from_le_bytes(out[22..26].try_into().unwrap()), -2);
        assert_eq!(&out[54..58], &[30, 20, 10, 255]);
        assert_eq!(&out[66..70], &[33, 23, 13, 255]);
        // Unity often shares a TYPELESS texture: same bytes, same order.
        assert_eq!(bmp(2, 2, 12, &px, 27).unwrap(), out);
        let bgra = bmp(2, 2, 12, &px, 87).unwrap();
        assert_eq!(bmp(2, 2, 12, &px, 90).unwrap(), bgra);
        assert_eq!(&bgra[54..58], &[10, 20, 30, 255]);
    }

    #[test]
    fn bmp_rejects_unknown_format_and_short_buffers() {
        assert!(bmp(2, 2, 8, &[0; 16], 10).is_none());
        assert!(bmp(2, 2, 8, &[0; 15], 87).is_none());
        assert!(bmp(2, 2, 4, &[0; 16], 87).is_none());
    }

    #[test]
    fn fingerprint_changes_with_content() {
        let a = vec![0u8; 64 * 64 * 4];
        let fa = fingerprint(64, 64, 256, &a, 4);
        assert_eq!(fa, fingerprint(64, 64, 256, &a, 4));
        // The first sampled pixel is (x, y) = (2, 2) on a 64x64 image.
        let mut b = a.clone();
        b[2 * 256 + 2 * 4] = 9;
        assert_ne!(fa, fingerprint(64, 64, 256, &b, 4));
        // A pixel between grid points is not sampled.
        let mut c = a.clone();
        c[0] = 9;
        assert_eq!(fa, fingerprint(64, 64, 256, &c, 4));
    }

    #[test]
    fn summary_percentiles() {
        let s = summarize(&[4.0, 1.0, 3.0, 2.0, 5.0]).unwrap();
        assert_eq!((s.count, s.p50, s.max), (5, 3.0, 5.0));
        assert!((s.mean - 3.0).abs() < 1e-9);
        assert!(summarize(&[]).is_none());
    }
}
