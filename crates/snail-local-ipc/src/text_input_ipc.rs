//! Local Unix stream IPC for bidirectional in-VR text input (`text_input.sock`).
//!
//! Allows any local OpenXR/VR application running as the same UID (such as the
//! Roblox VR bridge inside Bubblewrap) to notify `snail-server` when an in-game
//! text field gains or loses focus, and to receive live UTF-8 edits from
//! SnailXR's floating 3D keyboard without needing Wayland window focus.
//!
//! Wire format (little-endian, 14-byte header + UTF-8 payload):
//! - `[0..4]`  magic: `b"SXTI"`
//! - `[4]`     version: `1`
//! - `[5]`     kind:
//!   - App -> Server: `1` = Open, `2` = Sync, `3` = Close
//!   - Server -> App: `16` = Insert, `17` = Backspace, `18` = Submit, `19` = Dismiss, `20` = Clear
//! - `[6]`     flags: bit 0 = multiline, bit 1 = password (only for `Open`)
//! - `[7]`     reserved (`0`)
//! - `[8..12]` `session_id: u32`
//! - `[12..14]` `text_len: u16` (`<= MAX_TEXT_INPUT_BYTES`)
//! - `[14..14+text_len]` UTF-8 bytes

use std::collections::VecDeque;
use std::fs::{self, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use snail_protocol::{
    TextInputAction, MAX_TEXT_INPUT_BYTES, TEXT_INPUT_FLAG_MULTILINE, TEXT_INPUT_FLAG_OPEN,
    TEXT_INPUT_FLAG_PASSWORD,
};

use crate::connect::verify_same_user;

/// Default socket filename inside the SnailXR IPC directory (`~/.local/share/snailxr/run/`).
pub const TEXT_INPUT_SOCKET_NAME: &str = "text_input.sock";
/// Current local text-input IPC wire version.
pub const TEXT_INPUT_IPC_VERSION: u8 = 1;
/// Exact fixed header length in bytes.
pub const TEXT_INPUT_HEADER_LEN: usize = 14;
/// Maximum wire frame length in bytes.
pub const TEXT_INPUT_MAX_FRAME_LEN: usize = TEXT_INPUT_HEADER_LEN + MAX_TEXT_INPUT_BYTES;

const MAGIC: [u8; 4] = *b"SXTI";
const KIND_OPEN: u8 = 1;
const KIND_SYNC: u8 = 2;
const KIND_CLOSE: u8 = 3;
const KIND_INSERT: u8 = 16;
const KIND_BACKSPACE: u8 = 17;
const KIND_SUBMIT: u8 = 18;
const KIND_DISMISS: u8 = 19;
const KIND_CLEAR: u8 = 20;

const APP_FLAG_MULTILINE: u8 = 1 << 0;
const APP_FLAG_PASSWORD: u8 = 1 << 1;

/// App-to-server text-input focus message.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TextInputAppMessage {
    Open {
        session_id: u32,
        multiline: bool,
        password: bool,
        text: String,
    },
    Sync {
        session_id: u32,
        text: String,
    },
    Close {
        session_id: u32,
    },
}

/// Server-to-app text-input edit message.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TextInputServerMessage {
    pub session_id: u32,
    pub action: TextInputAction,
    pub text: String,
}

/// Snapshot of the current in-VR text field focus state shared between the IPC
/// thread/poller and the active headset session.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TextInputFocusSnapshot {
    pub revision: u64,
    pub session_id: u32,
    pub open: bool,
    pub multiline: bool,
    pub password: bool,
    pub text: String,
}

impl TextInputFocusSnapshot {
    /// Returns the protocol `TEXT_INPUT_FLAG_*` bitmask for this snapshot.
    pub const fn wire_flags(&self) -> u8 {
        if !self.open {
            return 0;
        }
        let mut flags = TEXT_INPUT_FLAG_OPEN;
        if self.multiline {
            flags |= TEXT_INPUT_FLAG_MULTILINE;
        }
        if self.password {
            flags |= TEXT_INPUT_FLAG_PASSWORD;
        }
        flags
    }
}

