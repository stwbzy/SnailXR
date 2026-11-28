//! One server connection: answer requests and, while capturing, turn each
//! useful vblank of the chosen CRTC into a frame.

use std::io;
use std::os::unix::fs::MetadataExt;
use std::time::{Duration, Instant};

use snail_local_ipc::{
    BufferInfo, BufferKind, CaptureConn, CaptureEvent, CaptureFrame, CaptureRequest, CaptureStatus,
    OutputInfo, MAX_CAPTURE_OUTPUTS,
};

use crate::drm::{self, Card, PlaneType};
use crate::table::{BufferKey, BufferTable, CursorState, Lookup, Pacer};

/// One display output and the planes that feed it.
#[derive(Clone, Debug)]
pub struct OutputPlanes {
    pub info: OutputInfo,
    /// Index of the CRTC in the card's list (for vblank waits).
    pub pipe: u32,
    pub primary: Option<u32>,
    pub cursor: Option<u32>,
    pub overlays: Vec<u32>,
}

/// Every CRTC with its connector name and planes.
pub fn outputs(card: &mut Card) -> io::Result<Vec<OutputPlanes>> {
    let resources = card.resources()?;
    let mut names = Vec::new();
    for &connector_id in &resources.connectors {
        let Ok(connector) = card.connector(connector_id) else {
            continue;
        };
        if !connector.connected || connector.encoder_id == 0 {
            continue;
        }
        if let Ok(crtc_id) = card.encoder_crtc(connector.encoder_id) {
            names.push((crtc_id, connector.name()));
        }
    }
    let mut planes = Vec::new();
    for plane_id in card.planes()? {
        let plane = card.plane(plane_id)?;
        let properties = card.plane_properties(plane_id)?;
        if let Some(kind) = drm::plane_type(&properties) {
            planes.push((plane, kind));
        }
    }
    let mut outputs = Vec::new();
    for (pipe, &crtc_id) in resources.crtcs.iter().enumerate().take(MAX_CAPTURE_OUTPUTS) {
        let crtc = card.crtc(crtc_id)?;
        let bit = 1_u32 << pipe;
        // A plane bound to this CRTC wins over one that merely could be.
        let pick = |kind: PlaneType| {
            let candidates = || {
                planes
                    .iter()
                    .filter(move |(plane, plane_kind)| {
                        *plane_kind == kind && plane.possible_crtcs & bit != 0
                    })
                    .map(|(plane, _)| plane)
            };
            candidates()
                .find(|plane| plane.crtc_id == crtc_id)
                .or_else(|| candidates().next())
                .map(|plane| plane.id)
        };
        let overlays = planes
            .iter()
            .filter(|(plane, kind)| *kind == PlaneType::Overlay && plane.possible_crtcs & bit != 0)
            .map(|(plane, _)| plane.id)
            .collect();
        let name = names
            .iter()
            .find(|(id, _)| *id == crtc_id)
            .map(|(_, name)| name.clone())
            .unwrap_or_default();
        let mode = crtc.mode;
        outputs.push(OutputPlanes {
            info: OutputInfo {
                crtc_id,
                name,
                active: mode.is_some() && crtc.fb_id != 0,
                width: mode.map_or(0, |mode| mode.width),
                height: mode.map_or(0, |mode| mode.height),
                refresh_millihz: mode.map_or(0, |mode| mode.refresh_millihz),
            },
            pipe: pipe as u32,
            primary: pick(PlaneType::Primary),
            cursor: pick(PlaneType::Cursor),
            overlays,
        });
    }
    Ok(outputs)
}

/// Counters printed when a connection ends.
#[derive(Clone, Copy, Debug, Default)]
pub struct CaptureReport {
    pub vblanks: u64,
    pub frames: u64,
    pub registrations: u64,
    pub unregistrations: u64,
    pub skipped_vblanks: u64,
}

struct TimerPacing {
    period: Duration,
    next_tick: Instant,
}

fn timer_period(refresh_millihz: u32, max_fps: u16) -> Duration {
    let cap_millihz = u32::from(max_fps).saturating_mul(1_000);
    let effective_millihz = match (refresh_millihz, cap_millihz) {
        (0, 0) => 60_000,
        (r, 0) => r,
        (0, c) => c,
        (r, c) => r.min(c),
    }
    .max(1_000);
    Duration::from_nanos(1_000_000_000_000_u64 / u64::from(effective_millihz))
}

