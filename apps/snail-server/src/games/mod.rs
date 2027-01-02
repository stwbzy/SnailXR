//! Quick VR game launcher, PC side: the last VR games played, their icons and
//! opening one of them (`docs/plans/GAME_LAUNCHER_PLAN.md`).
//!
//! One thread owns everything, because it reads files and runs programs: the
//! video and control loops only send it messages.

mod icon;
mod launch;
mod registry;
mod session;
pub mod steam;

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub use launch::LaunchFailure;
pub(crate) use session::GamesSession;
use snail_protocol::{game_icon_hash, GameLaunchFailure, GameLaunchState};
use steam::{recent_vr_games, steam_roots, SteamRoot};

/// From the order to the game connecting. With Steam closed VRChat took 36 s;
/// preparing shaders after an update takes longer.
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(120);

/// Synthetic app ID for the optional Roblox VR companion bridge (`"ROBX"`).
pub const ROBLOX_VR_APP_ID: u32 = 0x524F_4258;

/// How a listed VR game is launched.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LaunchTarget {
    Steam(SteamRoot),
    RobloxVr { launcher: PathBuf },
}

/// An installed VR game.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Game {
    pub app_id: u32,
    pub name: String,
    /// Unix seconds.
    pub last_played: u64,
    pub install_dir: PathBuf,
    pub target: LaunchTarget,
}

/// What became of the last order to open a game.
#[derive(Clone, Debug, Eq, PartialEq)]
enum LaunchState {
    Idle,
    Opening { app_id: u32, deadline: Instant },
    Open { app_id: u32 },
    Failed { app_id: u32, reason: LaunchFailure },
}

impl LaunchState {
    /// Wire form for a `GameLaunchStatus`.
    fn wire(&self) -> GameLaunchState {
        match self {
            Self::Idle => GameLaunchState::Idle,
            Self::Opening { app_id, .. } => GameLaunchState::Opening(*app_id),
            Self::Open { app_id } => GameLaunchState::Open(*app_id),
            Self::Failed { app_id, reason } => GameLaunchState::Failed(
                *app_id,
                match reason {
                    LaunchFailure::Steam(_) => GameLaunchFailure::Steam,
                    LaunchFailure::NotStarted => GameLaunchFailure::NotStarted,
                    LaunchFailure::NotInVr => GameLaunchFailure::NotInVr,
                    LaunchFailure::OtherGame => GameLaunchFailure::OtherGame,
                    LaunchFailure::NotListed => GameLaunchFailure::NotListed,
                },
            ),
        }
    }
}

/// A game ready to be sent to the headset.
#[derive(Clone, Debug, Eq, PartialEq)]
struct PublishedGame {
    app_id: u32,
    name: String,
    /// Unix seconds.
    last_played: u64,
    /// [`game_icon_hash`] and the PNG.
    icon: Option<(u64, Arc<[u8]>)>,
}

impl PublishedGame {
    fn icon_hash(&self) -> u64 {
        self.icon.as_ref().map_or(0, |(hash, _)| *hash)
    }
}

/// What the headset sessions read, renewed by the launcher's thread.
#[derive(Debug, Default)]
struct Published {
    list_revision: u64,
    vr_active: bool,
    games: Vec<PublishedGame>,
    /// Also changes with every launch order, so that each gets an answer.
    launch_revision: u64,
    launch: GameLaunchState,
}

/// Access to the launcher for the headset sessions.
#[derive(Clone, Debug)]
pub struct GamesLink {
    sender: Sender<Message>,
    published: Arc<Mutex<Published>>,
}

impl GamesLink {
    fn published(&self) -> MutexGuard<'_, Published> {
        self.published
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn refresh(&self) {
        let _ = self.sender.send(Message::Refresh);
    }

    fn launch(&self, app_id: u32) {
        let reply: Reply = Box::new(|outcome| match outcome {
            Ok(line) => println!("{line} (from the headset)"),
            Err(error) => eprintln!("games: {error}"),
        });
        let _ = self.sender.send(Message::Launch(app_id, reply));
    }
}

/// Gets the outcome of a request, on the launcher's thread.
pub type Reply = Box<dyn FnOnce(Result<String, String>) + Send>;

enum Message {
    /// The game connected to SnailXR; `Some(0)` if its process is unknown.
    Client(Option<u32>),
    /// A headset connected.
    Refresh,
    List(Reply),
    Launch(u32, Reply),
    Stop,
}

