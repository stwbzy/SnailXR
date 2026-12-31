//! Helpers shared by the end-to-end tests of this lab.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

use openvr_abi_lab::workspace_root;

pub struct TempDir {
    pub path: PathBuf,
}

impl TempDir {
    pub fn new(prefix: &str) -> io::Result<Self> {
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("{prefix}_{}_{}", std::process::id(), nanos));
        fs::create_dir_all(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
        Ok(Self { path })
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

pub fn find_or_build_vrclient_so(temp_target: &Path) -> PathBuf {
    let root = workspace_root();
    let newest_src = newest_mtime(&root.join("crates/snail-vrclient/src"));
    for rel in [
        "target/debug/libsnail_vrclient.so",
        "target/release/libsnail_vrclient.so",
    ] {
        let candidate = root.join(rel);
        if let Ok(meta) = fs::metadata(&candidate) {
            if let (Ok(so_mtime), Some(src_mtime)) = (meta.modified(), newest_src) {
                if so_mtime >= src_mtime {
                    return candidate;
                }
            } else {
                return candidate;
            }
        }
    }
    let status = Command::new("cargo")
        .current_dir(&root)
        .args(["build", "-p", "snail-vrclient", "--target-dir"])
        .arg(temp_target)
        .status()
        .expect("invoke cargo build -p snail-vrclient");
    assert!(status.success(), "cargo build -p snail-vrclient failed");
    temp_target.join("debug/libsnail_vrclient.so")
}

fn newest_mtime(dir: &Path) -> Option<SystemTime> {
    let mut best: Option<SystemTime> = None;
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        let t = if path.is_dir() {
            newest_mtime(&path)
        } else {
            fs::metadata(&path).and_then(|m| m.modified()).ok()
        };
        if let Some(ts) = t {
            best = Some(match best {
                Some(prev) if prev >= ts => prev,
                _ => ts,
            });
        }
    }
    best
}
