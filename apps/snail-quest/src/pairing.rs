//! Emparejamiento del visor con un PC (`PAIRING_V1`, RFC-0006).
//!
//! Tres piezas sobre `snail-pairing`, ninguna con E/S de red:
//!
//! - [`PairingHandle`]: el estado que ve el menú y las órdenes que da.
//! - [`PairingGate`]: del lado del hilo de red, decide si se puede conectar o
//!   hay que esperar al usuario. Ningún código se pide ni se envía sin una
//!   orden suya, y cada orden vale para un solo intento.
//! - [`PairingAttempt`]: lo que una conexión responde al reto del PC y cómo
//!   guarda el resultado.
//!
//! Aquí no se registra ningún secreto, código ni MAC.

use std::io;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use snail_core::SessionId;
use snail_pairing::{
    load_or_create_client_id, HeadsetExchange, HeadsetIntent, HeadsetOutcome, PairedServers,
    PairingCode, StoreError, SystemRandom, CLIENT_ID_FILE_NAME, PAIRED_SERVERS_FILE_NAME,
};
use snail_protocol::{PairingChallenge, PairingResponse, PairingResult, Sequence};

/// `retry_after_secs` of a PC that turned pairing off until it restarts.
const PAIRING_DISABLED: u16 = snail_pairing::PAIRING_DISABLED_RETRY_SECS;
/// A refused downgrade is probed again this seldom: an updated PC is picked up
/// and a transient failure heals without hammering anyone.
const DOWNGRADE_RETRY: Duration = Duration::from_secs(10);
/// Unanswered pairing exchanges in a row before the retries stop.
const MAX_UNANSWERED: u8 = 3;

/// Why the last step did not pair.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PairingError {
    /// The PC no longer accepts the stored secret.
    Rejected,
    /// The PC had no active code any more.
    Expired,
    WrongCode,
    /// The PC could not be reached for what the user asked.
    Unreachable,
}

/// Where pairing with the current PC stands.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum PairingPhase {
    /// Nothing to ask: no PC, no answer yet, or a PC without pairing.
    #[default]
    NotApplicable,
    /// The PC accepted the stored secret.
    Paired,
    /// Waits for the user to ask for a code.
    Required(Option<PairingError>),
    /// Asking the PC to show a code.
    Requesting,
    /// The PC shows a code: the user types it.
    EnterCode(Option<PairingError>),
    /// The typed code is being checked.
    Submitting,
    /// Too many wrong codes.
    Locked { remaining_secs: u16 },
    /// The PC turned pairing off until its server restarts.
    Disabled,
    /// A secret is stored for this destination and the server does not pair.
    Downgrade,
    /// The server could not prove it is the paired PC.
    Untrusted,
    /// The pairing files of the headset cannot be read or written.
    Storage,
    /// The PC keeps hanging up instead of answering (for instance because
    /// its pairing file is damaged).
    HostError,
}

impl PairingPhase {
    /// There is no session until the user does something.
    pub(crate) const fn needs_attention(self) -> bool {
        !matches!(self, Self::NotApplicable | Self::Paired)
    }
}

/// What the menu shows, cheap to copy.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct PairingView {
    pub phase: PairingPhase,
    /// A secret is stored for the current PC: it can be forgotten.
    pub stored: bool,
    /// Grows every time the user starts being needed; the menu opens itself
    /// once per value.
    pub prompt: u64,
}

/// What the user asked for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PairingCommand {
    /// Make the PC show a code.
    RequestCode,
    /// Pair with the typed code.
    SubmitCode(PairingCode),
    /// Leave the code entry.
    Cancel,
    /// Connect again without asking for anything.
    Retry,
    /// Delete the secret of the current PC.
    Forget,
    /// Delete every pairing file of the headset (they are damaged).
    Reset,
}

struct Shared {
    revision: AtomicU64,
    state: Mutex<State>,
    directory: Option<PathBuf>,
}

#[derive(Default)]
struct State {
    view: PairingView,
    command: Option<PairingCommand>,
}

/// Shared between the network worker and the menu. Like the other handles,
/// readers compare [`Self::revision`] (one atomic load) before locking.
#[derive(Clone)]
pub(crate) struct PairingHandle {
    shared: Arc<Shared>,
}

