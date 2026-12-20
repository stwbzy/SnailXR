//! One panel per user and app: opening the app again shows the one there is. A small socket in the
//! user's private runtime directory, where the second start leaves the token that lets the first
//! one come to the front.

use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Longest token read.
const MOST: u64 = 4_096;

/// What this start of the app is.
pub enum Claim {
    /// The only one. The listener hears of the others; without it they will open their own.
    First(Option<UnixListener>),
    /// There is one already, and it was told.
    Second,
}

fn socket(dir: &Path, app: &str) -> PathBuf {
    dir.join(format!("panel-{app}.sock"))
}

/// Finds out, for the app `app`, with its socket in `dir`.
pub fn claim(dir: &Path, app: &str, token: &str) -> Claim {
    let path = socket(dir, app);
    if let Ok(mut other) = UnixStream::connect(&path) {
        let _ = other.set_write_timeout(Some(Duration::from_secs(1)));
        if other.write_all(token.as_bytes()).is_ok() {
            return Claim::Second;
        }
    }
    let _ = std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir);
    // Nobody answers there: it was left by one that did not end well.
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).ok();
    if listener.is_some() {
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Claim::First(listener)
}

/// Calls `opened` from another thread with the token of each later start.
pub fn listen(listener: UnixListener, opened: impl Fn(String) + Send + 'static) {
    let hear = move || {
        for stream in listener.incoming().flatten() {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
            let mut token = String::new();
            let _ = stream.take(MOST).read_to_string(&mut token);
            opened(token);
        }
    };
    let _ = std::thread::Builder::new()
        .name("other-starts".into())
        .spawn(hear);
}

/// Leaves nothing behind.
pub fn release(dir: &Path, app: &str) {
    let _ = std::fs::remove_file(socket(dir, app));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn the_second_start_tells_the_first_and_a_dead_one_is_replaced() {
        let dir = std::env::temp_dir().join(format!("snailxr-instance-{}", std::process::id()));
        let app = "io.github.test";
        let Claim::First(Some(first)) = claim(&dir, app, "") else {
            panic!("nobody else is there");
        };
        let (tx, rx) = mpsc::channel();
        listen(first, move |token| {
            let _ = tx.send(token);
        });
        assert!(matches!(claim(&dir, app, "a token"), Claim::Second));
        let told = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(told, "a token");
        // Another app has its own.
        assert!(matches!(
            claim(&dir, "io.github.other", ""),
            Claim::First(Some(_))
        ));
        // That listener is gone, its file is not.
        assert!(matches!(
            claim(&dir, "io.github.other", ""),
            Claim::First(Some(_))
        ));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
