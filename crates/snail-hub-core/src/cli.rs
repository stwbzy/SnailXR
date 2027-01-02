//! The headless commands: `doctor`, `stage`, `script`, `run`. The graphical app calls the
//! same functions, so what is tested here is what the window shows.

use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::autostart::{self, Env};
use crate::daemon::{self, Client, DaemonOptions};
use crate::logfile::RotatingLog;
use crate::net::Ipv4Cidr;
use crate::obs_plugin::{self, Places};
use crate::paths::Paths;
use crate::preflight::{self, Status};
use crate::roblox_vr;
use crate::scripts::{self, Selection};
use crate::signal;
use crate::store::HubConfig;
use crate::supervisor::{standard_specs, Event, Policy, RunOptions, State, Stream, Supervisor};
use crate::system::{RealSystem, System};
use crate::usb;

const USAGE: &str = "\
snailxr-hub-cli: SnailXR Server without a window

USAGE:
  snailxr-hub-cli doctor                      check this PC (exit 1 when something blocks SnailXR)
  snailxr-hub-cli stage [--from FILE]         copy the capture helper to the staging directory
  snailxr-hub-cli script [--firewall] [--capture] [--uinput] [--standable-ports] [--lan CIDR]
                                              print the administrator script and the line to run it
                                              (no piece flag: everything `doctor` says is missing)
  snailxr-hub-cli run [--no-capture] [--force] [--server-bin FILE] [--capture-bin FILE] [-- SERVER_ARGS...]
                                              start snail-capture and snail-server and keep them alive
                                              (Ctrl-C stops them in order)
  snailxr-hub-cli daemon [run options] [--no-autostart] [--idle-exit MINUTES]
                                              the same supervisor as a daemon the window (or `ctl`) talks
                                              to; closing the window leaves it running
  snailxr-hub-cli ctl status|log [N]|start|stop|quit
  snailxr-hub-cli ctl pairings list|forget ID|reset
                                              talk to a running daemon
  snailxr-hub-cli autostart status|enable|disable|fix-conflicts
                                              start the daemon when you log in (nothing starts now;
                                              fix-conflicts turns off snailxr.service of the tarball)
  snailxr-hub-cli obs status|install|uninstall
                                              the «SnailXR (VR view)» source in native OBS and/or the
                                              OBS Flatpak (no root; restart OBS afterwards)
  snailxr-hub-cli roblox status|setup|import-sober|launch|uninstall [--quality balanced|quality|performance|legacy]
                                              inspect, set up, launch, or remove the optional Roblox VR bridge

  snailxr-hub-cli usb [connect]               a Quest on a USB cable: forward the server ports with
                                              `adb reverse` and say what the cable negotiated (`connect`
                                              also opens SnailXR on the headset)

The app never runs sudo: `script` only prints text for you to run.
";

fn take_value(args: &mut Vec<String>, flag: &str) -> Result<Option<String>, String> {
    let Some(at) = args.iter().position(|a| a == flag) else {
        return Ok(None);
    };
    if at + 1 >= args.len() {
        return Err(format!("{flag} needs a value"));
    }
    let value = args.remove(at + 1);
    args.remove(at);
    Ok(Some(value))
}

fn take_flag(args: &mut Vec<String>, flag: &str) -> bool {
    let before = args.len();
    args.retain(|a| a != flag);
    args.len() != before
}

fn finish(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    if let Some(extra) = args.first() {
        let _ = writeln!(out, "{USAGE}");
        return Err(format!("unexpected argument: {extra}"));
    }
    Ok(())
}

/// `usb`: prepares the cable once; exit code 1 unless the headset can use it.
fn usb_command(system: &dyn System, args: &[String], out: &mut dyn Write) -> Result<i32, String> {
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        [] => {
            let Some(info) = usb::check(system) else {
                let _ = writeln!(out, "no Quest on a USB cable");
                return Ok(1);
            };
            let _ = writeln!(out, "{}", info.summary());
            Ok(i32::from(info.state != usb::UsbState::Ready))
        }
        ["connect"] => match usb::connect(system) {
            Ok(outcome) => {
                let extra = if outcome.launched {
                    " (SnailXR launched on the headset)"
                } else {
                    ""
                };
                let _ = writeln!(out, "{}{extra}", outcome.info.summary());
                Ok(0)
            }
            Err(error) => {
                let _ = writeln!(out, "{error}");
                Ok(1)
            }
        },
        _ => {
            let _ = write!(out, "{USAGE}");
            Err("unknown usb command".into())
        }
    }
}