/// Handle to the launcher's thread, which ends with it.
#[derive(Debug)]
pub struct GamesService {
    link: GamesLink,
    client: Option<u32>,
    thread: Option<JoinHandle<()>>,
}

impl GamesService {
    pub fn start() -> io::Result<Self> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::other("HOME is not set"))?;
        let registry = registry::default_path().ok_or_else(|| io::Error::other("no state dir"))?;
        Self::start_with(home, registry, Box::new(launch::start))
    }

    /// Like [`Self::start`] for the Steam under `home`, keeping its record in
    /// `registry` and opening games with `start`.
    pub fn start_with(home: PathBuf, registry: PathBuf, start: StartGame) -> io::Result<Self> {
        Self::run(Launcher::new(home, registry, start))
    }

    fn run(mut launcher: Launcher) -> io::Result<Self> {
        let (sender, messages) = mpsc::channel();
        let link = GamesLink {
            sender,
            published: Arc::clone(&launcher.published),
        };
        let thread = std::thread::Builder::new()
            .name("games".into())
            .spawn(move || {
                launcher.refresh();
                loop {
                    launcher.publish();
                    let message = match launcher.deadline() {
                        Some(at) => {
                            messages.recv_timeout(at.saturating_duration_since(Instant::now()))
                        }
                        None => messages.recv().map_err(|_| RecvTimeoutError::Disconnected),
                    };
                    match message {
                        Ok(Message::Client(pid)) => launcher.client_changed(pid),
                        Ok(Message::Refresh) => launcher.refresh(),
                        Ok(Message::List(reply)) => {
                            launcher.refresh();
                            reply(Ok(launcher.summary()));
                        }
                        Ok(Message::Launch(app_id, reply)) => {
                            reply(launcher.launch(app_id));
                            launcher.answer = true;
                        }
                        Err(RecvTimeoutError::Timeout) => launcher.timed_out(),
                        Ok(Message::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
            })?;
        Ok(Self {
            link,
            client: None,
            thread: Some(thread),
        })
    }

    /// Access for the headset sessions.
    pub fn link(&self) -> GamesLink {
        self.link.clone()
    }

    /// Call regularly with the process of the connected VR game.
    pub fn set_client(&mut self, pid: Option<u32>) {
        if self.client != pid {
            self.client = pid;
            self.send(Message::Client(pid));
        }
    }

    /// The games and the state of the last launch, on one line.
    pub fn list(&self, reply: Reply) {
        self.send(Message::List(reply));
    }

    /// Opens a game of the list. The answer says whether the order was taken.
    pub fn launch(&self, app_id: u32, reply: Reply) {
        self.send(Message::Launch(app_id, reply));
    }

    fn send(&self, message: Message) {
        let sent = self.link.sender.send(message).map_err(|error| error.0);
        if let Err(Message::List(reply) | Message::Launch(_, reply)) = sent {
            reply(Err("the game launcher stopped".to_owned()));
        }
    }
}

impl Drop for GamesService {
    fn drop(&mut self) {
        self.send(Message::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Opens a game; returns once Steam took the order.
pub type StartGame = Box<dyn FnMut(&Game) -> io::Result<()> + Send>;

/// An icon already converted, and the file version it came from.
struct CachedIcon {
    source: PathBuf,
    modified: Option<SystemTime>,
    /// With its [`game_icon_hash`].
    png: Option<(u64, Arc<[u8]>)>,
}

struct Launcher {
    home: PathBuf,
    registry: PathBuf,
    played: HashMap<u32, u64>,
    games: Vec<Game>,
    icons: HashMap<u32, Vec<CachedIcon>>,
    client: Option<u32>,
    state: LaunchState,
    /// A launch was asked for since the last [`Self::publish`].
    answer: bool,
    published: Arc<Mutex<Published>>,
    start: StartGame,
}

impl Launcher {
    fn new(home: PathBuf, registry: PathBuf, start: StartGame) -> Self {
        Self {
            home,
            played: registry::load(&registry),
            registry,
            games: Vec::new(),
            icons: HashMap::new(),
            client: None,
            state: LaunchState::Idle,
            answer: false,
            published: Arc::default(),
            start,
        }
    }

    /// Reads the games again; icons only when their file changed.
    fn refresh(&mut self) {
        self.games = recent_vr_games(&steam_roots(&self.home), &self.played);
        if let Some(roblox) = roblox_vr_game(&self.home, &self.played) {
            if self.games.iter().all(|g| g.app_id != roblox.app_id) {
                self.games.push(roblox);
                self.games
                    .sort_by_key(|g| (std::cmp::Reverse(g.last_played), g.app_id));
                self.games.truncate(steam::MAX_GAMES);
            }
        }
        let mut old = std::mem::take(&mut self.icons);
        for game in &self.games {
            let mut known = old.remove(&game.app_id).unwrap_or_default();
            let mut tried = Vec::new();
            for source in icon::icon_sources(game) {
                let modified = source.metadata().and_then(|m| m.modified()).ok();
                let cached = known
                    .iter()
                    .position(|c| c.source == source && c.modified == modified)
                    .map(|at| known.swap_remove(at));
                let cached = cached.unwrap_or_else(|| CachedIcon {
                    png: icon::load_icon(&source).map(|png| (game_icon_hash(&png), png.into())),
                    source,
                    modified,
                });
                let found = cached.png.is_some();
                tried.push(cached);
                if found {
                    break;
                }
            }
            self.icons.insert(game.app_id, tried);
        }
    }

    fn icon(&self, app_id: u32) -> Option<&(u64, Arc<[u8]>)> {
        self.icons.get(&app_id)?.iter().find_map(|c| c.png.as_ref())
    }

    /// Shows the sessions what changed.
    fn publish(&mut self) {
        let games: Vec<_> = self
            .games
            .iter()
            .map(|game| PublishedGame {
                app_id: game.app_id,
                name: game.name.clone(),
                last_played: game.last_played,
                icon: self.icon(game.app_id).cloned(),
            })
            .collect();
        let vr_active = self.client.is_some();
        let launch = self.state.wire();
        let mut published = self
            .published
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if published.games != games || published.vr_active != vr_active {
            published.games = games;
            published.vr_active = vr_active;
            published.list_revision += 1;
        }
        if std::mem::take(&mut self.answer) || published.launch != launch {
            published.launch = launch;
            published.launch_revision += 1;
        }
    }

    fn client_changed(&mut self, pid: Option<u32>) {
        self.client = pid;
        let app_id = pid.and_then(running_app_id);
        self.client_is(app_id);
    }

    /// The connected game was identified (`None`: gone, or not from Steam).
    fn client_is(&mut self, app_id: Option<u32>) {
        if let Some(app_id) = app_id {
            self.played.insert(app_id, unix_now());
            if let Err(error) = registry::save(&self.registry, &self.played) {
                eprintln!("games: cannot save {}: {error}", self.registry.display());
            }
        }
        self.state = match std::mem::replace(&mut self.state, LaunchState::Idle) {
            LaunchState::Opening { app_id: wanted, .. }
            | LaunchState::Failed { app_id: wanted, .. }
                if app_id == Some(wanted) =>
            {
                println!("GAMES {wanted} is open in VR");
                LaunchState::Open { app_id: wanted }
            }
            LaunchState::Opening { app_id: wanted, .. } if self.client.is_some() => {
                LaunchState::Failed {
                    app_id: wanted,
                    reason: LaunchFailure::OtherGame,
                }
            }
            LaunchState::Open { .. } => LaunchState::Idle,
            state => state,
        };
        self.refresh();
    }

    fn launch(&mut self, app_id: u32) -> Result<String, String> {
        if self.client.is_some() {
            return Err("a VR game is already open".to_owned());
        }
        if matches!(self.state, LaunchState::Opening { .. }) {
            return Err("a game is already opening".to_owned());
        }
        let Some(game) = self.games.iter().find(|game| game.app_id == app_id) else {
            let reason = LaunchFailure::NotListed;
            let message = format!("{app_id}: {reason}");
            if app_id != 0 {
                self.state = LaunchState::Failed { app_id, reason };
            }
            return Err(message);
        };
        if let Err(error) = (self.start)(game) {
            let reason = LaunchFailure::Steam(error.to_string());
            let message = reason.to_string();
            self.state = LaunchState::Failed { app_id, reason };
            return Err(message);
        }
        self.state = LaunchState::Opening {
            app_id,
            deadline: Instant::now() + LAUNCH_TIMEOUT,
        };
        Ok(format!("LAUNCH opening {} ({app_id})", game.name))
    }

    fn deadline(&self) -> Option<Instant> {
        match self.state {
            LaunchState::Opening { deadline, .. } => Some(deadline),
            _ => None,
        }
    }

    fn timed_out(&mut self) {
        if let LaunchState::Opening { app_id, .. } = self.state {
            let reason = if is_running(app_id) {
                LaunchFailure::NotInVr
            } else {
                LaunchFailure::NotStarted
            };
            eprintln!("games: {app_id}: {reason}");
            self.state = LaunchState::Failed { app_id, reason };
        }
    }

    fn summary(&self) -> String {
        let now = unix_now();
        let mut parts: Vec<String> = self
            .games
            .iter()
            .map(|game| {
                let icon = self.icon(game.app_id).map_or_else(
                    || "no icon".to_owned(),
                    |(_, png)| format!("icon {} KB", png.len().div_ceil(1024)),
                );
                let minutes = now.saturating_sub(game.last_played) / 60;
                let ago = match minutes {
                    0..60 => format!("{minutes} min"),
                    60..2880 => format!("{} h", minutes / 60),
                    _ => format!("{} days", minutes / 1440),
                };
                format!("{} ({}), {ago} ago, {icon}", game.name, game.app_id)
            })
            .collect();
        if parts.is_empty() {
            parts.push("no VR games yet: open one in SnailXR and it will show here".to_owned());
        }
        match &self.state {
            LaunchState::Idle => {}
            LaunchState::Opening { app_id, .. } => parts.push(format!("opening {app_id}")),
            LaunchState::Open { app_id } => parts.push(format!("{app_id} open in VR")),
            LaunchState::Failed { app_id, reason } => parts.push(format!("{app_id}: {reason}")),
        }
        format!("GAMES {}", parts.join(" | "))
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs())
}

/// The Steam game a process belongs to. Its name cannot tell: Basis renames
/// itself to «Unity Main Thre».
fn running_app_id(pid: u32) -> Option<u32> {
    if pid == 0 {
        return None;
    }
    app_id_in(&std::fs::read(format!("/proc/{pid}/environ")).ok()?)
}

/// Detects an installed Roblox VR companion bridge with an active verified payload.
fn roblox_vr_game(home: &std::path::Path, played: &HashMap<u32, u64>) -> Option<Game> {
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".local/share"));
    let state_home = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".local/state"));
    let mut candidates = Vec::new();
    if let Some(override_dir) = std::env::var_os("SNAILXR_ROBLOX_VR_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        candidates.push(override_dir);
    }
    candidates.push(data_home.join("snailxr/roblox-vr"));

    for root in candidates {
        let launcher = root.join("tools/roblox-vr.sh");
        if !launcher.is_file() {
            continue;
        }
        let state_dir = if root.join("bin/mocktail").is_file()
            && root.join("config/roblox_compatibility.json").is_file()
        {
            std::env::var_os("SNAILXR_ROBLOX_STATE_DIR")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| state_home.join("snailxr/roblox-vr"))
        } else if root.join("build-roblox-launcher/mocktail").is_file() {
            root.join("build-roblox-launcher-state")
        } else {
            continue;
        };
        if !state_dir.join("data/current.json").is_file() {
            continue;
        }
        return Some(Game {
            app_id: ROBLOX_VR_APP_ID,
            name: "Roblox VR".to_owned(),
            last_played: played.get(&ROBLOX_VR_APP_ID).copied().unwrap_or(1),
            install_dir: root,
            target: LaunchTarget::RobloxVr { launcher },
        });
    }
    None
}

