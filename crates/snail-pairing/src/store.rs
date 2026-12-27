//! Persisted identities and secrets of both ends.
//!
//! Small line-based text files, bounded, versioned, written atomically with
//! mode 0600. A missing file is empty; a damaged one is an error and is never
//! rewritten on its own. The applications choose the directory.
//!
//! ```text
//! version=1
//! headset=<client id, 32 hex> <secret, 64 hex> <headset name>
//! ```
//!
//! ```text
//! version=1
//! server=<server id, 32 hex> <secret, 64 hex> <last IP address, or ->
//! ```

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::crypto::{Secret, SECRET_LEN};
use crate::random::{self, Random};

/// PC secrets file, next to `server_id` in the configuration directory.
pub const PAIRED_HEADSETS_FILE_NAME: &str = "paired_headsets";
/// Headset secrets file, in the internal data directory of the app.
pub const PAIRED_SERVERS_FILE_NAME: &str = "snailxr_pairings";
/// Headset identity file, in the internal data directory of the app.
pub const CLIENT_ID_FILE_NAME: &str = "snailxr_client_id";
/// Entries each secrets file keeps; adding another drops the oldest.
pub const MAX_PAIRINGS: usize = 16;
/// Longest headset name kept, in bytes.
pub const MAX_HEADSET_NAME_BYTES: usize = 64;

const MAX_FILE_BYTES: usize = 8 * 1024;
const VERSION_LINE: &str = "version=1";
const DEFAULT_HEADSET_NAME: &str = "headset";

/// Why a pairing file cannot be used. Never contains file contents.
#[derive(Debug)]
pub enum StoreError {
    /// The file system failed.
    Io(io::Error),
    /// Larger than any valid file.
    TooLarge,
    /// Not a file this version understands.
    Damaged {
        /// 1-based line.
        line: usize,
        /// What is wrong with it.
        reason: &'static str,
    },
}

impl fmt::Display for StoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(formatter),
            Self::TooLarge => formatter.write_str("the file is too large"),
            Self::Damaged { line, reason } => {
                write!(formatter, "damaged file, line {line}: {reason}")
            }
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for StoreError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// 32 lowercase hex characters, the form `server_id` also uses.
pub fn format_id(id: &[u8; 16]) -> String {
    encode_hex(id)
}

/// A headset the PC accepts.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PairedHeadset {
    /// Headset identity.
    pub client_id: [u8; 16],
    /// Shared secret.
    pub secret: Secret,
    /// Name from `ClientHello`, without control characters.
    pub name: String,
}

/// The PC's secrets file, oldest pairing first.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PairedHeadsets {
    entries: Vec<PairedHeadset>,
}

/// Why `pairings forget` did not remove anything.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ForgetError {
    /// No client ID starts with the text (or it is not hexadecimal).
    NotFound,
    /// Several do: give more characters.
    Ambiguous,
}

impl fmt::Display for ForgetError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NotFound => "no paired headset matches",
            Self::Ambiguous => "several paired headsets match, give more characters",
        })
    }
}

impl std::error::Error for ForgetError {}

impl PairedHeadsets {
    /// Reads the file; a missing one has no headsets.
    pub fn load(path: &Path) -> Result<Self, StoreError> {
        let entries = load_entries(path, "headset", |value, line| {
            let mut fields = value.splitn(3, ' ');
            let client_id = parse_id(fields.next(), line)?;
            if client_id == [0; 16] {
                return Err(damaged(line, "invalid id"));
            }
            let secret = parse_secret(fields.next(), line)?;
            let name = fields.next().unwrap_or_default();
            if name.trim().is_empty()
                || name.len() > MAX_HEADSET_NAME_BYTES
                || name.chars().any(char::is_control)
            {
                return Err(damaged(line, "invalid headset name"));
            }
            Ok((
                client_id,
                PairedHeadset {
                    client_id,
                    secret,
                    name: name.to_owned(),
                },
            ))
        })?;
        Ok(Self { entries })
    }