/// `doctor`: prints the report; exit code 1 when any check fails.
pub fn doctor(system: &dyn System, paths: &Paths, out: &mut dyn Write) -> i32 {
    let report = preflight::run(system, paths);
    let _ = write!(out, "{}", report.to_text());
    i32::from(report.worst() == Status::Fail)
}

/// `stage`: copies the helper next to the script so its hash can be verified as root.
pub fn stage(paths: &Paths, from: Option<PathBuf>, out: &mut dyn Write) -> Result<(), String> {
    let sha = scripts::stage_capture(paths, from.as_deref()).map_err(|e| e.to_string())?;
    let _ = writeln!(out, "staged {} ({sha})", paths.staged_capture().display());
    Ok(())
}

/// `script`: generates, stages and prints the administrator script.
pub fn script(
    system: &dyn System,
    paths: &Paths,
    mut selection: Selection,
    lan: Option<Ipv4Cidr>,
    out: &mut dyn Write,
) -> Result<(), String> {
    if selection == Selection::default() {
        selection = scripts::selection_for(&preflight::run(system, paths));
        if selection == Selection::default() {
            let _ = writeln!(out, "Nothing to do: this PC already has everything the administrator steps would set up.");
            return Ok(());
        }
    }
    let prepared = scripts::prepare(system, paths, selection, lan)?;
    let _ = write!(out, "{}", prepared.script.text);
    let _ = writeln!(
        out,
        "\n# ---- run it with this single line (works in bash, zsh and fish) ----"
    );
    let _ = writeln!(out, "{}", prepared.one_liner);
    Ok(())
}

fn print_event(event: &Event, out: &mut dyn Write) {
    match event {
        Event::Log(line) => {
            let tag = match line.stream {
                Stream::Hub => "hub",
                _ => line.source.as_str(),
            };
            let _ = writeln!(out, "[{tag}] {}", line.text);
        }
        Event::StateChanged(State::Failed { reason }) => {
            let _ = writeln!(out, "[hub] FAILED: {reason}");
        }
        _ => {}
    }
}

/// `run`: the supervisor in the foreground. Returns 0 after a clean stop, 1 when the server
/// could not be kept running.
pub fn run(
    paths: &Paths,
    options: &RunOptions,
    policy: Policy,
    out: &mut dyn Write,
) -> Result<i32, String> {
    if !options.force && preflight::server_listening(&RealSystem) {
        return Err(format!(
            "something already listens on TCP {}: another server is running (snailxr.service, \
             another terminal or another hub). Stop it first, or pass --force",
            crate::CONTROL_PORT
        ));
    }
    let (config, problems) = HubConfig::load(&paths.hub_conf());
    for problem in problems {
        let _ = writeln!(out, "[hub] settings: {problem}");
    }
    let (capture, server) = standard_specs(paths, &config, options);
    let mut supervisor = Supervisor::new(capture, server, policy);
    if let Ok(log) = RotatingLog::open(&paths.state, "hub.log", 1 << 20, 3) {
        supervisor = supervisor.with_log_file(log);
    }
    signal::install_termination_handlers();
    supervisor.start();
    let mut code = 0;
    loop {
        for event in supervisor.tick(Instant::now()) {
            print_event(&event, out);
            if matches!(event, Event::StateChanged(State::Failed { .. })) {
                code = 1;
            }
        }
        let _ = out.flush();
        if code != 0 || signal::termination_requested() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = writeln!(out, "[hub] stopping");
    let clean = supervisor.shutdown_with(Duration::from_secs(10), |event| print_event(event, out));
    if !clean {
        let _ = writeln!(out, "[hub] a process did not stop in time and was killed");
    }
    Ok(code)
}

/// The options `run` and `daemon` share. `--` ends them; what follows goes to `snail-server`.
fn run_options(args: &mut Vec<String>) -> Result<RunOptions, String> {
    let mut options = RunOptions::default();
    if let Some(at) = args.iter().position(|a| a == "--") {
        options.server_args = args
            .split_off(at)
            .into_iter()
            .skip(1)
            .map(Into::into)
            .collect();
    }
    options.no_capture = take_flag(args, "--no-capture");
    options.force = take_flag(args, "--force");
    options.server_bin = take_value(args, "--server-bin")?.map(PathBuf::from);
    options.capture_bin = take_value(args, "--capture-bin")?.map(PathBuf::from);
    Ok(options)
}

/// `daemon`: the supervisor in the foreground, with its socket. Returns 0 after `ctl quit`
/// or a termination signal.
fn daemon_command(
    paths: &Paths,
    mut args: Vec<String>,
    out: &mut dyn Write,
) -> Result<i32, String> {
    let mut options = DaemonOptions {
        handle_signals: true,
        ..DaemonOptions::default()
    };
    options.autostart = !take_flag(&mut args, "--no-autostart");
    options.idle_exit = match take_value(&mut args, "--idle-exit")? {
        Some(minutes) => Some(Duration::from_secs(
            60 * minutes
                .parse::<u64>()
                .map_err(|_| "--idle-exit takes whole minutes (0 = never)".to_owned())?,
        ))
        .filter(|d| !d.is_zero()),
        None => options.idle_exit,
    };
    options.run = run_options(&mut args)?;
    finish(&args, out)?;
    let socket = paths.hub_socket();
    // `serve` keeps the log writer borrowed, so the readiness line goes to stderr's twin: a
    // second handle on stdout is not needed, a plain print is enough.
    daemon::serve(
        paths,
        &options,
        || println!("[hub] daemon ready on {}", socket.display()),
        out,
    )
}

/// `ctl`: one request to a running daemon.
fn ctl_command(paths: &Paths, args: &[String], out: &mut dyn Write) -> Result<i32, String> {
    let client = Client::new(paths);
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["status"] => {
            let _ = write!(out, "{}", client.status()?.to_text());
        }
        ["log"] | ["log", _] => {
            let keep = match words.get(1) {
                Some(n) => n.parse::<usize>().map_err(|_| "log N: N is a number")?,
                None => 100,
            };
            let (lines, _) = client.log_since(0)?;
            for line in lines.iter().skip(lines.len().saturating_sub(keep)) {
                let _ = writeln!(out, "[{}] {}", line.source, line.text);
            }
        }
        ["start"] => client.start()?,
        ["stop"] => client.stop()?,
        ["quit"] => client.quit()?,
        ["pairings", "list"] => {
            let headsets = client.paired()?;
            if headsets.is_empty() {
                let _ = writeln!(out, "No paired headsets.");
            }
            for headset in headsets {
                let _ = writeln!(out, "{}  {}", headset.id, headset.name);
            }
        }
        ["pairings", "forget", id] => client.forget(id)?,
        ["pairings", "reset"] => client.reset_pairings()?,
        _ => {
            let _ = write!(out, "{USAGE}");
            return Err("unknown ctl command".into());
        }
    }
    Ok(0)
}

