//! What Steam has on disk: libraries, installed games and its list of VR ones.
//! Only reads files; nothing is asked to Steam or to the network.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::{Game, LaunchTarget};

/// Games offered to the headset.
pub const MAX_GAMES: usize = snail_protocol::MAX_GAMES;
/// Longest name sent to the headset.
pub const MAX_NAME_BYTES: usize = snail_protocol::MAX_GAME_NAME_BYTES;
/// `StateFlags` bit of a game that can be started.
const FULLY_INSTALLED: u32 = 4;

/// Which Steam a game belongs to, to start it with the same one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SteamKind {
    Native,
    Flatpak,
}

/// One Steam installation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SteamRoot {
    pub path: PathBuf,
    pub kind: SteamKind,
}

impl SteamRoot {
    /// This root's own folder and the ones in `libraryfolders.vdf`.
    pub fn libraries(&self) -> Vec<PathBuf> {
        let mut libraries = vec![self.path.clone()];
        if let Ok(vdf) = std::fs::read_to_string(self.path.join("steamapps/libraryfolders.vdf")) {
            libraries.extend(library_paths(&vdf));
        }
        distinct(libraries)
    }
}

/// The native and Flatpak Steam folders under `home` that exist.
pub fn steam_roots(home: &Path) -> Vec<SteamRoot> {
    let native = distinct(vec![
        home.join(".local/share/Steam"),
        home.join(".steam/steam"),
    ]);
    let flatpak = distinct(vec![
        home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam")
    ]);
    let root = |kind| move |path| SteamRoot { path, kind };
    native
        .into_iter()
        .map(root(SteamKind::Native))
        .chain(flatpak.into_iter().map(root(SteamKind::Flatpak)))
        .collect()
}

/// Existing folders without repeats; `.steam/steam` is usually a link.
fn distinct(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    paths
        .into_iter()
        .filter_map(|path| path.canonicalize().ok())
        .filter(|path| seen.insert(path.clone()))
        .collect()
}

/// The quoted strings of one VDF line, with `\"` and `\\` undone.
fn quoted(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = line.chars();
    while chars.any(|c| c == '"') {
        let mut text = String::new();
        loop {
            match chars.next() {
                Some('\\') => text.extend(chars.next()),
                Some('"') => break,
                Some(c) => text.push(c),
                None => return out,
            }
        }
        out.push(text);
    }
    out
}

/// The `"path"` values of `libraryfolders.vdf`.
pub fn library_paths(vdf: &str) -> Vec<PathBuf> {
    vdf.lines()
        .filter_map(|line| match quoted(line).as_slice() {
            [key, path] if key == "path" => Some(PathBuf::from(path)),
            _ => None,
        })
        .collect()
}

/// The parts of an `appmanifest_*.acf` used here.
#[derive(Debug, Default, Eq, PartialEq)]
struct AppManifest {
    app_id: u32,
    name: String,
    install_dir: String,
    state: u32,
    last_played: u64,
}

