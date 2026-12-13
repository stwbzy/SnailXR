//! SPT-0 spike, Linux side: find a running Proton game, build the environment
//! for a receiver started next to it, and convert paths for Wine. Pure code,
//! tested here; `main.rs` does the /proc reads and the launch.

use std::path::{Path, PathBuf};

/// One process as read from /proc.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proc {
    pub pid: u32,
    pub arg0: String,
    pub env: Vec<(String, String)>,
}

impl Proc {
    pub fn var(&self, key: &str) -> Option<&str> {
        self.env
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// The Windows file name of the program (`VRChat.exe` for
    /// `S:\common\VRChat\VRChat.exe`), if it is one.
    pub fn exe_name(&self) -> Option<&str> {
        let name = self.arg0.rsplit(['\\', '/']).next()?;
        name.to_ascii_lowercase().ends_with(".exe").then_some(name)
    }
}

/// `KEY=value` pairs of a NUL-separated /proc/<pid>/environ.
pub fn parse_environ(bytes: &[u8]) -> Vec<(String, String)> {
    bytes
        .split(|&b| b == 0)
        .filter_map(|entry| {
            let text = String::from_utf8_lossy(entry);
            let (k, v) = text.split_once('=')?;
            (!k.is_empty()).then(|| (k.to_owned(), v.to_owned()))
        })
        .collect()
}

/// The first argument of a NUL-separated /proc/<pid>/cmdline.
pub fn parse_arg0(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

/// The game process: a Wine program of Steam app `appid` named `exe`
/// (case-insensitive), the one with the lowest pid if several match.
pub fn find_game<'a>(procs: &'a [Proc], appid: &str, exe: &str) -> Result<&'a Proc, String> {
    procs
        .iter()
        .filter(|p| p.var("SteamAppId") == Some(appid) && p.var("WINEPREFIX").is_some())
        .filter(|p| p.exe_name().is_some_and(|n| n.eq_ignore_ascii_case(exe)))
        .min_by_key(|p| p.pid)
        .ok_or_else(|| format!("no running {exe} of Steam app {appid} under Proton was found"))
}

/// Variables of the game's environment that would load extra code into the
/// receiver (Steam overlay, fossilize, preloads) or that belong to other tools.
const DROPPED: &[&str] = &[
    "LD_PRELOAD",
    "WINE_LD_PRELOAD",
    "ENABLE_VK_LAYER_VALVE_steam_overlay_1",
    "ENABLE_VK_LAYER_VALVE_steam_fossilize_1",
    "SteamOverlayGameId",
    "SPOUT2PW_INSTANCE",
    "EAC_LAUNCHERDIR",
    "PROTON_EAC_RUNTIME",
    "MANGOHUD",
    "MANGOHUD_CONFIG",
    "ENABLE_VKBASALT",
];

/// The receiver's environment: the game's, minus [`DROPPED`], with the Steam
/// overlay and fossilize layers explicitly disabled.
pub fn receiver_env(game: &[(String, String)]) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = game
        .iter()
        .filter(|(k, _)| !DROPPED.contains(&k.as_str()))
        .cloned()
        .collect();
    for key in [
        "DISABLE_VK_LAYER_VALVE_steam_overlay_1",
        "DISABLE_VK_LAYER_VALVE_steam_fossilize_1",
    ] {
        env.retain(|(k, _)| k != key);
        env.push((key.to_owned(), "1".to_owned()));
    }
    env
}

/// The Wine loader the game uses: `<first compat tool>/files/bin/wine`.
pub fn wine_binary(game: &Proc) -> Option<PathBuf> {
    let tool = game.var("STEAM_COMPAT_TOOL_PATHS")?.split(':').next()?;
    (!tool.is_empty()).then(|| Path::new(tool).join("files/bin/wine"))
}

/// The Wine path of an absolute Unix path (Proton maps `Z:` to `/`).
pub fn wine_path(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    text.starts_with('/')
        .then(|| format!("Z:{}", text.replace('/', "\\")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc(pid: u32, arg0: &str, env: &[(&str, &str)]) -> Proc {
        Proc {
            pid,
            arg0: arg0.into(),
            env: env
                .iter()
                .map(|(k, v)| ((*k).into(), (*v).into()))
                .collect(),
        }
    }

    const GAME_ENV: &[(&str, &str)] = &[("SteamAppId", "438100"), ("WINEPREFIX", "/pfx/")];

    #[test]
    fn environ_and_cmdline_parsing() {
        let env = parse_environ(b"A=1\0B=x=y\0\0=bad\0NOEQ\0C=\0");
        assert_eq!(
            env,
            [
                ("A".into(), "1".into()),
                ("B".into(), "x=y".into()),
                ("C".into(), String::new())
            ]
        );
        assert_eq!(
            parse_arg0(b"S:\\common\\VRChat\\VRChat.exe\0--x\0"),
            "S:\\common\\VRChat\\VRChat.exe"
        );
    }

    #[test]
    fn finds_the_game_not_its_helpers() {
        let procs = [
            proc(10, "c:\\windows\\system32\\steam.exe", GAME_ENV),
            proc(11, "C:\\windows\\system32\\spout2pw.exe", GAME_ENV),
            proc(13, "S:\\common\\VRChat\\UnityCrashHandler64.exe", GAME_ENV),
            proc(12, "S:\\common\\VRChat\\VRChat.exe", GAME_ENV),
            proc(9, "S:\\common\\VRChat\\VRChat.exe", &[("SteamAppId", "1")]),
            proc(8, "/usr/bin/vrchat.exe-lookalike", GAME_ENV),
        ];
        assert_eq!(find_game(&procs, "438100", "vrchat.exe").unwrap().pid, 12);
        assert!(find_game(&procs, "438100", "Other.exe").is_err());
        assert!(find_game(&procs[..3], "438100", "VRChat.exe").is_err());
    }

    #[test]
    fn receiver_env_drops_injection_and_disables_layers() {
        let game = parse_environ(
            b"WINEPREFIX=/pfx/\0WINE_LD_PRELOAD=/x/gameoverlayrenderer.so\0ENABLE_VK_LAYER_VALVE_steam_overlay_1=1\0\
              DISABLE_VK_LAYER_VALVE_steam_overlay_1=0\0SPOUT2PW_INSTANCE=a\0WINEDLLOVERRIDES=d3d11=n\0",
        );
        let env = receiver_env(&game);
        let keys: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            keys,
            [
                "WINEPREFIX",
                "WINEDLLOVERRIDES",
                "DISABLE_VK_LAYER_VALVE_steam_overlay_1",
                "DISABLE_VK_LAYER_VALVE_steam_fossilize_1"
            ]
        );
        assert!(env
            .iter()
            .all(|(k, v)| !k.starts_with("DISABLE_") || v == "1"));
    }

    #[test]
    fn wine_binary_and_paths() {
        let game = proc(
            1,
            "x.exe",
            &[(
                "STEAM_COMPAT_TOOL_PATHS",
                "/p/proton-11:/p/SteamLinuxRuntime_4",
            )],
        );
        assert_eq!(
            wine_binary(&game).unwrap(),
            Path::new("/p/proton-11/files/bin/wine")
        );
        assert!(wine_binary(&proc(1, "x.exe", &[])).is_none());
        assert_eq!(
            wine_path(Path::new("/home/u/.cache/a b")).unwrap(),
            "Z:\\home\\u\\.cache\\a b"
        );
        assert!(wine_path(Path::new("relative")).is_none());
    }
}