impl PairingHandle {
    /// `directory` is the app's internal data directory; without one nothing
    /// can be paired.
    pub(crate) fn new(directory: Option<PathBuf>) -> Self {
        Self {
            shared: Arc::new(Shared {
                revision: AtomicU64::new(0),
                state: Mutex::new(State::default()),
                directory,
            }),
        }
    }

    pub(crate) fn revision(&self) -> u64 {
        self.shared.revision.load(Ordering::Acquire)
    }

    pub(crate) fn view(&self) -> PairingView {
        self.lock().view
    }

    /// The user's order; the view follows at once so the menu answers the
    /// click before the worker's next turn.
    pub(crate) fn send(&self, command: PairingCommand) {
        let mut state = self.lock();
        state.command = Some(command);
        let phase = match command {
            PairingCommand::RequestCode => PairingPhase::Requesting,
            PairingCommand::SubmitCode(_) => PairingPhase::Submitting,
            PairingCommand::Cancel => PairingPhase::Required(None),
            PairingCommand::Retry | PairingCommand::Forget | PairingCommand::Reset => {
                state.view.phase
            }
        };
        let stored = state.view.stored;
        self.set(&mut state, phase, stored);
    }

    /// An order that ends the running session.
    pub(crate) fn ends_session(&self) -> bool {
        matches!(
            self.lock().command,
            Some(PairingCommand::Forget | PairingCommand::Reset)
        )
    }

    /// The order not carried out yet.
    pub(crate) fn take_command(&self) -> Option<PairingCommand> {
        self.lock().command.take()
    }

    /// Drops a queued UI action once the connection already succeeded, while
    /// keeping session-ending commands (`Forget` / `Reset`).
    pub(crate) fn clear_non_ending_command(&self) {
        let mut state = self.lock();
        if !matches!(
            state.command,
            Some(PairingCommand::Forget | PairingCommand::Reset)
        ) {
            state.command = None;
        }
    }

    pub(crate) fn take_ending_command(&self) -> Option<PairingCommand> {
        let mut state = self.lock();
        if matches!(
            state.command,
            Some(PairingCommand::Forget | PairingCommand::Reset)
        ) {
            state.command.take()
        } else {
            None
        }
    }

    pub(crate) fn publish(&self, phase: PairingPhase, stored: bool) {
        let mut state = self.lock();
        self.set(&mut state, phase, stored);
    }

    fn set(&self, state: &mut State, phase: PairingPhase, stored: bool) {
        let mut next = state.view;
        if phase.needs_attention() && !next.phase.needs_attention() {
            next.prompt = next.prompt.wrapping_add(1);
        }
        next.phase = phase;
        next.stored = stored;
        if next == state.view {
            return;
        }
        // Only the kind of state, once per change; countdowns stay quiet.
        if std::mem::discriminant(&next.phase) != std::mem::discriminant(&state.view.phase) {
            log::info!("SnailXR pairing: {:?}", next.phase);
        }
        state.view = next;
        self.shared.revision.fetch_add(1, Ordering::Release);
    }

    fn directory(&self) -> Option<&Path> {
        self.shared.directory.as_deref()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }
}

/// The user's action that one connection carries out.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Intent {
    RequestCode,
    SubmitCode(PairingCode),
}

/// Why a connection ended at the pairing step. The server was reached; the
/// worker now waits for the user instead of reconnecting.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PairingStop {
    Required(Option<PairingError>),
    CodeShown,
    WrongCode,
    /// Seconds the PC asked to wait.
    Locked(u16),
    Downgrade,
    Untrusted,
    Storage,
}

/// The network worker's side: whether to connect, and with which intent.
pub(crate) struct PairingGate {
    /// Connections the PC closed without `PairingResult`, in a row.
    unanswered: u8,
    handle: PairingHandle,
    hold: bool,
    intent: Option<Intent>,
    /// The PC of the last challenge, for «forget this PC».
    server_id: Option<[u8; 16]>,
    locked_until: Option<Instant>,
    retry_at: Option<Instant>,
}

impl PairingGate {
    pub(crate) fn new(handle: PairingHandle) -> Self {
        Self {
            unanswered: 0,
            handle,
            hold: false,
            intent: None,
            server_id: None,
            locked_until: None,
            retry_at: None,
        }
    }

