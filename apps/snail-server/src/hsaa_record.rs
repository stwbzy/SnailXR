//! HSAA sequence recorder (plan HSAA-0): dumps raw rendered stereo eyes
//! (`snailxr-hsaa-recording 1`) together with exact pose, FOV, per-eye jitter,
//! and real GPU timings for offline post-AV1 benchmarking in `labs/hsaa-lab`.
//!
//! Runs after encoding on the frame-host worker only while a recording is
//! active (zero overhead when idle). The writer thread encodes binary PPM
//! (`P6`, SBS left|right in sRGB) and appends one manifest line per frame,
//! flushed immediately so a recording stopped early stays valid.
//!
//! If the disk falls behind (`HSAA_RECORD_QUEUE` full) or the rendered eye
//! dimensions change (Auto-DRS step), recording stops cleanly so the bench
//! never sees silent frame holes or mismatched resolutions.

use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use snail_local_ipc::JitterMode;

/// First manifest line of HSAA recording format v1.
pub const HSAA_RECORDING_MAGIC: &str = "snailxr-hsaa-recording 1";
/// Recording length when none is given.
pub const DEFAULT_HSAA_RECORD_SECONDS: u32 = 5;
/// Longest accepted recording (raw SBS RGB frames are larger than half-res luma).
pub const MAX_HSAA_RECORD_SECONDS: u32 = 30;
/// Bounded queue depth between frame-host worker and disk writer.
pub const HSAA_RECORD_QUEUE: usize = 8;

/// Request to capture a real VRChat sequence into `dir`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HsaaRecordRequest {
    pub dir: PathBuf,
    pub seconds: u32,
    pub delay_seconds: u32,
}

impl HsaaRecordRequest {
    /// Checks `seconds` and `delay_seconds` bounds.
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=MAX_HSAA_RECORD_SECONDS).contains(&self.seconds) {
            return Err(format!(
                "HSAA recording length must be 1..={MAX_HSAA_RECORD_SECONDS} s"
            ));
        }
        if self.delay_seconds > 3_600 {
            return Err("HSAA recording delay must be at most 3600 s".into());
        }
        Ok(())
    }
}

/// One raw stereo frame with exact pose, FOV, per-eye jitter, and GPU timings.
#[derive(Clone, Debug, PartialEq)]
pub struct HsaaRecordFrame {
    pub frame_id: u64,
    pub render_ns: u64,
    pub config_revision: u32,
    pub reference_space_generation: u32,
    pub spatial_revision: u32,
    pub position: [f32; 3],
    /// `[x, y, z, w]`.
    pub orientation: [f32; 4],
    /// Raw rendered width of each eye.
    pub eye_width: u32,
    /// Raw rendered height of each eye.
    pub eye_height: u32,
    /// Target stream width per eye.
    pub stream_eye_width: u32,
    /// Target stream height per eye.
    pub stream_eye_height: u32,
    /// Base unjittered FOV tangents `[left, right, up, down]` for `[left, right]`.
    pub fov_tan: [[f32; 4]; 2],
    pub left_jitter_mode: JitterMode,
    pub left_jitter_data: [f32; 4],
    pub right_jitter_mode: JitterMode,
    pub right_jitter_data: [f32; 4],
    pub vk_shader_gpu_ns: u64,
    pub vaapi_encode_ns: u64,
    pub resample_name: &'static str,
    /// Tightly packed sRGB RGB24 side-by-side (`2 * eye_width * eye_height * 3` bytes).
    pub sbs_rgb: Vec<u8>,
}

/// Recording phase reported to the operator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HsaaRecordPhase {
    Waiting,
    Recording,
    Finished,
    Stopped(String),
}

/// Live snapshot reported by `ctl hsaa-record`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HsaaRecordStatus {
    pub dir: PathBuf,
    pub phase: HsaaRecordPhase,
    pub target_frames: u32,
    pub queued_frames: u32,
    pub written_frames: u32,
    pub skipped_same_pose: u32,
    pub readback_errors: u32,
    pub bytes_written: u64,
}

impl fmt::Display for HsaaRecordStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let phase = match &self.phase {
            HsaaRecordPhase::Waiting => "waiting".to_owned(),
            HsaaRecordPhase::Recording => "recording".to_owned(),
            HsaaRecordPhase::Finished if self.written_frames < self.queued_frames => {
                "writing".to_owned()
            }
            HsaaRecordPhase::Finished => "done".to_owned(),
            HsaaRecordPhase::Stopped(reason) => format!("stopped ({reason})"),
        };
        write!(
            f,
            "HSAA-RECORD {phase}: {}/{} frames written ({} queued, {} skipped same pose) {:.1} MB in {}",
            self.written_frames,
            self.target_frames,
            self.queued_frames,
            self.skipped_same_pose,
            self.bytes_written as f64 / 1e6,
            self.dir.display()
        )
    }
}

