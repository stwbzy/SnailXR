//! The game's files as the game sees them, through `/proc/<pid>/root`.
//!
//! Steam's own container (pressure-vessel) shares the home directory and
//! `/dev/shm` with the host at the same paths, but Steam from Flathub does
//! not: its home is `~/.var/app/com.valvesoftware.Steam` and its `/dev/shm`
//! is a private `/dev/shm/flatpak-com.valvesoftware.Steam-XXXXXX` of the host
//! (Flatpak's `per-app-dev-shm`). Looking through `/proc/<pid>/root` gives
//! the right answer in both cases without telling them apart.
//!
//! `/proc/<pid>/root` is the game's mount view, as `ls` would follow it; the
//! game's memory is never read. The only things written through it are a
//! copy of the helper in the game's `~/.cache/snailxr/spout/` and the ring
//! files in its `/dev/shm`, both under our own user.

use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

use snail_spout::HELPER_EXE;

/// Where, below the game's home, the helper is copied when the game cannot
/// see it at its own path.
const HELPER_DIR: &str = ".cache/snailxr/spout";

/// The game's `/dev/shm`, as the game names it.
pub const SHM_INSIDE: &str = "/dev/shm";

pub struct GameView {
    root: PathBuf,
}

impl GameView {
    /// The view of process `pid`.
    pub fn of(pid: u32) -> Self {
        Self::at(PathBuf::from(format!("/proc/{pid}/root")))
    }

    /// A view rooted at `root` (tests use a plain directory).
    pub fn at(root: PathBuf) -> Self {
        Self { root }
    }

    /// The host path of `inside`, an absolute path as the game names it.
    pub fn outside(&self, inside: &Path) -> PathBuf {
        let mut path = self.root.clone();
        for part in inside.components() {
            match part {
                Component::Normal(name) => path.push(name),
                // `..` must never climb out of the root.
                Component::ParentDir => return self.root.join("nonexistent"),
                _ => {}
            }
        }
        path
    }

    /// The game's `/dev/shm` as the host reaches it.
    pub fn shm_dir(&self) -> PathBuf {
        self.outside(Path::new(SHM_INSIDE))
    }

    /// The path, as the game names it, of a helper the game can run: `helper`
    /// itself when the game sees that very file at the same path (native
    /// Steam), otherwise a copy in `<home>/.cache/snailxr/spout/` (Steam
    /// Flatpak), refreshed only when it differs.
    pub fn place_helper(&self, helper: &Path, home: Option<&str>) -> Result<PathBuf, String> {
        if same_file(helper, &self.outside(helper)) {
            return Ok(helper.to_owned());
        }
        let home = home
            .filter(|h| h.starts_with('/'))
            .ok_or("the game has no HOME, so the helper has nowhere to go")?;
        let dir_inside = Path::new(home).join(HELPER_DIR);
        let dir = self.outside(&dir_inside);
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("cannot create {} for the game: {e}", dir_inside.display()))?;
        let copy = dir.join(HELPER_EXE);
        let wanted =
            std::fs::read(helper).map_err(|e| format!("cannot read {}: {e}", helper.display()))?;
        if std::fs::read(&copy).ok().as_deref() != Some(&wanted[..]) {
            // A new name first, then a rename: a helper still running from the
            // old copy keeps its file, and a half-written copy is never used.
            let partial = dir.join(format!("{HELPER_EXE}.{}.part", std::process::id()));
            std::fs::write(&partial, &wanted)
                .and_then(|()| std::fs::rename(&partial, &copy))
                .map_err(|e| {
                    let _ = std::fs::remove_file(&partial);
                    format!("cannot copy the helper for the game: {e}")
                })?;
        }
        Ok(dir_inside.join(HELPER_EXE))
    }
}

/// Whether `a` and `b` are the same file (device and inode).
fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "snail-spout-view-test-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn inside_paths_stay_below_the_root() {
        let view = GameView::at(PathBuf::from("/proc/42/root"));
        assert_eq!(
            view.outside(Path::new("/home/u/x.exe")),
            Path::new("/proc/42/root/home/u/x.exe")
        );
        assert_eq!(view.shm_dir(), Path::new("/proc/42/root/dev/shm"));
        assert_eq!(
            view.outside(Path::new("/home/../../etc")),
            Path::new("/proc/42/root/nonexistent")
        );
        assert_eq!(
            GameView::of(7).outside(Path::new("/a")),
            Path::new("/proc/7/root/a")
        );
    }

    #[test]
    fn a_shared_home_runs_the_helper_in_place() {
        // The host's own root: every path is the same file inside.
        let dir = temp_dir("shared");
        let helper = dir.join(HELPER_EXE);
        std::fs::write(&helper, b"MZ helper").unwrap();
        let view = GameView::at(PathBuf::from("/"));
        assert_eq!(view.place_helper(&helper, None).unwrap(), helper);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_separate_home_gets_a_copy_refreshed_when_it_changes() {
        // A Flatpak-like root where the host's helper path does not exist.
        let dir = temp_dir("flatpak");
        let host = dir.join("host");
        let root = dir.join("root");
        std::fs::create_dir_all(&host).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        let helper = host.join(HELPER_EXE);
        std::fs::write(&helper, b"MZ one").unwrap();
        let view = GameView::at(root.clone());

        let inside = view.place_helper(&helper, Some("/home/u")).unwrap();
        assert_eq!(
            inside,
            Path::new("/home/u/.cache/snailxr/spout").join(HELPER_EXE)
        );
        let copy = view.outside(&inside);
        assert_eq!(std::fs::read(&copy).unwrap(), b"MZ one");
        let ino = std::fs::metadata(&copy).unwrap().ino();

        // Unchanged: the copy is left alone.
        view.place_helper(&helper, Some("/home/u")).unwrap();
        assert_eq!(std::fs::metadata(&copy).unwrap().ino(), ino);

        // Changed: replaced, and no partial file is left behind.
        std::fs::write(&helper, b"MZ two").unwrap();
        view.place_helper(&helper, Some("/home/u")).unwrap();
        assert_eq!(std::fs::read(&copy).unwrap(), b"MZ two");
        assert_eq!(
            std::fs::read_dir(copy.parent().unwrap()).unwrap().count(),
            1
        );

        assert!(view.place_helper(&helper, None).is_err());
        assert!(view.place_helper(&helper, Some("relative")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