    /// Replaces the file atomically. Saving an empty list after the user asks
    /// for a reset is the one way to replace a damaged file.
    pub fn save(&self, path: &Path) -> Result<(), StoreError> {
        let lines = self.entries.iter().map(|entry| {
            format!(
                "headset={} {} {}",
                format_id(&entry.client_id),
                encode_hex(entry.secret.as_bytes()),
                entry.name
            )
        });
        save_lines(path, lines)
    }

    /// Oldest first.
    pub fn entries(&self) -> &[PairedHeadset] {
        &self.entries
    }

    /// Secret of a headset.
    pub fn secret(&self, client_id: &[u8; 16]) -> Option<&Secret> {
        self.entries
            .iter()
            .find(|entry| entry.client_id == *client_id)
            .map(|entry| &entry.secret)
    }

    /// Adds or replaces a headset. Returns the entry dropped to stay within
    /// [`MAX_PAIRINGS`].
    pub fn insert(
        &mut self,
        client_id: [u8; 16],
        secret: Secret,
        name: &str,
    ) -> Option<PairedHeadset> {
        self.entries.retain(|entry| entry.client_id != client_id);
        self.entries.push(PairedHeadset {
            client_id,
            secret,
            name: sanitize_name(name),
        });
        (self.entries.len() > MAX_PAIRINGS).then(|| self.entries.remove(0))
    }

    /// Removes the only headset whose hex client ID starts with `prefix`.
    pub fn forget_prefix(&mut self, prefix: &str) -> Result<PairedHeadset, ForgetError> {
        let prefix = prefix.to_ascii_lowercase();
        if prefix.is_empty() {
            return Err(ForgetError::NotFound);
        }
        let mut matches = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| format_id(&entry.client_id).starts_with(&prefix))
            .map(|(index, _)| index);
        let index = matches.next().ok_or(ForgetError::NotFound)?;
        if matches.next().is_some() {
            return Err(ForgetError::Ambiguous);
        }
        Ok(self.entries.remove(index))
    }

    /// Removes every headset.
    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

/// A PC the headset is paired with.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PairedServer {
    /// `PairingChallenge::server_id`.
    pub server_id: [u8; 16],
    /// Shared secret.
    pub secret: Secret,
    /// Where it was last reached.
    pub address: Option<IpAddr>,
}

/// The headset's secrets file, oldest pairing first.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PairedServers {
    entries: Vec<PairedServer>,
}

impl PairedServers {
    /// Reads the file; a missing one has no servers.
    pub fn load(path: &Path) -> Result<Self, StoreError> {
        let entries = load_entries(path, "server", |value, line| {
            let mut fields = value.split(' ');
            let server_id = parse_id(fields.next(), line)?;
            let secret = parse_secret(fields.next(), line)?;
            let address = match fields.next() {
                Some("-") => None,
                Some(text) => Some(
                    text.parse::<IpAddr>()
                        .map(|ip: IpAddr| ip.to_canonical())
                        .map_err(|_| damaged(line, "invalid address"))?,
                ),
                None => return Err(damaged(line, "missing address")),
            };
            if fields.next().is_some() {
                return Err(damaged(line, "unexpected field"));
            }
            Ok((
                server_id,
                PairedServer {
                    server_id,
                    secret,
                    address,
                },
            ))
        })?;
        Ok(Self { entries })
    }

    /// Replaces the file atomically.
    pub fn save(&self, path: &Path) -> Result<(), StoreError> {
        let lines = self.entries.iter().map(|entry| {
            let address = entry
                .address
                .map_or_else(|| "-".to_owned(), |address| address.to_string());
            format!(
                "server={} {} {address}",
                format_id(&entry.server_id),
                encode_hex(entry.secret.as_bytes()),
            )
        });
        save_lines(path, lines)
    }

    /// Oldest first.
    pub fn entries(&self) -> &[PairedServer] {
        &self.entries
    }