    /// Another PC (or none): nothing of the previous one carries over.
    pub(crate) fn reset(&mut self) {
        let _ = self.handle.take_command();
        self.release();
        self.intent = None;
        self.server_id = None;
        self.handle.publish(PairingPhase::NotApplicable, false);
    }

    /// Carries out a pending `Forget` / `Reset` against the previous target
    /// before [`Self::reset`] switches away.
    pub(crate) fn flush_ending_command(&mut self, address: IpAddr, hint: Option<[u8; 16]>) {
        if let Some(command) = self.handle.take_ending_command() {
            self.apply(command, address, hint, Instant::now());
        }
    }

    /// Carries out the pending order and runs the countdowns.
    pub(crate) fn turn(&mut self, address: IpAddr, hint: Option<[u8; 16]>, now: Instant) {
        if let Some(command) = self.handle.take_command() {
            self.apply(command, address, hint, now);
        }
        if let Some(until) = self.locked_until {
            let stored = self.handle.view().stored;
            let left = until.saturating_duration_since(now);
            if left.is_zero() {
                self.locked_until = None;
                self.handle.publish(PairingPhase::Required(None), stored);
            } else {
                self.handle.publish(
                    PairingPhase::Locked {
                        remaining_secs: ceil_secs(left),
                    },
                    stored,
                );
            }
        }
        if self.retry_at.is_some_and(|at| now >= at) {
            self.retry_at = None;
            self.hold = false;
        }
    }

    fn apply(
        &mut self,
        command: PairingCommand,
        address: IpAddr,
        hint: Option<[u8; 16]>,
        now: Instant,
    ) {
        let stored = self.handle.view().stored;
        let locked = self.locked_until.is_some_and(|until| now < until);
        match command {
            // The countdown overwrites the optimistic view of the order.
            PairingCommand::RequestCode | PairingCommand::SubmitCode(_) if locked => {}
            PairingCommand::RequestCode => {
                self.release();
                self.intent = Some(Intent::RequestCode);
                self.handle.publish(PairingPhase::Requesting, stored);
            }
            PairingCommand::SubmitCode(code) => {
                self.release();
                self.intent = Some(Intent::SubmitCode(code));
                self.handle.publish(PairingPhase::Submitting, stored);
            }
            PairingCommand::Cancel => {
                self.intent = None;
                self.hold = true;
                self.handle.publish(PairingPhase::Required(None), stored);
            }
            PairingCommand::Retry => {
                self.release();
                self.intent = None;
                self.handle.publish(PairingPhase::NotApplicable, stored);
            }
            PairingCommand::Forget | PairingCommand::Reset => {
                let result = match self.handle.directory() {
                    Some(directory) if command == PairingCommand::Reset => reset_files(directory),
                    Some(directory) => forget(directory, [self.server_id, hint], address),
                    None => Ok(()),
                };
                self.release();
                self.intent = None;
                if let Err(error) = result {
                    log::warn!("SnailXR pairing: could not forget: {error}");
                    self.hold = true;
                    self.handle.publish(PairingPhase::Storage, stored);
                } else {
                    self.handle.publish(PairingPhase::NotApplicable, false);
                }
            }
        }
    }

    fn release(&mut self) {
        self.unanswered = 0;
        self.hold = false;
        self.locked_until = None;
        self.retry_at = None;
    }

    /// Whether the worker must not open a connection now.
    pub(crate) fn holding(&self) -> bool {
        self.hold
    }

    /// The next connection. It takes the intent: it is used at most once.
    pub(crate) fn attempt(&mut self, address: IpAddr, hint: Option<[u8; 16]>) -> PairingAttempt {
        PairingAttempt {
            directory: self.handle.directory().map(Path::to_path_buf),
            address,
            hint,
            intent: self.intent.take(),
            server_id: None,
            stored: false,
            exchange: None,
            session_material: None,
        }
    }

    /// The session was granted.
    pub(crate) fn succeeded(&mut self, attempt: &PairingAttempt) {
        self.handle.clear_non_ending_command();
        self.release();
        self.server_id = attempt.server_id;
        let phase = if attempt.server_id.is_some() {
            PairingPhase::Paired
        } else {
            PairingPhase::NotApplicable
        };
        self.handle.publish(phase, attempt.stored);
    }

