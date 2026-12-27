//! Starting the helper next to the running game, without launch options: join
//! the game's Steam Runtime container with `nsenter` (user and mount
//! namespaces, no root) and run the helper with the game's own Wine and
//! environment, minus the overlay and preload variables.
//!
//! Of the game it only reads /proc/<pid>/cmdline and /proc/<pid>/environ, as
//! `ps e` does; it never signals, traces or reads the memory of the game.

use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use snail_spout::channel::{BridgeMsg, HelperMsg};
use snail_spout::game::{helper_env, parse_arg0, parse_environ, wine_binary, wine_path, Proc};

use crate::container::GameView;
use crate::session::Event;

/// Every process of this user whose cmdline and environ can be read.
pub fn read_procs() -> Vec<Proc> {
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    dir.filter_map(|entry| {
        let entry = entry.ok()?;
        let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
        let cmdline = std::fs::read(entry.path().join("cmdline")).ok()?;
        let environ = std::fs::read(entry.path().join("environ")).ok()?;
        Some(Proc {
            pid,
            arg0: parse_arg0(&cmdline),
            env: parse_environ(&environ),
        })
    })
    .collect()
}

fn find_tool(name: &str) -> Result<PathBuf, String> {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    ["/usr/bin", "/bin", "/usr/sbin"]
        .iter()
        .map(|d| Path::new(d).join(name))
        .find(|p| p.exists())
        .ok_or_else(|| format!("{name} was not found (util-linux)"))
}

/// What the helper is asked to do.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HelperArgs {
    pub sender: Option<String>,
    pub fps: u32,
    pub keep_alpha: bool,
}

/// A running helper. Dropping it without [`Helper::stop`] still closes its
/// stdin, which makes it exit.
pub struct Helper {
    pub id: u64,
    child: Child,
    stdin: Option<ChildStdin>,
}

impl Helper {
    /// Starts the helper next to `game`. `helper` is its path as the game
    /// names it (see [`GameView::place_helper`]). Its stdout lines arrive as
    /// [`Event::Helper`], then [`Event::HelperGone`] when it ends.
    pub fn start(
        id: u64,
        game: &Proc,
        view: &GameView,
        helper: &Path,
        args: &HelperArgs,
        events: Sender<Event>,
    ) -> Result<Self, String> {
        let nsenter = find_tool("nsenter")?;
        let wine = wine_binary(game).ok_or("the game has no STEAM_COMPAT_TOOL_PATHS")?;
        if !view.outside(&wine).is_file() {
            return Err(format!("the game has no {}", wine.display()));
        }
        let helper_wine = wine_path(helper).ok_or("the helper path is not absolute UTF-8")?;
        let workdir = helper.parent().unwrap_or(Path::new("/"));

        let mut command = Command::new(&nsenter);
        command
            .args([
                "--preserve-credentials",
                "-U",
                "-m",
                "-t",
                &game.pid.to_string(),
            ])
            .arg(format!("--wd={}", workdir.display()))
            .arg("--")
            .arg(&wine)
            .arg(&helper_wine)
            .args(["--fps", &args.fps.to_string()]);
        if let Some(sender) = &args.sender {
            command.args(["--sender", sender]);
        }
        if args.keep_alpha {
            command.arg("--keep-alpha");
        }
        let mut child = command
            .env_clear()
            .envs(helper_env(&game.env))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot start nsenter: {e}"))?;

        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                match HelperMsg::parse(&line) {
                    Ok(msg) => {
                        if events.send(Event::Helper(id, msg)).is_err() {
                            return;
                        }
                    }
                    Err(e) => eprintln!("snail-spout-bridge: helper said something unknown: {e}"),
                }
            }
            let _ = events.send(Event::HelperGone(id));
        });
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                // Wine and the container's fontconfig are chatty; keep the rest.
                if !line.starts_with("Fontconfig ") {
                    eprintln!("snail-spout-bridge: helper: {line}");
                }
            }
        });
        Ok(Self {
            id,
            stdin: child.stdin.take(),
            child,
        })
    }

    pub fn send(&mut self, msg: &BridgeMsg) -> io::Result<()> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "helper stdin closed"))?;
        writeln!(stdin, "{}", msg.encode())?;
        stdin.flush()
    }

    /// Asks the helper to quit, waits up to `grace`, then kills it. Only this
    /// process (nsenter execs Wine in place, so it is the helper itself) is
    /// ever signalled.
    pub fn stop(mut self, grace: Duration) {
        let _ = self.send(&BridgeMsg::Quit);
        self.stdin = None;
        let until = Instant::now() + grace;
        while Instant::now() < until {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        eprintln!(
            "snail-spout-bridge: helper {} did not quit in {grace:?}; stopping it",
            self.child.id()
        );
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
