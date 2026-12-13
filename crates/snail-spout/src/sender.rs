//! The Spout2 shared-memory layout a receiver reads, and the pixel formats a
//! sender may share.
//!
//! Written from the public description in the Spout2 SDK (leadedge/Spout2,
//! BSD-2-Clause); no code of it is used:
//! - `SpoutSenderNames`: fixed 256-byte slots, each a NUL-terminated sender
//!   name; the list ends at the first empty slot.
//! - `ActiveSenderName`: one 256-byte slot.
//! - `<sender name>`: a 280-byte `SharedTextureInfo`, little endian:
//!   `shareHandle u32, width u32, height u32, format u32 (DXGI), usage u32,
//!   description [u8; 256], partnerId u32`.

/// Length of one sender-name slot.
pub const NAME_SLOT: usize = 256;
/// Shared memory holding the list of senders.
pub const SENDER_NAMES_MAP: &str = "SpoutSenderNames";
/// Shared memory holding the name of the active sender.
pub const ACTIVE_SENDER_MAP: &str = "ActiveSenderName";
/// Length of a sender's `SharedTextureInfo`.
pub const SHARED_INFO_LEN: usize = 280;

/// The NUL-terminated text at the start of `bytes` (non-UTF-8 bytes are
/// replaced, which only changes how a name is shown).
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

/// The sender to receive: `wanted` if given, else the active sender if it is
/// listed, else the first one whose name contains `prefer`, else the first.
pub fn choose_sender(
    names: &[String],
    active: Option<&str>,
    wanted: Option<&str>,
    prefer: &str,
) -> Option<String> {
    if let Some(name) = wanted {
        return names.iter().any(|n| n == name).then(|| name.to_owned());
    }
    active
        .filter(|a| names.iter().any(|n| n == a))
        .map(str::to_owned)
        .or_else(|| names.iter().find(|n| n.contains(prefer)).cloned())
        .or_else(|| names.first().cloned())
}

/// A sender's description of its shared texture.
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
    /// legacy shared handle, which 64-bit code sign-extends.
    pub fn handle_value(&self) -> isize {
        self.share_handle as i32 as isize
    }

    /// Whether `other` describes the same texture (a sender that resizes or
    /// restarts publishes a new handle or size).
    pub fn same_texture(&self, other: &Self) -> bool {
        (self.share_handle, self.width, self.height, self.format)
            == (other.share_handle, other.width, other.height, other.format)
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
        0 => "UNKNOWN",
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

/// How the bytes of a supported 8-bit format map to RGBA.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelOrder {
    /// R, G, B, A: copied as is.
    Rgba,
    /// B, G, R, A: red and blue swapped.
    Bgra,
    /// B, G, R, X: swapped, alpha set opaque.
    Bgrx,
}

/// The order of an 8-bit RGBA/BGRA format, or `None` for a format the
/// receiver does not convert.
pub fn pixel_order(format: u32) -> Option<PixelOrder> {
    match format {
        27..=29 => Some(PixelOrder::Rgba),
        87 | 90 | 91 => Some(PixelOrder::Bgra),
        88 => Some(PixelOrder::Bgrx),
        _ => None,
    }
}

