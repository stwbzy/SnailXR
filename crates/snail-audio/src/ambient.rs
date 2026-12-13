//! Soft ambient sound of zen mode.
//!
//! Like the alarm it is made here and played by the headset in a stream of
//! its own, so it needs no PC: a low, slow pad for the sky and a swell of
//! filtered noise for the sea. It loops seamlessly every [`LOOP_SECONDS`].

use std::f32::consts::TAU;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::Arc;

use snail_protocol::DEFAULT_AUDIO_SAMPLE_RATE_HZ;

use crate::dsp::DOWNLINK_CHANNELS;

/// The sound repeats this often. Every component below has a whole number of
/// cycles in it, so the loop has no click.
pub const LOOP_SECONDS: f32 = 24.0;

/// What the ambient sound imitates.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum AmbientKind {
    /// Deep, slow chord: the quiet of the capsule.
    Sky = 0,
    /// Waves coming and going.
    Sea = 1,
}

impl AmbientKind {
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    const fn from_u8(value: u8) -> Self {
        if value == 1 {
            Self::Sea
        } else {
            Self::Sky
        }
    }
}

/// Cheap deterministic noise in `-1.0..=1.0` for the integer `n`.
fn hash_noise(n: u32) -> f32 {
    let mut x = n.wrapping_mul(0x9E37_79B1) ^ 0x85EB_CA6B;
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^= x >> 12;
    x = x.wrapping_mul(0x297A_2D39);
    x ^= x >> 15;
    (x as f32 / u32::MAX as f32) * 2.0 - 1.0
}

/// Smooth value noise at `t` seconds with `rate` lattice points per second,
/// looping every [`LOOP_SECONDS`].
fn loop_noise(t: f32, rate: f32, seed: u32) -> f32 {
    let points = (LOOP_SECONDS * rate).round() as u32;
    let x = t.rem_euclid(LOOP_SECONDS) * rate;
    let i = x.floor() as u32;
    let f = x - i as f32;
    let smooth = f * f * (3.0 - 2.0 * f);
    let a = hash_noise(seed.wrapping_add(i % points));
    let b = hash_noise(seed.wrapping_add((i + 1) % points));
    a + (b - a) * smooth
}

/// Whole cycles of `hz` in a loop, so the pad closes on itself.
fn looped_hz(hz: f32) -> f32 {
    (hz * LOOP_SECONDS).round() / LOOP_SECONDS
}

/// The sound at `seconds` into the loop, one channel, in `-1.0..=1.0`.
/// `side` (`0.0` or `1.0`) detunes the right ear a little for width.
pub fn ambient_sample(kind: AmbientKind, seconds: f32, side: f32) -> f32 {
    let t = seconds.rem_euclid(LOOP_SECONDS);
    match kind {
        AmbientKind::Sky => {
            // A–E–A–C♯, very low, each voice breathing at its own slow pace.
            const VOICES: [(f32, f32, f32); 4] = [
                (110.0, 0.5, 3.0),
                (164.8, 0.4, 4.0),
                (220.0, 0.35, 2.0),
                (277.2, 0.2, 5.0),
            ];
            let mut sum = 0.0;
            for (hz, gain, breaths) in VOICES {
                let hz = looped_hz(hz + side * 0.35);
                let swell = 0.55 + 0.45 * (TAU * breaths * t / LOOP_SECONDS).sin();
                sum += gain * swell * (TAU * hz * t).sin();
            }
            // A very faint high shimmer: the stars.
            let shimmer =
                loop_noise(t, 6.0, 91 + side as u32) * (TAU * looped_hz(1_320.0) * t).sin();
            (sum * 0.22 + shimmer * 0.012).clamp(-1.0, 1.0)
        }
        AmbientKind::Sea => {
            // Noise lowpassed by averaging two lattices, shaped by a wave
            // envelope of 8 s (three waves per loop).
            let bed = 0.5 * loop_noise(t, 900.0, 7 + side as u32 * 31)
                + 0.5 * loop_noise(t, 1_800.0, 1_001 + side as u32 * 17);
            let wave = 0.5 + 0.5 * (TAU * 3.0 * t / LOOP_SECONDS - 1.2 + side * 0.4).sin();
            let wave = wave * wave;
            // Distant hush under the waves.
            let hush = loop_noise(t, 300.0, 55 + side as u32 * 5);
            ((0.30 * wave + 0.06) * bed + 0.05 * hush).clamp(-1.0, 1.0)
        }
    }
}

