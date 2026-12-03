//! The supervisor against real (shell) child processes: start order, readiness, graceful and
//! forced stop, restart with backoff, giving up, and running without capture.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use snail_hub_core::supervisor::{ChildSpec, Event, Policy, Ready, State, Supervisor};

fn sh(name: &str, script: &str, ready: Ready) -> ChildSpec {
    ChildSpec {
        name: name.into(),
        program: PathBuf::from("/bin/sh"),
        args: vec!["-c".into(), script.into()],
        env: Vec::new(),
        ready,
    }
}

/// Prints READY, then exits 0 when it reads `quit`, like `snail-server`.
fn polite_server() -> ChildSpec {
    sh(
        "server",
        "echo 'READY fake'; while read line; do [ \"$line\" = quit ] && exit 0; done",
        Ready::StdoutPrefix("READY".into()),
    )
}

fn fast() -> Policy {
    Policy {
        start_timeout: Duration::from_secs(5),
        backoff_initial: Duration::from_millis(20),
        backoff_max: Duration::from_millis(80),
        stable_after: Duration::from_secs(60),
        max_failures: 2,
        stop_grace: Duration::from_millis(600),
        log_capacity: 200,
    }
}

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hub-sup-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Ticks until `done` is true, returning every event seen. Panics after 8 s.
fn drive(
    supervisor: &mut Supervisor,
    mut done: impl FnMut(&Supervisor, &[Event]) -> bool,
) -> Vec<Event> {
    let mut seen = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        seen.extend(supervisor.tick(Instant::now()));
        if done(supervisor, &seen) {
            return seen;
        }
        assert!(
            Instant::now() < deadline,
            "timed out; state {:?}; events {seen:#?}",
            supervisor.state()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn exited<'a>(events: &'a [Event], name: &str) -> Vec<&'a str> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Exited {
                name: n, status, ..
            } if n == name => Some(status.as_str()),
            _ => None,
        })
        .collect()
}

fn socket_helper(path: &Path) -> ChildSpec {
    sh(
        "capture",
        &format!("touch '{}'; exec sleep 60", path.display()),
        Ready::PathExists(path.to_owned()),
    )
}