    /// The server was reached and pairing ended the connection.
    pub(crate) fn stopped(&mut self, attempt: &PairingAttempt, stop: PairingStop, now: Instant) {
        self.release();
        self.hold = true;
        self.server_id = attempt.server_id.or(self.server_id);
        let phase = match stop {
            PairingStop::Required(error) => PairingPhase::Required(error),
            PairingStop::CodeShown => PairingPhase::EnterCode(None),
            PairingStop::WrongCode => PairingPhase::EnterCode(Some(PairingError::WrongCode)),
            PairingStop::Locked(PAIRING_DISABLED) => PairingPhase::Disabled,
            PairingStop::Locked(0) => PairingPhase::Required(None),
            PairingStop::Locked(seconds) => {
                self.locked_until = Some(now + Duration::from_secs(u64::from(seconds)));
                PairingPhase::Locked {
                    remaining_secs: seconds,
                }
            }
            PairingStop::Downgrade => {
                self.retry_at = Some(now + DOWNGRADE_RETRY);
                PairingPhase::Downgrade
            }
            PairingStop::Untrusted => PairingPhase::Untrusted,
            PairingStop::Storage => PairingPhase::Storage,
        };
        self.handle.publish(phase, attempt.stored);
    }

    /// The PC closed the connection instead of sending `PairingResult`.
    /// One such close can be chance (another headset started a session
    /// first); an order of the user, or [`MAX_UNANSWERED`] in a row, stops
    /// the retries. `true` when it did.
    pub(crate) fn closed_without_result(&mut self, attempt: &PairingAttempt) -> bool {
        self.unanswered = self.unanswered.saturating_add(1);
        if attempt.intent.is_none() && self.unanswered < MAX_UNANSWERED {
            return false;
        }
        self.release();
        self.intent = None;
        self.hold = true;
        self.server_id = attempt.server_id.or(self.server_id);
        self.handle.publish(PairingPhase::HostError, attempt.stored);
        true
    }

    /// The connection failed for reasons of the network. An action of the
    /// user is reported back to them; it is not repeated on its own.
    pub(crate) fn failed(&mut self, attempt: &PairingAttempt) {
        self.unanswered = 0;
        let Some(intent) = attempt.intent else {
            return;
        };
        self.hold = true;
        let unreachable = Some(PairingError::Unreachable);
        let phase = match intent {
            Intent::RequestCode => PairingPhase::Required(unreachable),
            Intent::SubmitCode(_) => PairingPhase::EnterCode(unreachable),
        };
        let stored = self.handle.view().stored;
        self.handle.publish(phase, stored);
    }
}

fn ceil_secs(left: Duration) -> u16 {
    let seconds = left.as_secs() + u64::from(left.subsec_nanos() > 0);
    u16::try_from(seconds).unwrap_or(u16::MAX)
}

/// Pairing of one connection.
pub(crate) struct PairingAttempt {
    directory: Option<PathBuf>,
    address: IpAddr,
    /// `server_id` announced by discovery for this destination.
    hint: Option<[u8; 16]>,
    pub(crate) intent: Option<Intent>,
    /// From the challenge; `None` while the server has not paired.
    server_id: Option<[u8; 16]>,
    /// A secret is stored for this PC.
    stored: bool,
    exchange: Option<HeadsetExchange>,
    session_material: Option<snail_pairing::SessionMaterial>,
}

impl PairingAttempt {
    /// Returns the pairing transcript/secret material for `TRANSPORT_AEAD_V1`
    /// key derivation after [`Self::conclude`] succeeded.
    pub(crate) fn take_session_material(&mut self) -> Option<snail_pairing::SessionMaterial> {
        self.session_material.take()
    }
    /// The server does not pair: refused when this headset holds a secret for
    /// the destination (anti-downgrade).
    pub(crate) fn without_pairing(&mut self) -> Result<(), PairingStop> {
        let Some(directory) = &self.directory else {
            return Ok(());
        };
        let servers = load_servers(directory)?;
        if servers.requires_pairing(self.hint.as_ref(), self.address) {
            self.stored = true;
            return Err(PairingStop::Downgrade);
        }
        Ok(())
    }

