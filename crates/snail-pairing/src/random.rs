//! Injectable randomness.

use std::fs::File;
use std::io::{self, Read};

/// Source of the nonces, codes, secrets and headset identities.
///
/// Applications use [`SystemRandom`]; tests inject a deterministic source.
pub trait Random {
    /// Fills `bytes` completely or fails.
    fn fill(&mut self, bytes: &mut [u8]) -> io::Result<()>;
}

/// The kernel generator, read from `/dev/urandom` (Linux and Android).
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemRandom;

impl Random for SystemRandom {
    fn fill(&mut self, bytes: &mut [u8]) -> io::Result<()> {
        File::open("/dev/urandom")?.read_exact(bytes)
    }
}

pub(crate) fn array<const N: usize>(random: &mut dyn Random) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    random.fill(&mut bytes)?;
    Ok(bytes)
}