struct Capturing {
    output: OutputPlanes,
    max_fps: u16,
    pacer: Pacer,
    table: BufferTable,
    sequence: u64,
    frame_buffer: Option<u64>,
    /// Registered cursor buffer and the `fb_id` it came from.
    cursor_buffer: Option<(u32, u64)>,
    source: [u32; 4],
    /// Last status sent while not producing frames (sent once).
    idle_status: Option<CaptureStatus>,
    /// Monotonic-timer fallback when the DRM driver does not support
    /// `DRM_IOCTL_WAIT_VBLANK` (e.g. `nvidia-drm` returning `EOPNOTSUPP`).
    timer_pacing: Option<TimerPacing>,
}

/// Serves one connection until the server leaves.
pub fn serve(card: &mut Card, conn: &CaptureConn) -> io::Result<CaptureReport> {
    let mut report = CaptureReport::default();
    let mut capturing: Option<Capturing> = None;
    loop {
        let wait_ms = if capturing.is_some() { 0 } else { 1_000 };
        if conn.poll_readable(wait_ms) {
            match conn.recv_request(true) {
                Ok(None) => return Ok(report),
                Ok(Some(request)) => handle(card, conn, request, &mut capturing)?,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error),
            }
        }
        if let Some(state) = capturing.as_mut() {
            if let Err(status) = step(card, conn, state, &mut report)? {
                eprintln!("snail-capture: capture stopped: {status:?}");
                conn.send(&CaptureEvent::Status(status))?;
                capturing = None;
            }
        }
    }
}

fn handle(
    card: &mut Card,
    conn: &CaptureConn,
    request: CaptureRequest,
    capturing: &mut Option<Capturing>,
) -> io::Result<()> {
    match request {
        CaptureRequest::ListOutputs => {
            let outputs = outputs(card)?;
            let count = outputs.len() as u8;
            for (index, output) in outputs.into_iter().enumerate() {
                conn.send(&CaptureEvent::Output {
                    index: index as u8,
                    count,
                    info: output.info,
                })?;
            }
            conn.send(&CaptureEvent::OutputsDone { count })
        }
        CaptureRequest::Start { crtc_id, max_fps } => {
            let outputs = outputs(card)?;
            let Some(output) = outputs.into_iter().find(|o| o.info.crtc_id == crtc_id) else {
                return conn.send(&CaptureEvent::Status(CaptureStatus::UnknownCrtc));
            };
            eprintln!(
                "snail-capture: capturing {} (CRTC {crtc_id}) {}x{} max_fps={max_fps}",
                if output.info.name.is_empty() {
                    "?"
                } else {
                    &output.info.name
                },
                output.info.width,
                output.info.height
            );
            // A new start re-registers everything with the server.
            *capturing = Some(Capturing {
                output,
                max_fps,
                pacer: Pacer::new(max_fps),
                table: BufferTable::default(),
                sequence: 0,
                frame_buffer: None,
                cursor_buffer: None,
                source: [0; 4],
                idle_status: None,
                timer_pacing: None,
            });
            Ok(())
        }
        CaptureRequest::Stop => {
            *capturing = None;
            conn.send(&CaptureEvent::Status(CaptureStatus::Stopped))
        }
    }
}