    /// The response to the challenge, or why nothing is sent.
    pub(crate) fn answer(
        &mut self,
        challenge: &PairingChallenge,
        session_id: SessionId,
        sequence: Sequence,
    ) -> Result<PairingResponse, PairingStop> {
        self.server_id = Some(challenge.server_id);
        let directory = self.directory.as_deref().ok_or(PairingStop::Storage)?;
        let servers = load_servers(directory)?;
        let secret = servers.secret(&challenge.server_id).copied();
        self.stored = secret.is_some();
        let intent = match self.intent {
            Some(Intent::RequestCode) => HeadsetIntent::RequestCode,
            Some(Intent::SubmitCode(code)) => HeadsetIntent::SubmitCode(code),
            // Without an order of the user only a stored secret is used.
            None => HeadsetIntent::Authenticate(secret.ok_or(PairingStop::Required(None))?),
        };
        let client_id =
            load_or_create_client_id(&directory.join(CLIENT_ID_FILE_NAME), &mut SystemRandom)
                .map_err(|error| storage_failed(&error))?;
        let (exchange, response) = HeadsetExchange::start(
            challenge,
            session_id,
            sequence,
            client_id,
            intent,
            &mut SystemRandom,
        )
        .map_err(|error| {
            log::warn!("SnailXR pairing: no random bytes: {error}");
            PairingStop::Storage
        })?;
        self.exchange = Some(exchange);
        Ok(response)
    }

    /// Verifies the PC's answer and stores what it grants. `Ok` means the
    /// session continues on this connection.
    pub(crate) fn conclude(&mut self, result: &PairingResult) -> Result<(), PairingStop> {
        let (Some(exchange), Some(server_id), Some(directory)) = (
            self.exchange.take(),
            self.server_id,
            self.directory.as_deref(),
        ) else {
            return Err(PairingStop::Untrusted);
        };
        let path = directory.join(PAIRED_SERVERS_FILE_NAME);
        let (outcome, material) = exchange.finish_with_session(result);
        match outcome {
            HeadsetOutcome::Authenticated => {
                self.session_material = material;
                let mut servers = load_servers(directory)?;
                if servers.note_address(&server_id, self.address) {
                    // The pairing itself is intact if this fails.
                    if let Err(error) = servers.save(&path) {
                        log::warn!("SnailXR pairing: address not saved: {error}");
                    }
                }
                Ok(())
            }
            HeadsetOutcome::Paired { secret } => {
                self.session_material = material;
                let mut servers = load_servers(directory)?;
                servers.insert(server_id, secret, Some(self.address));
                servers
                    .save(&path)
                    .map_err(|error| storage_failed(&error))?;
                self.stored = true;
                Ok(())
            }
            // The stored secret stays until a new pairing replaces it.
            HeadsetOutcome::NotPaired => Err(PairingStop::Required(Some(match self.intent {
                Some(Intent::SubmitCode(_)) => PairingError::Expired,
                _ => PairingError::Rejected,
            }))),
            HeadsetOutcome::CodeShown => Err(PairingStop::CodeShown),
            HeadsetOutcome::WrongCode => Err(PairingStop::WrongCode),
            HeadsetOutcome::Locked { retry_after } => Err(PairingStop::Locked(
                u16::try_from(retry_after.as_secs()).unwrap_or(u16::MAX),
            )),
            HeadsetOutcome::UntrustedServer => Err(PairingStop::Untrusted),
        }
    }
}

fn storage_failed(error: &StoreError) -> PairingStop {
    // `StoreError` names the file and the line, never their content.
    log::warn!("SnailXR pairing: {error}");
    PairingStop::Storage
}

fn load_servers(directory: &Path) -> Result<PairedServers, PairingStop> {
    PairedServers::load(&directory.join(PAIRED_SERVERS_FILE_NAME))
        .map_err(|error| storage_failed(&error))
}

/// Deletes what is stored for the current destination, on the user's order.
fn forget(directory: &Path, ids: [Option<[u8; 16]>; 2], address: IpAddr) -> Result<(), StoreError> {
    let path = directory.join(PAIRED_SERVERS_FILE_NAME);
    let mut servers = PairedServers::load(&path)?;
    let address = address.to_canonical();
    let gone: Vec<[u8; 16]> = servers
        .entries()
        .iter()
        .filter(|entry| ids.contains(&Some(entry.server_id)) || entry.address == Some(address))
        .map(|entry| entry.server_id)
        .collect();
    for server_id in &gone {
        servers.forget(server_id);
    }
    if gone.is_empty() {
        return Ok(());
    }
    servers.save(&path)
}

