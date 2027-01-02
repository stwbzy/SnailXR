//! Pairing policy of `serve`: who may start a session, what an unpaired
//! headset gets and what the person at the PC is told (RFC-0006).
//!
//! The protocol itself lives in `snail-pairing`; the handshake that drives
//! this gate is in `synthetic.rs`. Without a gate (the lab commands) no
//! headset is asked to pair.

use std::net::IpAddr;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::events::{Event, Events};
use snail_core::SessionId;
use snail_pairing::{
    format_id, HostEvent, HostReply, IssuedChallenge, PairedHeadsets, PairingHost, SystemRandom,
    PAIRED_HEADSETS_FILE_NAME,
};
use snail_protocol::{CapabilityFlags, PairingResponse, Sequence};

/// Capabilities that `--allow-unpaired` headsets never get: they read the PC
/// screen, type or click on it, feed its microphone, change its settings,
/// write clips to its disk, or open its games.
const UNPAIRED_BLOCKED: CapabilityFlags = CapabilityFlags::DESKTOP_V1
    .union(CapabilityFlags::POINTER_V1)
    .union(CapabilityFlags::KEYBOARD_V1)
    .union(CapabilityFlags::DESKTOP_OVERLAY_V1)
    .union(CapabilityFlags::DESKTOP_LAYER_V1)
    .union(CapabilityFlags::MIC_V1)
    .union(CapabilityFlags::SETTINGS_V1)
    .union(CapabilityFlags::STREAMERS_V1)
    .union(CapabilityFlags::OVERLAY_EX_V1)
    .union(CapabilityFlags::GAME_LAUNCHER_V1)
    .union(CapabilityFlags::BODY_V1)
    .union(CapabilityFlags::TRACKING_V1)
    .union(CapabilityFlags::META_BODY_V1)
    .union(CapabilityFlags::HAND_TRACKING_V1)
    .union(CapabilityFlags::GAMEPAD_V1)
    .union(CapabilityFlags::WORKSPACES_V1)
    .union(CapabilityFlags::TEXT_INPUT_V1);

/// A repeated refusal is printed at most this often.
const REPEAT_LOG_PERIOD: Duration = Duration::from_secs(10);

/// `<config dir>/snailxr/paired_headsets`, next to `server_id`.
pub fn default_paired_headsets_path() -> Option<PathBuf> {
    crate::default_server_id_path().map(|path| path.with_file_name(PAIRED_HEADSETS_FILE_NAME))
}

/// A new code for the person at the PC to type on the headset.
pub struct PairingCodeNotice<'a> {
    /// Four ASCII digits.
    pub code: &'a str,
    /// Name the headset gave, safe to print.
    pub headset: &'a str,
    /// How long the code stays valid.
    pub expires_in: Duration,
}