    /// Secret for a PC.
    pub fn secret(&self, server_id: &[u8; 16]) -> Option<&Secret> {
        self.entries
            .iter()
            .find(|entry| entry.server_id == *server_id)
            .map(|entry| &entry.secret)
    }

    /// Adds or replaces a PC. Returns the entry dropped to stay within
    /// [`MAX_PAIRINGS`].
    pub fn insert(
        &mut self,
        server_id: [u8; 16],
        secret: Secret,
        address: Option<IpAddr>,
    ) -> Option<PairedServer> {
        self.entries.retain(|entry| entry.server_id != server_id);
        self.entries.push(PairedServer {
            server_id,
            secret,
            address: None,
        });
        let evicted = (self.entries.len() > MAX_PAIRINGS).then(|| self.entries.remove(0));
        if let Some(address) = address {
            self.note_address(&server_id, address);
        }
        evicted
    }

    /// Remembers where a paired PC answered (call after `Authenticated`).
    /// An address belongs to one PC. Returns whether anything changed.
    pub fn note_address(&mut self, server_id: &[u8; 16], address: IpAddr) -> bool {
        let address = address.to_canonical();
        if self.secret(server_id).is_none() {
            return false;
        }
        let mut changed = false;
        for entry in &mut self.entries {
            let updated = if entry.server_id == *server_id {
                Some(address)
            } else {
                entry.address.filter(|other| *other != address)
            };
            changed |= updated != entry.address;
            entry.address = updated;
        }
        changed
    }

    /// Removes a PC, only on an explicit user action.
    pub fn forget(&mut self, server_id: &[u8; 16]) -> bool {
        let before = self.entries.len();
        self.entries.retain(|entry| entry.server_id != *server_id);
        self.entries.len() != before
    }

    /// Anti-downgrade: whether a secret is stored for this destination, so a
    /// server without `PAIRING_V1` there must be refused. `server_id` is the
    /// one announced by discovery, if known.
    pub fn requires_pairing(&self, server_id: Option<&[u8; 16]>, address: IpAddr) -> bool {
        let address = address.to_canonical();
        self.entries
            .iter()
            .any(|entry| server_id == Some(&entry.server_id) || entry.address == Some(address))
    }
}

/// Reads the headset identity, creating it on first use. A damaged file is an
/// error: replacing it would silently unpair the headset.
pub fn load_or_create_client_id(
    path: &Path,
    random: &mut dyn Random,
) -> Result<[u8; 16], StoreError> {
    if let Some(text) = read_bounded(path)? {
        let id = text
            .strip_suffix('\n')
            .and_then(decode_hex::<16>)
            .filter(|id| *id != [0; 16]);
        return id.ok_or_else(|| damaged(1, "invalid client id"));
    }
    let id: [u8; 16] = random::array(random)?;
    if id == [0; 16] {
        return Err(io::Error::other("the random source returned zeros").into());
    }
    write_private_atomic(path, format!("{}\n", format_id(&id)).as_bytes())?;
    Ok(id)
}