#[test]
fn starts_capture_then_server_and_stops_server_first_gracefully() {
    let dir = temp("full");
    let mut supervisor = Supervisor::new(
        Some(socket_helper(&dir.join("capture.sock"))),
        polite_server(),
        fast(),
    );
    supervisor.start();
    let events = drive(&mut supervisor, |s, _| *s.state() == State::Running);
    let started: Vec<&str> = events
        .iter()
        .filter_map(|e| {
            if let Event::Started { name, .. } = e {
                Some(name.as_str())
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        started,
        ["capture", "server"],
        "the server must wait for the helper's socket"
    );
    assert!(supervisor.server_pid().is_some() && supervisor.capture_pid().is_some());
    assert!(supervisor
        .log()
        .any(|l| l.source == "server" && l.text == "READY fake"));

    supervisor.stop();
    let events = drive(&mut supervisor, |s, _| *s.state() == State::Stopped);
    assert_eq!(
        exited(&events, "server"),
        ["exit 0"],
        "`quit` on stdin is a clean exit, not a kill"
    );
    assert_eq!(exited(&events, "capture"), ["signal 15"]);
    let order: Vec<&str> = events
        .iter()
        .filter_map(|e| {
            if let Event::Exited { name, .. } = e {
                Some(name.as_str())
            } else {
                None
            }
        })
        .collect();
    assert_eq!(order, ["server", "capture"]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_dead_capture_helper_degrades_but_does_not_block_the_server() {
    let capture = sh(
        "capture",
        "echo 'no cap_sys_admin' >&2; exit 1",
        Ready::PathExists("/nonexistent/capture.sock".into()),
    );
    let mut supervisor = Supervisor::new(Some(capture), polite_server(), fast());
    supervisor.start();
    let events = drive(&mut supervisor, |s, _| {
        matches!(s.state(), State::Degraded { .. })
    });
    assert!(events
        .iter()
        .any(|e| matches!(e, Event::Ready { name } if name == "server")));
    assert!(supervisor
        .log()
        .any(|l| l.source == "capture" && l.text == "no cap_sys_admin"));
    assert!(supervisor.shutdown(Duration::from_secs(5)));
}

#[test]
fn without_capture_the_server_alone_is_running() {
    let mut supervisor = Supervisor::new(None, polite_server(), fast());
    supervisor.start();
    drive(&mut supervisor, |s, _| *s.state() == State::Running);
    assert!(supervisor.shutdown(Duration::from_secs(5)));
    assert_eq!(*supervisor.state(), State::Stopped);
}

#[test]
fn a_crash_loop_backs_off_then_fails_with_a_reason() {
    let crashing = sh(
        "server",
        "echo boom >&2; exit 3",
        Ready::StdoutPrefix("READY".into()),
    );
    let mut supervisor = Supervisor::new(None, crashing, fast());
    supervisor.start();
    let events = drive(&mut supervisor, |s, _| {
        matches!(s.state(), State::Failed { .. })
    });
    assert_eq!(
        exited(&events, "server"),
        ["exit 3", "exit 3", "exit 3"],
        "first try plus max_failures retries"
    );
    let delays: Vec<Duration> = events
        .iter()
        .filter_map(|e| {
            if let Event::RestartScheduled { after, .. } = e {
                Some(*after)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        delays,
        [Duration::from_millis(20), Duration::from_millis(40)]
    );
    let State::Failed { reason } = supervisor.state() else {
        unreachable!()
    };
    assert!(
        reason.contains("3 times") && reason.contains("exit 3"),
        "{reason}"
    );

    // A manual start forgets the failures and tries again.
    supervisor.start();
    let events = drive(&mut supervisor, |_, seen| {
        !exited(seen, "server").is_empty()
    });
    assert!(events.iter().any(|e| matches!(e, Event::Started { .. })));
}

#[test]
fn a_server_that_never_says_ready_is_killed_and_retried() {
    let mut policy = fast();
    policy.start_timeout = Duration::from_millis(250);
    policy.max_failures = 1;
    let mute = sh(
        "server",
        "exec sleep 60",
        Ready::StdoutPrefix("READY".into()),
    );
    let mut supervisor = Supervisor::new(None, mute, policy);
    supervisor.start();
    let events = drive(&mut supervisor, |s, _| {
        matches!(s.state(), State::Failed { .. })
    });
    assert_eq!(exited(&events, "server"), ["signal 9", "signal 9"]);
    assert!(supervisor
        .log()
        .any(|l| l.text.contains("was not ready after")));
}

#[test]
fn a_missing_program_fails_at_once_without_retrying() {
    let missing = ChildSpec {
        name: "server".into(),
        program: PathBuf::from("/nonexistent/snail-server"),
        args: vec!["serve".into()],
        env: Vec::new(),
        ready: Ready::Immediately,
    };
    let mut supervisor = Supervisor::new(None, missing, fast());
    supervisor.start();
    let events = drive(&mut supervisor, |s, _| {
        matches!(s.state(), State::Failed { .. })
    });
    let State::Failed { reason } = supervisor.state() else {
        unreachable!()
    };
    assert!(reason.contains("/nonexistent/snail-server"), "{reason}");
    assert!(!events
        .iter()
        .any(|e| matches!(e, Event::Started { .. } | Event::RestartScheduled { .. })));
}

#[test]
fn a_server_that_ignores_quit_and_sigterm_is_killed_after_the_grace_period() {
    let stubborn = sh(
        "server",
        "trap '' TERM; echo 'READY stubborn'; while true; do sleep 0.05; done",
        Ready::StdoutPrefix("READY".into()),
    );
    let mut supervisor = Supervisor::new(None, stubborn, fast());
    supervisor.start();
    drive(&mut supervisor, |s, _| *s.state() == State::Running);
    let began = Instant::now();
    supervisor.stop();
    let events = drive(&mut supervisor, |s, _| *s.state() == State::Stopped);
    assert_eq!(exited(&events, "server"), ["signal 9"]);
    assert!(
        began.elapsed() >= Duration::from_millis(500),
        "it must wait for the grace period first"
    );
}

#[test]
fn dropping_the_supervisor_leaves_no_children_behind() {
    let mut supervisor = Supervisor::new(None, polite_server(), fast());
    supervisor.start();
    drive(&mut supervisor, |s, _| *s.state() == State::Running);
    let pid = supervisor.server_pid().unwrap();
    drop(supervisor);
    assert!(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "child {pid} outlived the supervisor"
    );
}

#[test]
fn stale_ready_socket_is_removed_before_spawning_capture() {
    let dir = temp("stale-sock");
    let sock = dir.join("capture.sock");
    let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    drop(listener);
    assert!(sock.exists());

    let delayed_capture = sh(
        "capture",
        &format!("sleep 0.15; touch '{}'; exec sleep 60", sock.display()),
        Ready::PathExists(sock.clone()),
    );
    let mut supervisor = Supervisor::new(Some(delayed_capture), polite_server(), fast());
    supervisor.start();

    let events = drive(&mut supervisor, |s, _| *s.state() == State::Running);
    let ready_idx = events
        .iter()
        .position(|e| matches!(e, Event::Ready { name } if name == "capture"))
        .expect("capture Ready event");
    let server_started_idx = events
        .iter()
        .position(|e| matches!(e, Event::Started { name, .. } if name == "server"))
        .expect("server Started event");
    assert!(
        ready_idx < server_started_idx,
        "stale socket must be removed so capture becomes Ready before server starts: {events:#?}"
    );
    supervisor.stop();
    drive(&mut supervisor, |s, _| *s.state() == State::Stopped);
    let _ = std::fs::remove_dir_all(&dir);
}
