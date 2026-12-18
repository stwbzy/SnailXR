//! A body guessed from the head alone, for when Meta gives none.
//!
//! A frozen body can follow the head ([`crate::HeadAnchor`]) but not change
//! posture. Behind the system menu the user may well kneel, lie down or get
//! up, and the head is all there is: exactly what [`BodyEstimator`] works
//! with. It runs next to the frozen body and takes over where bending the
//! frozen legs is not enough.

use crate::anchor::{neck, EYES_TO_NECK, FLOOR_M};
use crate::calibration::Calibration;
use crate::config::{BodyConfig, TrackerRole, TrackerSet};
use crate::estimator::{BodyEstimator, BodyFrame};
use crate::input::BodyInput;
use crate::math::{smoothstep, Quat, Transform, Vec3};
use crate::meta::MetaSkeleton;
use crate::posture::Posture;
use crate::skeleton::BodyProportions;

/// Height of the ankle joint over the floor.
const ANKLE_M: f32 = 0.08;
/// The estimator waits before it believes a posture (0.5 s for lying), which
/// in VRChat looked slow (2026-12-18). Its clock runs this much faster: lying
/// down settles in 0.2 s instead of 0.8.
const PACE: f64 = 2.0;
/// Who gets up stands on its feet, and steps at twice their speed look like
/// dancing: between these shares of the standing height the clock goes back
/// to normal.
const UPRIGHT: (f32, f32) = (0.60, 0.75);

/// Off the floor, this share of how far the head looks down reaches the
/// estimator. On 2026-12-18 it took looking at the floor for crouching still,
/// the hips 38 cm behind the neck where Meta has 8 to 16, and, crouching or
/// getting up, for lying face down with the feet a metre behind.
const GAZE: f32 = 0.3;
/// Between these shares of the standing height the eyes leave the floor.
const OFF_FLOOR: (f32, f32) = (0.27, 0.40);

/// See the module documentation.
#[derive(Clone, Debug)]
pub struct BodyGuess {
    estimator: BodyEstimator,
    /// From the trackers of the estimator to the ones of Meta: both give the
    /// same T-pose, with their own proportions.
    fit: Vec<(TrackerRole, Transform)>,
    /// From the space the estimator began in to the current one.
    space: Transform,
    frame: Option<BodyFrame>,
    /// Time of the last head, and the clock of the estimator, seconds.
    last_ns: Option<u64>,
    clock_s: f64,
    /// The user has been low: from then on its feet show when they stand.
    been_low: bool,
}

impl BodyGuess {
    /// For the user of `skeleton` with the eyes at `head`; `None` if nobody
    /// has those proportions. Meta learns the height as the user stands up,
    /// so a head higher than the skeleton knows better.
    pub fn new(skeleton: &MetaSkeleton, head: &Transform) -> Option<Self> {
        let set = TrackerSet::Eight;
        let mut meta = skeleton.t_pose(set);
        let foot = meta.iter().find(|t| t.role == TrackerRole::LeftFoot)?;
        let ankles = -foot.pose.position.y;
        let eyes = head.position.y.max(ankles + ANKLE_M);
        let scale = (eyes - ANKLE_M) / ankles.max(0.1);
        for t in &mut meta {
            t.pose.position = t.pose.position * scale;
        }
        let height = BodyProportions::height_from_eye_height(eyes);
        let mut estimator = BodyEstimator::new(BodyConfig {
            trackers: set,
            user_height_m: Some(height),
            ..BodyConfig::default()
        })
        .ok()?;
        estimator.set_calibration(Calibration::assumed(height, 0.0, 0.0));
        let fit = estimator
            .t_pose()
            .iter()
            .filter_map(|own| {
                let meta = meta.iter().find(|t| t.role == own.role)?;
                Some((own.role, own.pose.inverse() * meta.pose))
            })
            .collect();
        Some(Self {
            estimator,
            fit,
            space: Transform::IDENTITY,
            frame: None,
            last_ns: None,
            clock_s: 0.0,
            been_low: false,
        })
    }

    /// The head at `time_ns`; the same sample twice changes nothing.
    pub fn follow(&mut self, head: &Transform, time_ns: u64) {
        let head = self.space.inverse() * *head;
        let passed = time_ns.saturating_sub(self.last_ns.unwrap_or(time_ns));
        self.last_ns = Some(self.last_ns.map_or(time_ns, |last| last.max(time_ns)));
        self.clock_s += passed as f64 * 1e-9 * self.pace();
        let input = BodyInput::head_only(self.clock_s, self.level_gaze(&head));
        self.frame = self.estimator.update(&input).frame;
        self.been_low |= self.height() < UPRIGHT.0;
    }

    /// The head looking down less, on the same neck, if it is off the floor.
    fn level_gaze(&self, head: &Transform) -> Transform {
        let Some(calibration) = self.estimator.calibration() else {
            return *head;
        };
        let down = (-head.rotation.forward().y).clamp(0.0, 1.0).asin();
        // The eyes of who looks down are lower than their height.
        let eyes = neck(head).y - EYES_TO_NECK.y - calibration.floor_y;
        let (from, to) = OFF_FLOOR;
        let up = smoothstep((eyes / calibration.eye_height() - from) / (to - from));
        let raise = Quat::from_axis_angle(Vec3::RIGHT, down * (1.0 - GAZE) * up);
        let rotation = (head.rotation * raise).normalize();
        let neck = calibration.proportions.eye_to_c1;
        Transform::new(head.transform_point(neck) - rotation.rotate(neck), rotation)
    }

    /// Height of the head, of the standing one.
    fn height(&self) -> f32 {
        let frame = self.frame.as_ref();
        frame.map_or(1.0, |f| f.posture.height_ratio)
    }

    fn pace(&self) -> f64 {
        if !self.been_low {
            return PACE;
        }
        let (from, to) = UPRIGHT;
        let up = smoothstep((self.height() - from) / (to - from));
        PACE + (1.0 - PACE) * f64::from(up)
    }

    /// `space` carries the old reference space into the new one.
    pub fn change_space(&mut self, space: &Transform) {
        self.space = *space * self.space;
    }

    pub fn pose(&self, role: TrackerRole) -> Option<Transform> {
        let own = self.frame.as_ref()?.tracker(role)?;
        let (_, fit) = self.fit.iter().find(|(r, _)| *r == role)?;
        let mut pose = self.space * own.pose * *fit;
        let floor = match role {
            TrackerRole::LeftFoot | TrackerRole::RightFoot => ANKLE_M,
            _ => FLOOR_M,
        };
        pose.position.y = pose.position.y.max(floor);
        Some(pose)
    }

    /// How much it is lying, `0..=1`.
    pub fn lying(&self) -> f32 {
        let frame = self.frame.as_ref();
        frame.map_or(0.0, |f| f.posture.weight(Posture::Lying))
    }
}