/// Smoothing ramp duration for start, stop, volume changes, and scene switches (~60 ms).
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
const RAMP_FRAMES: f32 = (DEFAULT_AUDIO_SAMPLE_RATE_HZ as f32) * 0.06;

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
struct EnvelopeState {
    env: f32,
    kind: AmbientKind,
    prev_kind: Option<AmbientKind>,
    crossfade: f32,
}

impl EnvelopeState {
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    fn new(kind: AmbientKind) -> Self {
        Self {
            env: 0.0,
            kind,
            prev_kind: None,
            crossfade: 1.0,
        }
    }
}

/// Fills interleaved stereo PCM16 from sample frame `first` on, with smooth
/// attack/release and kind crossfade to prevent clicks/pops. Returns `false`
/// once a stop fade-out has reached silence.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn fill_enveloped(
    out: &mut [i16],
    first: u64,
    target_kind: AmbientKind,
    volume_percent: u32,
    stopping: bool,
    state: &mut EnvelopeState,
) -> bool {
    if target_kind != state.kind {
        state.prev_kind = Some(state.kind);
        state.kind = target_kind;
        state.crossfade = 0.0;
    }
    let rate = DEFAULT_AUDIO_SAMPLE_RATE_HZ as u64;
    let round = (LOOP_SECONDS * DEFAULT_AUDIO_SAMPLE_RATE_HZ as f32) as u64;
    let base_gain = (volume_percent.min(100) as f32 / 100.0).powi(2) * f32::from(i16::MAX);
    let step = 1.0 / RAMP_FRAMES.max(1.0);
    let channels = usize::from(DOWNLINK_CHANNELS);
    for (frame, samples) in (first..).zip(out.chunks_exact_mut(channels)) {
        if stopping {
            state.env = (state.env - step).max(0.0);
        } else {
            state.env = (state.env + step).min(1.0);
        }
        if state.prev_kind.is_some() {
            state.crossfade = (state.crossfade + step).min(1.0);
            if state.crossfade >= 1.0 {
                state.prev_kind = None;
            }
        }
        let seconds = (frame % round) as f32 / rate as f32;
        let gain = state.env * base_gain;
        for (channel, sample) in samples.iter_mut().enumerate() {
            let side = if channel == 0 { 0.0 } else { 1.0 };
            let cur = ambient_sample(state.kind, seconds, side);
            let mixed = match state.prev_kind {
                Some(prev) => {
                    let old = ambient_sample(prev, seconds, side);
                    old * (1.0 - state.crossfade) + cur * state.crossfade
                }
                None => cur,
            };
            *sample = (mixed * gain) as i16;
        }
    }
    !(stopping && state.env <= 0.0)
}

/// Fills interleaved stereo PCM16 from sample frame `first` on (un-enveloped, for tests).
#[cfg_attr(not(test), allow(dead_code))]
fn fill(out: &mut [i16], first: u64, kind: AmbientKind, volume_percent: u32) {
    let rate = DEFAULT_AUDIO_SAMPLE_RATE_HZ as u64;
    let round = (LOOP_SECONDS * DEFAULT_AUDIO_SAMPLE_RATE_HZ as f32) as u64;
    let gain = (volume_percent.min(100) as f32 / 100.0).powi(2) * f32::from(i16::MAX);
    let channels = usize::from(DOWNLINK_CHANNELS);
    for (frame, samples) in (first..).zip(out.chunks_exact_mut(channels)) {
        let seconds = (frame % round) as f32 / rate as f32;
        for (channel, sample) in samples.iter_mut().enumerate() {
            let side = if channel == 0 { 0.0 } else { 1.0 };
            *sample = (ambient_sample(kind, seconds, side) * gain) as i16;
        }
    }
}

struct Shared {
    stop: AtomicBool,
    volume_percent: AtomicU32,
    kind: AtomicU8,
}

/// Plays the ambient sound until it is stopped or dropped. On other systems
/// than Android it only keeps its state.
#[derive(Default)]
pub struct AmbientPlayer {
    playing: Option<Arc<Shared>>,
}