/// `SteamAppId` in a `/proc/<pid>/environ`; falls back to Roblox VR bridge detection.
fn app_id_in(environ: &[u8]) -> Option<u32> {
    if let Some(value) = environ
        .split(|byte| *byte == 0)
        .find_map(|variable| variable.strip_prefix(b"SteamAppId="))
    {
        if let Some(app_id) = std::str::from_utf8(value)
            .ok()
            .and_then(|text| text.parse::<u32>().ok())
        {
            if app_id != 0 {
                return Some(app_id);
            }
        }
    }
    let is_roblox_vr = environ
        .split(|byte| *byte == 0)
        .any(|variable| variable == b"MOCKTAIL_VR_ENABLED=1");
    is_roblox_vr.then_some(ROBLOX_VR_APP_ID)
}

/// Whether any process of this user belongs to the game.
fn is_running(app_id: u32) -> bool {
    std::fs::read_dir("/proc").is_ok_and(|entries| {
        entries
            .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
            .any(|pid| running_app_id(pid) == Some(app_id))
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::Path;
    use std::sync::Mutex;

    use super::*;

    /// A throwaway home folder.
    pub(crate) struct TempHome(PathBuf);

    impl TempHome {
        pub(crate) fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("snailxr-games-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        pub(crate) fn path(&self) -> &Path {
            &self.0
        }

        pub(crate) fn steam(&self) -> PathBuf {
            let steam = self.0.join(".local/share/Steam");
            std::fs::create_dir_all(steam.join("config")).unwrap();
            std::fs::create_dir_all(steam.join("steamapps/common")).unwrap();
            steam
        }
    }

    impl Drop for TempHome {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    pub(crate) fn add_game(library: &Path, app_id: u32, name: &str, last_played: u64, state: u32) {
        let steamapps = library.join("steamapps");
        std::fs::create_dir_all(steamapps.join("common").join(app_id.to_string())).unwrap();
        std::fs::write(
            steamapps.join(format!("appmanifest_{app_id}.acf")),
            format!(
                "\"AppState\"\n{{\n\t\"appid\"\t\t\"{app_id}\"\n\t\"name\"\t\t\"{name}\"\n\
                 \t\"StateFlags\"\t\t\"{state}\"\n\t\"installdir\"\t\t\"{app_id}\"\n\
                 \t\"LastPlayed\"\t\t\"{last_played}\"\n}}\n"
            ),
        )
        .unwrap();
    }

    /// A launcher that knows games 1 and 2 and records what it starts.
    fn launcher(home: &TempHome) -> (Launcher, Arc<Mutex<Vec<u32>>>) {
        let steam = home.steam();
        std::fs::write(
            steam.join("config/steamapps.vrmanifest"),
            r#""steam.app.1" "steam.app.2""#,
        )
        .unwrap();
        add_game(&steam, 1, "One", 100, 4);
        add_game(&steam, 2, "Two", 200, 4);
        let started = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&started);
        let mut launcher = Launcher::new(
            home.path().to_owned(),
            home.path().join("state/vr_games"),
            Box::new(move |game| {
                log.lock().unwrap().push(game.app_id);
                Ok(())
            }),
        );
        launcher.refresh();
        (launcher, started)
    }

    fn connect(launcher: &mut Launcher, app_id: Option<u32>) {
        launcher.client = Some(0);
        launcher.client_is(app_id);
    }

    #[test]
    fn opens_only_listed_games_and_one_at_a_time() {
        let home = TempHome::new("launch");
        let (mut launcher, started) = launcher(&home);
        assert!(launcher.launch(3).is_err());
        assert!(launcher.launch(1).is_ok());
        assert!(launcher.launch(2).is_err(), "one is opening");
        connect(&mut launcher, Some(1));
        assert_eq!(launcher.state, LaunchState::Open { app_id: 1 });
        assert!(launcher.launch(2).is_err(), "one is open");
        launcher.client_changed(None);
        assert_eq!(launcher.state, LaunchState::Idle);
        assert!(launcher.launch(2).is_ok());
        assert_eq!(*started.lock().unwrap(), [1, 2]);
    }

    #[test]
    fn a_game_that_connected_is_remembered_and_goes_first() {
        let home = TempHome::new("remember");
        let (mut launcher, _) = launcher(&home);
        assert_eq!(launcher.games[0].app_id, 2);
        connect(&mut launcher, Some(1));
        assert_eq!(launcher.games[0].app_id, 1);
        let again = Launcher::new(
            home.path().to_owned(),
            home.path().join("state/vr_games"),
            Box::new(|_| Ok(())),
        );
        assert!(again.played.contains_key(&1));
    }

    #[test]
    fn a_failed_launch_says_why_and_can_be_repeated() {
        let home = TempHome::new("failed");
        let (mut launcher, _) = launcher(&home);
        launcher.launch(1).unwrap();
        launcher.timed_out();
        let failed = |reason| LaunchState::Failed { app_id: 1, reason };
        assert_eq!(launcher.state, failed(LaunchFailure::NotStarted));
        // It was only slow.
        connect(&mut launcher, Some(1));
        assert_eq!(launcher.state, LaunchState::Open { app_id: 1 });
        launcher.client_changed(None);

        launcher.launch(1).unwrap();
        connect(&mut launcher, None);
        assert_eq!(launcher.state, failed(LaunchFailure::OtherGame));
        launcher.client_changed(None);

        launcher.start = Box::new(|_| Err(io::Error::other("no steam")));
        assert!(launcher.launch(1).unwrap_err().contains("no steam"));
        launcher.start = Box::new(|_| Ok(()));
        assert!(launcher.launch(1).is_ok());
    }

    #[test]
    fn the_app_id_comes_from_the_environment() {
        assert_eq!(app_id_in(b"A=1\0SteamAppId=438100\0B=2"), Some(438_100));
        assert_eq!(app_id_in(b"XSteamAppId=5\0SteamAppId=0\0"), None);
        assert_eq!(
            app_id_in(b"MOCKTAIL_VR_ENABLED=1\0SNAILXR_ROBLOX_VR_QUALITY=balanced"),
            Some(ROBLOX_VR_APP_ID)
        );
        assert_eq!(app_id_in(b""), None);
    }

    /// What a session sends until it has nothing left, one line per message.
    fn drain(session: &mut GamesSession, png: &mut Vec<u8>) -> Vec<String> {
        let mut sent = Vec::new();
        while let Some(message) = session.next(snail_protocol::Sequence::new(1)) {
            sent.push(match message {
                snail_protocol::Message::GameList(list) => format!(
                    "list {} {:?}",
                    list.vr_active,
                    list.games().iter().map(|g| g.app_id).collect::<Vec<_>>()
                ),
                snail_protocol::Message::GameLaunchStatus(status) => format!("{:?}", status.state),
                snail_protocol::Message::GameIcon(icon) => {
                    assert_eq!(icon.offset as usize, png.len());
                    png.extend_from_slice(icon.data);
                    continue;
                }
                other => panic!("{other:?}"),
            });
        }
        sent
    }

    #[test]
    fn a_session_gets_the_list_icons_and_every_answer() {
        use snail_protocol::GameAction;
        let home = TempHome::new("session");
        let (mut launcher, _) = launcher(&home);
        let icon: Arc<[u8]> = (0..1000_u32).map(|n| n as u8).collect();
        let hash = game_icon_hash(&icon);
        launcher.icons.insert(
            1,
            vec![CachedIcon {
                source: PathBuf::new(),
                modified: None,
                png: Some((hash, Arc::clone(&icon))),
            }],
        );
        launcher.publish();
        let (sender, orders) = mpsc::channel();
        let mut session = GamesSession::new(GamesLink {
            sender,
            published: Arc::clone(&launcher.published),
        });
        assert!(matches!(orders.try_recv(), Ok(Message::Refresh)));
        let mut png = Vec::new();
        assert_eq!(drain(&mut session, &mut png), ["list false [2, 1]"]);
        assert!(png.is_empty(), "icons only on request");

        session.request(GameAction::Icon(hash));
        session.request(GameAction::Icon(hash));
        session.request(GameAction::Icon(5));
        assert!(drain(&mut session, &mut png).is_empty());
        assert_eq!(png[..], icon[..]);

        // The answer to a refused order is the state, even if it is the same.
        for expected in ["Opening(1)", "Opening(1)"] {
            session.request(GameAction::Launch(1));
            let Ok(Message::Launch(app_id, reply)) = orders.try_recv() else {
                panic!("no order");
            };
            reply(launcher.launch(app_id));
            launcher.answer = true;
            launcher.publish();
            assert_eq!(drain(&mut session, &mut png), [expected]);
        }
        connect(&mut launcher, Some(1));
        launcher.publish();
        assert_eq!(
            drain(&mut session, &mut png),
            ["list true [1, 2]", "Open(1)"]
        );
        launcher.publish();
        assert!(drain(&mut session, &mut png).is_empty());
    }

    #[test]
    fn the_service_answers_and_stops() {
        let home = TempHome::new("service");
        let (launcher, _) = launcher(&home);
        let service = GamesService::run(launcher).unwrap();
        let _session = service.link();
        let (tx, rx) = mpsc::channel();
        service.list(Box::new(move |answer| tx.send(answer).unwrap()));
        let answer = rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        assert!(answer.starts_with("GAMES Two (2)"), "{answer}");
        drop(service);
    }
}