/// Waits for the next vblank and maybe sends a frame. `Ok(Err(status))`
/// ends the capture with that status.
fn step(
    card: &mut Card,
    conn: &CaptureConn,
    state: &mut Capturing,
    report: &mut CaptureReport,
) -> io::Result<Result<(), CaptureStatus>> {
    let vblank = if let Some(timer) = state.timer_pacing.as_mut() {
        let now = Instant::now();
        if let Some(remaining) = timer.next_tick.checked_duration_since(now) {
            std::thread::sleep(remaining);
        }
        let after = Instant::now();
        timer.next_tick = (timer.next_tick + timer.period).max(after);
        drm::Vblank {
            time_ns: drm::monotonic_ns(),
        }
    } else {
        match card.wait_vblank(state.output.pipe) {
            Ok(vblank) => vblank,
            Err(error) if error.raw_os_error() == Some(libc::EOPNOTSUPP) => {
                let period = timer_period(state.output.info.refresh_millihz, state.max_fps);
                eprintln!(
                    "snail-capture: DRM vblank unsupported ({error}); falling back to {:.1} Hz timer pacing",
                    1e9 / period.as_nanos() as f64
                );
                state.timer_pacing = Some(TimerPacing {
                    period,
                    next_tick: Instant::now() + period,
                });
                drm::Vblank {
                    time_ns: drm::monotonic_ns(),
                }
            }
            Err(error) => {
                // The CRTC is off (DPMS) or gone: wait and look again.
                idle(conn, state, CaptureStatus::CrtcInactive)?;
                if error.raw_os_error() != Some(libc::EINVAL) {
                    eprintln!("snail-capture: vblank wait failed: {error}");
                }
                std::thread::sleep(Duration::from_millis(200));
                return Ok(Ok(()));
            }
        }
    };
    report.vblanks += 1;
    if !state.pacer.rate_allows(vblank.time_ns) {
        report.skipped_vblanks += 1;
        return Ok(Ok(()));
    }
    let Some(primary_id) = state.output.primary else {
        return Ok(Err(CaptureStatus::CrtcInactive));
    };
    let primary = card.plane(primary_id).map_err(device)?;
    if primary.fb_id == 0 || primary.crtc_id != state.output.info.crtc_id {
        idle(conn, state, CaptureStatus::CrtcInactive)?;
        return Ok(Ok(()));
    }
    let cursor = cursor_state(card, state.output.cursor, state.output.info.crtc_id)?;
    let Some(decision) = state.pacer.decide(primary.fb_id, cursor) else {
        report.skipped_vblanks += 1;
        return Ok(Ok(()));
    };

    if decision.content_changed() || state.frame_buffer.is_none() {
        let fb = match card.framebuffer(primary.fb_id) {
            Ok(fb) => fb,
            // The compositor can destroy a framebuffer between GETPLANE and GETFB2.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                report.skipped_vblanks += 1;
                return Ok(Ok(()));
            }
            Err(error) => return Err(device(error)),
        };
        match register(card, conn, state, report, &fb, BufferKind::Frame)? {
            Ok(buffer_id) => state.frame_buffer = Some(buffer_id),
            Err(status) => return Ok(Err(status)),
        }
        let properties = card.plane_properties(primary_id).map_err(device)?;
        // SRC_* are 16.16 fixed point.
        let source = |name: &str, fallback: u32| {
            drm::property(&properties, name).map_or(fallback, |value| (value >> 16) as u32)
        };
        state.source = [
            source("SRC_X", 0),
            source("SRC_Y", 0),
            source("SRC_W", fb.width),
            source("SRC_H", fb.height),
        ];
    }
    // A moving cursor only changes position: export its buffer only when
    // the cursor image (framebuffer) changes.
    let cursor_image_changed = state.cursor_buffer.map(|(fb_id, _)| fb_id) != Some(cursor.fb_id);
    if decision.cursor_changed() && cursor_image_changed {
        state.cursor_buffer = if cursor.fb_id == 0 {
            None
        } else {
            let fb = match card.framebuffer(cursor.fb_id) {
                Ok(fb) => fb,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    report.skipped_vblanks += 1;
                    return Ok(Ok(()));
                }
                Err(error) => return Err(device(error)),
            };
            match register(card, conn, state, report, &fb, BufferKind::Cursor)? {
                Ok(buffer_id) => Some((cursor.fb_id, buffer_id)),
                Err(status) => return Ok(Err(status)),
            }
        };
    }
    let hidden_overlays = state
        .output
        .overlays
        .iter()
        .filter(|&&id| {
            card.plane(id)
                .is_ok_and(|plane| plane.crtc_id == state.output.info.crtc_id && plane.fb_id != 0)
        })
        .count() as u8;

    state.sequence += 1;
    let frame = CaptureFrame {
        sequence: state.sequence,
        crtc_id: state.output.info.crtc_id,
        buffer_id: state.frame_buffer.unwrap_or(0),
        vblank_ns: vblank.time_ns,
        skipped_vblanks: decision.skipped,
        source: state.source,
        cursor_buffer_id: state.cursor_buffer.map_or(0, |(_, buffer_id)| buffer_id),
        cursor_position: [cursor.x, cursor.y],
        hidden_overlays,
        flags: decision.flags,
    };
    conn.send(&CaptureEvent::Frame(frame))?;
    state.pacer.sent(vblank.time_ns, primary.fb_id, cursor);
    state.idle_status = None;
    report.frames += 1;
    Ok(Ok(()))
}

fn device(error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("DRM: {error}"))
}

fn idle(conn: &CaptureConn, state: &mut Capturing, status: CaptureStatus) -> io::Result<()> {
    if state.idle_status != Some(status) {
        state.idle_status = Some(status);
        state.pacer.reset();
        conn.send(&CaptureEvent::Status(status))?;
    }
    Ok(())
}

