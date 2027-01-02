//! Sends each audio packet twice while the network loses packets.
//!
//! A sound packet holds 5 ms and travels alone: the headset can only cover a
//! lost one with the end of the one before, and a few every second sound
//! muddy. The copy leaves with the next packet. The headset keeps 15 ms of
//! sound and ignores repeats, so this needs no new protocol and no delay.

use std::time::{Duration, Instant};

/// Video packets lost, per mille, that turn the copies on.
const LOSS_ON_PERMILLE: u16 = 3;
/// They go on this long after the last loss.
const HOLD: Duration = Duration::from_secs(5);

/// `SNAILXR_AUDIO_REPEAT=off` sends every packet once, for comparisons.
pub(crate) fn enabled_from_env() -> bool {
    !matches!(
        std::env::var("SNAILXR_AUDIO_REPEAT")
            .as_deref()
            .map(str::trim),
        Ok("0" | "off" | "false" | "no")
    )
}

#[derive(Debug, Default)]
pub(crate) struct AudioRepeat {
    /// The packet before this one, as it was sent.
    previous: Vec<u8>,
    until: Option<Instant>,
    copies: u64,
}

impl AudioRepeat {
    /// Takes the smoothed loss of the video packets, which share the way.
    pub fn observe(&mut self, loss_permille: u16, now: Instant) {
        if loss_permille >= LOSS_ON_PERMILLE {
            self.until = Some(now + HOLD);
        }
    }

    /// `datagram` has just been sent: returns the one to send again, if any.
    /// A full network gets no copies.
    pub fn after(&mut self, datagram: &[u8], full: bool, now: Instant) -> Option<Vec<u8>> {
        let previous = std::mem::replace(&mut self.previous, datagram.to_vec());
        let on = !full && self.until.is_some_and(|until| now < until);
        (on && !previous.is_empty()).then(|| {
            self.copies += 1;
            previous
        })
    }

    pub fn copies(&self) -> u64 {
        self.copies
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snail_audio::AudioJitterBuffer;
    use snail_protocol::{Sequence, StreamId};

    #[test]
    fn copies_only_with_loss_and_room() {
        let (mut repeat, now) = (AudioRepeat::default(), Instant::now());
        assert_eq!(repeat.after(&[1], false, now), None);
        repeat.observe(LOSS_ON_PERMILLE - 1, now);
        assert_eq!(repeat.after(&[2], false, now), None);
        repeat.observe(LOSS_ON_PERMILLE, now);
        assert_eq!(repeat.after(&[3], false, now), Some(vec![2]));
        assert_eq!(repeat.after(&[4], true, now), None, "full");
        assert_eq!(repeat.after(&[5], false, now + HOLD), None, "long ago");
        assert_eq!(repeat.copies(), 1);
    }

    /// Gaps covered by the real buffer of the headset in one minute.
    fn gaps(loss_permille: u64, copies: bool) -> u64 {
        let (mut repeat, now) = (AudioRepeat::default(), Instant::now());
        if copies {
            repeat.observe(1_000, now);
        }
        let mut buffer = AudioJitterBuffer::new(2, 3);
        let (pcm, mut out) = ([1_u8; 960], [0_i16; 480]);
        let mut seed = 1_u64;
        let mut arrives = || {
            // xorshift64*
            seed ^= seed >> 12;
            seed ^= seed << 25;
            seed ^= seed >> 27;
            seed.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 33 > (loss_permille << 31) / 1_000
        };
        for n in 0_u32..12_000 {
            let copy = repeat.after(&n.to_le_bytes(), false, now);
            let copy = copy.map(|bytes| u32::from_le_bytes(bytes.try_into().unwrap()));
            for sequence in std::iter::once(n).chain(copy) {
                if arrives() {
                    let stream = StreamId::new(1).unwrap();
                    buffer.push_raw(stream, Sequence::new(sequence), 2, 240, &pcm);
                }
            }
            buffer.pop_exact_frame_i16(&mut out);
        }
        buffer.stats().plc_frames
    }

    #[test]
    fn the_copies_fill_almost_every_gap() {
        for loss_permille in [10, 20, 50] {
            let (once, twice) = (gaps(loss_permille, false), gaps(loss_permille, true));
            println!("{loss_permille} per mille: {once} gaps a minute, {twice} with copies");
            assert!(once > 12 * loss_permille * 7 / 10, "{once}");
            assert!(twice * 10 <= once, "{twice} of {once}");
        }
    }
}