type Announcer = Box<dyn FnMut(&PairingCodeNotice<'_>) + Send>;

#[derive(Default)]
struct Throttle(Option<Instant>);

impl Throttle {
    fn ready(&mut self) -> bool {
        let ready = self
            .0
            .is_none_or(|last| last.elapsed() >= REPEAT_LOG_PERIOD);
        if ready {
            self.0 = Some(Instant::now());
        }
        ready
    }
}

/// Pairing state of one running server.
pub struct PairingGate {
    host: PairingHost,
    secrets_path: PathBuf,
    allow_unpaired: bool,
    announce: Announcer,
    events: Events,
    legacy_log: Throttle,
    refusal_log: Throttle,
    error_log: Throttle,
}

impl PairingGate {
    /// Requires pairing. `server_id` is the content of the `server_id` file
    /// and `secrets_path` the `paired_headsets` file, read again on every
    /// attempt so `snail-server pairings` applies to a running server.
    pub fn new(server_id: [u8; 16], secrets_path: PathBuf) -> Self {
        Self {
            host: PairingHost::new(server_id),
            secrets_path,
            allow_unpaired: false,
            announce: Box::new(announce_code),
            events: Events::new(),
            legacy_log: Throttle::default(),
            refusal_log: Throttle::default(),
            error_log: Throttle::default(),
        }
    }

    /// Also admits headsets whose `ClientHello` has no `PAIRING_V1`, with
    /// restricted capabilities (`--allow-unpaired`).
    #[must_use]
    pub fn allow_unpaired(mut self, allow: bool) -> Self {
        self.allow_unpaired = allow;
        self
    }

    /// Returns `false` if `client_id` has been forgotten/revoked in the
    /// persisted `paired_headsets` file, so an active session disconnects at once.
    pub fn is_client_still_paired(&self, client_id: &[u8; 16]) -> bool {
        match PairedHeadsets::load(&self.secrets_path) {
            Ok(store) => store.secret(client_id).is_some(),
            // Keep session alive on transient read error; fail-closed only when
            // the store was read cleanly and no longer contains the client.
            Err(_) => true,
        }
    }

    /// Replaces how a new code reaches the person at the PC (stderr and
    /// `notify-send` by default).
    #[must_use]
    pub fn with_announcer(
        mut self,
        announce: impl FnMut(&PairingCodeNotice<'_>) + Send + 'static,
    ) -> Self {
        self.announce = Box::new(announce);
        self
    }

    /// Also tells the readers of the events channel about codes and results (F2). The text
    /// log, the notification and the announcer are unchanged.
    #[must_use]
    pub fn with_events(mut self, events: Events) -> Self {
        self.events = events;
        self
    }

    /// What `serve` prints at startup about who can connect.
    pub fn describe(&self) -> String {
        let mut text = match PairedHeadsets::load(&self.secrets_path) {
            Ok(paired) => format!(
                "PAIRING required: {} headset(s) paired ('snail-server pairings list'). A new \
                 headset asks for a 4-digit code that is shown here",
                paired.entries().len()
            ),
            Err(error) => format!(
                "PAIRING WARNING: {}: {error}. No headset can pair or authenticate until the \
                 file is fixed, or emptied with 'snail-server pairings reset'",
                self.secrets_path.display()
            ),
        };
        if self.allow_unpaired {
            text.push_str(
                "\nPAIRING WARNING: --allow-unpaired lets headsets without pairing support \
                 connect (no desktop, input, microphone, settings or clips). Any device on this \
                 network can pose as one: it can take the VR session, see its video, send \
                 tracking and controller input and hear PC audio",
            );
        }
        text
    }

    /// Whether headsets without `PAIRING_V1` are permitted (`--allow-unpaired`).
    pub(crate) const fn allows_unpaired(&self) -> bool {
        self.allow_unpaired
    }

    pub(crate) fn log_legacy_admitted(&self, headset: &str, peer: IpAddr) {
        let headset = printable(headset);
        eprintln!(
            "snail-server: pairing: unpaired headset \"{headset}\" ({peer}) admitted \
             (--allow-unpaired): desktop, input, microphone, settings and clips are off"
        );
    }

    pub(crate) fn log_legacy_rejected(&mut self, headset: &str, peer: IpAddr) {
        if self.legacy_log.ready() {
            let headset = printable(headset);
            eprintln!(
                "snail-server: pairing: rejected \"{headset}\" ({peer}): it does not support \
                 pairing. Update SnailXR on the headset, or start the server with \
                 --allow-unpaired"
            );
        }
    }

    /// Features advertised to an admitted headset without `PAIRING_V1`.
    pub(crate) const fn restrict_unpaired(features: CapabilityFlags) -> CapabilityFlags {
        CapabilityFlags::from_bits(features.bits() & !UNPAIRED_BLOCKED.bits())
    }

    /// The challenge to send right after `ServerHello`.
    pub(crate) fn challenge(
        &mut self,
        session_id: SessionId,
        sequence: Sequence,
    ) -> Option<IssuedChallenge> {
        match self.host.challenge(session_id, sequence, &mut SystemRandom) {
            Ok(issued) => Some(issued),
            Err(error) => {
                if self.error_log.ready() {
                    eprintln!("snail-server: pairing: random source failed: {error}");
                }
                None
            }
        }
    }

    /// Answers the headset and shows the code when there is a new one.
    /// `None` closes the connection without a result.
    pub(crate) fn respond(
        &mut self,
        issued: IssuedChallenge,
        response: &PairingResponse,
        headset: &str,
        peer: IpAddr,
    ) -> Option<HostReply> {
        let headset = printable(headset);
        let now = Instant::now();
        let was_disabled = self.host.pairing_disabled();
        let was_locked = self.host.is_locked(now);
        let reply = match self.host.respond_with_store(
            issued,
            response,
            &self.secrets_path,
            &headset,
            now,
            &mut SystemRandom,
        ) {
            Ok(reply) => reply,
            Err(error) => {
                if self.error_log.ready() {
                    eprintln!(
                        "snail-server: pairing: cannot answer \"{headset}\" ({peer}): {error} \
                         ({})",
                        self.secrets_path.display()
                    );
                }
                return None;
            }
        };
        let id = &format_id(&response.client_id)[..8];
        match reply.event {
            HostEvent::Authenticated => {
                self.pairing_result("authenticated", &headset, None, None);
                eprintln!(
                    "snail-server: pairing: paired headset \"{headset}\" ({peer}, id {id}) \
                     authenticated"
                );
            }
            HostEvent::Paired { .. } => {
                self.pairing_result("paired", &headset, None, None);
                eprintln!(
                    "snail-server: pairing: headset \"{headset}\" ({peer}, id {id}) is now paired"
                );
                if let Some(evicted) = &reply.evicted {
                    eprintln!(
                        "snail-server: pairing: removed the oldest pairing \"{}\" (limit reached)",
                        printable(&evicted.name)
                    );
                }
            }
            HostEvent::CodeShown {
                code,
                expires_in,
                newly_generated,
            } => {
                if newly_generated {
                    self.events.emit(Event::PairingCode {
                        code: code.as_str().to_owned(),
                        headset: headset.clone(),
                        expires: expires_in,
                    });
                    (self.announce)(&PairingCodeNotice {
                        code: code.as_str(),
                        headset: &headset,
                        expires_in,
                    });
                } else if self.refusal_log.ready() {
                    eprintln!(
                        "snail-server: pairing: \"{headset}\" ({peer}) asked again; the code \
                         shown above is still valid for {} s",
                        ceil_secs(expires_in)
                    );
                }
            }
            HostEvent::NotPaired => {
                if self.refusal_log.ready() {
                    eprintln!(
                        "snail-server: pairing: \"{headset}\" ({peer}) is not paired; start \
                         pairing from the headset"
                    );
                }
            }
            HostEvent::WrongCode { attempts_left } => {
                self.pairing_result("wrong_code", &headset, Some(attempts_left), None);
                eprintln!(
                    "snail-server: pairing: wrong code from \"{headset}\" ({peer}); \
                     {attempts_left} attempt(s) left"
                );
            }
            HostEvent::Locked { .. } => {
                let disabled = self.host.pairing_disabled();
                self.pairing_result(
                    if disabled { "disabled" } else { "locked" },
                    &headset,
                    None,
                    (!disabled).then_some(reply.result.retry_after_secs),
                );
                // The moment it happens is always printed.
                if disabled && (!was_disabled || self.refusal_log.ready()) {
                    eprintln!(
                        "snail-server: pairing: DISABLED after too many wrong codes (last from \
                         \"{headset}\", {peer}). Restart SnailXR to pair a headset again; \
                         paired headsets still connect"
                    );
                } else if !disabled && (!was_locked || self.refusal_log.ready()) {
                    eprintln!(
                        "snail-server: pairing: locked after wrong codes (\"{headset}\", {peer}); \
                         try again in {} s",
                        reply.result.retry_after_secs
                    );
                }
            }
        }
        Some(reply)
    }
}

impl PairingGate {
    fn pairing_result(
        &self,
        result: &'static str,
        headset: &str,
        attempts_left: Option<u8>,
        retry_after_s: Option<u16>,
    ) {
        self.events.emit(Event::PairingResult {
            result,
            headset: headset.to_owned(),
            attempts_left,
            retry_after_s,
        });
    }
}

/// A name from the network, without anything that could alter the terminal or
/// reorder the line around it.
pub fn printable(name: &str) -> String {
    let clean: String = name
        .chars()
        .filter(|&c| {
            !c.is_control()
                && !matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}')
                && c != '"'
        })
        .take(48)
        .collect();
    if clean.trim().is_empty() {
        "headset".to_owned()
    } else {
        clean
    }
}

fn ceil_secs(duration: Duration) -> u64 {
    duration
        .as_secs()
        .saturating_add(u64::from(duration.subsec_nanos() != 0))
}

/// Default announcer: a block on stderr (terminal or journal) and a desktop
/// notification when `notify-send` exists. Neither can block the server.
fn announce_code(notice: &PairingCodeNotice<'_>) {
    static NOTIFY_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

    let seconds = ceil_secs(notice.expires_in);
    eprintln!(
        "\n============================================================\n  \
         SnailXR pairing code:  {code}\n  \
         Type it on the headset \"{headset}\" within {seconds} seconds.\n  \
         If you are not pairing a headset, ignore this code.\n\
         ============================================================\n",
        code = notice.code,
        headset = notice.headset,
    );
    if NOTIFY_IN_FLIGHT
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let code = notice.code.to_owned();
    let expire_ms = notice.expires_in.as_millis();
    // Spawned and reaped aside: a stuck notification daemon must not stall handshakes.
    if std::thread::Builder::new()
        .name("pairing-notify".to_owned())
        .spawn(move || {
            if let Ok(mut child) = Command::new("notify-send")
                .arg("--app-name=SnailXR")
                .arg(format!("--expire-time={expire_ms}"))
                .arg(format!("SnailXR pairing code: {code}"))
                .arg("Type it on your headset. Ignore it if you are not pairing one.")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                let _ = child.wait();
            }
            NOTIFY_IN_FLIGHT.store(false, Ordering::Release);
        })
        .is_err()
    {
        NOTIFY_IN_FLIGHT.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpaired_headsets_lose_every_privileged_capability() {
        let all = CapabilityFlags::from_bits(u64::MAX);
        let kept = PairingGate::restrict_unpaired(all);
        for blocked in [
            CapabilityFlags::DESKTOP_V1,
            CapabilityFlags::POINTER_V1,
            CapabilityFlags::KEYBOARD_V1,
            CapabilityFlags::DESKTOP_OVERLAY_V1,
            CapabilityFlags::DESKTOP_LAYER_V1,
            CapabilityFlags::MIC_V1,
            CapabilityFlags::SETTINGS_V1,
            CapabilityFlags::STREAMERS_V1,
        ] {
            assert!(!kept.contains(blocked), "{blocked:?}");
        }
        for allowed in [
            CapabilityFlags::HEAD_POSE,
            CapabilityFlags::CONTROLLER_INPUT_SNAPSHOT,
            CapabilityFlags::AUDIO_V1,
        ] {
            assert!(kept.contains(allowed), "{allowed:?}");
        }
    }

    #[test]
    fn names_from_the_network_cannot_alter_the_terminal() {
        assert_eq!(printable("Quest 3S"), "Quest 3S");
        assert_eq!(printable("a\x1b[2J\r\nb\u{202e}\"c"), "a[2Jbc");
        assert_eq!(printable("\n \t"), "headset");
        assert_eq!(printable(&"x".repeat(500)).len(), 48);
    }
}
