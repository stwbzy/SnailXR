//! Sound of the wake-up alarm of the headset's sleep mode.
//!
//! It is made here and played by the headset itself, in a stream of its own:
//! the alarm rings with the PC off or the session down. It goes out like the
//! game audio (`AAUDIO_USAGE_GAME`), so the volume of the headset applies.

use std::f32::consts::TAU;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

use snail_protocol::DEFAULT_AUDIO_SAMPLE_RATE_HZ;

use crate::dsp::DOWNLINK_CHANNELS;

/// The melody repeats this often.
pub const CHIME_SECONDS: f32 = 2.4;

/// Notes of one round: when they start, in seconds, and their pitch in hertz.
const NOTES: [(f32, f32); 4] = [(0.0, 659.3), (0.28, 784.0), (0.56, 987.8), (1.12, 1318.5)];

/// The alarm at `seconds` after it started, in `-1.0..=1.0`: four soft bells
/// going up, then a rest.
pub fn chime(seconds: f32) -> f32 {
    let round = seconds.rem_euclid(CHIME_SECONDS);
    let mut sum = 0.0;
    for (start, pitch) in NOTES {
        // A bell outlives its round: the tail of the previous one is added.
        for t in [round - start, round - start + CHIME_SECONDS] {
            if t < 0.0 {
                continue;
            }
            let attack = (t / 0.008).min(1.0);
            let body = (TAU * pitch * t).sin() * (-t * 3.2).exp();
            let shine = (TAU * pitch * 2.76 * t).sin() * (-t * 9.0).exp();
            sum += attack * (0.40 * body + 0.10 * shine);
        }
    }
    sum.clamp(-1.0, 1.0)
}

/// Fills interleaved stereo PCM16 from sample frame `first` on.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn fill(out: &mut [i16], first: u64, volume_percent: u32) {
    let rate = u64::from(DEFAULT_AUDIO_SAMPLE_RATE_HZ);
    let round = (CHIME_SECONDS * DEFAULT_AUDIO_SAMPLE_RATE_HZ as f32) as u64;
    // Loudness goes with the square of the gain, close to how it is heard.
    let gain = (volume_percent.min(100) as f32 / 100.0).powi(2) * f32::from(i16::MAX);
    for (frame, samples) in (first..).zip(out.chunks_exact_mut(usize::from(DOWNLINK_CHANNELS))) {
        // Within the round: a float of the whole night would lose precision.
        let seconds = (frame % round) as f32 / rate as f32;
        samples.fill((chime(seconds) * gain) as i16);
    }
}

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    volume_percent: AtomicU32,
}

/// Plays the alarm until it is stopped or dropped. On other systems than
/// Android it only keeps its state.
#[derive(Default)]
pub struct AlarmPlayer {
    playing: Option<Arc<Shared>>,
}

impl AlarmPlayer {
    /// Starts the alarm, or changes its volume (percent) while it plays.
    pub fn play(&mut self, volume_percent: u8) {
        let volume = u32::from(volume_percent);
        if let Some(shared) = &self.playing {
            shared.volume_percent.store(volume, Ordering::Relaxed);
            return;
        }
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            volume_percent: AtomicU32::new(volume),
        });
        #[cfg(target_os = "android")]
        {
            let shared = shared.clone();
            crate::android::play_generated("snail-alarm", move |out, first| {
                if shared.stop.load(Ordering::Acquire) {
                    return false;
                }
                fill(out, first, shared.volume_percent.load(Ordering::Relaxed));
                true
            });
        }
        self.playing = Some(shared);
    }

    pub fn stop(&mut self) {
        if let Some(shared) = self.playing.take() {
            shared.stop.store(true, Ordering::Release);
        }
    }

    pub const fn is_playing(&self) -> bool {
        self.playing.is_some()
    }
}

impl Drop for AlarmPlayer {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loudness(samples: &[i16]) -> f32 {
        let sum: f64 = samples.iter().map(|s| f64::from(*s).powi(2)).sum();
        (sum / samples.len() as f64).sqrt() as f32
    }

    fn round_at(volume: u32, first: u64) -> Vec<i16> {
        let frames = (CHIME_SECONDS * DEFAULT_AUDIO_SAMPLE_RATE_HZ as f32) as usize;
        let mut out = vec![0_i16; frames * usize::from(DOWNLINK_CHANNELS)];
        fill(&mut out, first, volume);
        out
    }

    #[test]
    fn the_chime_is_heard_never_clips_and_has_no_clicks() {
        let round = round_at(100, 0);
        assert!(loudness(&round) > 2_500.0, "{}", loudness(&round));
        assert!(round.iter().all(|s| s.unsigned_abs() < 32_000));
        // No step between samples, the end of a round included.
        let twice: Vec<i16> = [round.clone(), round_at(100, 0)].concat();
        let left: Vec<i32> = twice.iter().step_by(2).map(|s| i32::from(*s)).collect();
        let jump = left.windows(2).map(|w| (w[1] - w[0]).abs()).max().unwrap();
        assert!(jump < 8_000, "{jump}");
    }

    #[test]
    fn volume_rises_smoothly_and_the_night_does_not_change_the_sound() {
        let volumes: Vec<f32> = [10, 40, 70, 100]
            .map(|volume| loudness(&round_at(volume, 0)))
            .to_vec();
        assert!(
            volumes.windows(2).all(|pair| pair[1] > pair[0] * 1.3),
            "{volumes:?}"
        );
        assert!(volumes[0] > 20.0);
        let round = (CHIME_SECONDS * DEFAULT_AUDIO_SAMPLE_RATE_HZ as f32) as u64;
        assert_eq!(round_at(80, 0), round_at(80, round * 12_000));
    }

    #[test]
    fn playing_again_only_changes_the_volume() {
        let mut player = AlarmPlayer::default();
        assert!(!player.is_playing());
        player.play(10);
        let shared = player.playing.clone().unwrap();
        player.play(60);
        assert!(Arc::ptr_eq(&shared, player.playing.as_ref().unwrap()));
        assert_eq!(shared.volume_percent.load(Ordering::Relaxed), 60);
        player.stop();
        assert!(shared.stop.load(Ordering::Relaxed) && !player.is_playing());
    }
}
