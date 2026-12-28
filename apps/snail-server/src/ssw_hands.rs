//! Hands of the motion fields (RFC-0007 §2.4): the thread that looks for them in the
//! picture.
//!
//! Finding both hands takes a few milliseconds, which the frame thread does not have
//! at the full rate of the game. It hands over the estimate and goes on; this thread
//! finds the hands, encodes the field and publishes it. If it is still busy with the
//! frame before, the frame thread sends the field without hands.

use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::thread::JoinHandle;
use std::time::Instant;

use snail_core::FrameId;
use snail_ssw::{
    ControllerPath, HandField, HandFrames, HandPicture, HandTracker, MotionField, Plane,
};

use crate::ssw_send::{FieldFacts, FieldJob, LiveMotionField, SeenDepth, SswFrame, SswSkip};

/// What the hands of a field are looked for in.
pub struct HandInput {
    /// Both eyes of its frame, as encoded and halved.
    pub halves: [Plane; 2],
    /// Until that frame at least.
    pub path: ControllerPath,
    /// Whether the headset moves panels too.
    pub panels: bool,
}

/// Looks for the hands, field after field.
#[derive(Default)]
struct HandSearch {
    tracker: HandTracker,
    last: Option<(FrameId, HandPicture)>,
}

impl HandSearch {
    fn picture(&mut self, frame: FrameId, seen: &SeenDepth, halves: [Plane; 2]) -> HandPictures {
        let now = HandPicture::from_halves([seen.eyes[0].width, seen.eyes[0].height], halves);
        let before = self.last.replace((frame, now.clone()));
        HandPictures { before, now }
    }

    fn find(
        &mut self,
        pictures: &HandPictures,
        input: &HandInput,
        [previous, current]: [&SswFrame; 2],
        field: &MotionField,
        seen: &SeenDepth,
        anchors: &[bool],
    ) -> Option<HandField> {
        let (id, before) = pictures.before.as_ref()?;
        if *id != previous.frame_id {
            return None;
        }
        let head = |f: &SswFrame| Some((f.position?, f.orientation));
        seen.with_lens(|lens| {
            let frames = HandFrames {
                previous: before,
                current: &pictures.now,
                intrinsics: seen.eyes,
                heads: [head(previous)?, head(current)?],
                ipd_m: seen.ipd_m,
                lens,
            };
            let drawn = [previous.render_ns, current.render_ns];
            let controller = |hand: usize, frame: usize, lag_ms: f32| {
                let lag = (f64::from(lag_ms) * 1e6) as u64;
                input.path.at(hand, drawn[frame].checked_sub(lag)?)
            };
            let depth = &seen.depth;
            if input.panels {
                self.tracker
                    .find_with_panels(&frames, field, depth, anchors, &controller)
            } else {
                self.tracker
                    .find_with_anchors(&frames, depth, Some(anchors), &controller)
            }
        })
    }
}

struct HandPictures {
    before: Option<(FrameId, HandPicture)>,
    now: HandPicture,
}

/// How a field went.
#[derive(Clone, Copy, Debug)]
pub struct HandReport {
    pub result: Result<FieldFacts, SswSkip>,
    pub scene_cut: bool,
    /// Looking for the hands and encoding.
    pub took_ns: u64,
}

/// The thread; it ends when this is dropped.
pub struct HandWorker {
    jobs: Option<SyncSender<(FieldJob, HandInput)>>,
    reports: Receiver<HandReport>,
    thread: Option<JoinHandle<()>>,
}

