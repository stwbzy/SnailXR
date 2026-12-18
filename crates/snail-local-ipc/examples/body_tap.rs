//! Records the trackers a running server hands to the VR app, read-only, next
//! to the app's own connection: `body_tap <pose.sock> <out.txt> [minutes]`.
//!
//! One line per new body: unix seconds, pose time (s), the head, then
//! `role flags px py pz qx qy qz qw` per tracker. `none` marks no trackers.
use std::io::Write;
use std::time::{Duration, Instant, SystemTime};

use snail_local_ipc::{PoseCursor, PoseReplyState, PoseV2Client};

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let minutes: u64 = args.get(3).and_then(|m| m.parse().ok()).unwrap_or(30);
    let connect = || PoseV2Client::connect_timeout(&args[1], Duration::from_secs(1));
    let mut client = connect()?;
    let mut out = std::io::BufWriter::new(std::fs::File::create_new(&args[2])?);
    let end = Instant::now() + Duration::from_secs(minutes * 60);
    let (mut last, mut flushed) = (0, Instant::now());
    while Instant::now() < end {
        let wait = Duration::from_millis(200);
        let reply = match client.request_latest_v3_timeout(PoseCursor::EMPTY, wait) {
            Ok(reply) => reply,
            // A busy PC (a game loading) or a server restarting: not the end.
            Err(error) => {
                eprintln!("{error}, connecting again");
                out.flush()?;
                std::thread::sleep(wait);
                if let Ok(again) = connect() {
                    client = again;
                }
                continue;
            }
        };
        if let PoseReplyState::Updated(head) | PoseReplyState::Unchanged(head) = reply.v2.head.state
        {
            if head.sequence != last {
                last = head.sequence;
                let unix = SystemTime::UNIX_EPOCH.elapsed().unwrap_or_default();
                write!(
                    out,
                    "{:.3} {:.4}",
                    unix.as_secs_f64(),
                    reply.body.pose_time_pc_ns as f64 * 1e-9
                )?;
                for v in head
                    .head
                    .pose
                    .position
                    .iter()
                    .chain(&head.head.pose.orientation)
                {
                    write!(out, " {v:.4}")?;
                }
                if reply.body.count == 0 {
                    write!(out, " none")?;
                }
                for t in reply.body.trackers() {
                    write!(out, " {} {}", t.role, t.flags)?;
                    for v in t.pose.position.iter().chain(&t.pose.orientation) {
                        write!(out, " {v:.4}")?;
                    }
                }
                writeln!(out)?;
            }
        }
        if flushed.elapsed() > Duration::from_millis(500) {
            out.flush()?;
            flushed = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(6));
    }
    out.flush()
}