fn parse_manifest(acf: &str) -> Option<AppManifest> {
    let mut app = AppManifest::default();
    let mut depth = 0_u32;
    for line in acf.lines() {
        match line.trim() {
            "{" => depth += 1,
            "}" => depth = depth.saturating_sub(1),
            // Nested blocks repeat keys (`"name"` of a language or a depot).
            _ if depth == 1 => {
                if let [key, value] = quoted(line).as_slice() {
                    match key.to_ascii_lowercase().as_str() {
                        "appid" => app.app_id = value.parse().ok()?,
                        "name" => app.name = printable(value),
                        "installdir" => app.install_dir = value.clone(),
                        "stateflags" => app.state = value.parse().ok()?,
                        "lastplayed" => app.last_played = value.parse().unwrap_or(0),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    let one_folder = !app.install_dir.is_empty()
        && !app.install_dir.contains('/')
        && app.install_dir != ".."
        && app.install_dir != ".";
    (app.app_id != 0 && !app.name.is_empty() && one_folder).then_some(app)
}

/// Without control characters and at most [`MAX_NAME_BYTES`] long.
fn printable(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().chars().filter(|c| !c.is_control()) {
        if out.len() + c.len_utf8() > MAX_NAME_BYTES {
            break;
        }
        out.push(c);
    }
    out
}

/// App ids in `config/steamapps.vrmanifest` (`"app_key": "steam.app.438100"`).
fn vr_app_ids(manifest: &str) -> HashSet<u32> {
    manifest
        .split("\"steam.app.")
        .skip(1)
        .filter_map(|rest| rest.split('"').next()?.parse().ok())
        .collect()
}

/// The last VR games played that are still installed, newest first.
///
/// `played` is SnailXR's own record: those are VR for sure, and its time wins
/// because Steam's also counts sessions on the desktop.
pub fn recent_vr_games(roots: &[SteamRoot], played: &HashMap<u32, u64>) -> Vec<Game> {
    let mut games: Vec<Game> = Vec::new();
    for root in roots {
        let vr = std::fs::read_to_string(root.path.join("config/steamapps.vrmanifest"))
            .map(|text| vr_app_ids(&text))
            .unwrap_or_default();
        for library in root.libraries() {
            let steamapps = library.join("steamapps");
            let Ok(entries) = std::fs::read_dir(&steamapps) else {
                continue;
            };
            for path in entries.filter_map(|e| e.ok().map(|e| e.path())) {
                let is_manifest = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("appmanifest_") && n.ends_with(".acf"));
                if !is_manifest {
                    continue;
                }
                let Some(app) = std::fs::read(&path)
                    .ok()
                    .and_then(|acf| parse_manifest(&String::from_utf8_lossy(&acf)))
                else {
                    continue;
                };
                let own_time = played.get(&app.app_id).copied();
                let last_played = own_time.unwrap_or(app.last_played);
                let install_dir = steamapps.join("common").join(&app.install_dir);
                if (own_time.is_some() || vr.contains(&app.app_id))
                    && last_played != 0
                    && app.state & FULLY_INSTALLED != 0
                    && games.iter().all(|g| g.app_id != app.app_id)
                    && install_dir.is_dir()
                {
                    games.push(Game {
                        app_id: app.app_id,
                        name: app.name,
                        last_played,
                        install_dir,
                        target: LaunchTarget::Steam(root.clone()),
                    });
                }
            }
        }
    }
    games.sort_by_key(|g| (std::cmp::Reverse(g.last_played), g.app_id));
    games.truncate(MAX_GAMES);
    games
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::games::tests::{add_game, TempHome};

    #[test]
    fn vdf_strings_are_unescaped() {
        assert_eq!(
            quoted(r#"	"name"		"The \"Lab\" C:\\x""#),
            ["name", r#"The "Lab" C:\x"#]
        );
        assert_eq!(quoted("\"open"), Vec::<String>::new());
        assert_eq!(
            library_paths("\t\"path\"\t\t\"/mnt/games\"\n\t\"label\"\t\"path\""),
            [PathBuf::from("/mnt/games")]
        );
    }

    #[test]
    fn manifest_reads_only_its_own_level() {
        let acf = "\"AppState\"\n{\n\"appid\" \"7\"\n\"name\" \"Real\"\n\"installdir\" \"Dir\"\n\
                   \"StateFlags\" \"6\"\n\"LastPlayed\" \"99\"\n\"UserConfig\"\n{\n\"name\" \"no\"\n}\n}\n";
        let app = parse_manifest(acf).unwrap();
        assert_eq!(
            (app.app_id, app.name.as_str(), app.last_played),
            (7, "Real", 99)
        );
        assert!(parse_manifest(&acf.replace("Dir", "../..")).is_none());
    }

    #[test]
    fn names_are_cut_between_characters() {
        let name = printable(&format!("a\u{7}{}", "ñ".repeat(60)));
        assert_eq!(name.len(), 63);
        assert!(name.starts_with("añ"));
    }

    #[test]
    fn newest_installed_vr_games_only() {
        let home = TempHome::new("recent");
        let steam = home.steam();
        std::fs::write(
            steam.join("config/steamapps.vrmanifest"),
            r#"{"applications":[{"app_key":"steam.app.1"},{"app_key": "steam.app.2"},
               {"app_key":"steam.app.3"},{"app_key":"steam.app.9"},{"app_key":"steam.app.5"}]}"#,
        )
        .unwrap();
        add_game(&steam, 1, "One", 100, 4);
        add_game(&steam, 2, "Two", 200, 4);
        add_game(&steam, 3, "Never played", 0, 4);
        add_game(&steam, 4, "Flat", 900, 4);
        add_game(&steam, 5, "Downloading", 800, 1026);
        add_game(&steam, 6, "Seen by SnailXR", 950, 4);
        let names = |played: &[(u32, u64)]| -> Vec<String> {
            recent_vr_games(&steam_roots(home.path()), &played.iter().copied().collect())
                .into_iter()
                .map(|g| g.name)
                .collect()
        };
        assert_eq!(names(&[]), ["Two", "One"]);
        // Our own time wins over Steam's, also when it is older.
        assert_eq!(names(&[(6, 150)]), ["Two", "Seen by SnailXR", "One"]);
        assert_eq!(
            names(&[(6, 150), (4, 300)]),
            ["Flat", "Two", "Seen by SnailXR"]
        );
        // Uninstalled since then.
        std::fs::remove_dir_all(steam.join("steamapps/common/2")).unwrap();
        assert_eq!(names(&[]), ["One"]);
    }

    #[test]
    fn flatpak_steam_and_other_libraries_are_found() {
        let home = TempHome::new("flatpak");
        let flatpak = home
            .path()
            .join(".var/app/com.valvesoftware.Steam/.local/share/Steam");
        let library = home.path().join("disk");
        for dir in [&flatpak, &library] {
            std::fs::create_dir_all(dir.join("steamapps")).unwrap();
        }
        std::fs::write(
            flatpak.join("steamapps/libraryfolders.vdf"),
            format!("\"path\" \"{}\"", library.display()),
        )
        .unwrap();
        add_game(&library, 8, "Elsewhere", 5, 4);
        let games = recent_vr_games(&steam_roots(home.path()), &HashMap::from([(8, 6)]));
        assert_eq!(games.len(), 1);
        assert!(matches!(
            &games[0].target,
            LaunchTarget::Steam(root) if root.kind == SteamKind::Flatpak
        ));
        assert_eq!(games[0].last_played, 6);
    }
}
