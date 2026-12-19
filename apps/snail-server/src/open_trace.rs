//! Timeline of one opening of the in-VR screen, in milliseconds since the
//! headset's `DesktopOverlay { visible: true }` arrived. Printed as one line
//! when the screen closes (or the timeline fills up).
//!
//! `SNAILXR_OPEN_TRACE=1` turns it on; otherwise every call returns at once.

use std::fmt::Write as _;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

const MAX_MARKS: usize = 64;

struct Timeline {
    started: Instant,
    marks: Vec<(&'static str, f64)>,
}

static TIMELINE: Mutex<Option<Timeline>> = Mutex::new(None);

fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("SNAILXR_OPEN_TRACE").is_some_and(|v| v == "1"))
}

/// The screen went from hidden to visible (`true`) or back (`false`).
pub(crate) fn visibility(visible: bool) {
    if !enabled() {
        return;
    }
    let previous = {
        let mut timeline = TIMELINE.lock().unwrap_or_else(|p| p.into_inner());
        let next = visible.then(|| Timeline {
            started: Instant::now(),
            marks: Vec::with_capacity(MAX_MARKS),
        });
        std::mem::replace(&mut *timeline, next)
    };
    if let Some(previous) = previous {
        let mut line = String::new();
        for (name, at) in &previous.marks {
            let _ = write!(line, " {name}={at:.1}");
        }
        eprintln!("snail-server: OPEN_TRACE{line}");
    }
}

/// Records `name`, at most `limit` times per opening.
pub(crate) fn mark(name: &'static str, limit: usize) {
    if !enabled() {
        return;
    }
    let mut timeline = TIMELINE.lock().unwrap_or_else(|p| p.into_inner());
    let Some(timeline) = timeline.as_mut() else {
        return;
    };
    if timeline.marks.len() < MAX_MARKS
        && timeline.marks.iter().filter(|(n, _)| *n == name).count() < limit
    {
        let at = timeline.started.elapsed().as_secs_f64() * 1_000.0;
        timeline.marks.push((name, at));
    }
}
