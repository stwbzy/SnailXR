//! Dedicated Linux `AF_UNIX` `SOCK_SEQPACKET` IPC channel (`dashboard.sock`) for
//! OpenVR dashboard overlay applications (e.g. Standable VR UI) running alongside
//! or without a primary VR game.
//!
//! Kept completely separate from Canal B (`frame.sock`) so a background dashboard
//! overlay never competes with an active VR game's zero-copy eye pipeline, works
//! with both OpenVR and OpenXR games as well as standalone desktop mode, and
//! receives isolated pointer/scroll/keyboard/quit events without touching host
//! `/dev/uinput`.

use std::fs;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::connect::{
    accept_seqpacket, bind_seqpacket, connect_seqpacket_timeout, create_seqpacket_pair,
    listen_seqpacket, peer_pid, poll_fd_readable, recv_seqpacket_with_fd, send_seqpacket_with_fd,
    set_nonblocking_fd, validate_private_parent, verify_same_user,
};
use crate::frame_ipc::{
    RegisterImageMsg, UnregisterImageMsg, UploadRawImageMsg, MAX_RAW_UPLOAD_BYTES,
    MAX_RAW_UPLOAD_DIM,
};

/// Default socket filename inside SnailXR's private runtime directory.
pub const DASHBOARD_SOCKET_NAME: &str = "dashboard.sock";
/// Wire protocol version for `dashboard.sock`.
pub const DASHBOARD_IPC_VERSION: u16 = 1;
/// Fixed wire size for client-to-server dashboard IPC packets.
pub const DASHBOARD_CLIENT_MSG_LEN: usize = 160;
/// Fixed wire size for server-to-client dashboard IPC packets.
pub const DASHBOARD_SERVER_MSG_LEN: usize = 48;
/// Maximum UTF-8 bytes stored for a dashboard overlay key or display name.
pub const MAX_DASHBOARD_TEXT_BYTES: usize = 56;

const MSG_REGISTER_DASHBOARD: u8 = 1;
const MSG_REGISTER_IMAGE: u8 = 2;
const MSG_UNREGISTER_IMAGE: u8 = 3;
const MSG_UPLOAD_RAW_IMAGE: u8 = 4;
const MSG_SUBMIT_FRAME: u8 = 5;
const MSG_UNREGISTER_DASHBOARD: u8 = 6;

const SRV_SET_VISIBILITY: u8 = 1;
const SRV_POINTER_MOVE: u8 = 2;
const SRV_POINTER_BUTTON: u8 = 3;
const SRV_POINTER_SCROLL: u8 = 4;
const SRV_KEYBOARD_INPUT: u8 = 5;
const SRV_KEYBOARD_DONE: u8 = 6;
const SRV_REQUEST_QUIT: u8 = 7;

/// Pointer button codes carried in [`DashboardServerMessage::PointerButton`].
pub const DASHBOARD_BUTTON_LEFT: u8 = 0;
pub const DASHBOARD_BUTTON_RIGHT: u8 = 1;
pub const DASHBOARD_BUTTON_MIDDLE: u8 = 2;

/// Registration metadata for one OpenVR dashboard overlay.
#[derive(Clone, Debug, PartialEq)]
pub struct DashboardOverlayInfo {
    pub overlay_id: u64,
    pub width: u32,
    pub height: u32,
    pub mouse_scale: [f32; 2],
    pub key: String,
    pub name: String,
}

/// Frame submission for one registered dashboard overlay.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DashboardSubmitFrameMsg {
    pub overlay_id: u64,
    pub image_id: u64,
    pub width: u32,
    pub height: u32,
    pub uv_bounds: [f32; 4],
    pub flags: u32,
}

/// Client-to-server `dashboard.sock` message.
#[derive(Debug)]
pub enum DashboardClientMessage {
    RegisterDashboard(DashboardOverlayInfo),
    RegisterImage {
        msg: RegisterImageMsg,
        dmabuf_fd: OwnedFd,
    },
    UnregisterImage(UnregisterImageMsg),
    UploadRawImage {
        msg: UploadRawImageMsg,
        rgba_fd: OwnedFd,
    },
    SubmitFrame {
        msg: DashboardSubmitFrameMsg,
        acquire_sync_fd: Option<OwnedFd>,
    },
    UnregisterDashboard {
        overlay_id: u64,
    },
}