/// `autostart`: sets up, removes or reports the start at login. Keeps `hub.conf` in step.
pub fn autostart_command(
    system: &dyn System,
    paths: &Paths,
    env: &Env,
    args: &[String],
    out: &mut dyn Write,
) -> Result<i32, String> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let status = match words.as_slice() {
        ["status"] => autostart::status(system, paths, env),
        ["enable"] => autostart::enable(system, paths, env)?,
        ["disable"] => autostart::disable(system, paths, env)?,
        ["fix-conflicts"] => autostart::resolve_conflicts(system, paths, env)?,
        _ => {
            let _ = write!(out, "{USAGE}");
            return Err("unknown autostart command".into());
        }
    };
    if words != ["status"] {
        let (mut config, _) = HubConfig::load(&paths.hub_conf());
        if config.autostart != status.enabled {
            config.autostart = status.enabled;
            config
                .save(&paths.hub_conf())
                .map_err(|e| format!("{}: {e}", paths.hub_conf().display()))?;
        }
    }
    let _ = write!(out, "{}", autostart::describe(&status));
    Ok(0)
}

/// `obs`: installs, removes or reports the OBS source. `exe` finds the plugin of this release.
pub fn obs_command(
    system: &dyn System,
    paths: &Paths,
    places: &Places,
    exe: &std::path::Path,
    args: &[String],
    out: &mut dyn Write,
) -> Result<i32, String> {
    let source = obs_plugin::find_source(paths, exe);
    let source = source.as_deref();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let status = match words.as_slice() {
        ["status"] => obs_plugin::status(places, source),
        ["install"] => obs_plugin::install(system, places, source)?,
        ["uninstall"] => obs_plugin::uninstall(system, places, source)?,
        _ => {
            let _ = write!(out, "{USAGE}");
            return Err("unknown obs command".into());
        }
    };
    let _ = write!(out, "{}", obs_plugin::describe(&status));
    Ok(0)
}

