//! snail-spout-bridge: the Linux side of the Spout camera for OBS
//! (docs/plans/SPOUT_CAMERA_OBS_PLAN.md §4.3).
//!
//! Serves `spout.sock` in the SnailXR IPC directory with the existing mirror
//! protocol (`snail_local_ipc::mirror`, shared-memory mode). While OBS is
//! connected it keeps `snail-spout-helper.exe` running next to the game
//! (found in /proc, no launch options) and passes its frames on through a ring
//! of slot files in the game's `/dev/shm`. When OBS disconnects, the helper is
//! stopped. Steam and Steam Flatpak both work: the game's files are looked at
//! through `/proc/<pid>/root` (see `container`).
//!
//! Started by systemd (`snail-spout.socket`, socket activation) it takes the
//! listening socket from systemd and exits after `--idle-exit` seconds (60 by
//! default) without OBS, so nothing stays running; systemd starts it again on
//! the next connection. Started by hand it binds the socket itself and keeps
//! running.
//!
//! Usage:
//!   snail-spout-bridge serve [--socket PATH] [--helper PATH] [--appid ID] [--exe NAME]
//!                            [--sender NAME] [--fps N] [--keep-alpha] [--idle-exit SECS]
//!   snail-spout-bridge clean      remove ring files of bridges no longer running
//!                                 (the systemd unit runs it after stopping)

mod container;
mod launch;
mod ring;
mod session;

use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use snail_local_ipc::mirror::MirrorListener;
use snail_spout::game::{VRCHAT_APPID, VRCHAT_EXE};
use snail_spout::SPOUT_SOCKET_NAME;

use crate::launch::HelperArgs;
use crate::session::Settings;

struct Options {
    socket: Option<PathBuf>,
    helper: Option<PathBuf>,
    appid: String,
    exe: String,
    sender: Option<String>,
    fps: u32,
    keep_alpha: bool,
    /// `None`: 60 s when started by systemd, never otherwise. `Some(0)`: never.
    idle_exit: Option<u64>,
}

/// Seconds without OBS before a socket-activated bridge exits.
const ACTIVATED_IDLE_EXIT: u64 = 60;

const USAGE: &str = "usage: snail-spout-bridge serve [--socket PATH] [--helper PATH] \
[--appid ID] [--exe NAME] [--sender NAME] [--fps N] [--keep-alpha] [--idle-exit SECS]
       snail-spout-bridge clean";

fn parse(args: &[String]) -> Result<Options, String> {
    let mut it = args.iter();
    if it.next().map(String::as_str) != Some("serve") {
        return Err(USAGE.into());
    }
    let mut opts = Options {
        socket: None,
        helper: None,
        appid: VRCHAT_APPID.into(),
        exe: VRCHAT_EXE.into(),
        sender: None,
        fps: 60,
        keep_alpha: false,
        idle_exit: None,
    };
    while let Some(arg) = it.next() {
        let mut value = || {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{arg} needs a value"))
        };
        match arg.as_str() {
            "--socket" => opts.socket = Some(value()?.into()),
            "--helper" => opts.helper = Some(value()?.into()),
            "--appid" => opts.appid = value()?,
            "--exe" => opts.exe = value()?,
            "--sender" => opts.sender = Some(value()?),
            "--fps" => {
                let text = value()?;
                opts.fps = text
                    .parse()
                    .ok()
                    .filter(|f| (1..=144).contains(f))
                    .ok_or_else(|| format!("--fps {text:?} must be 1..=144"))?;
            }
            "--keep-alpha" => opts.keep_alpha = true,
            "--idle-exit" => {
                let text = value()?;
                opts.idle_exit = Some(
                    text.parse()
                        .map_err(|_| format!("--idle-exit {text:?} must be whole seconds"))?,
                );
            }
            other => return Err(format!("unknown argument {other:?}\n{USAGE}")),
        }
    }
    Ok(opts)
}

/// `~/.local/share/snailxr/run/spout.sock`, next to `spectator.sock` (the
/// directory OBS, including the Flatpak, is given access to).
fn default_socket() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").ok_or("HOME is not set")?;
    Ok(PathBuf::from(home)
        .join(".local/share/snailxr/run")
        .join(SPOUT_SOCKET_NAME))
}