/// Copies `height` rows of `width` pixels from `src` (rows `src_pitch` bytes
/// apart, in `order`) into `dst` as tightly packed R, G, B, A rows
/// (`DRM_FORMAT_ABGR8888`). With `opaque`, alpha is set to 255: a game's
/// render texture often carries meaningless alpha, which OBS would show as
/// transparency. Returns `false`, copying nothing, if a buffer is too small.
pub fn copy_to_rgba(
    src: &[u8],
    src_pitch: usize,
    width: usize,
    height: usize,
    order: PixelOrder,
    opaque: bool,
    dst: &mut [u8],
) -> bool {
    let row = width * 4;
    if width == 0 || height == 0 || src_pitch < row || src.len() < src_pitch * (height - 1) + row {
        return false;
    }
    if dst.len() < row * height {
        return false;
    }
    for (y, out) in dst[..row * height].chunks_exact_mut(row).enumerate() {
        let line = &src[y * src_pitch..y * src_pitch + row];
        let alpha_mask = if opaque || order == PixelOrder::Bgrx {
            0xff
        } else {
            0
        };
        match order {
            PixelOrder::Rgba if alpha_mask == 0 => out.copy_from_slice(line),
            PixelOrder::Rgba => {
                for (o, i) in out
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(line.as_chunks::<4>().0)
                {
                    *o = [i[0], i[1], i[2], i[3] | alpha_mask];
                }
            }
            PixelOrder::Bgra | PixelOrder::Bgrx => {
                for (o, i) in out
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(line.as_chunks::<4>().0)
                {
                    *o = [i[2], i[1], i[0], i[3] | alpha_mask];
                }
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(name: &str) -> [u8; NAME_SLOT] {
        let mut s = [0u8; NAME_SLOT];
        s[..name.len()].copy_from_slice(name.as_bytes());
        s
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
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
        assert!(sender_names(&[1u8; 10]).is_empty());
    }

    #[test]
    fn choosing_a_sender() {
        let list = names(&["Other", "VRCSender1", "VRCSender2"]);
        assert_eq!(
            choose_sender(&list, Some("VRCSender2"), None, "VRC").unwrap(),
            "VRCSender2"
        );
        assert_eq!(
            choose_sender(&list, Some("Gone"), None, "VRC").unwrap(),
            "VRCSender1"
        );
        assert_eq!(choose_sender(&list, None, None, "Nope").unwrap(), "Other");
        assert_eq!(
            choose_sender(&list, None, Some("Other"), "VRC").unwrap(),
            "Other"
        );
        assert!(choose_sender(&list, None, Some("Missing"), "VRC").is_none());
        assert!(choose_sender(&[], None, None, "VRC").is_none());
    }

    #[test]
    fn shared_info_fields_and_handle_sign_extension() {
        let mut buf = [0u8; SHARED_INFO_LEN];
        buf[0..4].copy_from_slice(&0xC000_1234u32.to_le_bytes());
        buf[4..8].copy_from_slice(&1920u32.to_le_bytes());
        buf[8..12].copy_from_slice(&1080u32.to_le_bytes());
        buf[12..16].copy_from_slice(&28u32.to_le_bytes());
        buf[20..29].copy_from_slice(b"VRChat.ex");
        buf[276..280].copy_from_slice(&7u32.to_le_bytes());
        let info = SharedTextureInfo::parse(&buf);
        assert_eq!(
            (info.width, info.height, info.format, info.partner_id),
            (1920, 1080, 28, 7)
        );
        assert_eq!(info.description, "VRChat.ex");
        assert!(info.handle_value() < 0);
        let mut moved = info.clone();
        moved.description = "other".into();
        assert!(info.same_texture(&moved));
        moved.width = 1280;
        assert!(!info.same_texture(&moved));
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
    fn rgba_copy_drops_the_pitch_padding() {
        let src = [
            1, 2, 3, 4, 5, 6, 7, 8, 0, 0, 0, 0, //
            9, 10, 11, 12, 13, 14, 15, 16,
        ];
        let mut dst = [0u8; 16];
        assert!(copy_to_rgba(
            &src,
            12,
            2,
            2,
            PixelOrder::Rgba,
            false,
            &mut dst
        ));
        assert_eq!(dst, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
        assert!(copy_to_rgba(
            &src,
            12,
            2,
            2,
            PixelOrder::Rgba,
            true,
            &mut dst
        ));
        assert_eq!(
            dst,
            [1, 2, 3, 255, 5, 6, 7, 255, 9, 10, 11, 255, 13, 14, 15, 255]
        );
    }

    #[test]
    fn bgra_and_bgrx_are_swizzled() {
        let src = [10, 20, 30, 40];
        let mut dst = [0u8; 4];
        assert!(copy_to_rgba(
            &src,
            4,
            1,
            1,
            PixelOrder::Bgra,
            false,
            &mut dst
        ));
        assert_eq!(dst, [30, 20, 10, 40]);
        assert!(copy_to_rgba(
            &src,
            4,
            1,
            1,
            PixelOrder::Bgra,
            true,
            &mut dst
        ));
        assert_eq!(dst, [30, 20, 10, 255]);
        assert!(copy_to_rgba(
            &src,
            4,
            1,
            1,
            PixelOrder::Bgrx,
            false,
            &mut dst
        ));
        assert_eq!(dst, [30, 20, 10, 255]);
        assert_eq!(pixel_order(28), Some(PixelOrder::Rgba));
        assert_eq!(pixel_order(90), Some(PixelOrder::Bgra));
        assert_eq!(pixel_order(10), None);
    }

    #[test]
    fn short_buffers_copy_nothing() {
        let mut dst = [7u8; 16];
        assert!(!copy_to_rgba(
            &[0; 15],
            8,
            2,
            2,
            PixelOrder::Rgba,
            false,
            &mut dst
        ));
        assert!(!copy_to_rgba(
            &[0; 16],
            4,
            2,
            2,
            PixelOrder::Rgba,
            false,
            &mut dst
        ));
        assert!(!copy_to_rgba(
            &[0; 16],
            8,
            2,
            2,
            PixelOrder::Rgba,
            false,
            &mut dst[..15]
        ));
        assert!(!copy_to_rgba(
            &[0; 16],
            8,
            2,
            0,
            PixelOrder::Rgba,
            false,
            &mut dst
        ));
        assert_eq!(dst, [7u8; 16]);
    }
}
