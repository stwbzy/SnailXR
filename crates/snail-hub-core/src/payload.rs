//! The release this app came in, and how it is installed for the user.
//!
//! An AppImage is mounted somewhere else each time and goes away with the window, and Proton games
//! cannot see it. So nothing runs from it: its content (the same tree as the release tarball) is
//! installed in `~/.local/share/snailxr` by its own `install.sh`, which also tells Steam's games to
//! use SnailXR and can be undone with `snailxr-uninstall`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::paths::Paths;

/// A release tree: `bin/`, `openvr/`, `install.sh`, `VERSION`…
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Payload {
    root: PathBuf,
}

/// How a release compares with what is installed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Installed {
    /// Nothing is.
    Nothing,
    /// Another release, or another build of this one.
    Other,
    /// This very one.
    This,
}

fn same_file(a: &Path, b: &Path) -> bool {
    matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

impl Payload {
    /// The release `exe` belongs to, `<root>/bin/<exe>`. `None` for a development build.
    pub fn of(exe: &Path) -> Option<Self> {
        let root = exe.parent()?.parent()?;
        let whole = ["VERSION", "release-info", "install.sh", "bin/snail-server"]
            .iter()
            .all(|file| root.join(file).is_file());
        whole.then(|| Self {
            root: root.to_path_buf(),
        })
    }

    /// Its version.
    pub fn version(&self) -> String {
        std::fs::read_to_string(self.root.join("VERSION"))
            .unwrap_or_default()
            .trim()
            .to_owned()
    }

    /// Compares it with what this user has installed.
    pub fn installed(&self, paths: &Paths) -> Installed {
        let current = paths.current();
        if !paths.server_bin().is_file() {
            return Installed::Nothing;
        }
        // `release-info` carries a hash of every file, so two builds of a version differ.
        let info = |root: &Path| std::fs::read(root.join("release-info")).ok();
        if same_file(&self.root, &current)
            || (matches!(
                (info(&self.root), info(&current)),
                (Some(a), Some(b)) if a == b
            ) && paths.hub_bin().is_file())
        {
            Installed::This
        } else {
            Installed::Other
        }
    }

    /// Installs it for this user, replacing what there was. Running programs keep their files.
    /// No root. `Ok` carries what failed without stopping SnailXR from working.
    pub fn install(&self) -> Result<Option<String>, String> {
        // Its services would compete with this app's own manager.
        let (code, said) = run(&self.root.join("install.sh"), "--no-service")?;
        match code {
            0 => Ok(None),
            3 => Ok(Some(said)),
            _ => Err(said),
        }
    }
}

/// Puts SnailXR first again for Steam's games, after another VR program took its place.
pub fn register(paths: &Paths) -> Result<(), String> {
    match run(&paths.current().join("install.sh"), "--register-only")? {
        (0, _) => Ok(()),
        (_, said) => Err(said),
    }
}

/// Runs `install.sh` and returns its exit code and what it complained about.
fn run(script: &Path, flag: &str) -> Result<(i32, String), String> {
    let output = Command::new("bash")
        .arg(script)
        .arg(flag)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run {}: {e}", script.display()))?;
    let said = String::from_utf8_lossy(&output.stderr);
    Ok((output.status.code().unwrap_or(-1), complaints(&said)))
}

/// The warnings and errors of `install.sh` as one text.
fn complaints(stderr: &str) -> String {
    let lines: Vec<&str> = stderr
        .lines()
        .map(|line| {
            let line = line.trim();
            let line = line.strip_prefix("warning: ").unwrap_or(line);
            line.strip_prefix("error: ").unwrap_or(line)
        })
        // It only repeats that one of the lines before is serious.
        .filter(|line| !line.is_empty() && !line.starts_with("system requirements not met"))
        .collect();
    if lines.is_empty() {
        "the installer failed and did not say why".to_owned()
    } else {
        lines.join("; ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Sandbox {
        root: PathBuf,
        paths: Paths,
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn sandbox(tag: &str) -> Sandbox {
        let root = std::env::temp_dir().join(format!("hub-payload-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let home = root.join("home").to_string_lossy().into_owned();
        let paths = Paths::from_lookup(|k| (k == "HOME").then(|| home.clone())).unwrap();
        Sandbox { root, paths }
    }

    fn release(at: &Path, info: &str, installer: &str) -> Payload {
        std::fs::create_dir_all(at.join("bin")).unwrap();
        for (file, text) in [
            ("VERSION", "1.0.0\n"),
            ("release-info", info),
            ("install.sh", installer),
            ("bin/snail-server", "server"),
            ("bin/snailxr-hub", "hub"),
        ] {
            std::fs::write(at.join(file), text).unwrap();
        }
        Payload::of(&at.join("bin/snailxr-hub")).unwrap()
    }

    #[test]
    fn only_a_whole_release_counts_so_a_development_build_is_none() {
        let sandbox = sandbox("of");
        let root = sandbox.root.join("app");
        assert_eq!(Payload::of(&root.join("bin/snailxr-hub")), None);
        assert_eq!(release(&root, "a", "").version(), "1.0.0");
        std::fs::remove_file(root.join("install.sh")).unwrap();
        assert_eq!(Payload::of(&root.join("bin/snailxr-hub")), None);
    }

    #[test]
    fn another_build_of_the_same_version_is_another_release() {
        let sandbox = sandbox("compare");
        let paths = &sandbox.paths;
        let new = release(&sandbox.root.join("new"), "payload=b", "");
        assert_eq!(new.installed(paths), Installed::Nothing);
        let old = release(&paths.data.join("versions/1.0.0"), "payload=a", "");
        std::os::unix::fs::symlink("versions/1.0.0", paths.current()).unwrap();
        assert_eq!(new.installed(paths), Installed::Other);
        assert_eq!(old.installed(paths), Installed::This, "the installed copy");
        std::fs::write(paths.current().join("release-info"), "payload=b").unwrap();
        assert_eq!(new.installed(paths), Installed::This);
        std::fs::remove_file(paths.hub_bin()).unwrap();
        assert_eq!(
            new.installed(paths),
            Installed::Other,
            "a release from before there was an app"
        );
    }

    #[test]
    fn the_installer_runs_without_its_services_and_its_complaints_come_back() {
        let sandbox = sandbox("install");
        let install =
            |name: &str, script: &str| release(&sandbox.root.join(name), "", script).install();
        assert_eq!(install("good", "[ \"$*\" = --no-service ]"), Ok(None));
        assert_eq!(
            install("partly", "echo 'warning: cannot parse x' >&2; exit 3"),
            Ok(Some("cannot parse x".into()))
        );
        let script = "echo 'warning: no libva.so.2' >&2; echo '  install libva' >&2\n\
                      echo 'error: system requirements not met (use --x)' >&2; exit 1";
        assert_eq!(
            install("bad", script),
            Err("no libva.so.2; install libva".into())
        );
        assert!(install("silent", "exit 1")
            .unwrap_err()
            .contains("did not say why"));
    }
}