/// Server-to-client `dashboard.sock` event message.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DashboardServerMessage {
    SetVisibility {
        overlay_id: u64,
        visible: bool,
        active: bool,
    },
    PointerMove {
        overlay_id: u64,
        u: f32,
        v: f32,
    },
    PointerButton {
        overlay_id: u64,
        button: u8,
        pressed: bool,
        u: f32,
        v: f32,
    },
    PointerScroll {
        overlay_id: u64,
        dx: f32,
        dy: f32,
    },
    KeyboardInput {
        overlay_id: u64,
        len: u8,
        bytes: [u8; 8],
    },
    KeyboardDone {
        overlay_id: u64,
    },
    RequestQuit,
}

/// Server-side `SOCK_SEQPACKET` listener for dashboard overlay clients.
pub struct DashboardIpcListener {
    fd: OwnedFd,
    path: PathBuf,
}

impl DashboardIpcListener {
    pub fn bind(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        validate_private_parent(&path)?;
        if path.exists() {
            let _ = fs::remove_file(&path);
        }
        let fd = bind_seqpacket(&path)?;
        listen_seqpacket(&fd, 8)?;
        Ok(Self { fd, path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn accept(&self) -> io::Result<DashboardIpcServerConn> {
        let fd = accept_seqpacket(&self.fd)?;
        verify_same_user(&fd)?;
        set_nonblocking_fd(fd.as_raw_fd(), true)?;
        let pid = peer_pid(&fd);
        Ok(DashboardIpcServerConn { fd, peer_pid: pid })
    }
}

impl Drop for DashboardIpcListener {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Accepted server-side connection to one dashboard overlay client.
pub struct DashboardIpcServerConn {
    fd: OwnedFd,
    peer_pid: Option<u32>,
}

impl DashboardIpcServerConn {
    pub fn peer_pid(&self) -> Option<u32> {
        self.peer_pid
    }

    pub fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        set_nonblocking_fd(self.fd.as_raw_fd(), nonblocking)
    }

    pub fn recv_message(&self, dontwait: bool) -> io::Result<Option<DashboardClientMessage>> {
        let mut buf = [0_u8; DASHBOARD_CLIENT_MSG_LEN];
        match recv_seqpacket_with_fd(self.fd.as_raw_fd(), &mut buf, dontwait)? {
            None => Ok(None),
            Some((n, fd)) => {
                if n != DASHBOARD_CLIENT_MSG_LEN {
                    return Err(invalid_data("truncated DashboardIpc client message"));
                }
                Ok(Some(decode_client_message(&buf, fd)?))
            }
        }
    }

    pub fn send_message(&self, msg: DashboardServerMessage, dontwait: bool) -> io::Result<()> {
        let payload = encode_server_message(msg);
        let sent = send_seqpacket_with_fd(self.fd.as_raw_fd(), &payload, None, dontwait)?;
        if sent != payload.len() {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "short DashboardIpc server write",
            ));
        }
        Ok(())
    }
}

/// Client-side `dashboard.sock` connection owned by `snail-vrclient`.
pub struct DashboardIpcClient {
    fd: OwnedFd,
}

impl DashboardIpcClient {
    pub fn connect_timeout(path: impl AsRef<Path>, timeout: Duration) -> io::Result<Self> {
        let fd = connect_seqpacket_timeout(path.as_ref(), timeout)?;
        Ok(Self { fd })
    }

    pub fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        set_nonblocking_fd(self.fd.as_raw_fd(), nonblocking)
    }

    pub fn poll_readable(&self, timeout_ms: i32) -> bool {
        poll_fd_readable(self.fd.as_raw_fd(), timeout_ms)
    }

    fn send_client_payload(
        &self,
        payload: &[u8; DASHBOARD_CLIENT_MSG_LEN],
        fd: Option<&impl AsRawFd>,
        dontwait: bool,
        short_err: &'static str,
    ) -> io::Result<()> {
        let sent = send_seqpacket_with_fd(
            self.fd.as_raw_fd(),
            payload,
            fd.map(AsRawFd::as_raw_fd),
            dontwait,
        )?;
        if sent != payload.len() {
            return Err(io::Error::new(io::ErrorKind::WriteZero, short_err));
        }
        Ok(())
    }

    pub fn register_dashboard(
        &self,
        info: &DashboardOverlayInfo,
        dontwait: bool,
    ) -> io::Result<()> {
        let payload = encode_register_dashboard(info);
        self.send_client_payload(
            &payload,
            None::<&OwnedFd>,
            dontwait,
            "short RegisterDashboard",
        )
    }