/// Truncates `text` to valid UTF-8 fitting within `MAX_TEXT_INPUT_BYTES`.
pub fn clamp_utf8(text: &str) -> &str {
    if text.len() <= MAX_TEXT_INPUT_BYTES {
        return text;
    }
    let mut end = MAX_TEXT_INPUT_BYTES;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Encodes an app-to-server frame.
pub fn encode_app_message(msg: &TextInputAppMessage) -> Vec<u8> {
    let (kind, flags, session_id, text) = match msg {
        TextInputAppMessage::Open {
            session_id,
            multiline,
            password,
            text,
        } => {
            let mut flags = 0_u8;
            if *multiline {
                flags |= APP_FLAG_MULTILINE;
            }
            if *password {
                flags |= APP_FLAG_PASSWORD;
            }
            (KIND_OPEN, flags, *session_id, clamp_utf8(text))
        }
        TextInputAppMessage::Sync { session_id, text } => {
            (KIND_SYNC, 0, *session_id, clamp_utf8(text))
        }
        TextInputAppMessage::Close { session_id } => (KIND_CLOSE, 0, *session_id, ""),
    };
    encode_raw(kind, flags, session_id, text)
}

/// Encodes a server-to-app frame.
pub fn encode_server_message(msg: &TextInputServerMessage) -> Vec<u8> {
    let kind = match msg.action {
        TextInputAction::Insert => KIND_INSERT,
        TextInputAction::Backspace => KIND_BACKSPACE,
        TextInputAction::Submit => KIND_SUBMIT,
        TextInputAction::Dismiss => KIND_DISMISS,
        TextInputAction::Clear => KIND_CLEAR,
    };
    let text = if msg.action == TextInputAction::Insert {
        clamp_utf8(&msg.text)
    } else {
        ""
    };
    encode_raw(kind, 0, msg.session_id, text)
}

fn encode_raw(kind: u8, flags: u8, session_id: u32, text: &str) -> Vec<u8> {
    let payload = text.as_bytes();
    let mut out = Vec::with_capacity(TEXT_INPUT_HEADER_LEN + payload.len());
    out.extend_from_slice(&MAGIC);
    out.push(TEXT_INPUT_IPC_VERSION);
    out.push(kind);
    out.push(flags);
    out.push(0);
    out.extend_from_slice(&session_id.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

fn decode_header(hdr: &[u8; TEXT_INPUT_HEADER_LEN]) -> io::Result<(u8, u8, u32, usize)> {
    if hdr[0..4] != MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid text-input IPC magic",
        ));
    }
    if hdr[4] != TEXT_INPUT_IPC_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported text-input IPC version",
        ));
    }
    let kind = hdr[5];
    let flags = hdr[6];
    let session_id = u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
    let text_len = usize::from(u16::from_le_bytes([hdr[12], hdr[13]]));
    if text_len > MAX_TEXT_INPUT_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "text-input IPC payload exceeds limit",
        ));
    }
    Ok((kind, flags, session_id, text_len))
}

fn decode_app_frame(
    kind: u8,
    flags: u8,
    session_id: u32,
    payload: &[u8],
) -> io::Result<TextInputAppMessage> {
    let text = std::str::from_utf8(payload)
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid UTF-8 in text-input IPC",
            )
        })?
        .to_owned();
    match kind {
        KIND_OPEN => Ok(TextInputAppMessage::Open {
            session_id,
            multiline: flags & APP_FLAG_MULTILINE != 0,
            password: flags & APP_FLAG_PASSWORD != 0,
            text,
        }),
        KIND_SYNC => Ok(TextInputAppMessage::Sync { session_id, text }),
        KIND_CLOSE => Ok(TextInputAppMessage::Close { session_id }),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unknown app text-input IPC kind",
        )),
    }
}

