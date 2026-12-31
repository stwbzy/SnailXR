//! The app's own settings (`~/.config/snailxr/hub.conf`), `key = value` lines like `server.conf`.
//!
//! Lenient on read (a bad value falls back to its default and is reported, never fatal) and
//! lossless on write (unknown keys and comments written by a newer version survive).

use std::io::Write;
use std::path::Path;

use crate::net::Ipv4Cidr;

/// Settings of the app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HubConfig {
    /// `en` or `es`, for the versions that have no other. See [`Self::ui_language`].
    pub language: Option<String>,
    /// `auto`, to follow the desktop, or the code of the language chosen; `None` in the file of an
    /// older version.
    pub ui_language: Option<String>,
    /// Name of the look chosen in the UI.
    pub appearance: Option<String>,
    /// Name of the window's design chosen in the UI.
    pub design: Option<String>,
    /// Start with the desktop session.
    pub autostart: bool,
    /// Closing the window leaves the server running.
    pub background_on_close: bool,
    /// The first-run wizard was completed.
    pub wizard_done: bool,
    /// Start `snail-capture` (the user may not want the desktop in VR).
    pub capture_enabled: bool,
    /// Name the server advertises; `None` = the server's default.
    pub server_name: Option<String>,
    /// Network the firewall rules are limited to; `None` = detect.
    pub lan: Option<Ipv4Cidr>,
    unknown: Vec<String>,
}

impl Default for HubConfig {
    fn default() -> Self {
        Self {
            language: None,
            ui_language: None,
            appearance: None,
            design: None,
            autostart: false,
            background_on_close: true,
            wizard_done: false,
            capture_enabled: true,
            server_name: None,
            lan: None,
            unknown: Vec::new(),
        }
    }
}

fn parse_bool(value: &str) -> Option<bool> {
    match value {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" => Some(false),
        _ => None,
    }
}

/// `auto`, `fr`, `zh-Hant`. Which languages there are is the window's business.
fn is_language_code(value: &str) -> bool {
    (2..=16).contains(&value.len())
        && value.starts_with(|c: char| c.is_ascii_lowercase())
        && value.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// First words of the comment the app writes on top; dropped on read so it never doubles.
const HEADER: &str = "# SnailXR Server settings.";

impl HubConfig {
    /// Parses `text`; the second value lists what was ignored or replaced.
    pub fn parse(text: &str) -> (Self, Vec<String>) {
        let mut config = Self::default();
        let mut problems = Vec::new();
        for (number, raw) in text.lines().enumerate() {
            let line = raw.trim();
            let number = number + 1;
            if raw.starts_with(HEADER) {
                continue;
            }
            let Some((key, value)) = line.split_once('=').filter(|_| !line.starts_with('#')) else {
                if !line.is_empty() && !line.starts_with('#') {
                    problems.push(format!("line {number}: expected key = value"));
                }
                config.unknown.push(raw.to_owned());
                continue;
            };
            let (key, value) = (key.trim(), value.trim());
            let mut bad = |what: &str| {
                problems.push(format!("line {number}: {key} {what}, using the default"))
            };
            match key {
                "language" if matches!(value, "en" | "es") => {
                    config.language = Some(value.to_owned());
                }
                "language" => bad("must be en or es"),
                "ui_language" if is_language_code(value) => {
                    config.ui_language = Some(value.to_owned());
                }
                "ui_language" => bad("must be auto or a language code"),
                "appearance" if !value.is_empty() && value.len() <= 64 => {
                    config.appearance = Some(value.to_owned());
                }
                "appearance" => bad("is empty or too long"),
                "design" if !value.is_empty() && value.len() <= 64 => {
                    config.design = Some(value.to_owned());
                }
                "design" => bad("is empty or too long"),
                "autostart" | "background_on_close" | "wizard_done" | "capture_enabled" => {
                    match parse_bool(value) {
                        Some(flag) => match key {
                            "autostart" => config.autostart = flag,
                            "background_on_close" => config.background_on_close = flag,
                            "wizard_done" => config.wizard_done = flag,
                            _ => config.capture_enabled = flag,
                        },
                        None => bad("must be true or false"),
                    }
                }
                "server_name"
                    if !value.is_empty()
                        && value.len() <= 64
                        && !value.chars().any(char::is_control) =>
                {
                    config.server_name = Some(value.to_owned());
                }
                "server_name" => bad("must be 1-64 printable characters"),
                "lan" => match value.parse() {
                    Ok(cidr) => config.lan = Some(cidr),
                    Err(error) => problems.push(format!("line {number}: {error}")),
                },
                _ => config.unknown.push(raw.to_owned()),
            }
        }
        (config, problems)
    }

    /// The file text: known keys first, then whatever else was in the file.
    pub fn to_text(&self) -> String {
        let mut out = format!("{HEADER} Edited by the app; safe to edit by hand.\n");
        if let Some(language) = &self.language {
            out += &format!("language = {language}\n");
        }
        if let Some(language) = &self.ui_language {
            out += &format!("ui_language = {language}\n");
        }
        if let Some(appearance) = &self.appearance {
            out += &format!("appearance = {appearance}\n");
        }
        if let Some(design) = &self.design {
            out += &format!("design = {design}\n");
        }
        out += &format!("autostart = {}\n", self.autostart);
        out += &format!("background_on_close = {}\n", self.background_on_close);
        out += &format!("wizard_done = {}\n", self.wizard_done);
        out += &format!("capture_enabled = {}\n", self.capture_enabled);
        if let Some(name) = &self.server_name {
            out += &format!("server_name = {name}\n");
        }
        if let Some(lan) = &self.lan {
            out += &format!("lan = {lan}\n");
        }
        for line in &self.unknown {
            out += line;
            out.push('\n');
        }
        out
    }

    /// Loads the file; a missing file is the defaults.
    pub fn load(path: &Path) -> (Self, Vec<String>) {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                (Self::default(), Vec::new())
            }
            Err(error) => (
                Self::default(),
                vec![format!("{}: {error}", path.display())],
            ),
        }
    }

    /// Writes atomically (temporary file + rename) with mode 0600, creating the directory.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        write_atomic(path, self.to_text().as_bytes(), 0o600)
    }
}