/// `roblox`: checks status, imports Sober APKs read-only, or launches Roblox VR.
pub fn roblox_command(
    system: &dyn System,
    places: &roblox_vr::Places,
    args: &[String],
    out: &mut dyn Write,
) -> Result<i32, String> {
    let mut owned = args.to_vec();
    let sub = if owned.is_empty() {
        "status".to_owned()
    } else {
        owned.remove(0)
    };
    match sub.as_str() {
        "status" => {
            finish(&owned, out)?;
            let status = roblox_vr::status(places);
            let _ = write!(out, "{}", roblox_vr::describe(&status));
            Ok(i32::from(!status.ready()))
        }
        "setup" => {
            finish(&owned, out)?;
            let status = roblox_vr::setup(places, |stage| {
                let msg = match stage {
                    roblox_vr::SetupStage::Downloading => "Downloading Roblox VR companion...",
                    roblox_vr::SetupStage::InstallingBridge => "Verifying and installing bridge...",
                    roblox_vr::SetupStage::PreparingRoblox => {
                        "Preparing Roblox from Sober (this takes ~20s)..."
                    }
                };
                let _ = writeln!(out, "{msg}");
            })?;
            let _ = write!(out, "{}", roblox_vr::describe(&status));
            Ok(i32::from(!status.ready()))
        }
        "uninstall" => {
            finish(&owned, out)?;
            let status = roblox_vr::uninstall(places)?;
            let _ = write!(out, "{}", roblox_vr::describe(&status));
            Ok(0)
        }
        "import-sober" => {
            finish(&owned, out)?;
            let output = roblox_vr::import_sober(system, places)?;
            if !output.is_empty() {
                let _ = writeln!(out, "{output}");
            }
            Ok(0)
        }
        "launch" => {
            let quality = take_value(&mut owned, "--quality")?.unwrap_or_else(|| "balanced".into());
            finish(&owned, out)?;
            roblox_vr::launch_vr(places, &quality)?;
            let _ = writeln!(out, "Launched Roblox VR (quality={quality})");
            Ok(0)
        }
        _ => {
            let _ = write!(out, "{USAGE}");
            Err("unknown roblox command".into())
        }
    }
}