fn cursor_state(card: &mut Card, cursor: Option<u32>, crtc_id: u32) -> io::Result<CursorState> {
    let hidden = CursorState {
        fb_id: 0,
        x: 0,
        y: 0,
    };
    let Some(cursor_id) = cursor else {
        return Ok(hidden);
    };
    let plane = card.plane(cursor_id).map_err(device)?;
    if plane.fb_id == 0 || plane.crtc_id != crtc_id {
        return Ok(hidden);
    }
    let properties = card.plane_properties(cursor_id).map_err(device)?;
    // CRTC_X/CRTC_Y are signed (a cursor can hang off the left edge) and are
    // only exposed when DRM_CLIENT_CAP_ATOMIC is active. If either is missing,
    // hide the hardware cursor rather than pinning a ghost copy at (0, 0).
    let (Some(x), Some(y)) = (
        drm::property(&properties, "CRTC_X"),
        drm::property(&properties, "CRTC_Y"),
    ) else {
        return Ok(hidden);
    };
    Ok(CursorState {
        fb_id: plane.fb_id,
        x: x as i64 as i32,
        y: y as i64 as i32,
    })
}

/// Exports `fb` and registers it with the server unless it already has it.
/// Every handle `GETFB2` gave is closed again before returning.
fn register(
    card: &Card,
    conn: &CaptureConn,
    state: &mut Capturing,
    report: &mut CaptureReport,
    fb: &drm::Framebuffer,
    kind: BufferKind,
) -> io::Result<Result<u64, CaptureStatus>> {
    let handles = fb.distinct_handles();
    let result = register_handles(card, conn, state, report, fb, kind);
    for handle in handles {
        card.close_handle(handle);
    }
    result
}

fn register_handles(
    card: &Card,
    conn: &CaptureConn,
    state: &mut Capturing,
    report: &mut CaptureReport,
    fb: &drm::Framebuffer,
    kind: BufferKind,
) -> io::Result<Result<u64, CaptureStatus>> {
    if !fb.has_handles() {
        return Ok(Err(CaptureStatus::NotPrivileged));
    }
    let Some(handle) = fb.single_handle() else {
        return Ok(Err(CaptureStatus::UnsupportedFramebuffer));
    };
    let fd = card.export(handle).map_err(device)?;
    let file = std::fs::File::from(fd);
    let metadata = file.metadata()?;
    let key = BufferKey {
        device: metadata.dev(),
        inode: metadata.ino(),
        format: fb.format,
        modifier: fb.modifier,
        width: fb.width,
        height: fb.height,
        pitch: fb.pitches[0],
    };
    let (buffer_id, evicted) = match state.table.lookup(key, kind) {
        Lookup::Known(buffer_id) => return Ok(Ok(buffer_id)),
        Lookup::New { buffer_id, evicted } => (buffer_id, evicted),
    };
    if let Some(evicted) = evicted {
        conn.send(&CaptureEvent::Unregister { buffer_id: evicted })?;
        report.unregistrations += 1;
    }
    let size = dmabuf_size(&file);
    let plane_count = fb.plane_count();
    let mut offsets = [0; 4];
    let mut pitches = [0; 4];
    let planes = usize::from(plane_count);
    offsets[..planes].copy_from_slice(&fb.offsets[..planes]);
    pitches[..planes].copy_from_slice(&fb.pitches[..planes]);
    let info = BufferInfo {
        buffer_id,
        kind,
        width: fb.width,
        height: fb.height,
        drm_format: fb.format,
        modifier: fb.modifier,
        plane_count,
        offsets,
        pitches,
        size,
    };
    let started = Instant::now();
    if let Err(error) = conn.send(&CaptureEvent::Register {
        info,
        fd: file.into(),
    }) {
        state.table.forget(buffer_id);
        return Err(error);
    }
    report.registrations += 1;
    eprintln!(
        "snail-capture: registered {kind:?} buffer {buffer_id}: {}x{} {} modifier={:#x} planes={plane_count} size={size} ({} µs)",
        fb.width,
        fb.height,
        drm::fourcc(fb.format),
        fb.modifier,
        started.elapsed().as_micros()
    );
    Ok(Ok(buffer_id))
}

/// DMA-BUFs report their size through `lseek(SEEK_END)`.
fn dmabuf_size(file: &std::fs::File) -> u64 {
    use std::io::{Seek, SeekFrom};
    let mut file = file;
    let size = file.seek(SeekFrom::End(0)).unwrap_or(0);
    let _ = file.seek(SeekFrom::Start(0));
    size
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timer_period_caps_to_monitor_and_max_fps() {
        assert_eq!(timer_period(60_000, 60), Duration::from_nanos(16_666_666));
        assert_eq!(timer_period(144_000, 60), Duration::from_nanos(16_666_666));
        assert_eq!(timer_period(60_000, 90), Duration::from_nanos(16_666_666));
        assert_eq!(timer_period(0, 72), Duration::from_nanos(13_888_888));
        assert_eq!(timer_period(0, 0), Duration::from_nanos(16_666_666));
    }
}
