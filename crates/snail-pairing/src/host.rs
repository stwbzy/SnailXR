//! PC side: challenges, the code window, attempts and lockouts.
//!
//! The state machine does no I/O besides the injected random source (and the
//! secrets file in [`PairingHost::respond_with_store`]) and takes the time as
//! an argument, so a server can share one behind a `Mutex` between handshakes
//! and tests control the clock.

use std::fmt;
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use snail_core::SessionId;
use snail_protocol::{
    PairingChallenge, PairingKind, PairingResponse, PairingResult, PairingStatus, Sequence,
};

use crate::crypto::{constant_time_eq, CodeKey, Exchange, PairingCode, Secret, SECRET_LEN};
use crate::random::{self, Random};
use crate::store::{PairedHeadset, PairedHeadsets, StoreError};

/// How long a code stays valid.
pub const CODE_LIFETIME: Duration = Duration::from_secs(120);
/// Wrong codes that invalidate the code and start a lockout.
pub const MAX_CODE_ATTEMPTS: u8 = 3;
/// First lockout; each consecutive one doubles it.
pub const FIRST_LOCKOUT: Duration = Duration::from_secs(60);
/// Longest lockout.
pub const MAX_LOCKOUT: Duration = Duration::from_secs(15 * 60);
/// Wrong codes in total, with no successful pairing in between, after which
/// pairing stays disabled until the server restarts.
pub const MAX_TOTAL_FAILURES: u8 = 9;
/// `retry_after_secs` of a [`PairingStatus::Locked`] that only a server
/// restart lifts. No timed lockout reaches it.
pub const PAIRING_DISABLED_RETRY_SECS: u16 = u16::MAX;

/// A challenge waiting for its one response.
///
/// [`PairingHost::respond`] consumes it, so a challenge is never answered
/// twice. Keep it with the connection that sent it.
#[derive(Debug)]
pub struct IssuedChallenge {
    session_id: SessionId,
    message: PairingChallenge,
}

impl IssuedChallenge {
    /// The message to send right after `ServerHello`.
    pub const fn message(&self) -> PairingChallenge {
        self.message
    }
}

/// What happened, for logs, notifications and the CLI.
///
/// `Debug` shows neither the code nor the secret.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostEvent {
    /// A paired headset proved its secret.
    Authenticated,
    /// The code was right: **persist `secret` before sending the result**.
    Paired {
        /// New secret of this headset.
        secret: Secret,
    },
    /// Unknown headset, wrong secret, or a code submitted with none active.
    NotPaired,
    /// Show `code` to the user.
    CodeShown {
        /// Digits to display.
        code: PairingCode,
        /// Remaining validity.
        expires_in: Duration,
        /// False when an active code was asked for again.
        newly_generated: bool,
    },
    /// The code was wrong and is still valid.
    WrongCode {
        /// Attempts before the lockout.
        attempts_left: u8,
    },
    /// Codes are refused for a while.
    Locked {
        /// Time left.
        retry_after: Duration,
    },
}

/// Answer to one [`PairingResponse`].
#[derive(Clone, Debug)]
pub struct HostReply {
    /// The message to send.
    pub result: PairingResult,
    /// What happened.
    pub event: HostEvent,
    /// Oldest entry dropped from a full secrets file, only set by
    /// [`PairingHost::respond_with_store`].
    pub evicted: Option<PairedHeadset>,
    /// Shared secret for deriving post-pairing AEAD session keys (`v0.31`),
    /// present whenever [`Self::grants_session`] is true.
    pub session_secret: Option<Secret>,
}

impl HostReply {
    /// Whether the session continues on this connection. Otherwise the server
    /// closes it after sending [`Self::result`].
    pub const fn grants_session(&self) -> bool {
        matches!(
            self.event,
            HostEvent::Authenticated | HostEvent::Paired { .. }
        )
    }
}

