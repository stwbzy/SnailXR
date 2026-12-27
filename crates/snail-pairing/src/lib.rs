#![doc = include_str!("../README.md")]

mod crypto;
mod headset;
mod host;
mod random;
mod sha256;
mod store;

pub use crypto::{
    constant_time_eq, hmac_sha256, CodeKey, Exchange, PairingCode, Secret, CODE_LEN, SECRET_LEN,
    TRANSCRIPT_LEN,
};
pub use headset::{HeadsetExchange, HeadsetIntent, HeadsetOutcome, SessionMaterial};
pub use host::{
    HostEvent, HostReply, IssuedChallenge, PairingError, PairingHost, CODE_LIFETIME, FIRST_LOCKOUT,
    MAX_CODE_ATTEMPTS, MAX_LOCKOUT, MAX_TOTAL_FAILURES, PAIRING_DISABLED_RETRY_SECS,
};
pub use random::{Random, SystemRandom};
pub use sha256::{sha256, Sha256, DIGEST_LEN};
pub use store::{
    format_id, load_or_create_client_id, write_private_atomic, ForgetError, PairedHeadset,
    PairedHeadsets, PairedServer, PairedServers, StoreError, CLIENT_ID_FILE_NAME,
    MAX_HEADSET_NAME_BYTES, MAX_PAIRINGS, PAIRED_HEADSETS_FILE_NAME, PAIRED_SERVERS_FILE_NAME,
};

#[cfg(test)]
mod test_hex {
    pub(crate) fn hex(text: &str) -> Vec<u8> {
        assert_eq!(text.len() % 2, 0);
        (0..text.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
            .collect()
    }
}