fn reset_files(directory: &Path) -> Result<(), StoreError> {
    for name in [PAIRED_SERVERS_FILE_NAME, CLIENT_ID_FILE_NAME] {
        match std::fs::remove_file(directory.join(name)) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(StoreError::Io(error)),
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use snail_pairing::Secret;

    const SERVER: [u8; 16] = [7; 16];
    const OTHER: [u8; 16] = [9; 16];

    /// A private directory that goes away with the test.
    pub(crate) struct TempDir(pub PathBuf);

    impl TempDir {
        pub(crate) fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("snailxr-pairing-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn address() -> IpAddr {
        "10.0.0.2".parse().unwrap()
    }

    fn challenge(server_id: [u8; 16]) -> PairingChallenge {
        PairingChallenge {
            sequence: Sequence::new(0),
            nonce: [3; 16],
            server_id,
        }
    }

    fn store_secret(directory: &Path, server_id: [u8; 16], address: IpAddr) {
        let secret = Secret::from_bytes([5; 32]);
        let mut servers = PairedServers::default();
        servers.insert(server_id, secret, Some(address));
        servers
            .save(&directory.join(PAIRED_SERVERS_FILE_NAME))
            .unwrap();
    }

    fn stored(directory: &Path, server_id: [u8; 16]) -> bool {
        PairedServers::load(&directory.join(PAIRED_SERVERS_FILE_NAME))
            .unwrap()
            .secret(&server_id)
            .is_some()
    }

    fn setup(name: &str) -> (TempDir, PairingHandle, PairingGate) {
        let directory = TempDir::new(name);
        let handle = PairingHandle::new(Some(directory.0.clone()));
        let gate = PairingGate::new(handle.clone());
        (directory, handle, gate)
    }

    #[test]
    fn nothing_is_requested_without_an_order() {
        let (_directory, handle, mut gate) = setup("no-order");
        let mut attempt = gate.attempt(address(), None);
        assert!(attempt.intent.is_none());
        let stop = attempt
            .answer(&challenge(SERVER), SessionId::new(1), Sequence::new(1))
            .unwrap_err();
        assert_eq!(stop, PairingStop::Required(None));
        gate.stopped(&attempt, stop, Instant::now());
        assert!(gate.holding());
        assert_eq!(handle.view().phase, PairingPhase::Required(None));
        assert_eq!(handle.view().prompt, 1);
        // Turns without orders keep waiting, however long.
        gate.turn(address(), None, Instant::now() + Duration::from_secs(3600));
        assert!(gate.holding());
    }

    #[test]
    fn an_order_is_used_once() {
        let (_directory, handle, mut gate) = setup("once");
        handle.send(PairingCommand::RequestCode);
        assert_eq!(handle.view().phase, PairingPhase::Requesting);
        gate.turn(address(), None, Instant::now());
        assert!(!gate.holding());
        let mut attempt = gate.attempt(address(), None);
        let response = attempt
            .answer(&challenge(SERVER), SessionId::new(1), Sequence::new(1))
            .unwrap();
        assert_eq!(response.kind, snail_protocol::PairingKind::RequestCode);
        assert!(gate.attempt(address(), None).intent.is_none());
    }

    #[test]
    fn a_stored_secret_authenticates_and_is_kept_when_rejected() {
        let (directory, handle, mut gate) = setup("rejected");
        store_secret(&directory.0, SERVER, address());
        let mut attempt = gate.attempt(address(), None);
        let response = attempt
            .answer(&challenge(SERVER), SessionId::new(1), Sequence::new(1))
            .unwrap();
        assert_eq!(response.kind, snail_protocol::PairingKind::Authenticate);
        let stop = attempt
            .conclude(&PairingResult {
                sequence: Sequence::new(1),
                status: snail_protocol::PairingStatus::NotPaired,
                retry_after_secs: 0,
                server_proof: [0; 32],
                wrapped_secret: [0; 32],
            })
            .unwrap_err();
        assert_eq!(stop, PairingStop::Required(Some(PairingError::Rejected)));
        gate.stopped(&attempt, stop, Instant::now());
        assert!(handle.view().stored);
        assert!(stored(&directory.0, SERVER));
    }

    #[test]
    fn a_wrong_server_proof_is_not_trusted() {
        let (directory, _handle, mut gate) = setup("untrusted");
        store_secret(&directory.0, SERVER, address());
        let mut attempt = gate.attempt(address(), None);
        attempt
            .answer(&challenge(SERVER), SessionId::new(1), Sequence::new(1))
            .unwrap();
        let stop = attempt.conclude(&PairingResult {
            sequence: Sequence::new(1),
            status: snail_protocol::PairingStatus::Authenticated,
            retry_after_secs: 0,
            server_proof: [1; 32],
            wrapped_secret: [0; 32],
        });
        assert_eq!(stop, Err(PairingStop::Untrusted));
    }

    #[test]
    fn a_locked_pc_counts_down_and_ignores_orders_meanwhile() {
        let (_directory, handle, mut gate) = setup("locked");
        let attempt = gate.attempt(address(), None);
        let start = Instant::now();
        gate.stopped(&attempt, PairingStop::Locked(60), start);
        assert_eq!(
            handle.view().phase,
            PairingPhase::Locked { remaining_secs: 60 }
        );
        handle.send(PairingCommand::RequestCode);
        gate.turn(address(), None, start + Duration::from_millis(1500));
        assert!(gate.holding());
        assert_eq!(
            handle.view().phase,
            PairingPhase::Locked { remaining_secs: 59 }
        );
        gate.turn(address(), None, start + Duration::from_secs(60));
        assert_eq!(handle.view().phase, PairingPhase::Required(None));
        assert!(gate.holding(), "the lock ending does not request a code");
        assert!(gate.attempt(address(), None).intent.is_none());
    }

    #[test]
    fn a_disabled_pc_asks_to_be_restarted() {
        let (_directory, handle, mut gate) = setup("disabled");
        let attempt = gate.attempt(address(), None);
        gate.stopped(&attempt, PairingStop::Locked(u16::MAX), Instant::now());
        assert_eq!(handle.view().phase, PairingPhase::Disabled);
        gate.turn(
            address(),
            None,
            Instant::now() + Duration::from_secs(100_000),
        );
        assert_eq!(handle.view().phase, PairingPhase::Disabled);
        assert!(gate.holding());
    }

    #[test]
    fn a_paired_destination_refuses_a_server_without_pairing() {
        let (directory, handle, mut gate) = setup("downgrade");
        store_secret(&directory.0, SERVER, address());
        // Same address.
        let stop = gate.attempt(address(), None).without_pairing();
        assert_eq!(stop, Err(PairingStop::Downgrade));
        // Same PC announced by discovery at a new address.
        let moved: IpAddr = "10.0.0.9".parse().unwrap();
        let stop = gate.attempt(moved, Some(SERVER)).without_pairing();
        assert_eq!(stop, Err(PairingStop::Downgrade));
        // Another destination works as before pairing existed.
        assert_eq!(gate.attempt(moved, Some(OTHER)).without_pairing(), Ok(()));

        let mut attempt = gate.attempt(address(), None);
        let stop = attempt.without_pairing().unwrap_err();
        let start = Instant::now();
        gate.stopped(&attempt, stop, start);
        assert!(handle.view().stored);
        gate.turn(address(), None, start + Duration::from_secs(1));
        assert!(gate.holding());
        gate.turn(address(), None, start + DOWNGRADE_RETRY);
        assert!(!gate.holding(), "probed again, seldom");

        handle.send(PairingCommand::Forget);
        assert!(handle.ends_session());
        gate.turn(address(), None, start + DOWNGRADE_RETRY);
        assert!(!stored(&directory.0, SERVER));
        assert_eq!(handle.view().phase, PairingPhase::NotApplicable);
        assert_eq!(gate.attempt(address(), None).without_pairing(), Ok(()));
    }

    #[test]
    fn a_damaged_file_is_kept_until_the_user_resets_it() {
        let (directory, handle, mut gate) = setup("damaged");
        let path = directory.0.join(PAIRED_SERVERS_FILE_NAME);
        std::fs::write(&path, "garbage").unwrap();
        let mut attempt = gate.attempt(address(), None);
        let stop = attempt
            .answer(&challenge(SERVER), SessionId::new(1), Sequence::new(1))
            .unwrap_err();
        assert_eq!(stop, PairingStop::Storage);
        assert_eq!(attempt.without_pairing(), Err(PairingStop::Storage));
        gate.stopped(&attempt, stop, Instant::now());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "garbage");
        handle.send(PairingCommand::Reset);
        gate.turn(address(), None, Instant::now());
        assert!(!path.exists());
        assert!(!gate.holding());
    }

    #[test]
    fn a_network_failure_returns_the_order_to_the_user() {
        let (_directory, handle, mut gate) = setup("unreachable");
        let attempt = gate.attempt(address(), None);
        gate.failed(&attempt);
        assert!(!gate.holding(), "plain reconnection goes on");
        let code = PairingCode::parse("0042").unwrap();
        handle.send(PairingCommand::SubmitCode(code));
        gate.turn(address(), None, Instant::now());
        let attempt = gate.attempt(address(), None);
        gate.failed(&attempt);
        assert!(gate.holding());
        assert_eq!(
            handle.view().phase,
            PairingPhase::EnterCode(Some(PairingError::Unreachable))
        );
        assert!(!format!("{:?}", PairingCommand::SubmitCode(code)).contains("0042"));
    }

    #[test]
    fn the_prompt_grows_once_per_episode() {
        let handle = PairingHandle::new(None);
        handle.publish(PairingPhase::Required(None), false);
        handle.publish(PairingPhase::Requesting, false);
        handle.publish(PairingPhase::EnterCode(None), false);
        assert_eq!(handle.view().prompt, 1);
        let revision = handle.revision();
        handle.publish(PairingPhase::EnterCode(None), false);
        assert_eq!(handle.revision(), revision);
        handle.publish(PairingPhase::Paired, true);
        handle.publish(PairingPhase::Required(Some(PairingError::Rejected)), true);
        assert_eq!(handle.view().prompt, 2);
    }

    #[test]
    fn stale_cancel_during_submit_does_not_block_next_reconnect() {
        let (_directory, handle, mut gate) = setup("stale_cancel");
        let code = PairingCode::parse("0042").unwrap();
        handle.send(PairingCommand::SubmitCode(code));
        gate.turn(address(), None, Instant::now());
        let mut attempt = gate.attempt(address(), None);
        attempt.server_id = Some(SERVER);
        attempt.stored = true;
        // User clicked Cancel while SubmitCode was in flight, then PC accepted.
        handle.send(PairingCommand::Cancel);
        gate.succeeded(&attempt);
        assert_eq!(handle.view().phase, PairingPhase::Paired);

        // Next turn after a session drop must not consume that stale Cancel.
        gate.turn(address(), Some(SERVER), Instant::now());
        assert!(!gate.holding());
        assert_eq!(handle.view().phase, PairingPhase::Paired);
    }

    #[test]
    fn retry_clears_error_phase_and_flush_runs_forget_before_reset() {
        let (directory, handle, mut gate) = setup("retry_and_flush");
        store_secret(&directory.0, SERVER, address());
        let attempt = gate.attempt(address(), Some(SERVER));
        gate.stopped(&attempt, PairingStop::Downgrade, Instant::now());
        assert_eq!(handle.view().phase, PairingPhase::Downgrade);

        handle.send(PairingCommand::Retry);
        gate.turn(address(), Some(SERVER), Instant::now());
        assert_eq!(handle.view().phase, PairingPhase::NotApplicable);
        assert!(!gate.holding());

        handle.send(PairingCommand::Forget);
        gate.flush_ending_command(address(), Some(SERVER));
        gate.reset();
        assert!(!stored(&directory.0, SERVER));
    }

    #[test]
    fn non_consecutive_closed_before_result_resets_counter() {
        let (_directory, handle, mut gate) = setup("non_consecutive");
        for _ in 0..2 {
            let attempt = gate.attempt(address(), None);
            assert!(!gate.closed_without_result(&attempt));
        }
        // Unrelated network failure breaks the consecutive streak.
        let attempt = gate.attempt(address(), None);
        gate.failed(&attempt);
        let attempt = gate.attempt(address(), None);
        assert!(!gate.closed_without_result(&attempt));
        assert_ne!(handle.view().phase, PairingPhase::HostError);
    }
}
