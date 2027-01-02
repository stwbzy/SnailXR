//! Starts a game through its own Steam and names what went wrong.

use std::ffi::OsString;
use std::io;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

use super::steam::SteamKind;
use super::{Game, LaunchTarget};

/// Why a game did not open in VR.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LaunchFailure {
    /// Steam itself could not be run.
    Steam(String),
    /// Steam took the order and the game never started: an update, or a
    /// question on the desktop.
    NotStarted,
    /// The game runs, but not in VR.
    NotInVr,
    /// Another VR game connected meanwhile.
    OtherGame,
    /// It is not one of the last VR games.
    NotListed,
}

impl std::fmt::Display for LaunchFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Steam(error) => write!(f, "cannot run Steam: {error}"),
            Self::NotStarted => f.write_str("the game did not start; look at Steam on the desktop"),
            Self::NotInVr => {
                f.write_str("the game is open but not in VR; check its launch options in Steam")
            }
            Self::OtherGame => f.write_str("another VR game opened"),
            Self::NotListed => f.write_str("it is not one of the last VR games (see 'games')"),
        }
    }
}

/// The program and arguments that open `game` in VR.
///
/// `launch/<id>/VR` is the URL Steam writes in its own VR manifest;
/// `rungameid/<id>` asks on the desktop whether to use VR. A scope of its own
/// keeps a Steam started here alive when the server stops.
fn launch_line(game: &Game, scope: bool) -> Vec<OsString> {
    let mut line: Vec<OsString> = Vec::new();
    if scope {
        line.extend(["systemd-run", "--user", "--scope", "--quiet", "--collect"].map(Into::into));
    }
    match &game.target {
        LaunchTarget::Steam(root) => {
            match root.kind {
                SteamKind::Native => line.push("steam".into()),
                SteamKind::Flatpak => {
                    line.extend(["flatpak", "run", "com.valvesoftware.Steam"].map(Into::into));
                }
            }
            line.push(format!("steam://launch/{}/VR", game.app_id).into());
        }
        LaunchTarget::RobloxVr { launcher } => {
            line.push(launcher.as_os_str().to_os_string());
            line.push("vr".into());
        }
    }
    line
}

/// Tells Steam to open `game`. Returns once Steam was run, not when the game
/// is ready.
pub fn start(game: &Game) -> io::Result<()> {
    let scope = in_path("systemd-run") && std::env::var_os("XDG_RUNTIME_DIR").is_some();
    let line = launch_line(game, scope);
    let mut command = Command::new(&line[0]);
    command
        .args(&line[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // Ctrl+C in the server's terminal must not close Steam.
        .process_group(0);
    // Left by the AppImage this server may come from.
    for name in ["APPDIR", "APPIMAGE", "ARGV0", "OWD"] {
        command.env_remove(name);
    }
    let program = &line[if scope { 5 } else { 0 }];
    let program_path = std::path::Path::new(program);
    let available = if program_path.is_absolute() {
        program_path.is_file()
    } else {
        in_path(program)
    };
    if !available {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("'{}' is not installed", program.to_string_lossy()),
        ));
    }
    let mut child = command.spawn()?;
    // A Steam that was closed stays as our child: collect it when it ends.
    std::thread::Builder::new()
        .name("steam-launch".into())
        .spawn(move || child.wait())?;
    Ok(())
}

fn in_path(program: impl AsRef<std::path::Path>) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(&program).is_file()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::games::steam::SteamRoot;

    #[test]
    fn opens_with_the_steam_that_has_the_game() {
        let game = |kind| Game {
            app_id: 438_100,
            name: "VRChat".into(),
            last_played: 1,
            install_dir: "/x".into(),
            target: LaunchTarget::Steam(SteamRoot {
                path: "/s".into(),
                kind,
            }),
        };
        assert_eq!(
            launch_line(&game(SteamKind::Native), false),
            ["steam", "steam://launch/438100/VR"]
        );
        let line = launch_line(&game(SteamKind::Flatpak), true);
        assert_eq!(line[0], "systemd-run");
        assert_eq!(
            line[5..],
            [
                "flatpak",
                "run",
                "com.valvesoftware.Steam",
                "steam://launch/438100/VR"
            ]
        );
        let roblox = Game {
            app_id: crate::games::ROBLOX_VR_APP_ID,
            name: "Roblox VR".into(),
            last_played: 1,
            install_dir: "/r".into(),
            target: LaunchTarget::RobloxVr {
                launcher: "/r/tools/roblox-vr.sh".into(),
            },
        };
        assert_eq!(launch_line(&roblox, false), ["/r/tools/roblox-vr.sh", "vr"]);
    }
}