/// Writes `bytes` to `path` so readers see the old or the new file, never a
/// part, with mode 0600. Creates the parent directory.
pub fn write_private_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not a file path"))?;
    fs::create_dir_all(parent)?;
    #[cfg(unix)]
    if parent != Path::new(".") && parent != Path::new("/tmp") {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);

    let mut attempts = 0;
    let (temporary, mut file): (PathBuf, _) = loop {
        let mut temporary = std::ffi::OsString::from(".");
        temporary.push(name);
        temporary.push(format!(
            ".{}.{}.tmp",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let temporary = parent.join(temporary);
        match options.open(&temporary) {
            Ok(file) => break (temporary, file),
            // Left behind by an earlier process with the same identifier.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists && attempts < 64 => {
                attempts += 1;
            }
            Err(error) => return Err(error),
        }
    };
    let written = (|| {
        // The mode above is filtered by the umask.
        #[cfg(unix)]
        file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temporary, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
        return written;
    }
    // Makes the rename durable where directories can be synced.
    if let Ok(directory) = fs::File::open(parent) {
        let _ = directory.sync_all();
    }
    Ok(())
}

const fn damaged(line: usize, reason: &'static str) -> StoreError {
    StoreError::Damaged { line, reason }
}

fn read_bounded(path: &Path) -> Result<Option<String>, StoreError> {
    // Checked before opening: opening a FIFO would block, and symlinks must not be followed.
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.file_type().is_file() => {
            return Err(io::Error::other("not a regular file").into());
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("not a regular file").into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err(StoreError::TooLarge);
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| damaged(1, "not UTF-8"))
}

fn load_entries<T>(
    path: &Path,
    key: &str,
    parse: impl Fn(&str, usize) -> Result<([u8; 16], T), StoreError>,
) -> Result<Vec<T>, StoreError> {
    let Some(text) = read_bounded(path)? else {
        return Ok(Vec::new());
    };
    // A truncated last line must not pass as a shorter valid one.
    let Some(body) = text.strip_suffix('\n') else {
        return Err(damaged(text.lines().count().max(1), "truncated"));
    };
    let mut lines = body.split('\n').zip(1..);
    if lines.next().map(|(line, _)| line) != Some(VERSION_LINE) {
        return Err(damaged(1, "unknown version"));
    }
    let mut ids = Vec::new();
    let mut entries = Vec::new();
    for (line, number) in lines.filter(|(line, _)| !line.is_empty()) {
        let value = line
            .strip_prefix(key)
            .and_then(|rest| rest.strip_prefix('='))
            .ok_or_else(|| damaged(number, "unknown entry"))?;
        let (id, entry) = parse(value, number)?;
        if ids.contains(&id) {
            return Err(damaged(number, "duplicate id"));
        }
        if entries.len() == MAX_PAIRINGS {
            return Err(damaged(number, "too many entries"));
        }
        ids.push(id);
        entries.push(entry);
    }
    Ok(entries)
}

fn save_lines(path: &Path, lines: impl Iterator<Item = String>) -> Result<(), StoreError> {
    let mut text = format!("{VERSION_LINE}\n");
    for line in lines {
        text.push_str(&line);
        text.push('\n');
    }
    write_private_atomic(path, text.as_bytes())?;
    Ok(())
}

fn parse_id(field: Option<&str>, line: usize) -> Result<[u8; 16], StoreError> {
    field
        .and_then(decode_hex::<16>)
        .ok_or_else(|| damaged(line, "invalid id"))
}

fn parse_secret(field: Option<&str>, line: usize) -> Result<Secret, StoreError> {
    field
        .and_then(decode_hex::<SECRET_LEN>)
        .map(Secret::from_bytes)
        .ok_or_else(|| damaged(line, "invalid secret"))
}

fn sanitize_name(name: &str) -> String {
    let stripped: String = name.chars().filter(|c| !c.is_control()).collect();
    let mut clean = String::new();
    for character in stripped.trim().chars() {
        if clean.len() + character.len_utf8() > MAX_HEADSET_NAME_BYTES {
            break;
        }
        clean.push(character);
    }
    while clean.ends_with(char::is_whitespace) {
        clean.pop();
    }
    if clean.is_empty() {
        clean.push_str(DEFAULT_HEADSET_NAME);
    }
    clean
}

fn encode_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    bytes
        .iter()
        .flat_map(|byte| [byte >> 4, byte & 0x0f])
        .map(|nibble| char::from(DIGITS[usize::from(nibble)]))
        .collect()
}

fn decode_hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != N * 2 {
        return None;
    }
    let nibble = |byte: u8| char::from(byte).to_digit(16);
    let mut bytes = [0; N];
    for (value, pair) in bytes.iter_mut().zip(text.as_bytes().as_chunks::<2>().0) {
        *value = u8::try_from(nibble(pair[0])? * 16 + nibble(pair[1])?).ok()?;
    }
    Some(bytes)
}