/// Atomic write: a crash never leaves a half-written file.
pub fn write_atomic(path: &Path, bytes: &[u8], mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let pid = std::process::id();
    for _ in 0..16 {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let temporary = parent.join(format!(".{name}.{pid}.{seq}.tmp"));
        let mut file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&temporary)
        {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        };
        let result = (|| {
            file.write_all(bytes)?;
            file.sync_all()?;
            std::fs::rename(&temporary, path)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        return result;
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate unique temporary file for atomic write",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_keep_the_server_running_when_the_window_closes() {
        let config = HubConfig::default();
        assert!(config.background_on_close && config.capture_enabled);
        assert!(!config.wizard_done && !config.autostart);
    }

    #[test]
    fn round_trip_keeps_every_value() {
        let config = HubConfig {
            language: Some("en".into()),
            ui_language: Some("zh-Hant".into()),
            appearance: Some("Nácar".into()),
            design: Some("perla".into()),
            autostart: true,
            wizard_done: true,
            server_name: Some("Mi PC".into()),
            lan: Some("192.168.1.0/24".parse().unwrap()),
            ..HubConfig::default()
        };
        let (back, problems) = HubConfig::parse(&config.to_text());
        assert_eq!(back, config);
        assert!(problems.is_empty(), "{problems:?}");
    }

    #[test]
    fn bad_values_fall_back_and_are_reported() {
        let (config, problems) = HubConfig::parse(
            "language = fr\nui_language = ???\nautostart = maybe\nlan = 1.2.3.4/99\nserver_name =\nnonsense\n",
        );
        assert_eq!((config.language, config.ui_language), (None, None));
        assert!(!config.autostart);
        assert_eq!(config.lan, None);
        assert_eq!(problems.len(), 6, "{problems:?}");
    }

    #[test]
    fn unknown_keys_and_comments_survive_a_rewrite() {
        let (config, _) = HubConfig::parse("# mine\nfuture_key = 42\nlanguage = es\n");
        let text = config.to_text();
        assert!(
            text.contains("future_key = 42") && text.contains("# mine"),
            "{text}"
        );
        assert_eq!(HubConfig::parse(&text).0.to_text(), text);
    }

    #[test]
    fn save_is_atomic_private_and_creates_the_directory() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("hub-store-{}", std::process::id()));
        let path = dir.join("deep/hub.conf");
        let mut config = HubConfig {
            wizard_done: true,
            ..HubConfig::default()
        };
        config.save(&path).unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(HubConfig::load(&path).0.wizard_done);
        config.wizard_done = false;
        config.save(&path).unwrap();
        assert!(!HubConfig::load(&path).0.wizard_done);
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            1,
            "no temporary left"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_missing_file_is_just_the_defaults() {
        let (config, problems) = HubConfig::load(Path::new("/nonexistent/hub.conf"));
        assert_eq!(config, HubConfig::default());
        assert!(problems.is_empty());
    }

    #[test]
    fn concurrent_write_atomic_calls_do_not_collide() {
        let dir = std::env::temp_dir().join(format!("hub-store-conc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("hub.conf");
        std::thread::scope(|scope| {
            for i in 0..8 {
                let p = &path;
                scope.spawn(move || {
                    for j in 0..5 {
                        write_atomic(p, format!("worker={i}-{j}\n").as_bytes(), 0o600).unwrap();
                    }
                });
            }
        });
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.starts_with("worker="), "{content}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
