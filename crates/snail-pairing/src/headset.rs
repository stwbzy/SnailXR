//! Headset side: one response per challenge and verification of the result.

use std::io;
use std::time::Duration;

use snail_core::SessionId;
use snail_protocol::{
    PairingChallenge, PairingKind, PairingResponse, PairingResult, PairingStatus, Sequence,
};

use crate::crypto::{constant_time_eq, CodeKey, Exchange, PairingCode, Secret};
use crate::random::{self, Random};

/// What the headset wants from this connection.
#[derive(Clone, Copy, Debug)]
pub enum HeadsetIntent {
    /// Use the secret stored for `PairingChallenge::server_id`.
    Authenticate(Secret),
    /// Make the PC show a code.
    ///
    /// Send it only after the user asks: never from a reconnection loop.
    RequestCode,
    /// Pair with the code the user typed.
    SubmitCode(PairingCode),
}

/// Verified meaning of a [`PairingResult`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HeadsetOutcome {
    /// The PC proved the stored secret. The session continues.
    Authenticated,
    /// Pairing succeeded: save `secret`. The session continues.
    Paired {
        /// New secret for this PC.
        secret: Secret,
    },
    /// The PC does not accept this headset, or no code is active. Offer to
    /// pair; keep any stored secret until a new pairing succeeds.
    NotPaired,
    /// The PC shows a code: ask the user for it and reconnect.
    CodeShown,
    /// Ask for the code again.
    WrongCode,
    /// Wait before trying again.
    Locked {
        /// Time left, as reported by the PC (unauthenticated).
        retry_after: Duration,
    },
    /// The PC failed to prove what it claims, or answered something that does
    /// not fit the request. Drop the connection and store nothing.
    UntrustedServer,
}

impl HeadsetOutcome {
    /// Whether the session continues on this connection.
    pub const fn grants_session(&self) -> bool {
        matches!(self, Self::Authenticated | Self::Paired { .. })
    }
}

/// Transcript and secret material produced by a successful pairing exchange,
/// used to derive `TRANSPORT_AEAD_V1` directional session keys (`v0.31`).
#[derive(Clone, Copy, Debug)]
pub struct SessionMaterial {
    /// Long-term shared secret for this headset-PC pair.
    pub secret: Secret,
    /// Stable 16-byte server identifier from `PairingChallenge`.
    pub server_id: [u8; 16],
    /// Stable 16-byte headset identifier from `PairingResponse`.
    pub client_id: [u8; 16],
    /// 16-byte server nonce from `PairingChallenge`.
    pub server_nonce: [u8; 16],
    /// 16-byte headset nonce from `PairingResponse`.
    pub client_nonce: [u8; 16],
}

/// An exchange waiting for its result.
#[derive(Debug)]
pub struct HeadsetExchange {
    sequence: Sequence,
    server_id: [u8; 16],
    exchange: Exchange,
    pending: Pending,
}

#[derive(Debug)]
enum Pending {
    Authenticate(Secret),
    RequestCode,
    SubmitCode(CodeKey),
}

impl HeadsetExchange {
    /// Builds the response to `challenge`.
    ///
    /// `session_id` is the one of `ServerHello`, `sequence` the headset's next
    /// control sequence and `client_id` the stored headset identity.
    pub fn start(
        challenge: &PairingChallenge,
        session_id: SessionId,
        sequence: Sequence,
        client_id: [u8; 16],
        intent: HeadsetIntent,
        random: &mut dyn Random,
    ) -> io::Result<(Self, PairingResponse)> {
        let exchange = Exchange {
            nonce: challenge.nonce,
            session_id,
            client_id,
            client_nonce: random::array(random)?,
        };
        let (kind, mac, pending) = match intent {
            HeadsetIntent::Authenticate(secret) => (
                PairingKind::Authenticate,
                exchange.auth_client_mac(&secret),
                Pending::Authenticate(secret),
            ),
            HeadsetIntent::RequestCode => (PairingKind::RequestCode, [0; 32], Pending::RequestCode),
            HeadsetIntent::SubmitCode(code) => {
                let key = CodeKey::derive(&code, &challenge.server_id);
                (
                    PairingKind::SubmitCode,
                    exchange.pair_client_mac(&key),
                    Pending::SubmitCode(key),
                )
            }
        };
        let response = PairingResponse {
            sequence,
            client_id,
            kind,
            client_nonce: exchange.client_nonce,
            mac,
        };
        Ok((
            Self {
                sequence,
                server_id: challenge.server_id,
                exchange,
                pending,
            },
            response,
        ))
    }

    /// Verifies the answer of the PC.
    pub fn finish(self, result: &PairingResult) -> HeadsetOutcome {
        self.finish_with_session(result).0
    }

    /// Verifies the answer of the PC and, on success, also returns the
    /// [`SessionMaterial`] needed to derive `TRANSPORT_AEAD_V1` session keys.
    pub fn finish_with_session(
        self,
        result: &PairingResult,
    ) -> (HeadsetOutcome, Option<SessionMaterial>) {
        if result.sequence != self.sequence {
            return (HeadsetOutcome::UntrustedServer, None);
        }
        let exchange = &self.exchange;
        let make_material = |secret: Secret| SessionMaterial {
            secret,
            server_id: self.server_id,
            client_id: exchange.client_id,
            server_nonce: exchange.nonce,
            client_nonce: exchange.client_nonce,
        };
        let locked = HeadsetOutcome::Locked {
            retry_after: Duration::from_secs(u64::from(result.retry_after_secs)),
        };
        match (self.pending, result.status) {
            (Pending::Authenticate(secret), PairingStatus::Authenticated) => {
                if constant_time_eq(&exchange.auth_server_proof(&secret), &result.server_proof) {
                    (HeadsetOutcome::Authenticated, Some(make_material(secret)))
                } else {
                    (HeadsetOutcome::UntrustedServer, None)
                }
            }
            (Pending::SubmitCode(key), PairingStatus::Paired) => {
                let proof = exchange.pair_server_proof(&key, &result.wrapped_secret);
                if constant_time_eq(&proof, &result.server_proof) {
                    let secret = exchange.unwrap_secret(&key, &result.wrapped_secret);
                    (
                        HeadsetOutcome::Paired { secret },
                        Some(make_material(secret)),
                    )
                } else {
                    (HeadsetOutcome::UntrustedServer, None)
                }
            }
            (Pending::Authenticate(_) | Pending::SubmitCode(_), PairingStatus::NotPaired) => {
                (HeadsetOutcome::NotPaired, None)
            }
            (Pending::RequestCode, PairingStatus::CodeShown) => (HeadsetOutcome::CodeShown, None),
            (Pending::SubmitCode(_), PairingStatus::WrongCode) => (HeadsetOutcome::WrongCode, None),
            (Pending::RequestCode | Pending::SubmitCode(_), PairingStatus::Locked) => {
                (locked, None)
            }
            _ => (HeadsetOutcome::UntrustedServer, None),
        }
    }
}
