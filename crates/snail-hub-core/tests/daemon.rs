//! The daemon against a fake `snail-server` (a shell script): its socket, the status it
//! reports, the events it folds in, start/stop/quit, pairings, and the ways it must refuse.

use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use snail_hub_core::daemon::{self, Client, DaemonOptions, DaemonStatus};
use snail_hub_core::paths::Paths;
use snail_hub_core::supervisor::{Policy, RunOptions};

const FAKE_SERVER: &str = r#"#!/bin/sh
case "$1" in
  pairings)
    case "$2" in
      list) echo "0a1b2c3d  Quest 3"; echo "ffee0011  Quest Pro";;
      forget) echo "$3" > "$(dirname "$0")/forgot.txt"; echo "Forgot $3";;
      reset) echo reset > "$(dirname "$0")/reset.txt"; echo "Removed";;
      *) echo "usage" >&2; exit 2;;
    esac
    exit 0;;
  settings)
    conf="$(dirname "$0")/fake.conf"
    case "$2" in
      --json) echo "{\"settings\":[{\"name\":\"ssw_mode\",\"value\":\"$(cat "$conf" 2>/dev/null || echo auto)\",\"apply\":\"live\"}]}";;
      set) [ "$4" = bad ] && { echo "snail-server error: ssw_mode: invalid value 'bad'" >&2; exit 1; }
           echo "$4" > "$conf";;
    esac
    exit 0;;
esac
echo "READY fake"
echo "args: $*"
while read line; do [ "$line" = quit ] && exit 0; done
"#;

struct Rig {
    root: PathBuf,
    paths: Paths,
    client: Client,
    thread: Option<JoinHandle<Result<i32, String>>>,
}