/// Why [`PairingHost::respond_with_store`] could not answer. The server closes
/// the connection without a result.
#[derive(Debug)]
pub enum PairingError {
    /// The random source failed.
    Random(io::Error),
    /// The secrets file could not be read or written.
    Store(StoreError),
}

impl fmt::Display for PairingError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Random(error) => write!(formatter, "random source failed: {error}"),
            Self::Store(error) => write!(formatter, "paired headsets file: {error}"),
        }
    }
}

impl std::error::Error for PairingError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Random(error) => Some(error),
            Self::Store(error) => Some(error),
        }
    }
}

impl From<StoreError> for PairingError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

#[derive(Clone, Copy, Debug)]
struct CodeWindow {
    code: PairingCode,
    expires_at: Instant,
}

/// Pairing state of one PC, shared by all its connections.
///
/// The code window, the lockout and the wrong code count live in memory:
/// restarting the server forgets them.
#[derive(Debug)]
pub struct PairingHost {
    server_id: [u8; 16],
    window: Option<CodeWindow>,
    // Survives expired codes, so waiting for a new code earns no attempts.
    failures: u8,
    // Since the start or the last successful pairing.
    total_failures: u8,
    consecutive_lockouts: u32,
    locked_until: Option<Instant>,
    last_now: Option<Instant>,
}

impl PairingHost {
    /// State for the PC identified by `server_id` (the `server_id` file).
    pub const fn new(server_id: [u8; 16]) -> Self {
        Self {
            server_id,
            window: None,
            failures: 0,
            total_failures: 0,
            consecutive_lockouts: 0,
            locked_until: None,
            last_now: None,
        }
    }

    /// Whether [`MAX_TOTAL_FAILURES`] wrong codes turned pairing off until the
    /// server restarts. Paired headsets keep authenticating.
    pub const fn pairing_disabled(&self) -> bool {
        self.total_failures >= MAX_TOTAL_FAILURES
    }

    /// Whether timed lockout is active at `now`.
    pub fn is_locked(&self, now: Instant) -> bool {
        self.lockout_left(now).is_some()
    }

    fn clamp_now(&mut self, now: Instant) -> Instant {
        let monotonic = self.last_now.map_or(now, |prev| prev.max(now));
        self.last_now = Some(monotonic);
        monotonic
    }

    /// A fresh challenge for the connection of `session_id`.
    pub fn challenge(
        &self,
        session_id: SessionId,
        sequence: Sequence,
        random: &mut dyn Random,
    ) -> io::Result<IssuedChallenge> {
        Ok(IssuedChallenge {
            session_id,
            message: PairingChallenge {
                sequence,
                nonce: random::array(random)?,
                server_id: self.server_id,
            },
        })
    }

    /// Answers the headset. `stored` is the secret saved for
    /// `response.client_id`, if any.
    ///
    /// The result echoes the sequence of the response. On error nothing
    /// changes and no result must be sent. Most servers want
    /// [`Self::respond_with_store`].
    pub fn respond(
        &mut self,
        challenge: IssuedChallenge,
        response: &PairingResponse,
        stored: Option<&Secret>,
        now: Instant,
        random: &mut dyn Random,
    ) -> io::Result<HostReply> {
        let now = self.clamp_now(now);
        let exchange = Exchange {
            nonce: challenge.message.nonce,
            session_id: challenge.session_id,
            client_id: response.client_id,
            client_nonce: response.client_nonce,
        };
        let sequence = response.sequence;
        match response.kind {
            PairingKind::Authenticate => Ok(authenticate(&exchange, response, stored, sequence)),
            PairingKind::RequestCode => self.request_code(sequence, now, random),
            PairingKind::SubmitCode => self.submit_code(&exchange, response, sequence, now, random),
        }
    }