    pub fn register_image(
        &self,
        msg: RegisterImageMsg,
        dmabuf_fd: &impl AsRawFd,
        dontwait: bool,
    ) -> io::Result<()> {
        let payload = encode_register_image(msg);
        self.send_client_payload(&payload, Some(dmabuf_fd), dontwait, "short RegisterImage")
    }

    pub fn unregister_image(&self, msg: UnregisterImageMsg, dontwait: bool) -> io::Result<()> {
        let payload = encode_unregister_image(msg);
        self.send_client_payload(
            &payload,
            None::<&OwnedFd>,
            dontwait,
            "short UnregisterImage",
        )
    }

    pub fn upload_raw_image(
        &self,
        msg: UploadRawImageMsg,
        rgba_fd: &impl AsRawFd,
        dontwait: bool,
    ) -> io::Result<()> {
        let payload = encode_upload_raw_image(msg);
        self.send_client_payload(&payload, Some(rgba_fd), dontwait, "short UploadRawImage")
    }

    pub fn submit_frame(
        &self,
        msg: DashboardSubmitFrameMsg,
        acquire_sync_fd: Option<&impl AsRawFd>,
        dontwait: bool,
    ) -> io::Result<()> {
        let payload = encode_submit_frame(msg);
        self.send_client_payload(&payload, acquire_sync_fd, dontwait, "short SubmitFrame")
    }

    pub fn unregister_dashboard(&self, overlay_id: u64, dontwait: bool) -> io::Result<()> {
        let payload = encode_unregister_dashboard(overlay_id);
        self.send_client_payload(
            &payload,
            None::<&OwnedFd>,
            dontwait,
            "short UnregisterDashboard",
        )
    }

    pub fn try_recv_server_message(&self) -> io::Result<Option<DashboardServerMessage>> {
        let mut buf = [0_u8; DASHBOARD_SERVER_MSG_LEN];
        match recv_seqpacket_with_fd(self.fd.as_raw_fd(), &mut buf, true) {
            Ok(None) => Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "dashboard IPC server closed connection",
            )),
            Ok(Some((n, _fd))) => {
                if n != DASHBOARD_SERVER_MSG_LEN {
                    return Err(invalid_data("truncated DashboardIpc server message"));
                }
                Ok(Some(decode_server_message(&buf)?))
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(e) => Err(e),
        }
    }
}

/// Creates a connected `(DashboardIpcClient, DashboardIpcServerConn)` pair for unit tests.
pub fn dashboard_seqpacket_pair() -> io::Result<(DashboardIpcClient, DashboardIpcServerConn)> {
    let (a, b) = create_seqpacket_pair()?;
    let pid = peer_pid(&b);
    Ok((
        DashboardIpcClient { fd: a },
        DashboardIpcServerConn {
            fd: b,
            peer_pid: pid,
        },
    ))
}

