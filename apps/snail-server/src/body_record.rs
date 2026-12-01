//! `body record`: writes the body estimator input (headset and controller
//! poses) and its events to a `snail-body` recording, for replaying a real
//! session in `labs/body-lab` (`body-lab replay FILE`).
//!
//! The tracking thread only formats a line and `try_send`s it via a lightweight
//! [`BodyRecorderSender`]; a writer thread does the file I/O. Lines that do not
//! fit in the queue are dropped and counted, never waited for. Stopping or
//! dropping [`BodyRecorder`] signals the writer thread and joins it so the file
//! is always drained and flushed even when no headset is streaming.

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use snail_body::recording::{format_event, format_sample, RecordingEvent, HEADER};
use snail_body::BodyInput;

/// Queued lines (about 11 s of samples at 90 Hz).
const QUEUE_LINES: usize = 1024;
/// The file is flushed at least this often, so a killed server loses little.
const FLUSH_EVERY: Duration = Duration::from_millis(500);

#[derive(Debug)]
enum RecordMsg {
    Line(String),
    Stop,
}

/// Non-blocking sender held by `BodyService` on the tracking thread.
#[derive(Clone, Debug)]
pub struct BodyRecorderSender {
    tx: SyncSender<RecordMsg>,
    dropped: Arc<AtomicU64>,
    alive: Arc<AtomicBool>,
}

impl BodyRecorderSender {
    /// `true` while the writer thread is still open and accepting lines.
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// Queues one sanitized sample. `false` once the writer has stopped.
    pub fn sample(&self, input: &BodyInput) -> bool {
        let clean = input.sanitized();
        if !clean.time_s.is_finite() {
            return self.is_alive();
        }
        self.line(format_sample(&clean))
    }

    /// Queues one event. `false` once the writer has stopped.
    pub fn event(&self, event: &RecordingEvent) -> bool {
        self.line(format_event(event))
    }

    fn line(&self, line: String) -> bool {
        if !self.is_alive() {
            return false;
        }
        match self.tx.try_send(RecordMsg::Line(line)) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                true
            }
            Err(TrySendError::Disconnected(_)) => {
                self.alive.store(false, Ordering::Release);
                false
            }
        }
    }
}

/// Owner of a running recording (lives on the control/stdin side). Dropping or
/// calling [`Self::stop`] signals the writer thread and joins it cleanly.
#[derive(Debug)]
pub struct BodyRecorder {
    sender: BodyRecorderSender,
    writer: Option<JoinHandle<()>>,
}

impl BodyRecorder {
    /// Creates `path` (which must not exist) and starts the writer thread.
    pub fn start(path: &Path) -> io::Result<Self> {
        let mut file = BufWriter::new(File::create_new(path)?);
        let safe_display: String = path
            .display()
            .to_string()
            .chars()
            .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
            .collect();
        writeln!(file, "{HEADER}")?;
        writeln!(
            file,
            "# snail-server {}: replay with `body-lab replay {}`",
            env!("CARGO_PKG_VERSION"),
            safe_display
        )?;
        file.flush()?;
        let (tx, rx) = mpsc::sync_channel::<RecordMsg>(QUEUE_LINES);
        let dropped = Arc::new(AtomicU64::new(0));
        let alive = Arc::new(AtomicBool::new(true));
        let path: PathBuf = path.to_owned();
        let dropped_count = Arc::clone(&dropped);
        let alive_flag = Arc::clone(&alive);
        let handle = std::thread::Builder::new()
            .name("body-record".to_owned())
            .spawn(move || {
                let mut lines = 0_u64;
                let mut last_flush = Instant::now();
                let result = (|| -> io::Result<()> {
                    loop {
                        let wait = FLUSH_EVERY.saturating_sub(last_flush.elapsed());
                        match rx.recv_timeout(wait) {
                            Ok(RecordMsg::Line(line)) => {
                                writeln!(file, "{line}")?;
                                lines += 1;
                                if last_flush.elapsed() >= FLUSH_EVERY {
                                    file.flush()?;
                                    last_flush = Instant::now();
                                }
                            }
                            Ok(RecordMsg::Stop) | Err(RecvTimeoutError::Disconnected) => {
                                return file.flush();
                            }
                            Err(RecvTimeoutError::Timeout) => {
                                file.flush()?;
                                last_flush = Instant::now();
                            }
                        }
                    }
                })();
                alive_flag.store(false, Ordering::Release);
                let dropped = dropped_count.load(Ordering::Relaxed);
                match result {
                    Ok(()) => println!(
                        "BODY recording saved: {} ({lines} lines, {dropped} dropped)",
                        path.display()
                    ),
                    Err(error) => eprintln!(
                        "BODY recording {} stopped: {error} ({lines} lines written)",
                        path.display()
                    ),
                }
            })?;
        Ok(Self {
            sender: BodyRecorderSender { tx, dropped, alive },
            writer: Some(handle),
        })
    }

    pub fn sender(&self) -> BodyRecorderSender {
        self.sender.clone()
    }

    pub fn is_alive(&self) -> bool {
        self.sender.is_alive()
    }

    /// Queues one sample directly (used by tests).
    #[cfg(test)]
    pub fn sample(&self, input: &BodyInput) -> bool {
        self.sender.sample(input)
    }

    /// Queues one event directly (used by tests).
    #[cfg(test)]
    pub fn event(&self, event: &RecordingEvent) -> bool {
        self.sender.event(event)
    }

    /// Stops and joins the writer thread so the file is flushed and closed.
    pub fn stop(mut self) {
        self.finish();
    }

    fn finish(&mut self) {
        self.sender.alive.store(false, Ordering::Release);
        let _ = self.sender.tx.send(RecordMsg::Stop);
        if let Some(handle) = self.writer.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for BodyRecorder {
    fn drop(&mut self) {
        self.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snail_body::recording::{parse_entries, RecordingEntry};
    use snail_body::{BodyConfig, Quat, Transform, Vec3};

    #[test]
    fn writes_a_recording_body_lab_can_read() {
        let dir = std::env::temp_dir().join(format!("snail-body-record-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.rec");
        let _ = std::fs::remove_file(&path);
        let input = BodyInput::head_only(
            1.25,
            Transform::new(Vec3::new(0.0, 1.6, 0.0), Quat::from_yaw(0.2)),
        );
        let recorder = BodyRecorder::start(&path).unwrap();
        assert!(recorder.event(&RecordingEvent::Config(Some(BodyConfig::default()))));
        assert!(recorder.sample(&input));
        assert!(recorder.event(&RecordingEvent::Calibrate));
        // Drop joins the writer thread, so the file is immediately complete.
        drop(recorder);
        // Never overwrites an existing file.
        assert!(BodyRecorder::start(&path).is_err());

        let text = std::fs::read_to_string(&path).unwrap();
        let entries = parse_entries(&text).unwrap();
        assert_eq!(
            entries,
            vec![
                RecordingEntry::Event(RecordingEvent::Config(Some(BodyConfig::default()))),
                RecordingEntry::Sample(input),
                RecordingEntry::Event(RecordingEvent::Calibrate),
            ]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
