//! Wire enums of the pairing messages (`PAIRING_V1`, RFC-0006).
//!
//! This crate only defines the bytes. The cryptography, the code window and
//! the persisted secrets live in `snail-pairing`.

/// What a [`crate::PairingResponse`] asks the PC to do.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum PairingKind {
    /// Prove possession of the secret stored for this PC.
    Authenticate = 0,
    /// Ask the PC to show a pairing code. The MAC must be all zeros.
    RequestCode = 1,
    /// Prove knowledge of the code shown by the PC.
    SubmitCode = 2,
}

impl PairingKind {
    pub(crate) const fn from_wire(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Authenticate),
            1 => Some(Self::RequestCode),
            2 => Some(Self::SubmitCode),
            _ => None,
        }
    }
}

/// Outcome carried by a [`crate::PairingResult`].
///
/// Only [`Self::Authenticated`] and [`Self::Paired`] keep the session; after
/// any other status the server closes the connection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum PairingStatus {
    /// The stored secret was proven. Carries `server_proof`.
    Authenticated = 0,
    /// The code was right. Carries `server_proof` and `wrapped_secret`.
    Paired = 1,
    /// Unknown headset, wrong secret, or no code is active.
    NotPaired = 2,
    /// The PC is showing a code.
    CodeShown = 3,
    /// The submitted code was wrong.
    WrongCode = 4,
    /// Too many wrong codes. Carries a nonzero `retry_after_secs`.
    Locked = 5,
}

impl PairingStatus {
    pub(crate) const fn from_wire(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Authenticated),
            1 => Some(Self::Paired),
            2 => Some(Self::NotPaired),
            3 => Some(Self::CodeShown),
            4 => Some(Self::WrongCode),
            5 => Some(Self::Locked),
            _ => None,
        }
    }
}