fn decode_server_frame(
    kind: u8,
    session_id: u32,
    payload: &[u8],
) -> io::Result<TextInputServerMessage> {
    let text = std::str::from_utf8(payload)
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid UTF-8 in text-input IPC",
            )
        })?
        .to_owned();
    let action = match kind {
        KIND_INSERT => TextInputAction::Insert,
        KIND_BACKSPACE => TextInputAction::Backspace,
        KIND_SUBMIT => TextInputAction::Submit,
        KIND_DISMISS => TextInputAction::Dismiss,
        KIND_CLEAR => TextInputAction::Clear,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unknown server text-input IPC kind",
            ));
        }
    };
    Ok(TextInputServerMessage {
        session_id,
        action,
        text,
    })
}

/// Incremental non-blocking frame reader for a single Unix stream.
#[derive(Debug, Default)]
struct FrameReader {
    buf: Vec<u8>,
}

impl FrameReader {
    fn drain_into<T>(
        &mut self,
        stream: &mut UnixStream,
        decode: impl Fn(u8, u8, u32, &[u8]) -> io::Result<T>,
    ) -> io::Result<(Vec<T>, bool)> {
        let mut tmp = [0_u8; 1024];
        let mut eof = false;
        loop {
            match stream.read(&mut tmp) {
                Ok(0) => {
                    eof = true;
                    break;
                }
                Ok(n) => {
                    self.buf.extend_from_slice(&tmp[..n]);
                    if self.buf.len() > TEXT_INPUT_MAX_FRAME_LEN * 8 {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "text-input IPC receive buffer overflow",
                        ));
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err),
            }
        }
        let mut out = Vec::new();
        while self.buf.len() >= TEXT_INPUT_HEADER_LEN {
            let mut hdr = [0_u8; TEXT_INPUT_HEADER_LEN];
            hdr.copy_from_slice(&self.buf[..TEXT_INPUT_HEADER_LEN]);
            let (kind, flags, session_id, text_len) = decode_header(&hdr)?;
            let total = TEXT_INPUT_HEADER_LEN + text_len;
            if self.buf.len() < total {
                break;
            }
            let msg = decode(
                kind,
                flags,
                session_id,
                &self.buf[TEXT_INPUT_HEADER_LEN..total],
            )?;
            self.buf.drain(..total);
            out.push(msg);
        }
        Ok((out, eof))
    }
}

struct ActiveClient {
    stream: UnixStream,
    reader: FrameReader,
}

#[derive(Default)]
struct SharedState {
    focus: TextInputFocusSnapshot,
    outgoing: VecDeque<TextInputServerMessage>,
    connected: bool,
}

/// Non-blocking Unix socket server owned by `snail-server` for `text_input.sock`.
///
/// Supports polling directly from the session/control loop without spawning an
/// extra thread, and also exposes a cloneable [`TextInputBridgeHandle`] for
/// reading focus snapshots or queuing headset edits.
pub struct TextInputIpcServer {
    socket_path: PathBuf,
    listener: UnixListener,
    client: Option<ActiveClient>,
    shared: Arc<Mutex<SharedState>>,
}

/// Thread-safe handle shared with the session control loop.
#[derive(Clone, Default)]
pub struct TextInputBridgeHandle {
    shared: Arc<Mutex<SharedState>>,
}

impl TextInputBridgeHandle {
    /// Latest focus state reported by the connected app.
    pub fn snapshot(&self) -> TextInputFocusSnapshot {
        self.shared
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .focus
            .clone()
    }

    /// True while a local VR app is connected to `text_input.sock`.
    pub fn is_connected(&self) -> bool {
        self.shared
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .connected
    }

    /// Queues a headset edit to be delivered to the connected VR app.
    /// Returns `true` if a client is currently connected.
    pub fn send_event(&self, msg: TextInputServerMessage) -> bool {
        let mut s = self.shared.lock().unwrap_or_else(|p| p.into_inner());
        if !s.connected {
            return false;
        }
        if s.outgoing.len() >= 64 {
            s.outgoing.pop_front();
        }
        s.outgoing.push_back(msg);
        true
    }
}