/// Entry point of `snailxr-hub-cli`. Returns the process exit code.
pub fn main_with(mut args: Vec<String>, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" || args[0] == "help" {
        let _ = write!(out, "{USAGE}");
        return i32::from(args.is_empty());
    }
    let command = args.remove(0);
    let paths = match Paths::from_env() {
        Ok(paths) => paths,
        Err(message) => {
            let _ = writeln!(err, "error: {message}");
            return 2;
        }
    };
    let outcome: Result<i32, String> = (|| match command.as_str() {
        "doctor" => {
            finish(&args, out)?;
            Ok(doctor(&RealSystem, &paths, out))
        }
        "stage" => {
            let from = take_value(&mut args, "--from")?.map(PathBuf::from);
            finish(&args, out)?;
            stage(&paths, from, out).map(|()| 0)
        }
        "script" => {
            let selection = Selection {
                firewall: take_flag(&mut args, "--firewall"),
                capture: take_flag(&mut args, "--capture"),
                uinput: take_flag(&mut args, "--uinput"),
                standable_ports: take_flag(&mut args, "--standable-ports")
                    || take_flag(&mut args, "--with-standable-ports"),
            };
            let lan = take_value(&mut args, "--lan")?
                .map(|text| text.parse::<Ipv4Cidr>().map_err(|e| format!("--lan: {e}")))
                .transpose()?;
            finish(&args, out)?;
            script(&RealSystem, &paths, selection, lan, out).map(|()| 0)
        }
        "run" => {
            let options = run_options(&mut args)?;
            finish(&args, out)?;
            run(&paths, &options, Policy::default(), out)
        }
        "usb" => usb_command(&RealSystem, &args, out),
        "daemon" => daemon_command(&paths, std::mem::take(&mut args), out),
        "ctl" => ctl_command(&paths, &args, out),
        "autostart" => autostart_command(&RealSystem, &paths, &Env::from_process(), &args, out),
        "obs" => {
            let exe =
                std::env::current_exe().map_err(|e| format!("cannot find this program: {e}"))?;
            let places = Places::from_process(&paths);
            obs_command(&RealSystem, &paths, &places, &exe, &args, out)
        }
        "roblox" => {
            let exe =
                std::env::current_exe().map_err(|e| format!("cannot find this program: {e}"))?;
            let places = roblox_vr::Places::from_process(&paths, &exe);
            roblox_command(&RealSystem, &places, &args, out)
        }
        other => {
            let _ = write!(out, "{USAGE}");
            Err(format!("unknown command: {other}"))
        }
    })();
    match outcome {
        Ok(code) => code,
        Err(message) => {
            let _ = writeln!(err, "error: {message}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::fake::FakeSystem;

    fn temp_paths(tag: &str) -> (Paths, PathBuf) {
        let root = std::env::temp_dir().join(format!("hub-cli-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let home = root.to_string_lossy().into_owned();
        let paths = Paths::from_lookup(|k| (k == "HOME").then(|| home.clone())).unwrap();
        (paths, root)
    }

    #[test]
    fn flags_are_taken_once_and_values_need_a_value() {
        let mut args: Vec<String> = ["--lan", "10.0.0.0/8", "--uinput", "x"]
            .map(String::from)
            .to_vec();
        assert!(take_flag(&mut args, "--uinput"));
        assert_eq!(
            take_value(&mut args, "--lan").unwrap().as_deref(),
            Some("10.0.0.0/8")
        );
        assert_eq!(args, ["x"]);
        let mut dangling: Vec<String> = vec!["--lan".into()];
        assert!(take_value(&mut dangling, "--lan").is_err());
        assert!(finish(&args, &mut Vec::new()).is_err());
    }

    #[test]
    fn script_with_nothing_missing_says_so_and_writes_nothing() {
        let (paths, root) = temp_paths("nothing");
        let system = FakeSystem::new()
            .writable_path("/dev/uinput")
            .file(paths.capture_helper().to_str().unwrap(), "h")
            .command(
                &format!("getcap {}", paths.capture_helper().display()),
                true,
                "x cap_sys_admin=ep",
            );
        let mut out = Vec::new();
        script(&system, &paths, Selection::default(), None, &mut out).unwrap();
        assert!(String::from_utf8(out).unwrap().contains("Nothing to do"));
        assert!(!paths.staged_script().exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn script_for_uinput_is_written_hashed_and_has_a_one_liner() {
        let (paths, root) = temp_paths("uinput");
        let mut out = Vec::new();
        let selection = Selection {
            uinput: true,
            ..Selection::default()
        };
        script(&FakeSystem::new(), &paths, selection, None, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("sudo udevadm control --reload-rules"));
        let staged = std::fs::read_to_string(paths.staged_script()).unwrap();
        assert!(text.starts_with(&staged));
        let line = text.lines().last().unwrap();
        assert!(
            line.contains("sha256sum -c")
                && line.contains(&crate::sha256::sha256_hex(staged.as_bytes()))
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn script_with_an_active_firewall_and_no_lan_refuses_instead_of_opening_to_everyone() {
        let (paths, root) = temp_paths("nolan");
        let system = FakeSystem::new().file(paths.ufw_conf().to_str().unwrap(), "ENABLED=yes\n");
        let selection = Selection {
            firewall: true,
            ..Selection::default()
        };
        let error = script(&system, &paths, selection, None, &mut Vec::new()).unwrap_err();
        assert!(error.contains("local network"), "{error}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn doctor_exit_code_follows_the_worst_finding() {
        let (paths, root) = temp_paths("doctor");
        let mut out = Vec::new();
        assert_eq!(doctor(&FakeSystem::new(), &paths, &mut out), 1);
        assert!(String::from_utf8(out).unwrap().contains("[FAIL]"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn autostart_enable_and_disable_keep_the_settings_file_in_step() {
        let (paths, root) = temp_paths("autostart");
        let hub = paths.hub_bin();
        std::fs::create_dir_all(hub.parent().unwrap()).unwrap();
        std::fs::write(&hub, "x").unwrap();
        let kde = Env::from_lookup(|k| (k == "XDG_CURRENT_DESKTOP").then(|| "KDE".into()));
        let run = |word: &str| {
            let mut out = Vec::new();
            let code = autostart_command(
                &FakeSystem::new(),
                &paths,
                &kde,
                &[word.to_owned()],
                &mut out,
            );
            (code, String::from_utf8(out).unwrap())
        };
        let (code, text) = run("enable");
        assert_eq!(code, Ok(0));
        assert!(text.contains("enabled: yes"), "{text}");
        assert!(HubConfig::load(&paths.hub_conf()).0.autostart);
        assert!(run("status").1.contains("enabled: yes"));
        assert!(run("disable").1.contains("enabled: no"));
        assert!(!HubConfig::load(&paths.hub_conf()).0.autostart);
        assert!(run("nonsense").0.is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stage_copies_and_reports_the_hash() {
        let (paths, root) = temp_paths("stage");
        let source = root.join("helper");
        std::fs::write(&source, b"helper bytes").unwrap();
        let mut out = Vec::new();
        stage(&paths, Some(source), &mut out).unwrap();
        assert!(String::from_utf8(out)
            .unwrap()
            .contains(&crate::sha256::sha256_hex(b"helper bytes")));
        assert_eq!(
            std::fs::read(paths.staged_capture()).unwrap(),
            b"helper bytes"
        );
        assert!(stage(&paths, Some(root.join("missing")), &mut Vec::new()).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
}