    /// [`Self::respond`] with the secrets file at `path`.
    ///
    /// The file is read on every call, so `pairings forget` and `reset` apply
    /// to a running server, and a new secret is on disk before this returns.
    /// A damaged file is an error and is left untouched. If saving a new
    /// secret fails the code is already spent: report it and close.
    pub fn respond_with_store(
        &mut self,
        challenge: IssuedChallenge,
        response: &PairingResponse,
        path: &Path,
        headset_name: &str,
        now: Instant,
        random: &mut dyn Random,
    ) -> Result<HostReply, PairingError> {
        let mut headsets = PairedHeadsets::load(path)?;
        let mut reply = self
            .respond(
                challenge,
                response,
                headsets.secret(&response.client_id),
                now,
                random,
            )
            .map_err(PairingError::Random)?;
        if let HostEvent::Paired { secret } = reply.event {
            reply.evicted = headsets.insert(response.client_id, secret, headset_name);
            headsets.save(path)?;
        }
        Ok(reply)
    }

    fn lockout_left(&self, now: Instant) -> Option<Duration> {
        self.locked_until
            .map(|until| until.saturating_duration_since(now))
            .filter(|left| !left.is_zero())
    }

    fn active_window(&mut self, now: Instant) -> Option<CodeWindow> {
        self.window = self.window.filter(|window| now < window.expires_at);
        self.window
    }

    fn request_code(
        &mut self,
        sequence: Sequence,
        now: Instant,
        random: &mut dyn Random,
    ) -> io::Result<HostReply> {
        if self.pairing_disabled() {
            return Ok(disabled(sequence));
        }
        if let Some(left) = self.lockout_left(now) {
            return Ok(locked(sequence, left));
        }
        let (window, newly_generated) = match self.active_window(now) {
            Some(window) => (window, false),
            None => {
                let window = CodeWindow {
                    code: PairingCode::generate(random)?,
                    expires_at: now + CODE_LIFETIME,
                };
                self.window = Some(window);
                (window, true)
            }
        };
        Ok(reply(
            PairingResult::bare(sequence, PairingStatus::CodeShown),
            HostEvent::CodeShown {
                code: window.code,
                expires_in: window.expires_at.saturating_duration_since(now),
                newly_generated,
            },
        ))
    }

    fn submit_code(
        &mut self,
        exchange: &Exchange,
        response: &PairingResponse,
        sequence: Sequence,
        now: Instant,
        random: &mut dyn Random,
    ) -> io::Result<HostReply> {
        if self.pairing_disabled() {
            return Ok(disabled(sequence));
        }
        if let Some(left) = self.lockout_left(now) {
            return Ok(locked(sequence, left));
        }
        let Some(window) = self.active_window(now) else {
            return Ok(not_paired(sequence));
        };
        let key = CodeKey::derive(&window.code, &self.server_id);
        if !constant_time_eq(&exchange.pair_client_mac(&key), &response.mac) {
            return Ok(self.wrong_code(sequence, now));
        }
        // Draw the secret before spending the code: an error changes nothing.
        let secret = Secret::from_bytes(random::array::<SECRET_LEN>(random)?);
        self.window = None;
        self.failures = 0;
        self.total_failures = 0;
        self.consecutive_lockouts = 0;
        self.locked_until = None;
        let wrapped_secret = exchange.wrap_secret(&key, &secret);
        let mut result = PairingResult::bare(sequence, PairingStatus::Paired);
        result.server_proof = exchange.pair_server_proof(&key, &wrapped_secret);
        result.wrapped_secret = wrapped_secret;
        Ok(reply(result, HostEvent::Paired { secret }))
    }

    fn wrong_code(&mut self, sequence: Sequence, now: Instant) -> HostReply {
        self.failures += 1;
        self.total_failures = self.total_failures.saturating_add(1);
        if self.pairing_disabled() {
            self.window = None;
            return disabled(sequence);
        }
        if self.failures < MAX_CODE_ATTEMPTS {
            return reply(
                PairingResult::bare(sequence, PairingStatus::WrongCode),
                HostEvent::WrongCode {
                    attempts_left: MAX_CODE_ATTEMPTS - self.failures,
                },
            );
        }
        self.window = None;
        self.failures = 0;
        let duration = lockout_duration(self.consecutive_lockouts);
        self.consecutive_lockouts = self.consecutive_lockouts.saturating_add(1);
        self.locked_until = Some(now + duration);
        locked(sequence, duration)
    }
}

