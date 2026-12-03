//! The only door between the checks and the machine. Real in the app, [`fake::FakeSystem`]
//! in tests, so a check is verified in green and in red without touching the host.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// What a finished command printed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CmdOutput {
    /// Exit status was 0.
    pub success: bool,
    /// Standard output, lossy UTF-8.
    pub stdout: String,
}

/// Files and commands a check may use. Everything is read-only by contract.
pub trait System {
    /// Text of a file, `None` when missing or unreadable.
    fn read(&self, path: &Path) -> Option<String>;
    /// The path exists (follows symlinks).
    fn exists(&self, path: &Path) -> bool;
    /// The path can be opened for writing by this user (nothing is written).
    fn writable(&self, path: &Path) -> bool;
    /// SHA-256 of a file, `None` when missing or unreadable.
    fn digest(&self, path: &Path) -> Option<String>;
    /// Names inside a directory, sorted; empty when missing.
    fn list(&self, dir: &Path) -> Vec<String>;
    /// Runs `program` (looked up in `PATH` and the sbin directories), at most 4 s.
    /// `None` when it is not installed or timed out.
    fn run(&self, program: &str, args: &[&str]) -> Option<CmdOutput>;
}

/// The real machine.
pub struct RealSystem;

fn find_program(program: &str) -> Option<PathBuf> {
    if program.contains('/') {
        return Some(PathBuf::from(program));
    }
    let path = std::env::var("PATH").unwrap_or_default();
    let found = path
        .split(':')
        .chain(["/usr/sbin", "/sbin"])
        .map(|dir| Path::new(dir).join(program))
        .find(|candidate| candidate.is_file());
    found
}

impl System for RealSystem {
    fn read(&self, path: &Path) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }

    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn writable(&self, path: &Path) -> bool {
        std::fs::OpenOptions::new().write(true).open(path).is_ok()
    }

    fn digest(&self, path: &Path) -> Option<String> {
        crate::sha256::sha256_file(path).ok()
    }

    fn list(&self, dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    fn run(&self, program: &str, args: &[&str]) -> Option<CmdOutput> {
        let mut child = Command::new(find_program(program)?)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut stdout = child.stdout.take()?;
        let reader = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = std::io::Read::read_to_end(&mut stdout, &mut bytes);
            bytes
        });
        let deadline = Instant::now() + Duration::from_secs(4);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
            }
        };
        let bytes = reader.join().unwrap_or_default();
        Some(CmdOutput {
            success: status?.success(),
            stdout: String::from_utf8_lossy(&bytes).into_owned(),
        })
    }
}

/// A scripted machine for tests and for the UI's demo mode.
pub mod fake {
    use super::{CmdOutput, System};
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};

    /// Files, writable paths and command answers set up by the test.
    #[derive(Default, Clone)]
    pub struct FakeSystem {
        files: BTreeMap<PathBuf, String>,
        writable: BTreeSet<PathBuf>,
        dirs: BTreeMap<PathBuf, Vec<String>>,
        commands: BTreeMap<String, CmdOutput>,
    }

    impl FakeSystem {
        /// An empty machine: nothing exists, no command is installed.
        pub fn new() -> Self {
            Self::default()
        }

        /// A readable file.
        pub fn file(mut self, path: impl Into<PathBuf>, text: &str) -> Self {
            self.files.insert(path.into(), text.to_owned());
            self
        }

        /// A path that exists and can be written (e.g. `/dev/uinput`).
        pub fn writable_path(mut self, path: impl Into<PathBuf>) -> Self {
            let path = path.into();
            self.files.entry(path.clone()).or_default();
            self.writable.insert(path);
            self
        }

        /// A directory with entries.
        pub fn dir(mut self, path: impl Into<PathBuf>, names: &[&str]) -> Self {
            self.dirs
                .insert(path.into(), names.iter().map(|n| (*n).to_owned()).collect());
            self
        }

        /// An installed command: key is `program arg arg`, exactly as called.
        pub fn command(mut self, call: &str, success: bool, stdout: &str) -> Self {
            self.commands.insert(
                call.to_owned(),
                CmdOutput {
                    success,
                    stdout: stdout.to_owned(),
                },
            );
            self
        }
    }

    impl System for FakeSystem {
        fn read(&self, path: &Path) -> Option<String> {
            self.files.get(path).cloned()
        }

        fn exists(&self, path: &Path) -> bool {
            self.files.contains_key(path) || self.dirs.contains_key(path)
        }

        fn writable(&self, path: &Path) -> bool {
            self.writable.contains(path)
        }

        fn digest(&self, path: &Path) -> Option<String> {
            self.files
                .get(path)
                .map(|text| crate::sha256::sha256_hex(text.as_bytes()))
        }

        fn list(&self, dir: &Path) -> Vec<String> {
            self.dirs.get(dir).cloned().unwrap_or_default()
        }

        fn run(&self, program: &str, args: &[&str]) -> Option<CmdOutput> {
            let call = std::iter::once(program)
                .chain(args.iter().copied())
                .collect::<Vec<_>>()
                .join(" ");
            self.commands.get(&call).cloned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_run_reports_output_status_and_missing_programs() {
        let out = RealSystem.run("sh", &["-c", "echo hola"]).unwrap();
        assert!(out.success && out.stdout == "hola\n");
        assert!(!RealSystem.run("sh", &["-c", "exit 3"]).unwrap().success);
        assert_eq!(RealSystem.run("definitely-not-installed-xyz", &[]), None);
    }

    #[test]
    fn real_run_times_out_instead_of_hanging() {
        let start = Instant::now();
        assert_eq!(RealSystem.run("sleep", &["30"]), None);
        assert!(start.elapsed() < Duration::from_secs(8));
    }

    #[test]
    fn real_filesystem_primitives() {
        assert!(RealSystem.exists(Path::new("/")));
        assert!(!RealSystem.writable(Path::new("/proc/version")));
        assert!(RealSystem.list(Path::new("/nonexistent")).is_empty());
    }
}
