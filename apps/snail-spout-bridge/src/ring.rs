//! The ring of frame slots shared by the helper (writer, inside the game's
//! container) and OBS (reader): one file per slot in the game's `/dev/shm`.
//! Steam's own container shares the host's; Steam Flatpak has a private
//! `/dev/shm/flatpak-<app>-XXXXXX` of the host, reached through
//! `/proc/<pid>/root/dev/shm` (see `container`).
//!
//! Each file is created new (`O_EXCL`, so an existing file or symlink is never
//! reused) with mode 0600 and a name that holds our uid, pid and a nonce. Once
//! the helper has mapped the slots they are unlinked: only the open
//! descriptors (ours, the helper's and OBS's) keep them alive, and nothing is
//! left in `/dev/shm` when the last one closes.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// The host's `/dev/shm`.
pub const SHM_DIR: &str = "/dev/shm";
const NAME_PREFIX: &str = "snailxr-spout-";
/// Flatpak's per-app `/dev/shm` directories inside the host's.
const FLATPAK_SHM_PREFIX: &str = "flatpak-";

pub struct Ring {
    pub generation: u32,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub size: u64,
    /// The common start of the slot paths; slot `n` is `<prefix><n>`.
    pub prefix: PathBuf,
    /// Open handle to the shm directory so [`Ring::unlink`] still succeeds via
    /// `/proc/self/fd/<fd>/<name>` if `/proc/<game_pid>/root` disappears first.
    dir_handle: Option<File>,
    files: Vec<File>,
    linked: Vec<PathBuf>,
    /// Whether the helper confirmed it mapped the slots.
    pub mapped: bool,
    /// Slots OBS holds (sent and not yet released).
    pub held: Vec<bool>,
}

/// `<uid>-<pid>-<nonce>`: unique per bridge run, recognisable for cleanup.
pub fn run_tag(uid: u32, pid: u32, nonce: u64) -> String {
    format!("{uid}-{pid}-{nonce:x}")
}

impl Ring {
    pub fn create(
        dir: &Path,
        tag: &str,
        generation: u32,
        width: u32,
        height: u32,
        slots: u32,
    ) -> io::Result<Self> {
        let stride = width
            .checked_mul(4)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "width too large"))?;
        let size = u64::from(stride) * u64::from(height);
        let prefix = dir.join(format!("{NAME_PREFIX}{tag}-{generation}-"));
        let mut ring = Self {
            generation,
            width,
            height,
            stride,
            size,
            prefix,
            dir_handle: File::open(dir).ok(),
            files: Vec::new(),
            linked: Vec::new(),
            mapped: false,
            held: vec![false; slots as usize],
        };
        for slot in 0..slots {
            let path = ring.slot_path(slot);
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)?;
            // Recorded first, so a failure below still unlinks it on drop.
            ring.linked.push(path);
            file.set_len(size)?;
            ring.files.push(file);
        }
        Ok(ring)
    }

    pub fn slot_path(&self, slot: u32) -> PathBuf {
        let mut name = self.prefix.clone().into_os_string();
        name.push(slot.to_string());
        PathBuf::from(name)
    }

    pub fn slots(&self) -> u32 {
        self.files.len() as u32
    }

    /// Descriptors of the slots, to hand to OBS.
    pub fn fds(&self) -> io::Result<Vec<OwnedFd>> {
        self.files
            .iter()
            .map(|f| f.try_clone().map(OwnedFd::from))
            .collect()
    }

    /// Removes the slot names; the open descriptors keep the memory.
    pub fn unlink(&mut self) {
        let dir_fd = self.dir_handle.as_ref().map(|d| d.as_raw_fd());
        for path in self.linked.drain(..) {
            if std::fs::remove_file(&path).is_err() {
                if let (Some(fd), Some(name)) = (dir_fd, path.file_name()) {
                    let fallback = PathBuf::from(format!("/proc/self/fd/{fd}")).join(name);
                    let _ = std::fs::remove_file(fallback);
                }
            }
        }
    }
}

impl Drop for Ring {
    fn drop(&mut self) {
        self.unlink();
    }
}

/// The uid and pid in a slot file name of ours, if it is one.
fn parse_name(name: &str) -> Option<(u32, u32)> {
    let rest = name.strip_prefix(NAME_PREFIX)?;
    let mut parts = rest.split('-');
    let uid = parts.next()?.parse().ok()?;
    let pid = parts.next()?.parse().ok()?;
    Some((uid, pid))
}

/// [`clean_stale`] in `shm` (the host's `/dev/shm`) and in the Flatpak
/// per-app directories inside it that belong to `uid` (symlinks are skipped).
pub fn clean_stale_all(shm: &Path, uid: u32) -> usize {
    let mut removed = clean_stale(shm, uid);
    let Ok(entries) = std::fs::read_dir(shm) else {
        return removed;
    };
    for entry in entries.flatten() {
        let ours = entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.starts_with(FLATPAK_SHM_PREFIX));
        let dir = entry.path();
        let is_own_dir = dir
            .symlink_metadata()
            .is_ok_and(|m| m.is_dir() && m.uid() == uid);
        if ours && is_own_dir {
            removed += clean_stale(&dir, uid);
        }
    }
    removed
}

