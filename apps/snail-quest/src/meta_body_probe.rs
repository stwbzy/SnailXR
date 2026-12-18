//! `debug=meta_body` (MF-0): records what Meta body tracking returns, with no
//! PC involved, to `files/meta_body_probe.txt`.
//!
//! One record per line, fields separated by spaces, joints in wire order:
//! - `S count (x y z qx qy qz qw)×17`: the rest pose.
//! - `J time_ns active confidence fidelity calibration count generation
//!   (x y z qx qy qz qw flags)×17`: one located body.
//!
//! `cargo run -p snail-body --example meta_probe` reads it.

use std::fmt::Write as _;
use std::io::{BufWriter, Write as _};
use std::path::Path;
use std::sync::mpsc::{sync_channel, SyncSender};

use snail_core::{MetaBodyFidelity, MetaBodySkeletonSnapshot, MetaBodySnapshot};

pub(crate) const FILE_NAME: &str = "meta_body_probe.txt";
/// The recording stops here; about half an hour.
const MAX_BYTES: usize = 256 * 1024 * 1024;

type Seen = (bool, MetaBodyFidelity, snail_core::MetaBodyCalibration, u32);

pub(crate) struct MetaBodyProbe {
    lines: SyncSender<String>,
    last: Option<Seen>,
}

impl MetaBodyProbe {
    /// Starts a new recording in `directory`, replacing the previous one.
    pub(crate) fn start(directory: &Path) -> Option<Self> {
        let path = directory.join(FILE_NAME);
        let file = match std::fs::File::create(&path) {
            Ok(file) => file,
            Err(error) => {
                log::error!("Meta body probe: cannot create {}: {error}", path.display());
                return None;
            }
        };
        let (lines, received) = sync_channel::<String>(256);
        let spawned = std::thread::Builder::new()
            .name("meta-body-probe".into())
            .spawn(move || {
                let mut file = BufWriter::new(file);
                let mut written = 0;
                for (index, line) in received.iter().enumerate() {
                    written += line.len();
                    if written > MAX_BYTES || file.write_all(line.as_bytes()).is_err() {
                        break;
                    }
                    if index % 72 == 0 && file.flush().is_err() {
                        break;
                    }
                }
                log::info!("Meta body probe: recording closed");
            });
        if let Err(error) = spawned {
            log::error!("Meta body probe: no writer thread: {error}");
            return None;
        }
        log::info!("Meta body probe: recording to {}", path.display());
        Some(Self { lines, last: None })
    }

    /// Render thread: never blocks.
    pub(crate) fn skeleton(&self, skeleton: &MetaBodySkeletonSnapshot) {
        let mut line = format!("S {}", skeleton.skeleton_changed_count);
        for (position, orientation) in &skeleton.joints {
            push_pose(&mut line, position, orientation);
        }
        line.push('\n');
        log::info!(
            "Meta body probe: rest skeleton {}",
            skeleton.skeleton_changed_count
        );
        let _ = self.lines.try_send(line);
    }

    /// Render thread: never blocks; a full queue loses the sample.
    pub(crate) fn joints(&mut self, body: &MetaBodySnapshot) {
        let seen = (
            body.active,
            body.fidelity,
            body.calibration,
            body.skeleton_changed_count,
        );
        if self.last != Some(seen) {
            self.last = Some(seen);
            log::info!(
                "Meta body probe: active={} confidence={:.2} fidelity={:?} calibration={:?} skeleton={}",
                body.active,
                body.confidence,
                body.fidelity,
                body.calibration,
                body.skeleton_changed_count
            );
        }
        let mut line = format!(
            "J {} {} {} {} {} {} {}",
            body.pose_time.as_nanos(),
            u8::from(body.active),
            body.confidence,
            body.fidelity as u8,
            body.calibration as u8,
            body.skeleton_changed_count,
            body.reference_space_generation.get()
        );
        for joint in &body.joints {
            push_pose(&mut line, &joint.position, &joint.orientation);
            let _ = write!(line, " {}", joint.flags);
        }
        line.push('\n');
        let _ = self.lines.try_send(line);
    }
}

fn push_pose(line: &mut String, position: &[f32; 3], orientation: &[f32; 4]) {
    for value in position.iter().chain(orientation) {
        let _ = write!(line, " {value:.5}");
    }
}
