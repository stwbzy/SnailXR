//! SnailXR's own record of the VR games that connected to it, and when.
//! One `<app id> <unix seconds>` per line, readable only by the user.

use std::collections::HashMap;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// More than anyone plays; keeps a damaged file from growing.
const MAX_ENTRIES: usize = 256;

/// `$XDG_STATE_HOME/snailxr/vr_games`, or under `~/.local/state`.
pub fn default_path() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/state")))?;
    Some(state.join("snailxr/vr_games"))
}

/// Unreadable lines are skipped; a missing file is an empty record.
pub fn load(path: &Path) -> HashMap<u32, u64> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return HashMap::new();
    };
    text.lines()
        .filter_map(|line| {
            let (app_id, time) = line.split_once(' ')?;
            Some((app_id.parse().ok()?, time.trim().parse().ok()?))
        })
        .take(MAX_ENTRIES)
        .collect()
}

/// Replaces the file whole, so a crash leaves the old one.
pub fn save(path: &Path, played: &HashMap<u32, u64>) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    let mut newest: Vec<_> = played.iter().collect();
    newest.sort_by_key(|(app_id, time)| (std::cmp::Reverse(**time), **app_id));
    let temporary = path.with_extension("tmp");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temporary)?;
    for (app_id, time) in newest.into_iter().take(MAX_ENTRIES) {
        writeln!(file, "{app_id} {time}")?;
    }
    file.sync_all()?;
    std::fs::rename(&temporary, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::games::tests::TempHome;

    #[test]
    fn round_trips_and_survives_damage() {
        let home = TempHome::new("registry");
        let path = home.path().join("state/snailxr/vr_games");
        assert!(load(&path).is_empty());
        let played = HashMap::from([(438_100, 1_700_000_000), (7, 5)]);
        save(&path, &played).unwrap();
        assert_eq!(load(&path), played);
        std::fs::write(&path, "7 5\nnonsense\n8\n9 x\n").unwrap();
        assert_eq!(load(&path), HashMap::from([(7, 5)]));
    }
}