fn fast() -> Policy {
    Policy {
        start_timeout: Duration::from_secs(5),
        backoff_initial: Duration::from_millis(20),
        backoff_max: Duration::from_millis(80),
        stable_after: Duration::from_secs(60),
        max_failures: 2,
        stop_grace: Duration::from_millis(800),
        log_capacity: 200,
    }
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn fresh(tag: &str) -> (PathBuf, Paths) {
    // Short on purpose: a Unix socket path is limited to ~100 bytes.
    let root = PathBuf::from(format!("/tmp/hd-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let home = root.to_string_lossy().into_owned();
    let runtime = format!("{home}/run");
    std::fs::create_dir_all(&runtime).unwrap();
    let paths = Paths::from_lookup(|key| match key {
        "HOME" => Some(home.clone()),
        "XDG_RUNTIME_DIR" => Some(runtime.clone()),
        _ => None,
    })
    .unwrap();
    (root, paths)
}

fn fake_server(root: &std::path::Path) -> PathBuf {
    let script = root.join("fake-server");
    std::fs::write(&script, FAKE_SERVER).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

fn options(root: &std::path::Path, tweak: impl FnOnce(&mut DaemonOptions)) -> DaemonOptions {
    let mut options = DaemonOptions {
        run: RunOptions {
            server_bin: Some(fake_server(root)),
            no_capture: true,
            force: true,
            ..RunOptions::default()
        },
        policy: fast(),
        idle_exit: None,
        usb_check: || None,
        ..DaemonOptions::default()
    };
    tweak(&mut options);
    options
}

impl Rig {
    fn start(tag: &str, tweak: impl FnOnce(&mut DaemonOptions)) -> Self {
        let (root, paths) = fresh(tag);
        let options = options(&root, tweak);
        let thread_paths = paths.clone();
        let thread = std::thread::spawn(move || {
            daemon::serve(&thread_paths, &options, || {}, &mut std::io::sink())
        });
        let client = Client::new(&paths);
        wait_until("the daemon to answer", || client.alive());
        Self {
            root,
            paths,
            client,
            thread: Some(thread),
        }
    }

    fn status(&self) -> DaemonStatus {
        self.client.status().unwrap()
    }

    fn log_text(&self) -> String {
        self.client
            .log_since(0)
            .unwrap()
            .0
            .iter()
            .map(|l| format!("[{}] {}\n", l.source, l.text))
            .collect()
    }

    /// Plays the server's events socket: waits for the daemon to connect, then sends `lines`.
    fn serve_events(&self, lines: &[&str]) -> UnixStream {
        let socket = self.paths.server_events_socket();
        let listener = UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(_) => {
                    assert!(
                        Instant::now() < deadline,
                        "the daemon never connected to the events socket"
                    );
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
        };
        for line in lines {
            stream.write_all(line.as_bytes()).unwrap();
            stream.write_all(b"\n").unwrap();
        }
        stream
    }

    fn quit(mut self) -> Result<i32, String> {
        self.client.quit().unwrap();
        let result = self.thread.take().unwrap().join().unwrap();
        let _ = std::fs::remove_dir_all(&self.root);
        result
    }
}

fn alive(pid: u32) -> bool {
    std::path::Path::new(&format!("/proc/{pid}")).exists()
}

#[test]
fn it_starts_the_server_reports_it_and_stops_it_on_request() {
    let rig = Rig::start("cycle", |_| {});
    wait_until("the server to be running", || {
        rig.status().state == "running"
    });
    let status = rig.status();
    let pid = status.server_pid.expect("a server pid");
    assert!(status.wanted && alive(pid));
    assert_eq!(status.daemon_pid, std::process::id());

    // The daemon asked the server for its events channel, and nothing else was invented.
    let log = rig.log_text();
    let events_arg = format!(
        "--events-socket {}",
        rig.paths.server_events_socket().display()
    );
    assert!(log.contains("[server] READY fake"), "{log}");
    assert!(
        log.contains(&format!("[server] args: serve --no-desktop {events_arg}")),
        "{log}"
    );

    rig.client.stop().unwrap();
    wait_until("the server to stop", || rig.status().state == "stopped");
    assert!(!rig.status().wanted);
    assert!(!alive(pid), "stop must really end the server");

    rig.client.start().unwrap();
    wait_until("the server to run again", || {
        rig.status().state == "running"
    });
    let again = rig.status().server_pid.unwrap();
    assert_ne!(again, pid);

    let socket = rig.paths.hub_socket();
    assert!(rig.quit().is_ok());
    assert!(!alive(again), "quit must not leave the server behind");
    assert!(!socket.exists(), "the socket is removed on exit");
}

#[test]
fn log_lines_have_sequence_numbers_so_the_window_only_asks_for_new_ones() {
    let rig = Rig::start("seq", |_| {});
    wait_until("the server to be running", || {
        rig.status().state == "running"
    });
    let (all, end) = rig.client.log_since(0).unwrap();
    assert!(all.len() >= 3);
    assert!(all.windows(2).all(|w| w[1].seq == w[0].seq + 1));
    assert_eq!(end, all.last().unwrap().seq);
    assert_eq!(rig.status().log_end, end);
    let (nothing, same) = rig.client.log_since(end).unwrap();
    assert!(nothing.is_empty() && same == end);
    rig.client.stop().unwrap();
    wait_until("new lines after stop", || {
        !rig.client.log_since(end).unwrap().0.is_empty()
    });
    let (fresh, _) = rig.client.log_since(end).unwrap();
    assert!(fresh.iter().all(|l| l.seq > end));
    rig.quit().unwrap();
}

#[test]
fn what_the_server_reports_shows_up_in_the_status() {
    let rig = Rig::start("events", |_| {});
    wait_until("the server to be running", || {
        rig.status().state == "running"
    });
    assert!(!rig.status().events, "no events channel yet");
    let mut feed = rig.serve_events(&[
        r#"{"event":"hello","protocol":1,"server":"snail-server","version":"1","pid":1}"#,
        r#"{"event":"ready","control":"0.0.0.0:39451","realtime":"0.0.0.0:39452","discovery":39450,"name":"Mi PC","ip":"192.168.1.5"}"#,
        r#"{"event":"headset","state":"connected","name":"Quest 3"}"#,
        r#"{"event":"pairing_code","code":"4821","headset":"Quest 3","expires_ms":60000}"#,
        r#"{"event":"desktop","active":true,"output":"DP-1","outputs":["DP-1","HDMI-A-1"]}"#,
        "this is not json",
        r#"{"event":"warning","code":"sndbuf_clamped","text":"The send buffer was clamped"}"#,
    ]);
    wait_until("the headset to appear", || rig.status().headset.is_some());
    let status = rig.status();
    assert!(status.events);
    assert_eq!(
        status.ready.as_ref().unwrap().ip.as_deref(),
        Some("192.168.1.5")
    );
    assert_eq!(status.headset.as_deref(), Some("Quest 3"));
    let pairing = status.pairing.expect("a pairing code");
    assert_eq!(pairing.code, "4821");
    assert!(pairing.expires_in_ms > 50_000 && pairing.expires_in_ms <= 60_000);
    assert_eq!(status.desktop.unwrap().outputs, ["DP-1", "HDMI-A-1"]);
    assert_eq!(status.warnings[0].code, "sndbuf_clamped");

    feed.write_all(
        b"{\"event\":\"pairing_result\",\"result\":\"paired\",\"headset\":\"Quest 3\"}\n",
    )
    .unwrap();
    wait_until("the code to be consumed", || rig.status().pairing.is_none());
    assert_eq!(rig.status().outcome.unwrap().result, "paired");

    // The server going away empties what it said: the window must not show a stale headset.
    drop(feed);
    wait_until("the stale state to clear", || {
        let s = rig.status();
        !s.events && s.headset.is_none() && s.ready.is_none()
    });
    rig.quit().unwrap();
}

#[test]
fn a_second_daemon_refuses_and_the_first_keeps_working() {
    let rig = Rig::start("twice", |_| {});
    let second = daemon::serve(
        &rig.paths,
        &options(&rig.root, |_| {}),
        || panic!("a second daemon must not report ready"),
        &mut std::io::sink(),
    );
    assert!(second.unwrap_err().contains("already running"));
    assert!(rig.client.alive());
    wait_until("the server to be running", || {
        rig.status().state == "running"
    });
    rig.quit().unwrap();
}

#[test]
fn a_leftover_socket_from_a_crashed_daemon_is_replaced() {
    let (root, paths) = fresh("stale");
    std::fs::create_dir_all(paths.hub_dir()).unwrap();
    drop(UnixListener::bind(paths.hub_socket()).unwrap()); // the file stays, nobody listens
    assert!(paths.hub_socket().exists());
    let opts = options(&root, |o| o.autostart = false);
    let p = paths.clone();
    let thread = std::thread::spawn(move || daemon::serve(&p, &opts, || {}, &mut std::io::sink()));
    let client = Client::new(&paths);
    wait_until("the daemon to answer", || client.alive());
    client.quit().unwrap();
    assert!(thread.join().unwrap().is_ok());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn the_socket_directory_is_private() {
    let rig = Rig::start("mode", |o| o.autostart = false);
    let dir_mode = std::fs::metadata(rig.paths.hub_dir())
        .unwrap()
        .permissions()
        .mode();
    let sock_mode = std::fs::metadata(rig.paths.hub_socket())
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(dir_mode & 0o077, 0, "directory {dir_mode:o}");
    assert_eq!(sock_mode & 0o077, 0, "socket {sock_mode:o}");
    rig.quit().unwrap();
}

#[test]
fn another_server_on_the_port_blocks_starting_instead_of_fighting_it() {
    let rig = Rig::start("foreign", |o| {
        o.run.force = false;
        o.foreign_check = || true;
    });
    wait_until("the foreign server to be noticed", || {
        rig.status().foreign_server
    });
    let status = rig.status();
    assert_eq!(
        (status.state.as_str(), status.server_pid),
        ("stopped", None)
    );
    let error = rig.client.start().unwrap_err();
    assert!(error.contains("already listens"), "{error}");
    assert!(rig.log_text().contains("not starting"));
    rig.quit().unwrap();
}

#[test]
fn it_exits_by_itself_when_idle_and_stopped() {
    let (root, paths) = fresh("idle");
    let opts = options(&root, |o| {
        o.autostart = false;
        o.idle_exit = Some(Duration::from_millis(300));
    });
    let p = paths.clone();
    let thread = std::thread::spawn(move || daemon::serve(&p, &opts, || {}, &mut std::io::sink()));
    wait_until("the idle daemon to exit", || thread.is_finished());
    assert!(thread.join().unwrap().is_ok());
    assert!(!paths.hub_socket().exists());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_running_server_keeps_the_daemon_alive_however_idle_it_is() {
    let rig = Rig::start("busy", |o| o.idle_exit = Some(Duration::from_millis(200)));
    wait_until("the server to be running", || {
        rig.status().state == "running"
    });
    std::thread::sleep(Duration::from_millis(600));
    assert!(
        rig.client.alive(),
        "idle exit must wait for a stopped server"
    );
    rig.quit().unwrap();
}

#[test]
fn headsets_are_listed_and_forgotten_through_the_server_binary() {
    let rig = Rig::start("pair", |o| o.autostart = false);
    let headsets = rig.client.paired().unwrap();
    assert_eq!(headsets.len(), 2);
    assert_eq!(
        (headsets[0].id.as_str(), headsets[0].name.as_str()),
        ("0a1b2c3d", "Quest 3")
    );
    rig.client.forget("0a1b2c3d").unwrap();
    assert_eq!(
        std::fs::read_to_string(rig.root.join("forgot.txt"))
            .unwrap()
            .trim(),
        "0a1b2c3d"
    );
    rig.client.reset_pairings().unwrap();
    assert!(rig.root.join("reset.txt").exists());
    // Anything that is not a hex id never reaches a command line.
    for bad in ["--help", "../x", "a;b", "zz"] {
        let _ = std::fs::remove_file(rig.root.join("forgot.txt"));
        assert!(rig.client.forget(bad).is_err(), "{bad}");
        assert!(
            !rig.root.join("forgot.txt").exists(),
            "{bad} reached the server"
        );
    }
    rig.quit().unwrap();
}

#[test]
fn without_a_running_server_the_settings_come_from_and_go_to_its_file() {
    let rig = Rig::start("set-off", |o| o.autostart = false);
    let settings = rig.client.settings().unwrap();
    assert!(!settings.live);
    assert_eq!(settings.get("ssw_mode"), Some("auto"));
    rig.client.set("ssw_mode", "locked-half").unwrap();
    assert_eq!(
        rig.client.settings().unwrap().get("ssw_mode"),
        Some("locked-half")
    );
    // The server's own words when it refuses a value, and nothing saved.
    let error = rig.client.set("ssw_mode", "bad").unwrap_err();
    assert_eq!(error, "ssw_mode: invalid value 'bad'");
    assert_eq!(
        rig.client.settings().unwrap().get("ssw_mode"),
        Some("locked-half")
    );
    assert!(rig.client.set("ssw_mode", "--config").is_err());
    assert!(raw(&rig, b"set ssw_mode a b\n").contains("unknown request"));
    rig.quit().unwrap();
}

/// Plays `control.sock` of a running server: answers each line with what `reply` says and
/// keeps what was asked.
fn serve_control(
    rig: &Rig,
    reply: fn(&str) -> String,
) -> (
    std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    use std::io::{BufRead, BufReader};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    let socket = rig.paths.control_socket();
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let (log, end) = (asked.clone(), stop.clone());
    std::thread::spawn(move || {
        while !end.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            };
            stream.set_nonblocking(false).unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let _ = writeln!(stream, "{}", reply(line.trim()));
            log.lock().unwrap().push(line.trim().to_owned());
        }
    });
    (asked, stop)
}

#[test]
fn a_running_server_is_asked_and_told_directly_and_the_change_is_saved_too() {
    let rig = Rig::start("set-on", |_| {});
    wait_until("the server to be running", || {
        rig.status().state == "running"
    });
    let (asked, stop) = serve_control(&rig, |line| {
        match line {
        "settings --json" => {
            r#"OK {"settings":[{"name":"ssw_mode","value":"off","apply":"live"}]}"#.into()
        }
        "status --json" => r#"OK {"uptime_s":61,"stream":{"codec":"hevc","fps":72,"bitrate_mbps":65.0,"game":true,"game_fps":70.1,"ssw_fps":2.0,"ssw_active":true}}"#.into(),
        "set refresh_hz 500" => "ERROR refresh_hz: out of range".into(),
        _ => "OK".into(),
    }
    });
    let feed = rig.serve_events(&[
        r#"{"event":"hello","protocol":1,"server":"snail-server","version":"1","pid":1}"#,
        r#"{"event":"headset","state":"connected","name":"Quest 3"}"#,
    ]);
    wait_until("the video numbers", || rig.status().video.is_some());
    let frames = rig.status().video.unwrap().frames();
    assert_eq!((frames.game, frames.ssw, frames.repeated), (70, 2, 0));

    let settings = rig.client.settings().unwrap();
    assert!(settings.live);
    assert_eq!(settings.get("ssw_mode"), Some("off"));
    rig.client.set("ssw_mode", "auto").unwrap();
    assert!(asked
        .lock()
        .unwrap()
        .iter()
        .any(|l| l == "set ssw_mode auto"));
    let saved = || std::fs::read_to_string(rig.root.join("fake.conf")).unwrap();
    assert_eq!(saved().trim(), "auto");
    // Refused by the stream: the file keeps what works.
    let error = rig.client.set("refresh_hz", "500").unwrap_err();
    assert_eq!(error, "refresh_hz: out of range");
    assert_eq!(saved().trim(), "auto");

    drop(feed);
    wait_until("the numbers to go with the server", || {
        rig.status().video.is_none()
    });
    stop.store(true, std::sync::atomic::Ordering::Release);
    rig.quit().unwrap();
}

#[test]
fn nobody_looking_means_nobody_asks_the_server() {
    let rig = Rig::start("quiet", |_| {});
    let (asked, stop) = serve_control(&rig, |_| "OK {}".into());
    let _feed = rig.serve_events(&[r#"{"event":"hello","protocol":1}"#]);
    wait_until("a first question", || {
        rig.status();
        !asked.lock().unwrap().is_empty()
    });
    // `ping` keeps the daemon busy but is not a window looking at the status.
    std::thread::sleep(Duration::from_millis(4_600));
    let before = asked.lock().unwrap().len();
    std::thread::sleep(Duration::from_millis(1_500));
    assert!(rig.client.alive());
    assert_eq!(asked.lock().unwrap().len(), before);
    stop.store(true, std::sync::atomic::Ordering::Release);
    rig.quit().unwrap();
}

fn raw(rig: &Rig, bytes: &[u8]) -> String {
    let mut stream = UnixStream::connect(rig.paths.hub_socket()).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    stream.write_all(bytes).unwrap();
    let mut reply = String::new();
    let _ = stream.read_to_string(&mut reply);
    reply
}

#[test]
fn garbage_requests_get_an_error_and_never_hurt_the_daemon() {
    let rig = Rig::start("junk", |o| o.autostart = false);
    assert!(raw(&rig, b"launch the missiles\n").contains("unknown request"));
    assert!(raw(&rig, &[b'x'; 2000]).contains("request too long"));
    assert!(raw(&rig, b"log banana\n").contains("log needs a number"));
    assert!(raw(&rig, b"\xff\xfe\n").contains("\"ok\":false"));
    assert_eq!(raw(&rig, b""), "", "an empty connection gets nothing");
    // A client that connects and goes silent must not block the next one for long.
    let _silent = UnixStream::connect(rig.paths.hub_socket()).unwrap();
    let began = Instant::now();
    assert!(rig.client.alive());
    assert!(began.elapsed() < Duration::from_secs(4));
    rig.quit().unwrap();
}

#[test]
fn the_cli_runs_a_daemon_and_talks_to_it() {
    use std::process::{Command, Stdio};
    let (root, paths) = fresh("cli");
    let script = fake_server(&root);
    let cli = env!("CARGO_BIN_EXE_snailxr-hub-cli");
    let home = root.to_string_lossy().into_owned();
    let command = |args: &[&str]| {
        let mut command = Command::new(cli);
        command
            .args(args)
            .env("HOME", &home)
            .env("XDG_RUNTIME_DIR", format!("{home}/run"))
            .env_remove("XDG_DATA_HOME")
            .stdin(Stdio::null());
        command
    };
    let mut daemon = command(&[
        "daemon",
        "--no-capture",
        "--force",
        "--server-bin",
        script.to_str().unwrap(),
    ])
    .stdout(Stdio::null())
    .spawn()
    .unwrap();
    let client = Client::new(&paths);
    wait_until("the CLI daemon to answer", || client.alive());
    wait_until("it to be running", || {
        client.status().is_ok_and(|s| s.state == "running")
    });

    let status = command(&["ctl", "status"]).output().unwrap();
    let text = String::from_utf8_lossy(&status.stdout).into_owned();
    assert!(
        status.status.success() && text.contains("state: running"),
        "{text}"
    );
    let log = command(&["ctl", "log", "5"]).output().unwrap();
    assert!(String::from_utf8_lossy(&log.stdout).contains("[server] READY fake"));
    let none = command(&["ctl", "pairings", "list"]).output().unwrap();
    assert!(String::from_utf8_lossy(&none.stdout).contains("Quest 3"));
    assert!(!command(&["ctl", "explode"])
        .output()
        .unwrap()
        .status
        .success());

    assert!(command(&["ctl", "quit"]).output().unwrap().status.success());
    wait_until("the daemon to exit", || {
        daemon.try_wait().unwrap().is_some()
    });
    assert!(daemon.wait().unwrap().success());
    // With no daemon, `ctl` says so instead of hanging.
    let gone = command(&["ctl", "status"]).output().unwrap();
    assert!(!gone.status.success());
    assert!(String::from_utf8_lossy(&gone.stderr).contains("not running"));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn ensure_running_reuses_a_live_daemon_and_never_starts_a_second() {
    let rig = Rig::start("ensure", |o| o.autostart = false);
    let before = rig.status().daemon_pid;
    // `/bin/false` would fail if it were spawned: a live daemon must be found first.
    let client = daemon::ensure_running(
        &rig.paths,
        std::path::Path::new("/bin/false"),
        &[],
        Duration::from_secs(1),
    )
    .unwrap();
    assert_eq!(client.status().unwrap().daemon_pid, before);
    rig.quit().unwrap();

    // Nothing answers and the program never creates a socket: a clear error, in time.
    let (root, paths) = fresh("ensure2");
    let began = Instant::now();
    let error = daemon::ensure_running(
        &paths,
        std::path::Path::new("/bin/true"),
        &[],
        Duration::from_millis(400),
    )
    .unwrap_err();
    assert!(error.contains("did not come up"), "{error}");
    assert!(began.elapsed() < Duration::from_secs(3));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn oversized_newline_less_event_stream_disconnects_cleanly() {
    let rig = Rig::start("oom", |_| {});
    wait_until("the server to be running", || {
        rig.status().state == "running"
    });
    let mut feed = rig.serve_events(&[
        r#"{"event":"hello","protocol":1,"server":"snail-server","version":"1","pid":1}"#,
    ]);
    wait_until("events channel connected", || rig.status().events);

    // Send more than 1 MiB without a newline; events_feed must drop the connection
    // rather than resetting the Take limit and growing unboundedly.
    let junk = vec![b'x'; (1 << 20) + 1024];
    let _ = feed.write_all(&junk);
    wait_until("oversized feed disconnected", || !rig.status().events);
    drop(feed);
    rig.quit().unwrap();
}
