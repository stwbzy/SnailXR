//! spout-lab: SPT-0 spike launcher (docs/plans/SPOUT_CAMERA_OBS_PLAN.md).
//!
//! Starts the read-only Spout receiver (receiver/, a Windows program) next to a
//! game that is already running under Proton, without launch options: it joins
//! the game's Steam Runtime container with `nsenter` (user + mount namespaces,
//! no root) and runs the receiver with the game's own Wine and environment,
//! minus the overlay and preload variables.
//!
//! It never signals, traces or reads the memory of the game; it only reads
//! /proc/<pid>/cmdline and /proc/<pid>/environ, as `ps e` does.
//!
//! Usage:
//!   spout-lab list [options]   list Spout senders and the chosen one's description
//!   spout-lab grab [options]   also copy frames for a while, measure, save BMPs
//! Options: --appid 438100  --exe VRChat.exe  --sender NAME  --seconds 10  --fps 60
//!          --receiver PATH (default: receiver/target/x86_64-pc-windows-gnu/release/spout-lab-receiver.exe)
//!          --out DIR (default: ~/.cache/snailxr/spout-lab/<unix time>)

use spout_lab::{find_game, parse_arg0, parse_environ, receiver_env, wine_binary, wine_path, Proc};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const RECEIVER_EXE: &str = "spout-lab-receiver.exe";

struct Options {
    grab: bool,
    appid: String,
    exe: String,
    receiver_args: Vec<String>,
    seconds: f64,
    receiver: PathBuf,
    out: Option<PathBuf>,
}

fn parse(args: &[String]) -> Result<Options, String> {
    let mut it = args.iter();
    let grab = match it.next().map(String::as_str) {
        Some("list") => false,
        Some("grab") => true,
        _ => return Err("usage: spout-lab list|grab [options] (see the source header)".into()),
    };
    let default_receiver = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("receiver/target/x86_64-pc-windows-gnu/release")
        .join(RECEIVER_EXE);
    let mut opts = Options {
        grab,
        appid: "438100".into(),
        exe: "VRChat.exe".into(),
        receiver_args: Vec::new(),
        seconds: 10.0,
        receiver: default_receiver,
        out: None,
    };
    while let Some(arg) = it.next() {
        let mut value = || {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{arg} needs a value"))
        };
        match arg.as_str() {
            "--appid" => opts.appid = value()?,
            "--exe" => opts.exe = value()?,
            "--receiver" => opts.receiver = value()?.into(),
            "--out" => opts.out = Some(value()?.into()),
            "--sender" | "--fps" => {
                let v = value()?;
                opts.receiver_args.extend([arg.clone(), v]);
            }
            "--seconds" => {
                let v = value()?;
                opts.seconds = v
                    .parse()
                    .map_err(|_| format!("--seconds {v:?} is not a number"))?;
                opts.receiver_args.extend([arg.clone(), v]);
            }
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    Ok(opts)
}

/// Every process of this user whose cmdline and environ can be read.
fn read_procs() -> Vec<Proc> {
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

/// Pids of the Wine processes of one prefix.
fn prefix_pids(prefix: &str) -> BTreeSet<u32> {
    read_procs()
        .into_iter()
        .filter(|p| p.var("WINEPREFIX") == Some(prefix))
        .map(|p| p.pid)
        .collect()
}

fn find_tool(name: &str) -> Result<PathBuf, String> {
    ["/usr/bin", "/bin", "/usr/sbin"]
        .iter()
        .map(|d| Path::new(d).join(name))
        .find(|p| p.exists())
        .ok_or_else(|| format!("{name} was not found (util-linux)"))
}

fn run(opts: &Options) -> Result<(), String> {
    if !opts.receiver.is_file() {
        return Err(format!(
            "{} does not exist; build it first:\n  cd labs/spout-lab/receiver && \
             CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc \
             cargo build --release --target x86_64-pc-windows-gnu",
            opts.receiver.display()
        ));
    }
    let nsenter = find_tool("nsenter")?;
    let procs = read_procs();
    let game = find_game(&procs, &opts.appid, &opts.exe)?;
    let prefix = game.var("WINEPREFIX").unwrap_or_default().to_owned();
    let wine = wine_binary(game).ok_or("the game has no STEAM_COMPAT_TOOL_PATHS")?;
    if !wine.is_file() {
        return Err(format!("{} does not exist", wine.display()));
    }
    println!("game: pid {} {} (prefix {prefix})", game.pid, game.arg0);
    println!("wine: {}", wine.display());

    // The receiver and its output live under the home directory, which the
    // Steam Runtime container shares at the same path.
    let out = match &opts.out {
        Some(dir) => dir.clone(),
        None => {
            let home = std::env::var_os("HOME").ok_or("HOME is not set")?;
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            PathBuf::from(home)
                .join(".cache/snailxr/spout-lab")
                .join(stamp.to_string())
        }
    };
    std::fs::create_dir_all(&out).map_err(|e| format!("cannot create {}: {e}", out.display()))?;
    let exe = out.join(RECEIVER_EXE);
    std::fs::copy(&opts.receiver, &exe).map_err(|e| format!("cannot copy the receiver: {e}"))?;
    let out_wine = wine_path(&out).ok_or("the output path is not absolute UTF-8")?;
    let exe_wine = wine_path(&exe).ok_or("the receiver path is not absolute UTF-8")?;

    let mut receiver_args = opts.receiver_args.clone();
    if opts.grab {
        receiver_args.push("--grab".into());
    }
    receiver_args.extend(["--out".into(), out_wine]);

    let before = prefix_pids(&prefix);
    let mut child = Command::new(&nsenter)
        .args([
            "--preserve-credentials",
            "-U",
            "-m",
            "-t",
            &game.pid.to_string(),
        ])
        .arg(format!("--wd={}", out.display()))
        .arg("--")
        .arg(&wine)
        .arg(&exe_wine)
        .args(&receiver_args)
        .env_clear()
        .envs(receiver_env(&game.env))
        .spawn()
        .map_err(|e| format!("cannot start nsenter: {e}"))?;
    let receiver_pid = child.id();

    // nsenter execs Wine in place (no new PID namespace), so this pid is the
    // receiver: it is the only process this tool will ever stop.
    let limit = Duration::from_secs_f64(if opts.grab { opts.seconds } else { 0.0 } + 60.0);
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break status;
        }
        if started.elapsed() > limit {
            eprintln!("receiver (pid {receiver_pid}) did not finish in {limit:?}; stopping it");
            let _ = child.kill();
            break child.wait().map_err(|e| e.to_string())?;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    println!(
        "receiver exited with {status} after {:.1} s",
        started.elapsed().as_secs_f64()
    );

    // G6: nothing of ours may stay behind in the game's prefix.
    std::thread::sleep(Duration::from_millis(500));
    let left: Vec<u32> = prefix_pids(&prefix).difference(&before).copied().collect();
    if left.is_empty() {
        println!("no new process left in the prefix");
    } else {
        println!("WARNING: new processes in the prefix after the run (not touched): {left:?}");
    }
    println!("output: {}", out.display());
    if status.success() {
        Ok(())
    } else {
        Err("the receiver failed; see the output above".into())
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match parse(&args).and_then(|opts| run(&opts)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("spout-lab: {e}");
            ExitCode::FAILURE
        }
    }
}