/// Removes slot files left by bridges of this user that are no longer running
/// (a bridge killed before the helper mapped its ring). Returns how many.
pub fn clean_stale(dir: &Path, uid: u32) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some((file_uid, pid)) = name.to_str().and_then(parse_name) else {
            continue;
        };
        if file_uid != uid || Path::new(&format!("/proc/{pid}")).exists() {
            continue;
        }
        // Only regular files we own.
        let Ok(meta) = entry.path().symlink_metadata() else {
            continue;
        };
        if meta.is_file() && meta.uid() == uid && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::os::unix::fs::PermissionsExt;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "snail-spout-ring-test-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn slots_are_private_sized_and_unlinked() {
        let dir = temp_dir("slots");
        let mut ring = Ring::create(&dir, "1000-1-ab", 3, 4, 2, 4).unwrap();
        assert_eq!((ring.stride, ring.size, ring.slots()), (16, 32, 4));
        let path = ring.slot_path(2);
        assert_eq!(path, dir.join("snailxr-spout-1000-1-ab-3-2"));
        let meta = std::fs::metadata(&path).unwrap();
        assert_eq!((meta.len(), meta.permissions().mode() & 0o777), (32, 0o600));

        // A writer through the path and a reader through the fd see the same bytes.
        let mut writer = OpenOptions::new().write(true).open(&path).unwrap();
        writer.write_all(b"pixels").unwrap();
        let mut reader = File::from(ring.fds().unwrap().remove(2));
        reader.seek(SeekFrom::Start(0)).unwrap();
        let mut got = [0u8; 6];
        reader.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"pixels");

        ring.unlink();
        assert!(!path.exists());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn an_existing_name_is_never_reused() {
        let dir = temp_dir("exists");
        std::fs::write(dir.join("snailxr-spout-t-1-0"), b"x").unwrap();
        assert!(Ring::create(&dir, "t", 1, 4, 4, 2).is_err());
        // The failed ring removed nothing it did not create.
        assert!(dir.join("snailxr-spout-t-1-0").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn dropping_a_ring_unlinks_it() {
        let dir = temp_dir("drop");
        drop(Ring::create(&dir, "t", 1, 4, 4, 2).unwrap());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn stale_files_of_dead_bridges_are_removed() {
        let dir = temp_dir("stale");
        let uid = std::fs::metadata("/proc/self").unwrap().uid();
        let me = std::process::id();
        // pid 0 never names a running process in /proc.
        let dead = dir.join(format!("snailxr-spout-{uid}-0-1-1-0"));
        let alive = dir.join(format!("snailxr-spout-{uid}-{me}-1-1-0"));
        let other_user = dir.join(format!("snailxr-spout-{}-0-1-1-0", uid + 1));
        let unrelated = dir.join("something-else");
        for p in [&dead, &alive, &other_user, &unrelated] {
            std::fs::write(p, b"x").unwrap();
        }
        assert_eq!(clean_stale(&dir, uid), 1);
        assert!(!dead.exists());
        assert!(alive.exists() && other_user.exists() && unrelated.exists());
        assert_eq!(parse_name("snailxr-spout-1000-42-ff-1-0"), Some((1000, 42)));
        assert_eq!(parse_name("snailxr-spout-x"), None);
        assert_eq!(run_tag(1000, 42, 255), "1000-42-ff");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn flatpak_shm_directories_are_cleaned_too() {
        let dir = temp_dir("flatpak");
        let uid = std::fs::metadata("/proc/self").unwrap().uid();
        let name = format!("snailxr-spout-{uid}-0-1-1-0");
        let app = dir.join("flatpak-com.valvesoftware.Steam-AbC123");
        let other = dir.join("other-dir");
        let elsewhere = temp_dir("flatpak-elsewhere");
        for d in [&app, &other] {
            std::fs::create_dir(d).unwrap();
            std::fs::write(d.join(&name), b"x").unwrap();
        }
        std::fs::write(dir.join(&name), b"x").unwrap();
        std::fs::write(elsewhere.join(&name), b"x").unwrap();
        // A symlink named like a Flatpak directory is not followed.
        std::os::unix::fs::symlink(&elsewhere, dir.join("flatpak-link-x")).unwrap();

        assert_eq!(clean_stale_all(&dir, uid), 2);
        assert!(!dir.join(&name).exists() && !app.join(&name).exists());
        assert!(other.join(&name).exists() && elsewhere.join(&name).exists());
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&elsewhere).unwrap();
    }
}