/// Owned by the frame-host worker while an HSAA capture is armed or running.
pub struct HsaaRecorder {
    status: Arc<Mutex<HsaaRecordStatus>>,
    tx: Option<SyncSender<HsaaRecordFrame>>,
    writer: Option<JoinHandle<()>>,
    delay: Duration,
    first_seen: Option<Instant>,
    extent: Option<(u32, u32)>,
    last_render_ns: Option<u64>,
    refresh_hz: u32,
}

impl HsaaRecorder {
    /// Creates `request.dir` (must be missing or empty) and spawns the writer thread.
    pub fn start(request: &HsaaRecordRequest, refresh_hz: u32) -> Result<Self, String> {
        request.validate()?;
        prepare_dir(&request.dir).map_err(|e| format!("{}: {e}", request.dir.display()))?;
        let refresh_hz = refresh_hz.max(1);
        let target_frames = request.seconds.saturating_mul(refresh_hz);
        let status = Arc::new(Mutex::new(HsaaRecordStatus {
            dir: request.dir.clone(),
            phase: HsaaRecordPhase::Waiting,
            target_frames,
            queued_frames: 0,
            written_frames: 0,
            skipped_same_pose: 0,
            readback_errors: 0,
            bytes_written: 0,
        }));
        let (tx, rx) = mpsc::sync_channel(HSAA_RECORD_QUEUE);
        let dir = request.dir.clone();
        let writer_status = Arc::clone(&status);
        let writer = thread::Builder::new()
            .name("snailxr-hsaa-record".into())
            .spawn(move || {
                let result = write_recording(&dir, refresh_hz, &rx, &writer_status);
                drop(rx);
                if let Ok(mut status) = writer_status.lock() {
                    if let Err(error) = result {
                        status.phase = S_ERROR(error);
                    }
                    eprintln!("{status}");
                }
            })
            .map_err(|e| format!("HSAA recorder thread: {e}"))?;
        Ok(Self {
            status,
            tx: Some(tx),
            writer: Some(writer),
            delay: Duration::from_secs(u64::from(request.delay_seconds)),
            first_seen: None,
            extent: None,
            last_render_ns: None,
            refresh_hz,
        })
    }

    pub fn status(&self) -> HsaaRecordStatus {
        self.status
            .lock()
            .map_or_else(|poisoned| poisoned.into_inner().clone(), |s| s.clone())
    }

    pub const fn refresh_hz(&self) -> u32 {
        self.refresh_hz
    }

    pub fn wants_frame(&mut self, now: Instant) -> bool {
        if self.tx.is_none() {
            return false;
        }
        let first = *self.first_seen.get_or_insert(now);
        if now.duration_since(first) < self.delay {
            return false;
        }
        let mut status = self.lock();
        if status.phase == HsaaRecordPhase::Waiting {
            status.phase = HsaaRecordPhase::Recording;
            eprintln!(
                "HSAA-RECORD recording {} frames to {}",
                status.target_frames,
                status.dir.display()
            );
        }
        true
    }

    pub fn push(&mut self, frame: HsaaRecordFrame) {
        let Some(tx) = &self.tx else { return };
        let expected_len = frame
            .eye_width
            .checked_mul(2)
            .and_then(|w| w.checked_mul(frame.eye_height))
            .and_then(|px| px.checked_mul(3))
            .map(|n| n as usize);
        if expected_len != Some(frame.sbs_rgb.len())
            || frame.eye_width == 0
            || frame.eye_height == 0
        {
            self.stop("frame buffer does not match its size".into());
            return;
        }
        if self
            .last_render_ns
            .is_some_and(|last| frame.render_ns <= last)
        {
            let mut status = self.lock();
            status.skipped_same_pose = status.skipped_same_pose.saturating_add(1);
            return;
        }
        let extent = (frame.eye_width, frame.eye_height);
        if *self.extent.get_or_insert(extent) != extent {
            self.stop(format!(
                "render eye size changed to {}x{} (keep scale fixed while recording)",
                extent.0, extent.1
            ));
            return;
        }
        let render_ns = frame.render_ns;
        match tx.try_send(frame) {
            Ok(()) => {
                self.last_render_ns = Some(render_ns);
                let done = {
                    let mut status = self.lock();
                    status.queued_frames += 1;
                    status.queued_frames >= status.target_frames
                };
                if done {
                    self.lock().phase = HsaaRecordPhase::Finished;
                    self.tx = None;
                }
            }
            Err(TrySendError::Full(_)) => self.stop("the disk did not keep up".into()),
            Err(TrySendError::Disconnected(_)) => self.tx = None,
        }
    }