impl TextInputIpcServer {
    /// Binds a non-blocking, same-user-verified `text_input.sock` listener.
    pub fn bind(socket_path: impl AsRef<Path>) -> io::Result<Self> {
        let path = socket_path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let _ = fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        fs::set_permissions(&path, Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            socket_path: path,
            listener,
            client: None,
            shared: Arc::new(Mutex::new(SharedState::default())),
        })
    }

    /// Returns a cloneable handle for reading focus state and queueing edits.
    pub fn handle(&self) -> TextInputBridgeHandle {
        TextInputBridgeHandle {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Socket path on disk.
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Accepts new same-user connections, reads incoming focus updates, and
    /// flushes queued headset edits. Never blocks.
    pub fn poll(&mut self) {
        // Accept newest client (replaces stale client if a previous app died).
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    if verify_same_user(&stream).is_err() {
                        continue;
                    }
                    if stream.set_nonblocking(true).is_err() {
                        continue;
                    }
                    self.replace_client(Some(ActiveClient {
                        stream,
                        reader: FrameReader::default(),
                    }));
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }

        let mut drop_client = false;
        let mut messages = Vec::new();
        if let Some(client) = &mut self.client {
            match client
                .reader
                .drain_into(&mut client.stream, decode_app_frame)
            {
                Ok((msgs, eof)) => {
                    messages = msgs;
                    if eof {
                        drop_client = true;
                    }
                }
                Err(_) => {
                    drop_client = true;
                }
            }
        }

        if !messages.is_empty() {
            let mut s = self.shared.lock().unwrap_or_else(|p| p.into_inner());
            for msg in messages {
                match msg {
                    TextInputAppMessage::Open {
                        session_id,
                        multiline,
                        password,
                        text,
                    } => {
                        s.focus.session_id = session_id;
                        s.focus.open = true;
                        s.focus.multiline = multiline;
                        s.focus.password = password;
                        s.focus.text = if password { String::new() } else { text };
                        s.focus.revision = s.focus.revision.wrapping_add(1);
                    }
                    TextInputAppMessage::Sync { session_id, text } => {
                        if s.focus.open
                            && s.focus.session_id == session_id
                            && !s.focus.password
                            && s.focus.text != text
                        {
                            s.focus.text = text;
                            s.focus.revision = s.focus.revision.wrapping_add(1);
                        }
                    }
                    TextInputAppMessage::Close { session_id } => {
                        if s.focus.open && (session_id == 0 || s.focus.session_id == session_id) {
                            s.focus.open = false;
                            s.focus.multiline = false;
                            s.focus.password = false;
                            s.focus.text.clear();
                            s.focus.revision = s.focus.revision.wrapping_add(1);
                        }
                    }
                }
            }
        }

        if !drop_client {
            let pending: Vec<TextInputServerMessage> = {
                let mut s = self.shared.lock().unwrap_or_else(|p| p.into_inner());
                s.outgoing.drain(..).collect()
            };
            if let Some(client) = &mut self.client {
                for msg in pending {
                    let bytes = encode_server_message(&msg);
                    if write_all_nonblocking(&mut client.stream, &bytes).is_err() {
                        drop_client = true;
                        break;
                    }
                }
            }
        }

        if drop_client {
            self.replace_client(None);
        }
    }

    fn replace_client(&mut self, next: Option<ActiveClient>) {
        let had_client = self.client.is_some();
        self.client = next;
        let connected = self.client.is_some();
        let mut s = self.shared.lock().unwrap_or_else(|p| p.into_inner());
        s.connected = connected;
        s.outgoing.clear();
        if (had_client || !connected) && s.focus.open {
            s.focus.open = false;
            s.focus.multiline = false;
            s.focus.password = false;
            s.focus.text.clear();
            s.focus.revision = s.focus.revision.wrapping_add(1);
        }
    }
}

impl Drop for TextInputIpcServer {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.socket_path);
    }
}