impl HandWorker {
    /// Starts it; `publish` takes the fields that are ready.
    pub fn start(publish: impl Fn(LiveMotionField) + Send + 'static) -> std::io::Result<Self> {
        let (jobs, inbox) = sync_channel::<(FieldJob, HandInput)>(1);
        let (outbox, reports) = std::sync::mpsc::channel();
        let run = move || {
            let mut search = HandSearch::default();
            while let Ok((job, input)) = inbox.recv() {
                let started = Instant::now();
                let scene_cut = job.scene_cut();
                let pictures = job
                    .depth()
                    .map(|seen| search.picture(job.frame_id(), seen, input.halves.clone()));
                let result = job.build(|frames, field, seen, anchors| {
                    search.find(pictures.as_ref()?, &input, frames, field, seen, anchors)
                });
                let report = HandReport {
                    result: result.as_ref().map(LiveMotionField::facts).map_err(|e| *e),
                    scene_cut,
                    took_ns: u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX),
                };
                if let Ok(field) = result {
                    publish(field);
                }
                if outbox.send(report).is_err() {
                    break;
                }
            }
        };
        let thread = std::thread::Builder::new()
            .name("snail-ssw-hands".into())
            .spawn(run)?;
        Ok(Self {
            jobs: Some(jobs),
            reports,
            thread: Some(thread),
        })
    }

    /// Hands over a field. Gives it back if the thread is busy or gone.
    pub fn send(&self, job: FieldJob, input: HandInput) -> Result<(), Box<FieldJob>> {
        let Some(jobs) = &self.jobs else {
            return Err(Box::new(job));
        };
        jobs.try_send((job, input)).map_err(|error| match error {
            TrySendError::Full((job, _)) | TrySendError::Disconnected((job, _)) => Box::new(job),
        })
    }

    /// The next field that went, without waiting.
    pub fn report(&self) -> Option<HandReport> {
        self.reports.try_recv().ok()
    }
}

impl Drop for HandWorker {
    fn drop(&mut self) {
        self.jobs = None;
        if let Some(thread) = self.thread.take() {
            // A panic there already said so; the stream goes on without hands.
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use snail_ssw::{DepthField, Estimate, EyeIntrinsics, FieldShape, Quat};

    use super::*;
    use crate::ssw_send::SswChain;

    /// Two frames of a wall, with nothing that a controller carries.
    fn job(chain: &mut SswChain, id: u64) -> (FieldJob, HandInput) {
        let shape = FieldShape::covering(2, 640, 720, 16, 2).unwrap();
        let eye = EyeIntrinsics::symmetric(1.0, 320, 360);
        chain.begin(SswFrame {
            frame_id: FrameId::new(id),
            render_ns: id * 14_000_000,
            config_revision: 1,
            reference_space_generation: 1,
            keyframe: false,
            orientation: Quat::IDENTITY,
            position: Some([0.0, 1.6, 0.0]),
        });
        let estimate = Estimate {
            field: MotionField::zeroed(shape),
            scene_cut: false,
            mean_residual: 1.0,
            mean_texture: 1.0,
        };
        let seen = SeenDepth {
            depth: DepthField::from_parts(shape, vec![0.5; shape.blocks()]).unwrap(),
            eyes: [eye; 2],
            ipd_m: 0.064,
            foveation: None,
        };
        let halves = [0, 1].map(|_| Plane::from_fn(160, 180, |x, y| (x * y) as u8).unwrap());
        let path = ControllerPath::default();
        (
            chain
                .prepare(estimate, Some(seen), false, 8_000, 1)
                .unwrap(),
            HandInput {
                halves,
                path,
                panels: true,
            },
        )
    }

    #[test]
    fn the_thread_publishes_every_field_it_takes() {
        let (sent, published) = std::sync::mpsc::channel();
        let worker = HandWorker::start(move |field| sent.send(field).unwrap()).unwrap();
        let mut chain = SswChain::default();
        let _ = chain.begin(SswFrame {
            frame_id: FrameId::new(1),
            render_ns: 14_000_000,
            config_revision: 1,
            reference_space_generation: 1,
            keyframe: false,
            orientation: Quat::IDENTITY,
            position: Some([0.0, 1.6, 0.0]),
        });
        for id in 2..5 {
            let (job, input) = job(&mut chain, id);
            assert!(worker.send(job, input).is_ok());
            let field = published
                .recv_timeout(std::time::Duration::from_secs(20))
                .unwrap();
            assert_eq!(field.frame_id, FrameId::new(id));
            // Without controllers it is the field as it was.
            let facts = field.facts();
            assert!(facts.with_depth && !facts.with_hands);
        }
        // A thread that is behind gives fields back, and nothing waits for it.
        let refused = (5..40).any(|id| {
            let (job, input) = job(&mut chain, id);
            worker
                .send(job, input)
                .is_err_and(|job| job.frame_id() == FrameId::new(id))
        });
        assert!(refused);
        drop(worker);
    }
}
