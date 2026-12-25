//! Quick VR game launcher, PC side: the last VR games played, their icons and
//! opening one of them (`docs/plans/GAME_LAUNCHER_PLAN.md`).
//!
//! One thread owns everything, because it reads files and runs programs: the
//! video and control loops only send it messages.

mod icon;
mod launch;
mod registry;
pub mod steam;

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub use launch::LaunchFailure;
use steam::{recent_vr_games, steam_roots, SteamRoot};

/// From the order to the game connecting. With Steam closed VRChat took 36 s;
/// preparing shaders after an update takes longer.
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(120);

/// An installed VR game.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Game {
    pub app_id: u32,
    pub name: String,
    /// Unix seconds.
    pub last_played: u64,
    pub install_dir: PathBuf,
    pub steam: SteamRoot,
}

/// What became of the last order to open a game.
#[derive(Clone, Debug, Eq, PartialEq)]
enum LaunchState {
    Idle,
    Opening { app_id: u32, deadline: Instant },
    Open { app_id: u32 },
    Failed { app_id: u32, reason: LaunchFailure },
}

/// Gets the outcome of a request, on the launcher's thread.
pub type Reply = Box<dyn FnOnce(Result<String, String>) + Send>;

enum Message {
    /// The game connected to SnailXR; `Some(0)` if its process is unknown.
    Client(Option<u32>),
    List(Reply),
    Launch(u32, Reply),
}

/// Handle to the launcher's thread, which ends with it.
#[derive(Debug)]
pub struct GamesService {
    sender: Option<Sender<Message>>,
    client: Option<u32>,
    thread: Option<JoinHandle<()>>,
}

impl GamesService {
    pub fn start() -> io::Result<Self> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::other("HOME is not set"))?;
        let registry = registry::default_path().ok_or_else(|| io::Error::other("no state dir"))?;
        Self::run(Launcher::new(home, registry, Box::new(launch::start)))
    }

    fn run(mut launcher: Launcher) -> io::Result<Self> {
        let (sender, messages) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("games".into())
            .spawn(move || {
                launcher.refresh();
                loop {
                    let message = match launcher.deadline() {
                        Some(at) => {
                            messages.recv_timeout(at.saturating_duration_since(Instant::now()))
                        }
                        None => messages.recv().map_err(|_| RecvTimeoutError::Disconnected),
                    };
                    match message {
                        Ok(Message::Client(pid)) => launcher.client_changed(pid),
                        Ok(Message::List(reply)) => {
                            launcher.refresh();
                            reply(Ok(launcher.summary()));
                        }
                        Ok(Message::Launch(app_id, reply)) => reply(launcher.launch(app_id)),
                        Err(RecvTimeoutError::Timeout) => launcher.timed_out(),
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
            })?;
        Ok(Self {
            sender: Some(sender),
            client: None,
            thread: Some(thread),
        })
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
        let message = match &self.sender {
            Some(sender) => sender.send(message).map_err(|error| error.0),
            None => Err(message),
        };
        if let Err(Message::List(reply) | Message::Launch(_, reply)) = message {
            reply(Err("the game launcher stopped".to_owned()));
        }
    }
}

impl Drop for GamesService {
    fn drop(&mut self) {
        self.sender = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

type StartGame = Box<dyn FnMut(&Game) -> io::Result<()> + Send>;

/// An icon already converted, and the file version it came from.
struct CachedIcon {
    source: PathBuf,
    modified: Option<SystemTime>,
    png: Option<Arc<[u8]>>,
}

struct Launcher {
    home: PathBuf,
    registry: PathBuf,
    played: HashMap<u32, u64>,
    games: Vec<Game>,
    icons: HashMap<u32, Vec<CachedIcon>>,
    client: Option<u32>,
    state: LaunchState,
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
            start,
        }
    }

    /// Reads the games again; icons only when their file changed.
    fn refresh(&mut self) {
        self.games = recent_vr_games(&steam_roots(&self.home), &self.played);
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
                    png: icon::load_icon(&source).map(Into::into),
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

    fn icon(&self, app_id: u32) -> Option<&Arc<[u8]>> {
        self.icons.get(&app_id)?.iter().find_map(|c| c.png.as_ref())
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
        let game = self
            .games
            .iter()
            .find(|game| game.app_id == app_id)
            .ok_or_else(|| format!("{app_id} is not one of the last VR games (see 'games')"))?;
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
                    |png| format!("icon {} KB", png.len().div_ceil(1024)),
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

/// `SteamAppId` in a `/proc/<pid>/environ`; 0 is a program outside Steam.
fn app_id_in(environ: &[u8]) -> Option<u32> {
    let value = environ
        .split(|byte| *byte == 0)
        .find_map(|variable| variable.strip_prefix(b"SteamAppId="))?;
    let app_id = std::str::from_utf8(value).ok()?.parse().ok()?;
    (app_id != 0).then_some(app_id)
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
        assert_eq!(app_id_in(b""), None);
    }

    #[test]
    fn the_service_answers_and_stops() {
        let home = TempHome::new("service");
        let (launcher, _) = launcher(&home);
        let service = GamesService::run(launcher).unwrap();
        let (tx, rx) = mpsc::channel();
        service.list(Box::new(move |answer| tx.send(answer).unwrap()));
        let answer = rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        assert!(answer.starts_with("GAMES Two (2)"), "{answer}");
        drop(service);
    }
}