/// Client helper (used in tests and Rust OpenXR apps).
pub struct TextInputIpcClient {
    stream: UnixStream,
    reader: FrameReader,
}

impl TextInputIpcClient {
    pub fn connect(socket_path: impl AsRef<Path>) -> io::Result<Self> {
        let stream = UnixStream::connect(socket_path)?;
        stream.set_nonblocking(true)?;
        Ok(Self {
            stream,
            reader: FrameReader::default(),
        })
    }

    pub fn send(&mut self, msg: &TextInputAppMessage) -> io::Result<()> {
        let bytes = encode_app_message(msg);
        write_all_nonblocking(&mut self.stream, &bytes)
    }

    pub fn poll(&mut self) -> io::Result<Vec<TextInputServerMessage>> {
        let (msgs, eof) = self
            .reader
            .drain_into(&mut self.stream, |kind, _flags, session_id, payload| {
                decode_server_frame(kind, session_id, payload)
            })?;
        if eof && msgs.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "text-input IPC server disconnected",
            ));
        }
        Ok(msgs)
    }
}

fn write_all_nonblocking(stream: &mut UnixStream, mut data: &[u8]) -> io::Result<()> {
    let mut retries = 0_u32;
    while !data.is_empty() {
        match stream.write(data) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "text-input IPC short write",
                ));
            }
            Ok(n) => {
                data = &data[n..];
                retries = 0;
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) if err.kind() == io::ErrorKind::WouldBlock && retries < 32 => {
                retries += 1;
                std::thread::yield_now();
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_sock(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("snailxr-ti-test-{}-{}", std::process::id(), name));
        let _ = fs::create_dir_all(&dir);
        dir.join(TEXT_INPUT_SOCKET_NAME)
    }

    #[test]
    fn open_sync_edit_and_disconnect_auto_close() {
        let path = temp_sock("roundtrip");
        let mut server = TextInputIpcServer::bind(&path).unwrap();
        let handle = server.handle();

        let mut client = TextInputIpcClient::connect(&path).unwrap();
        server.poll();
        assert!(handle.is_connected());

        client
            .send(&TextInputAppMessage::Open {
                session_id: 7,
                multiline: false,
                password: false,
                text: "hola".into(),
            })
            .unwrap();
        server.poll();
        let snap = handle.snapshot();
        assert!(snap.open);
        assert_eq!(snap.session_id, 7);
        assert_eq!(snap.text, "hola");
        assert_eq!(snap.wire_flags(), TEXT_INPUT_FLAG_OPEN);

        assert!(handle.send_event(TextInputServerMessage {
            session_id: 7,
            action: TextInputAction::Insert,
            text: " mundo".into(),
        }));
        assert!(handle.send_event(TextInputServerMessage {
            session_id: 7,
            action: TextInputAction::Submit,
            text: String::new(),
        }));
        server.poll();

        let received = client.poll().unwrap();
        assert_eq!(received.len(), 2);
        assert_eq!(received[0].action, TextInputAction::Insert);
        assert_eq!(received[0].text, " mundo");
        assert_eq!(received[1].action, TextInputAction::Submit);

        // Dropping the client auto-closes the focus session so Quest hides the keyboard.
        drop(client);
        server.poll();
        assert!(!handle.is_connected());
        assert!(!handle.snapshot().open);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn password_field_never_exposes_initial_text() {
        let path = temp_sock("password");
        let mut server = TextInputIpcServer::bind(&path).unwrap();
        let handle = server.handle();
        let mut client = TextInputIpcClient::connect(&path).unwrap();
        server.poll();
        client
            .send(&TextInputAppMessage::Open {
                session_id: 9,
                multiline: false,
                password: true,
                text: "secret123".into(),
            })
            .unwrap();
        server.poll();
        let snap = handle.snapshot();
        assert!(snap.open);
        assert!(snap.password);
        assert!(snap.text.is_empty());
        assert_eq!(
            snap.wire_flags(),
            TEXT_INPUT_FLAG_OPEN | TEXT_INPUT_FLAG_PASSWORD
        );
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }
}