/// Creates the socket's directory (mode 0700) if it is missing; the listener
/// refuses a directory others can enter.
fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    if dir.is_dir() {
        return Ok(());
    }
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| format!("cannot create {}: {e}", dir.display()))
}

/// How long to wait without OBS before exiting; `None`: never.
fn idle_limit(requested: Option<u64>, activated: bool) -> Option<Duration> {
    let secs = requested.unwrap_or(if activated { ACTIVATED_IDLE_EXIT } else { 0 });
    (secs > 0).then(|| Duration::from_secs(secs))
}

fn run(opts: Options) -> Result<(), String> {
    let inherited = MirrorListener::from_systemd()
        .map_err(|e| format!("the socket systemd passed is unusable: {e}"))?;
    let activated = inherited.is_some();
    if activated && opts.socket.is_some() {
        return Err("--socket cannot be used when systemd passes the socket".into());
    }
    let socket = match opts.socket {
        Some(path) => path,
        None => default_socket()?,
    };
    if !activated {
        if let Some(dir) = socket.parent() {
            ensure_private_dir(dir)?;
        }
    }
    let idle = idle_limit(opts.idle_exit, activated);
    let helper = opts.helper.unwrap_or_else(session::default_helper);
    if !helper.is_file() {
        return Err(format!(
            "{} does not exist; build it with\n  cd apps/snail-spout-helper && \
             CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc \
             cargo build --release --target x86_64-pc-windows-gnu",
            helper.display()
        ));
    }
    let uid = own_uid()?;
    let removed = ring::clean_stale_all(Path::new(ring::SHM_DIR), uid);
    if removed > 0 {
        eprintln!("snail-spout-bridge: removed {removed} stale ring files");
    }
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let settings = Settings {
        appid: opts.appid,
        exe: opts.exe,
        helper,
        helper_args: HelperArgs {
            sender: opts.sender,
            fps: opts.fps,
            keep_alpha: opts.keep_alpha,
        },
        tag: ring::run_tag(uid, std::process::id(), nonce),
    };

    let listener = match inherited {
        Some(listener) => listener,
        None => MirrorListener::bind(&socket)
            .map_err(|e| format!("cannot listen on {}: {e}", socket.display()))?,
    };
    eprintln!(
        "snail-spout-bridge: listening on {}{} (helper {})",
        socket.display(),
        if activated {
            ", socket from systemd"
        } else {
            ""
        },
        settings.helper.display()
    );
    let mut idle_since = Instant::now();
    loop {
        match listener.accept() {
            Ok(Some(conn)) => {
                session::serve(conn, &listener, &settings);
                idle_since = Instant::now();
            }
            Ok(None) => {
                if idle.is_some_and(|limit| idle_since.elapsed() >= limit) {
                    eprintln!(
                        "snail-spout-bridge: no OBS for {}s; exiting",
                        idle_since.elapsed().as_secs()
                    );
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            Err(e) => {
                eprintln!("snail-spout-bridge: refused a connection: {e}");
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

fn own_uid() -> Result<u32, String> {
    Ok(std::fs::metadata("/proc/self")
        .map_err(|e| format!("cannot read /proc/self: {e}"))?
        .uid())
}

/// `clean`: ring files whose bridge is gone (stopped by systemd mid-session).
fn clean() -> Result<(), String> {
    let removed = ring::clean_stale_all(Path::new(ring::SHM_DIR), own_uid()?);
    eprintln!("snail-spout-bridge: removed {removed} stale ring files");
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = if args == ["clean"] {
        clean()
    } else {
        parse(&args).and_then(run)
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("snail-spout-bridge: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn idle_exit_defaults_to_a_minute_only_under_systemd() {
        assert_eq!(idle_limit(None, true), Some(Duration::from_secs(60)));
        assert_eq!(idle_limit(None, false), None);
        assert_eq!(idle_limit(Some(0), true), None);
        assert_eq!(idle_limit(Some(5), false), Some(Duration::from_secs(5)));
    }

    #[test]
    fn parses_idle_exit() {
        let opts = parse(&args(&["serve", "--idle-exit", "30"])).unwrap();
        assert_eq!(opts.idle_exit, Some(30));
        assert_eq!(parse(&args(&["serve"])).unwrap().idle_exit, None);
        assert!(parse(&args(&["serve", "--idle-exit", "-1"])).is_err());
        assert!(parse(&args(&["serve", "--idle-exit"])).is_err());
    }
}
