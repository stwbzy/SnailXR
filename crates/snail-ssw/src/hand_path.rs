//! Where the controllers were a moment ago. The PC and the headset keep the same
//! samples, so both see the hands move alike.

use std::collections::VecDeque;

use crate::hands::{between, Rigid};

/// Poses kept: half a second on screen and what the game and the network take, at
/// 120 Hz.
const PATH_LEN: usize = 96;
/// Longest hole between two poses that is filled in.
const MAX_GAP_NS: u64 = 60_000_000;

/// Where the controllers were, by headset time.
#[derive(Clone, Debug, Default)]
pub struct ControllerPath {
    samples: VecDeque<(u64, [Option<Rigid>; 2])>,
}

impl ControllerPath {
    /// Adds the poses of `time_ns`; one already there is replaced.
    pub fn push(&mut self, time_ns: u64, hands: [Option<Rigid>; 2]) {
        while self
            .samples
            .back()
            .is_some_and(|(last, _)| *last >= time_ns)
        {
            self.samples.pop_back();
        }
        if self.samples.len() == PATH_LEN {
            self.samples.pop_front();
        }
        self.samples.push_back((time_ns, hands));
    }

    /// Forgets it: the space changed.
    pub fn clear(&mut self) {
        self.samples.clear();
    }

    /// Pose of a controller at `time_ns`, between the samples around.
    pub fn at(&self, hand: usize, time_ns: u64) -> Option<Rigid> {
        let next = self.samples.partition_point(|(time, _)| *time < time_ns);
        let (after, to) = self.samples.get(next)?;
        if *after == time_ns {
            return to[hand];
        }
        let (before, from) = self.samples.get(next.checked_sub(1)?)?;
        let gap = after - before;
        if gap > MAX_GAP_NS {
            return None;
        }
        between(
            from[hand]?,
            to[hand]?,
            (time_ns - before) as f32 / gap as f32,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::Quat;

    fn grip(x: f32) -> Option<Rigid> {
        Some(([x, 1.0, -0.4], Quat::IDENTITY))
    }

    #[test]
    fn the_path_fills_in_between_samples_only() {
        let mut path = ControllerPath::default();
        for (ms, x) in [(100, 0.0), (110, 0.1), (120, 0.3)] {
            path.push(ms * 1_000_000, [grip(x), None]);
        }
        let x = |ms: f32| {
            path.at(0, (ms * 1e6) as u64)
                .map(|(at, _)| (at[0] * 1_000.0).round())
        };
        assert_eq!(x(100.0), Some(0.0));
        assert_eq!(x(105.0), Some(50.0));
        assert_eq!(x(115.0), Some(200.0));
        assert_eq!(x(120.0), Some(300.0));
        assert_eq!((x(99.0), x(121.0)), (None, None), "never a guess");
        assert!(path.at(1, 105_000_000).is_none(), "no controller");
    }

    #[test]
    fn the_path_has_no_long_holes_and_stays_short() {
        let mut path = ControllerPath::default();
        path.push(0, [grip(0.0); 2]);
        path.push(MAX_GAP_NS + 1, [grip(1.0); 2]);
        assert!(path.at(0, MAX_GAP_NS / 2).is_none());
        // The same time again: the last one counts.
        path.push(MAX_GAP_NS + 1, [grip(2.0); 2]);
        assert_eq!(path.at(0, MAX_GAP_NS + 1), grip(2.0));
        for i in 0..200 {
            path.push(MAX_GAP_NS + 2 + i, [grip(0.0); 2]);
        }
        assert_eq!(path.samples.len(), PATH_LEN);
        path.clear();
        assert!(path.at(0, MAX_GAP_NS + 9).is_none());
    }
}