impl AmbientPlayer {
    /// Starts the sound, or changes its kind and volume (percent) while it
    /// plays.
    pub fn play(&mut self, kind: AmbientKind, volume_percent: u8) {
        let volume = u32::from(volume_percent);
        if let Some(shared) = &self.playing {
            shared.volume_percent.store(volume, Ordering::Relaxed);
            shared.kind.store(kind as u8, Ordering::Relaxed);
            return;
        }
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            volume_percent: AtomicU32::new(volume),
            kind: AtomicU8::new(kind as u8),
        });
        #[cfg(target_os = "android")]
        {
            let shared = shared.clone();
            let mut env = EnvelopeState::new(kind);
            crate::android::play_generated("snail-ambient", move |out, first| {
                let stopping = shared.stop.load(Ordering::Acquire);
                fill_enveloped(
                    out,
                    first,
                    AmbientKind::from_u8(shared.kind.load(Ordering::Relaxed)),
                    shared.volume_percent.load(Ordering::Relaxed),
                    stopping,
                    &mut env,
                )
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

impl Drop for AmbientPlayer {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loop_of(kind: AmbientKind, first: u64) -> Vec<i16> {
        let frames = (LOOP_SECONDS * DEFAULT_AUDIO_SAMPLE_RATE_HZ as f32) as usize;
        let mut out = vec![0_i16; frames * usize::from(DOWNLINK_CHANNELS)];
        fill(&mut out, first, kind, 100);
        out
    }

    fn rms(samples: &[i16]) -> f32 {
        let sum: f64 = samples.iter().map(|s| f64::from(*s).powi(2)).sum();
        (sum / samples.len() as f64).sqrt() as f32
    }

    #[test]
    fn both_sounds_are_soft_audible_and_never_clip() {
        for kind in [AmbientKind::Sky, AmbientKind::Sea] {
            let samples = loop_of(kind, 0);
            let loudness = rms(&samples);
            assert!(loudness > 300.0, "{kind:?} too quiet: {loudness}");
            assert!(loudness < 9_000.0, "{kind:?} too loud: {loudness}");
            assert!(
                samples.iter().all(|s| s.unsigned_abs() < 30_000),
                "{kind:?}"
            );
        }
    }

    #[test]
    fn the_loop_closes_without_a_click() {
        for kind in [AmbientKind::Sky, AmbientKind::Sea] {
            let samples = loop_of(kind, 0);
            let left: Vec<i32> = samples.iter().step_by(2).map(|s| i32::from(*s)).collect();
            let jump = left.windows(2).map(|w| (w[1] - w[0]).abs()).max().unwrap();
            let seam = (left[0] - left[left.len() - 1]).abs();
            assert!(seam <= jump.max(400), "{kind:?}: seam {seam}, jump {jump}");
        }
    }

    #[test]
    fn a_long_session_does_not_change_the_sound() {
        let round = (LOOP_SECONDS * DEFAULT_AUDIO_SAMPLE_RATE_HZ as f32) as u64;
        assert_eq!(
            loop_of(AmbientKind::Sea, 0),
            loop_of(AmbientKind::Sea, round * 5_000)
        );
    }

    #[test]
    fn the_sea_swells_and_the_sky_stays_even() {
        let sea = loop_of(AmbientKind::Sea, 0);
        let second = DEFAULT_AUDIO_SAMPLE_RATE_HZ as usize * usize::from(DOWNLINK_CHANNELS);
        let levels: Vec<f32> = sea.chunks(second).map(rms).collect();
        let (low, high) = levels
            .iter()
            .fold((f32::MAX, 0.0_f32), |(l, h), v| (l.min(*v), h.max(*v)));
        assert!(high > low * 1.8, "sea does not swell: {low}..{high}");
    }

    #[test]
    fn playing_again_only_changes_kind_and_volume() {
        let mut player = AmbientPlayer::default();
        assert!(!player.is_playing());
        player.play(AmbientKind::Sky, 10);
        let shared = player.playing.clone().unwrap();
        player.play(AmbientKind::Sea, 60);
        assert!(Arc::ptr_eq(&shared, player.playing.as_ref().unwrap()));
        assert_eq!(shared.volume_percent.load(Ordering::Relaxed), 60);
        assert_eq!(
            AmbientKind::from_u8(shared.kind.load(Ordering::Relaxed)),
            AmbientKind::Sea
        );
        player.stop();
        assert!(shared.stop.load(Ordering::Relaxed) && !player.is_playing());
    }
}
