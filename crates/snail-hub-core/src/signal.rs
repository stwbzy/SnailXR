//! The only `unsafe` of the crate: catching SIGINT/SIGTERM for the headless runner and
//! signalling the children. Everything else in the crate is safe code.

#![allow(unsafe_code)]

use std::sync::atomic::{AtomicBool, Ordering};

static TERMINATION: AtomicBool = AtomicBool::new(false);

extern "C" fn on_termination(_: libc::c_int) {
    // Async-signal-safe: a single atomic store.
    TERMINATION.store(true, Ordering::Release);
}

/// Makes SIGINT and SIGTERM set [`termination_requested`] instead of killing the process,
/// so the supervisor can stop its children first.
pub fn install_termination_handlers() {
    TERMINATION.store(false, Ordering::Release);
    // SAFETY: the handler only performs an atomic store, which is async-signal-safe.
    unsafe {
        libc::signal(
            libc::SIGINT,
            on_termination as *const () as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGTERM,
            on_termination as *const () as libc::sighandler_t,
        );
    }
}

/// Ignores SIGHUP: the daemon must survive the terminal that started it being closed.
pub fn ignore_hangup() {
    // SAFETY: setting a signal's disposition to SIG_IGN has no memory-safety preconditions.
    unsafe {
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
    }
}

/// True once SIGINT or SIGTERM arrived.
pub fn termination_requested() -> bool {
    TERMINATION.load(Ordering::Acquire)
}

/// Keeps what this process was given open (besides stdin, stdout and stderr) from its children.
///
/// An AppImage stays mounted while anybody has the descriptors its runtime hands down, and the
/// daemon outlives the window by hours.
pub fn keep_descriptors_from_children() {
    let Ok(entries) = std::fs::read_dir("/proc/self/fd") else {
        return;
    };
    let open: Vec<libc::c_int> = entries
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
        .filter(|&fd| fd > 2)
        .collect();
    for fd in open {
        // SAFETY: F_SETFD changes no memory, and a number that is no longer open only fails.
        unsafe {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
    }
}

/// Signals the hub sends to its children.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    /// Ask politely (SIGTERM).
    Term,
    /// Do not ask (SIGKILL).
    Kill,
}

/// Sends `signal` to process `pid`; false when it no longer exists.
pub fn send(pid: u32, signal: Signal) -> bool {
    let number = match signal {
        Signal::Term => libc::SIGTERM,
        Signal::Kill => libc::SIGKILL,
    };
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if pid <= 1 {
        return false;
    }
    // SAFETY: `kill` has no memory-safety preconditions; pid > 1 is checked above so it can
    // never address a process group or every process.
    unsafe { libc::kill(pid, number) == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_pids_that_would_address_groups_or_init() {
        for pid in [0, 1] {
            assert!(!send(pid, Signal::Term));
        }
        assert!(!send(u32::MAX, Signal::Kill));
    }

    #[test]
    fn children_do_not_get_the_descriptors_this_process_was_given() {
        use std::os::fd::AsRawFd;
        let file = std::fs::File::open("/proc/self/stat").unwrap();
        let fd = file.as_raw_fd();
        let seen = || {
            let path = format!("/proc/self/fd/{fd}");
            let mut test = std::process::Command::new("test");
            test.args(["-e", &path]).status().unwrap().success()
        };
        // SAFETY: the descriptor is open; this is how an AppImage's runtime leaves its own.
        unsafe { libc::fcntl(fd, libc::F_SETFD, 0) };
        assert!(seen());
        keep_descriptors_from_children();
        assert!(!seen());
    }

    #[test]
    fn terminates_a_child() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        assert!(send(child.id(), Signal::Term));
        assert!(!child.wait().unwrap().success());
    }
}