fn invalid_data(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

fn write_u16(buf: &mut [u8], off: usize, v: u16) {
    buf[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

fn write_u32(buf: &mut [u8], off: usize, v: u32) {
    buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

fn write_u64(buf: &mut [u8], off: usize, v: u64) {
    buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

fn write_f32(buf: &mut [u8], off: usize, v: f32) {
    buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

fn read_u16(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

fn read_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

fn read_u64(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
        buf[off + 6],
        buf[off + 7],
    ])
}

fn read_f32(buf: &[u8], off: usize) -> f32 {
    f32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

fn write_truncated_utf8(dst: &mut [u8], text: &str) -> u8 {
    let mut end = text.len().min(dst.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    dst[..end].copy_from_slice(&text.as_bytes()[..end]);
    end as u8
}

fn read_utf8(src: &[u8], len: u8) -> io::Result<String> {
    let n = usize::from(len);
    if n > src.len() {
        return Err(invalid_data("dashboard text length out of bounds"));
    }
    std::str::from_utf8(&src[..n])
        .map(str::to_owned)
        .map_err(|_| invalid_data("dashboard text is not valid UTF-8"))
}

fn encode_register_dashboard(info: &DashboardOverlayInfo) -> [u8; DASHBOARD_CLIENT_MSG_LEN] {
    let mut b = [0_u8; DASHBOARD_CLIENT_MSG_LEN];
    write_u16(&mut b, 0, DASHBOARD_IPC_VERSION);
    b[2] = MSG_REGISTER_DASHBOARD;
    write_u64(&mut b, 8, info.overlay_id);
    write_u32(&mut b, 16, info.width);
    write_u32(&mut b, 20, info.height);
    write_f32(&mut b, 24, info.mouse_scale[0]);
    write_f32(&mut b, 28, info.mouse_scale[1]);
    let key_len = write_truncated_utf8(&mut b[34..34 + MAX_DASHBOARD_TEXT_BYTES], &info.key);
    let name_len = write_truncated_utf8(&mut b[90..90 + MAX_DASHBOARD_TEXT_BYTES], &info.name);
    b[32] = key_len;
    b[33] = name_len;
    b
}

fn encode_register_image(msg: RegisterImageMsg) -> [u8; DASHBOARD_CLIENT_MSG_LEN] {
    let mut b = [0_u8; DASHBOARD_CLIENT_MSG_LEN];
    write_u16(&mut b, 0, DASHBOARD_IPC_VERSION);
    b[2] = MSG_REGISTER_IMAGE;
    write_u64(&mut b, 8, msg.image_id);
    write_u32(&mut b, 16, msg.width);
    write_u32(&mut b, 20, msg.height);
    write_u32(&mut b, 24, msg.vk_format);
    write_u32(&mut b, 28, msg.sample_count);
    write_u64(&mut b, 32, msg.drm_modifier);
    write_u32(&mut b, 40, u32::from(msg.plane_count));
    for i in 0..4 {
        write_u32(&mut b, 44 + i * 4, msg.offsets[i]);
        write_u32(&mut b, 60 + i * 4, msg.strides[i]);
    }
    write_u64(&mut b, 76, msg.mem_size);
    b
}

fn encode_unregister_image(msg: UnregisterImageMsg) -> [u8; DASHBOARD_CLIENT_MSG_LEN] {
    let mut b = [0_u8; DASHBOARD_CLIENT_MSG_LEN];
    write_u16(&mut b, 0, DASHBOARD_IPC_VERSION);
    b[2] = MSG_UNREGISTER_IMAGE;
    write_u64(&mut b, 8, msg.image_id);
    b
}

fn encode_upload_raw_image(msg: UploadRawImageMsg) -> [u8; DASHBOARD_CLIENT_MSG_LEN] {
    let mut b = [0_u8; DASHBOARD_CLIENT_MSG_LEN];
    write_u16(&mut b, 0, DASHBOARD_IPC_VERSION);
    b[2] = MSG_UPLOAD_RAW_IMAGE;
    write_u64(&mut b, 8, msg.image_id);
    write_u32(&mut b, 16, msg.width);
    write_u32(&mut b, 20, msg.height);
    write_u64(&mut b, 24, msg.mem_size);
    b
}

fn encode_submit_frame(msg: DashboardSubmitFrameMsg) -> [u8; DASHBOARD_CLIENT_MSG_LEN] {
    let mut b = [0_u8; DASHBOARD_CLIENT_MSG_LEN];
    write_u16(&mut b, 0, DASHBOARD_IPC_VERSION);
    b[2] = MSG_SUBMIT_FRAME;
    write_u64(&mut b, 8, msg.overlay_id);
    write_u64(&mut b, 16, msg.image_id);
    write_u32(&mut b, 24, msg.width);
    write_u32(&mut b, 28, msg.height);
    for (i, v) in msg.uv_bounds.into_iter().enumerate() {
        write_f32(&mut b, 32 + i * 4, v);
    }
    write_u32(&mut b, 48, msg.flags);
    b
}

fn encode_unregister_dashboard(overlay_id: u64) -> [u8; DASHBOARD_CLIENT_MSG_LEN] {
    let mut b = [0_u8; DASHBOARD_CLIENT_MSG_LEN];
    write_u16(&mut b, 0, DASHBOARD_IPC_VERSION);
    b[2] = MSG_UNREGISTER_DASHBOARD;
    write_u64(&mut b, 8, overlay_id);
    b
}

fn decode_client_message(
    b: &[u8; DASHBOARD_CLIENT_MSG_LEN],
    fd: Option<OwnedFd>,
) -> io::Result<DashboardClientMessage> {
    if read_u16(b, 0) != DASHBOARD_IPC_VERSION {
        return Err(invalid_data("unsupported DashboardIpc version"));
    }
    match b[2] {
        MSG_REGISTER_DASHBOARD => {
            if fd.is_some() {
                return Err(invalid_data("unexpected fd on RegisterDashboard"));
            }
            let overlay_id = read_u64(b, 8);
            if overlay_id == 0 {
                return Err(invalid_data("invalid zero overlay_id"));
            }
            let width = read_u32(b, 16);
            let height = read_u32(b, 20);
            let mx = read_f32(b, 24);
            let my = read_f32(b, 28);
            if !mx.is_finite() || !my.is_finite() {
                return Err(invalid_data("non-finite dashboard mouse_scale"));
            }
            let key = read_utf8(&b[34..34 + MAX_DASHBOARD_TEXT_BYTES], b[32])?;
            let name = read_utf8(&b[90..90 + MAX_DASHBOARD_TEXT_BYTES], b[33])?;
            Ok(DashboardClientMessage::RegisterDashboard(
                DashboardOverlayInfo {
                    overlay_id,
                    width,
                    height,
                    mouse_scale: [mx, my],
                    key,
                    name,
                },
            ))
        }
        MSG_REGISTER_IMAGE => {
            let Some(dmabuf_fd) = fd else {
                return Err(invalid_data("RegisterImage missing DMA-BUF fd"));
            };
            let mut offsets = [0_u32; 4];
            let mut strides = [0_u32; 4];
            for i in 0..4 {
                offsets[i] = read_u32(b, 44 + i * 4);
                strides[i] = read_u32(b, 60 + i * 4);
            }
            let msg = RegisterImageMsg {
                image_id: read_u64(b, 8),
                width: read_u32(b, 16),
                height: read_u32(b, 20),
                vk_format: read_u32(b, 24),
                sample_count: read_u32(b, 28),
                drm_modifier: read_u64(b, 32),
                plane_count: u8::try_from(read_u32(b, 40))
                    .map_err(|_| invalid_data("plane_count overflow"))?,
                offsets,
                strides,
                mem_size: read_u64(b, 76),
            };
            if msg.image_id == 0
                || msg.width == 0
                || msg.height == 0
                || msg.plane_count == 0
                || msg.plane_count > 4
                || msg.mem_size == 0
            {
                return Err(invalid_data("invalid DashboardIpc RegisterImage fields"));
            }
            Ok(DashboardClientMessage::RegisterImage { msg, dmabuf_fd })
        }
        MSG_UNREGISTER_IMAGE => {
            if fd.is_some() {
                return Err(invalid_data("unexpected fd on UnregisterImage"));
            }
            let image_id = read_u64(b, 8);
            if image_id == 0 {
                return Err(invalid_data("invalid zero image_id on UnregisterImage"));
            }
            Ok(DashboardClientMessage::UnregisterImage(
                UnregisterImageMsg { image_id },
            ))
        }
        MSG_UPLOAD_RAW_IMAGE => {
            let Some(rgba_fd) = fd else {
                return Err(invalid_data("UploadRawImage missing memfd"));
            };
            let msg = UploadRawImageMsg {
                image_id: read_u64(b, 8),
                width: read_u32(b, 16),
                height: read_u32(b, 20),
                mem_size: read_u64(b, 24),
            };
            let expected = u64::from(msg.width)
                .checked_mul(u64::from(msg.height))
                .and_then(|px| px.checked_mul(4));
            if msg.image_id == 0
                || msg.width == 0
                || msg.height == 0
                || msg.width > MAX_RAW_UPLOAD_DIM
                || msg.height > MAX_RAW_UPLOAD_DIM
                || expected != Some(msg.mem_size)
                || msg.mem_size > MAX_RAW_UPLOAD_BYTES
            {
                return Err(invalid_data("invalid DashboardIpc UploadRawImage fields"));
            }
            Ok(DashboardClientMessage::UploadRawImage { msg, rgba_fd })
        }
        MSG_SUBMIT_FRAME => {
            let msg = DashboardSubmitFrameMsg {
                overlay_id: read_u64(b, 8),
                image_id: read_u64(b, 16),
                width: read_u32(b, 24),
                height: read_u32(b, 28),
                uv_bounds: [
                    read_f32(b, 32),
                    read_f32(b, 36),
                    read_f32(b, 40),
                    read_f32(b, 44),
                ],
                flags: read_u32(b, 48),
            };
            if msg.overlay_id == 0
                || msg.image_id == 0
                || msg.width == 0
                || msg.height == 0
                || msg.uv_bounds.iter().any(|v| !v.is_finite())
            {
                return Err(invalid_data("invalid DashboardIpc SubmitFrame fields"));
            }
            Ok(DashboardClientMessage::SubmitFrame {
                msg,
                acquire_sync_fd: fd,
            })
        }
        MSG_UNREGISTER_DASHBOARD => {
            if fd.is_some() {
                return Err(invalid_data("unexpected fd on UnregisterDashboard"));
            }
            let overlay_id = read_u64(b, 8);
            if overlay_id == 0 {
                return Err(invalid_data("invalid zero overlay_id"));
            }
            Ok(DashboardClientMessage::UnregisterDashboard { overlay_id })
        }
        _ => Err(invalid_data("unknown DashboardIpc client message kind")),
    }
}

fn encode_server_message(msg: DashboardServerMessage) -> [u8; DASHBOARD_SERVER_MSG_LEN] {
    let mut b = [0_u8; DASHBOARD_SERVER_MSG_LEN];
    write_u16(&mut b, 0, DASHBOARD_IPC_VERSION);
    match msg {
        DashboardServerMessage::SetVisibility {
            overlay_id,
            visible,
            active,
        } => {
            b[2] = SRV_SET_VISIBILITY;
            b[3] = u8::from(visible) | (u8::from(active) << 1);
            write_u64(&mut b, 8, overlay_id);
        }
        DashboardServerMessage::PointerMove { overlay_id, u, v } => {
            b[2] = SRV_POINTER_MOVE;
            write_u64(&mut b, 8, overlay_id);
            write_f32(&mut b, 16, u);
            write_f32(&mut b, 20, v);
        }
        DashboardServerMessage::PointerButton {
            overlay_id,
            button,
            pressed,
            u,
            v,
        } => {
            b[2] = SRV_POINTER_BUTTON;
            b[3] = button;
            b[4] = u8::from(pressed);
            write_u64(&mut b, 8, overlay_id);
            write_f32(&mut b, 16, u);
            write_f32(&mut b, 20, v);
        }
        DashboardServerMessage::PointerScroll { overlay_id, dx, dy } => {
            b[2] = SRV_POINTER_SCROLL;
            write_u64(&mut b, 8, overlay_id);
            write_f32(&mut b, 16, dx);
            write_f32(&mut b, 20, dy);
        }
        DashboardServerMessage::KeyboardInput {
            overlay_id,
            len,
            bytes,
        } => {
            b[2] = SRV_KEYBOARD_INPUT;
            b[3] = len.min(8);
            write_u64(&mut b, 8, overlay_id);
            b[16..24].copy_from_slice(&bytes);
        }
        DashboardServerMessage::KeyboardDone { overlay_id } => {
            b[2] = SRV_KEYBOARD_DONE;
            write_u64(&mut b, 8, overlay_id);
        }
        DashboardServerMessage::RequestQuit => {
            b[2] = SRV_REQUEST_QUIT;
        }
    }
    b
}

fn decode_server_message(b: &[u8; DASHBOARD_SERVER_MSG_LEN]) -> io::Result<DashboardServerMessage> {
    if read_u16(b, 0) != DASHBOARD_IPC_VERSION {
        return Err(invalid_data("unsupported DashboardIpc server version"));
    }
    match b[2] {
        SRV_SET_VISIBILITY => Ok(DashboardServerMessage::SetVisibility {
            overlay_id: read_u64(b, 8),
            visible: (b[3] & 1) != 0,
            active: (b[3] & 2) != 0,
        }),
        SRV_POINTER_MOVE => {
            let u = read_f32(b, 16);
            let v = read_f32(b, 20);
            if !u.is_finite() || !v.is_finite() {
                return Err(invalid_data("non-finite PointerMove coordinates"));
            }
            Ok(DashboardServerMessage::PointerMove {
                overlay_id: read_u64(b, 8),
                u,
                v,
            })
        }
        SRV_POINTER_BUTTON => {
            let u = read_f32(b, 16);
            let v = read_f32(b, 20);
            if !u.is_finite() || !v.is_finite() || b[3] > DASHBOARD_BUTTON_MIDDLE || b[4] > 1 {
                return Err(invalid_data("invalid PointerButton fields"));
            }
            Ok(DashboardServerMessage::PointerButton {
                overlay_id: read_u64(b, 8),
                button: b[3],
                pressed: b[4] == 1,
                u,
                v,
            })
        }
        SRV_POINTER_SCROLL => {
            let dx = read_f32(b, 16);
            let dy = read_f32(b, 20);
            if !dx.is_finite() || !dy.is_finite() {
                return Err(invalid_data("non-finite PointerScroll deltas"));
            }
            Ok(DashboardServerMessage::PointerScroll {
                overlay_id: read_u64(b, 8),
                dx,
                dy,
            })
        }
        SRV_KEYBOARD_INPUT => {
            if b[3] > 8 {
                return Err(invalid_data("invalid KeyboardInput length"));
            }
            let mut bytes = [0_u8; 8];
            bytes.copy_from_slice(&b[16..24]);
            Ok(DashboardServerMessage::KeyboardInput {
                overlay_id: read_u64(b, 8),
                len: b[3],
                bytes,
            })
        }
        SRV_KEYBOARD_DONE => Ok(DashboardServerMessage::KeyboardDone {
            overlay_id: read_u64(b, 8),
        }),
        SRV_REQUEST_QUIT => Ok(DashboardServerMessage::RequestQuit),
        _ => Err(invalid_data("unknown DashboardIpc server message kind")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connect::create_memfd_file;

    #[test]
    fn roundtrips_all_client_and_server_dashboard_messages() {
        let (client, server) = dashboard_seqpacket_pair().unwrap();
        assert_eq!(server.peer_pid(), Some(std::process::id()));

        let info = DashboardOverlayInfo {
            overlay_id: 7,
            width: 1280,
            height: 720,
            mouse_scale: [1280.0, 720.0],
            key: "standable.settings".into(),
            name: "Standable UI".into(),
        };
        client.register_dashboard(&info, false).unwrap();
        match server.recv_message(false).unwrap().unwrap() {
            DashboardClientMessage::RegisterDashboard(got) => assert_eq!(got, info),
            other => panic!("unexpected {other:?}"),
        }

        let raw_fd = create_memfd_file(c"dash_raw");
        let raw_msg = UploadRawImageMsg {
            image_id: 42,
            width: 4,
            height: 2,
            mem_size: 4 * 2 * 4,
        };
        client.upload_raw_image(raw_msg, &raw_fd, false).unwrap();
        match server.recv_message(false).unwrap().unwrap() {
            DashboardClientMessage::UploadRawImage { msg, .. } => assert_eq!(msg, raw_msg),
            other => panic!("unexpected {other:?}"),
        }

        let submit = DashboardSubmitFrameMsg {
            overlay_id: 7,
            image_id: 42,
            width: 1280,
            height: 720,
            uv_bounds: [0.0, 0.0, 1.0, 1.0],
            flags: 0,
        };
        client
            .submit_frame(submit, None::<&OwnedFd>, false)
            .unwrap();
        match server.recv_message(false).unwrap().unwrap() {
            DashboardClientMessage::SubmitFrame {
                msg,
                acquire_sync_fd,
            } => {
                assert_eq!(msg, submit);
                assert!(acquire_sync_fd.is_none());
            }
            other => panic!("unexpected {other:?}"),
        }

        client.unregister_dashboard(7, false).unwrap();
        match server.recv_message(false).unwrap().unwrap() {
            DashboardClientMessage::UnregisterDashboard { overlay_id } => assert_eq!(overlay_id, 7),
            other => panic!("unexpected {other:?}"),
        }

        let events = [
            DashboardServerMessage::SetVisibility {
                overlay_id: 7,
                visible: true,
                active: true,
            },
            DashboardServerMessage::PointerMove {
                overlay_id: 7,
                u: 0.25,
                v: 0.75,
            },
            DashboardServerMessage::PointerButton {
                overlay_id: 7,
                button: DASHBOARD_BUTTON_LEFT,
                pressed: true,
                u: 0.25,
                v: 0.75,
            },
            DashboardServerMessage::PointerScroll {
                overlay_id: 7,
                dx: 0.0,
                dy: -1.5,
            },
            DashboardServerMessage::KeyboardInput {
                overlay_id: 7,
                len: 1,
                bytes: [b'a', 0, 0, 0, 0, 0, 0, 0],
            },
            DashboardServerMessage::KeyboardDone { overlay_id: 7 },
            DashboardServerMessage::RequestQuit,
        ];
        for ev in events {
            server.send_message(ev, false).unwrap();
            assert_eq!(client.try_recv_server_message().unwrap(), Some(ev));
        }
        assert_eq!(client.try_recv_server_message().unwrap(), None);
    }
}