    pub fn readback_failed(&mut self, error: &str) {
        self.lock().readback_errors += 1;
        self.stop(format!("GPU eye readback failed: {error}"));
    }

    pub fn stop(&mut self, reason: String) {
        if self.tx.take().is_some() {
            let mut status = self.lock();
            if !matches!(status.phase, HsaaRecordPhase::Finished) {
                status.phase = HsaaRecordPhase::Stopped(reason);
            }
        }
    }

    pub fn is_closed(&self) -> bool {
        self.tx.is_none()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HsaaRecordStatus> {
        self.status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Drop for HsaaRecorder {
    fn drop(&mut self) {
        self.stop("server stopped".into());
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

#[allow(non_snake_case)]
fn S_ERROR(error: io::Error) -> HsaaRecordPhase {
    HsaaRecordPhase::Stopped(format!("write failed: {error}"))
}

fn prepare_dir(dir: &Path) -> io::Result<()> {
    match fs::read_dir(dir) {
        Ok(mut entries) => {
            if entries.next().is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "directory is not empty (choose a new one)",
                ));
            }
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::create_dir_all(dir),
        Err(error) => Err(error),
    }
}

fn normalized(q: [f32; 4]) -> [f32; 4] {
    let n = q.iter().map(|v| v * v).sum::<f32>().sqrt();
    if n.is_finite() && n > 1e-6 {
        q.map(|v| v / n)
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}

fn write_recording(
    dir: &Path,
    refresh_hz: u32,
    rx: &mpsc::Receiver<HsaaRecordFrame>,
    status: &Mutex<HsaaRecordStatus>,
) -> io::Result<()> {
    let mut manifest: Option<BufWriter<File>> = None;
    let mut written = 0_u32;
    while let Ok(frame) = rx.recv() {
        if manifest.is_none() {
            let mut out = BufWriter::new(File::create(dir.join("manifest.txt"))?);
            writeln!(out, "{HSAA_RECORDING_MAGIC}")?;
            writeln!(
                out,
                "# snail-server --hsaa-record: raw rendered SBS stereo eyes (sRGB RGB24, {})",
                frame.resample_name
            )?;
            writeln!(out, "refresh_hz {refresh_hz}")?;
            writeln!(
                out,
                "stream_eye {} {}",
                frame.stream_eye_width, frame.stream_eye_height
            )?;
            for (eye, t) in frame.fov_tan.iter().enumerate() {
                writeln!(
                    out,
                    "eye {eye} {} {} {} {} {} {}",
                    frame.eye_width, frame.eye_height, t[0], t[1], t[2], t[3]
                )?;
            }
            writeln!(
                out,
                "# frame file frame_id render_ns config_rev ref_gen spatial_rev px py pz qx qy qz qw jmode_l jlx jly jlz jlw jmode_r jrx jry jrz jrw vk_shader_ns encode_ns"
            )?;
            manifest = Some(out);
        }
        let out = manifest.as_mut().expect("created above");
        let name = format!("{written:06}.ppm");
        let sbs_w = frame.eye_width * 2;
        let sbs_h = frame.eye_height;
        let mut ppm = BufWriter::new(File::create(dir.join(&name))?);
        let header = format!("P6\n{sbs_w} {sbs_h}\n255\n");
        ppm.write_all(header.as_bytes())?;
        ppm.write_all(&frame.sbs_rgb)?;
        let written_bytes = header.len() as u64 + frame.sbs_rgb.len() as u64;
        ppm.into_inner().map_err(io::IntoInnerError::into_error)?;

        let q = normalized(frame.orientation);
        let p = frame.position;
        let jl = frame.left_jitter_data;
        let jr = frame.right_jitter_data;
        writeln!(
            out,
            "frame {name} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {}",
            frame.frame_id,
            frame.render_ns,
            frame.config_revision,
            frame.reference_space_generation,
            frame.spatial_revision,
            p[0],
            p[1],
            p[2],
            q[0],
            q[1],
            q[2],
            q[3],
            frame.left_jitter_mode.as_str(),
            jl[0],
            jl[1],
            jl[2],
            jl[3],
            frame.right_jitter_mode.as_str(),
            jr[0],
            jr[1],
            jr[2],
            jr[3],
            frame.vk_shader_gpu_ns,
            frame.vaapi_encode_ns,
        )?;
        out.flush()?;
        written += 1;
        if let Ok(mut status) = status.lock() {
            status.written_frames = written;
            status.bytes_written += written_bytes;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FOV: [[f32; 4]; 2] = [[-1.05, 1.0, 1.0, -1.05], [-1.0, 1.05, 1.0, -1.05]];

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("snailxr-hsaarec-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn frame(i: u64, render_ns: u64, eye_w: u32, eye_h: u32) -> HsaaRecordFrame {
        HsaaRecordFrame {
            frame_id: i,
            render_ns,
            config_revision: 1,
            reference_space_generation: 2,
            spatial_revision: 3,
            position: [0.0, 1.7, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
            eye_width: eye_w,
            eye_height: eye_h,
            stream_eye_width: 1600,
            stream_eye_height: 1792,
            fov_tan: FOV,
            left_jitter_mode: JitterMode::Projection,
            left_jitter_data: [0.001, -0.002, 0.0, 0.0],
            right_jitter_mode: JitterMode::Projection,
            right_jitter_data: [0.001, -0.002, 0.0, 0.0],
            vk_shader_gpu_ns: 950_000,
            vaapi_encode_ns: 2_100_000,
            resample_name: "hsaa",
            sbs_rgb: vec![i as u8; (2 * eye_w * eye_h * 3) as usize],
        }
    }

    #[test]
    fn writes_manifest_and_ppm_and_skips_same_pose() {
        let dir = temp_dir("ok");
        let req = HsaaRecordRequest {
            dir: dir.clone(),
            seconds: 1,
            delay_seconds: 0,
        };
        let mut rec = HsaaRecorder::start(&req, 3).unwrap();
        assert_eq!(rec.status().phase, HsaaRecordPhase::Waiting);
        assert!(rec.wants_frame(Instant::now()));
        assert_eq!(rec.status().phase, HsaaRecordPhase::Recording);

        rec.push(frame(1, 100, 8, 6));
        rec.push(frame(2, 100, 8, 6)); // duplicate pose time -> skipped
        rec.push(frame(3, 200, 8, 6));
        rec.push(frame(4, 300, 8, 6));
        assert!(rec.is_closed());
        drop(rec);

        let manifest = fs::read_to_string(dir.join("manifest.txt")).unwrap();
        assert!(manifest.contains("snailxr-hsaa-recording 1"));
        assert!(manifest.contains("refresh_hz 3"));
        assert!(manifest.contains("stream_eye 1600 1792"));
        assert!(manifest.contains("eye 0 8 6 -1.05 1 1 -1.05"));
        let frames: Vec<_> = manifest
            .lines()
            .filter(|l| l.starts_with("frame "))
            .collect();
        assert_eq!(frames.len(), 3);
        assert!(frames[0].contains("projection 0.001 -0.002 0 0"));

        let ppm0 = fs::read(dir.join("000000.ppm")).unwrap();
        assert!(ppm0.starts_with(b"P6\n16 6\n255\n"));
        assert_eq!(ppm0.len(), b"P6\n16 6\n255\n".len() + 16 * 6 * 3);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stops_on_resize_and_validates_bounds() {
        let dir = temp_dir("resize");
        let req = HsaaRecordRequest {
            dir: dir.clone(),
            seconds: 5,
            delay_seconds: 0,
        };
        let mut rec = HsaaRecorder::start(&req, 10).unwrap();
        assert!(rec.wants_frame(Instant::now()));
        rec.push(frame(1, 100, 8, 6));
        rec.push(frame(2, 200, 12, 8));
        assert!(rec.is_closed());
        assert!(matches!(
            rec.status().phase,
            HsaaRecordPhase::Stopped(r) if r.contains("12x8")
        ));
        drop(rec);
        let _ = fs::remove_dir_all(&dir);

        assert!(HsaaRecordRequest {
            dir: temp_dir("b0"),
            seconds: 0,
            delay_seconds: 0,
        }
        .validate()
        .is_err());
        assert!(HsaaRecordRequest {
            dir: temp_dir("b31"),
            seconds: MAX_HSAA_RECORD_SECONDS + 1,
            delay_seconds: 0,
        }
        .validate()
        .is_err());
    }
}