/// Lockout after `previous` consecutive ones: 60 s, 120 s, ... up to 15 min.
fn lockout_duration(previous: u32) -> Duration {
    FIRST_LOCKOUT
        .saturating_mul(1_u32 << previous.min(16))
        .min(MAX_LOCKOUT)
}

fn authenticate(
    exchange: &Exchange,
    response: &PairingResponse,
    stored: Option<&Secret>,
    sequence: Sequence,
) -> HostReply {
    let Some(secret) = stored else {
        return not_paired(sequence);
    };
    if !constant_time_eq(&exchange.auth_client_mac(secret), &response.mac) {
        return not_paired(sequence);
    }
    let mut result = PairingResult::bare(sequence, PairingStatus::Authenticated);
    result.server_proof = exchange.auth_server_proof(secret);
    let mut r = reply(result, HostEvent::Authenticated);
    r.session_secret = Some(*secret);
    r
}

const fn reply(result: PairingResult, event: HostEvent) -> HostReply {
    let session_secret = match event {
        HostEvent::Paired { secret } => Some(secret),
        _ => None,
    };
    HostReply {
        result,
        event,
        evicted: None,
        session_secret,
    }
}

const fn not_paired(sequence: Sequence) -> HostReply {
    reply(
        PairingResult::bare(sequence, PairingStatus::NotPaired),
        HostEvent::NotPaired,
    )
}

fn disabled(sequence: Sequence) -> HostReply {
    let mut result = PairingResult::bare(sequence, PairingStatus::Locked);
    result.retry_after_secs = PAIRING_DISABLED_RETRY_SECS;
    reply(
        result,
        HostEvent::Locked {
            retry_after: Duration::from_secs(u64::from(PAIRING_DISABLED_RETRY_SECS)),
        },
    )
}

fn locked(sequence: Sequence, left: Duration) -> HostReply {
    let mut result = PairingResult::bare(sequence, PairingStatus::Locked);
    // Rounded up, so a locked result never says zero seconds, and capped below
    // PAIRING_DISABLED_RETRY_SECS so a timed lockout never collides with it.
    let seconds = left
        .as_secs()
        .saturating_add(u64::from(left.subsec_nanos() != 0));
    result.retry_after_secs = u16::try_from(seconds)
        .unwrap_or(PAIRING_DISABLED_RETRY_SECS - 1)
        .clamp(1, PAIRING_DISABLED_RETRY_SECS - 1);
    reply(result, HostEvent::Locked { retry_after: left })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lockouts_double_up_to_fifteen_minutes() {
        let seconds: Vec<u64> = (0..7).map(|n| lockout_duration(n).as_secs()).collect();
        assert_eq!(seconds, [60, 120, 240, 480, 900, 900, 900]);
        assert_eq!(lockout_duration(u32::MAX), MAX_LOCKOUT);
    }

    #[test]
    fn locked_results_round_seconds_up_and_stay_below_disabled_sentinel() {
        let result = |left| locked(Sequence::new(0), left).result.retry_after_secs;
        assert_eq!(result(Duration::from_secs(60)), 60);
        assert_eq!(result(Duration::from_millis(59_001)), 60);
        assert_eq!(result(Duration::from_nanos(1)), 1);
        assert_eq!(
            result(Duration::from_secs(u64::MAX)),
            PAIRING_DISABLED_RETRY_SECS - 1
        );
        assert_eq!(
            disabled(Sequence::new(0)).result.retry_after_secs,
            PAIRING_DISABLED_RETRY_SECS
        );
    }
}
