//! Opt-in trace of what a game asks the runtime to show around loading screens.
//!
//! Off unless `SNAILXR_LOADTRACE` is set to something other than `0`, or the file
//! `~/.local/share/snailxr/run/loadtrace.on` exists when the game starts. Lines go to
//! `loadtrace.log` in the same directory. Only call names, overlay keys, sizes, colours and
//! transforms are written: never pixels, overlay titles, file paths or world names.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::fs::File;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// A game left running for hours must not fill the disk.
const MAX_LOG_BYTES: usize = 8 * 1024 * 1024;
const SUMMARY_PERIOD: Duration = Duration::from_secs(1);
/// Repeated states (an overlay moved every frame) are written at most this often per key.
const STATE_PERIOD: Duration = Duration::from_millis(100);

#[derive(Default)]
struct StateLine {
    written: String,
    pending: Option<String>,
    written_at: Option<Instant>,
}

struct Tracer<W> {
    out: W,
    started: Instant,
    written_bytes: usize,
    calls: BTreeMap<&'static str, u32>,
    states: HashMap<String, StateLine>,
    summary_at: Instant,
}

impl<W: std::io::Write> Tracer<W> {
    fn new(out: W, now: Instant) -> Self {
        Self {
            out,
            started: now,
            written_bytes: 0,
            calls: BTreeMap::new(),
            states: HashMap::new(),
            summary_at: now,
        }
    }

    fn write_line(&mut self, now: Instant, line: &str) {
        if self.written_bytes >= MAX_LOG_BYTES {
            return;
        }
        let t = now.saturating_duration_since(self.started).as_secs_f64();
        let text = format!("{t:9.3} {line}\n");
        self.written_bytes += text.len();
        let _ = self.out.write_all(text.as_bytes());
    }

    fn call(&mut self, now: Instant, name: &'static str) {
        *self.calls.entry(name).or_insert(0) += 1;
        let elapsed = now.saturating_duration_since(self.summary_at);
        if elapsed < SUMMARY_PERIOD {
            return;
        }
        self.summary_at = now;
        self.flush_pending(now);
        let mut line = format!("calls {:.2}s", elapsed.as_secs_f32());
        for (name, count) in std::mem::take(&mut self.calls) {
            let _ = write!(line, " {name}={count}");
        }
        self.write_line(now, &line);
    }

    fn state(&mut self, now: Instant, key: &str, line: String) {
        let entry = self.states.entry(key.to_owned()).or_default();
        if entry.written == line {
            entry.pending = None;
            return;
        }
        let too_soon = entry
            .written_at
            .is_some_and(|at| now.saturating_duration_since(at) < STATE_PERIOD);
        if too_soon {
            entry.pending = Some(line);
            return;
        }
        entry.written.clone_from(&line);
        entry.pending = None;
        entry.written_at = Some(now);
        self.write_line(now, &line);
    }

    fn flush_pending(&mut self, now: Instant) {
        let mut lines = Vec::new();
        for entry in self.states.values_mut() {
            if let Some(line) = entry.pending.take() {
                entry.written.clone_from(&line);
                entry.written_at = Some(now);
                lines.push(line);
            }
        }
        for line in lines {
            self.write_line(now, &line);
        }
    }
}

fn run_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join(".local/share/snailxr/run"))
}

fn tracer() -> Option<&'static Mutex<Tracer<File>>> {
    static TRACER: OnceLock<Option<Mutex<Tracer<File>>>> = OnceLock::new();
    TRACER
        .get_or_init(|| {
            if cfg!(test) {
                return None;
            }
            let dir = run_dir()?;
            let wanted = match std::env::var_os("SNAILXR_LOADTRACE") {
                Some(v) => v != "0",
                None => dir.join("loadtrace.on").exists(),
            };
            if !wanted {
                return None;
            }
            let mut file = File::options()
                .create(true)
                .append(true)
                .open(dir.join("loadtrace.log"))
                .ok()?;
            let unix = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            writeln!(file, "=== pid={} unix={unix}", std::process::id()).ok()?;
            Some(Mutex::new(Tracer::new(file, Instant::now())))
        })
        .as_ref()
}

#[inline]
pub fn enabled() -> bool {
    tracer().is_some()
}

fn with_tracer(f: impl FnOnce(&mut Tracer<File>, Instant)) {
    if let Some(t) = tracer() {
        let mut t = t.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut t, Instant::now());
    }
}

/// Counts one API call; totals are written once a second.
#[inline]
pub fn call(name: &'static str) {
    with_tracer(|t, now| t.call(now, name));
}

/// Writes a one-off event.
pub fn event(line: impl FnOnce() -> String) {
    if enabled() {
        let line = line();
        with_tracer(|t, now| t.write_line(now, &line));
    }
}

/// Writes the current state of `key` when it differs from the last one written.
pub fn state(key: &str, line: impl FnOnce() -> String) {
    if enabled() {
        let line = line();
        with_tracer(|t, now| t.state(now, key, line));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(t: &Tracer<Vec<u8>>) -> String {
        String::from_utf8(t.out.clone()).unwrap()
    }

    #[test]
    fn repeated_state_is_written_once_and_the_last_value_is_never_lost() {
        let start = Instant::now();
        let mut t = Tracer::new(Vec::new(), start);
        t.state(start, "ov1", "alpha=0.0".into());
        t.state(start, "ov1", "alpha=0.0".into());
        for step in 1..=5_u64 {
            let now = start + Duration::from_millis(step * 10);
            t.state(now, "ov1", format!("alpha=0.{step}"));
        }
        assert_eq!(text(&t).lines().count(), 1);

        t.call(start + Duration::from_millis(1_500), "Submit");
        let out = text(&t);
        assert!(out.contains("alpha=0.5"), "{out}");
        assert!(!out.contains("alpha=0.3"), "{out}");
        assert!(out.contains("Submit=1"), "{out}");
    }

    #[test]
    fn log_stops_growing_at_the_cap() {
        let start = Instant::now();
        let mut t = Tracer::new(Vec::new(), start);
        t.written_bytes = MAX_LOG_BYTES;
        t.write_line(start, "late");
        assert!(t.out.is_empty());
    }
}
