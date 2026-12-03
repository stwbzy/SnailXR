//! Pairing of `serve` end to end over loopback (RFC-0006): who gets a session
//! and what an unauthenticated or unpaired headset can reach.
//!
//! The server is the dynamic PCVR one with settings, desktop, clips and the
//! audio capabilities, without an encoder, a capture helper or a host audio
//! runtime.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use snail_core::{Capabilities, SessionId};
use snail_pairing::{
    HeadsetExchange, HeadsetIntent, HeadsetOutcome, PairedHeadsets, PairingCode, Secret,
    SystemRandom,
};
use snail_protocol::{
    current_version, decode_message, encode_message, CapabilityFlags, ClientHello, ClipAction,
    ClipCommand, CodecId, CodecSet, DesktopOverlay, Disconnect, DisconnectReason,
    EndpointCapabilities, Envelope, KeyEvent, Message, PairingChallenge, PairingResult,
    PointerButton, PointerButtonId, ProtocolVersion, Sequence, ServerHello, SettingEntry,
    SettingId, SettingValue, SettingsQuery, SettingsUpdate, SourceSelect, StreamReady, StreamStart,
    WireList,
};
use snail_server::control::{settings_link, ControlApplier, ServerSettings, StreamControl};
use snail_server::streamers::{ClipService, StreamersLink};
use snail_server::{
    DesktopLink, DesktopSource, DynamicStreamController, Events, LiveTrackingSink,
    LiveVideoMailbox, M7SyntheticServer, PairingGate, SyntheticBoundEndpoints,
    SyntheticServerConfig, SyntheticServerReport, VideoSourceProfile,
};
use snail_transport::{ControlReceiveOutcome, ControlSendOutcome, TcpControlStream};

const SERVER_ID: [u8; 16] = [0x5a; 16];
const CLIENT_ID: [u8; 16] = [0xc1; 16];
const FRAME_LIMIT: usize = 2_048;
const REFRESH_MILLIHZ: u32 = 90_000;
const BITRATE_BPS: u32 = 8_000_000;

/// Everything a current headset offers.
fn headset_features() -> CapabilityFlags {
    CapabilityFlags::HEAD_POSE
        .union(CapabilityFlags::DESKTOP_V1)
        .union(CapabilityFlags::POINTER_V1)
        .union(CapabilityFlags::KEYBOARD_V1)
        .union(CapabilityFlags::DESKTOP_OVERLAY_V1)
        .union(CapabilityFlags::AUDIO_V1)
        .union(CapabilityFlags::MIC_V1)
        .union(CapabilityFlags::SETTINGS_V1)
        .union(CapabilityFlags::STREAMERS_V1)
        .union(CapabilityFlags::PAIRING_V1)
}

/// The same headset before it learned to pair.
fn legacy_features() -> CapabilityFlags {
    CapabilityFlags::from_bits(headset_features().bits() & !CapabilityFlags::PAIRING_V1.bits())
}

const PRIVILEGED: [CapabilityFlags; 8] = [
    CapabilityFlags::DESKTOP_V1,
    CapabilityFlags::POINTER_V1,
    CapabilityFlags::KEYBOARD_V1,
    CapabilityFlags::DESKTOP_OVERLAY_V1,
    CapabilityFlags::DESKTOP_LAYER_V1,
    CapabilityFlags::MIC_V1,
    CapabilityFlags::SETTINGS_V1,
    CapabilityFlags::STREAMERS_V1,
];

fn loopback() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)
}

/// Records what reaches the stream.
#[derive(Default)]
struct Stream(Vec<String>);

impl StreamControl for Stream {
    fn restart_stream(
        &mut self,
        w: u32,
        h: u32,
        mhz: u32,
        bps: u32,
        codec: snail_server::control::CodecPreference,
    ) -> Result<bool, String> {
        self.0
            .push(format!("restart {w}x{h}@{mhz} {bps} {}", codec.name()));
        Ok(true)
    }
    fn set_bitrate(&mut self, bps: u32) -> Result<u32, String> {
        self.0.push(format!("bitrate {bps}"));
        Ok(bps)
    }
    fn set_abr(&mut self, enabled: bool) -> Result<(), String> {
        self.0.push(format!("abr {enabled}"));
        Ok(())
    }
    fn set_resample(&mut self, _: snail_server::ResampleQuality) -> Result<(), String> {
        Ok(())
    }
    fn set_sharpness(&mut self, _: u8) -> Result<(), String> {
        Ok(())
    }
    fn set_drs_bounds(&mut self, _: u16, _: u16) -> Result<(), String> {
        Ok(())
    }
    fn set_manual_scale(&mut self, _: u16) -> Result<(), String> {
        Ok(())
    }
    fn set_auto_drs(&mut self, _: bool) -> Result<(), String> {
        Ok(())
    }
    fn set_ssw(&mut self, _: snail_server::SswMode, _: u32) -> Result<(), String> {
        Ok(())
    }
}

struct NoSink;

impl snail_runtime::TrackingSink for NoSink {
    fn try_submit_tracking(
        &mut self,
        _: snail_runtime::RuntimeTracking,
    ) -> snail_runtime::TrackingSubmit {
        snail_runtime::TrackingSubmit::Accepted
    }
    fn clear_tracking(&mut self) {}
}

impl LiveTrackingSink for NoSink {}

struct Server {
    endpoints: SyntheticBoundEndpoints,
    directory: PathBuf,
    codes: Arc<Mutex<Vec<String>>>,
    events: Events,
    desktop: Arc<DesktopLink>,
    controller: Arc<DynamicStreamController>,
    session_active: Arc<AtomicBool>,
    mailbox: LiveVideoMailbox,
    server: JoinHandle<SyntheticServerReport>,
    stop_host: Arc<AtomicBool>,
    host: JoinHandle<(ControlApplier, Stream)>,
}

impl Server {
    fn start(allow_unpaired: bool) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let directory = std::env::temp_dir().join(format!(
            "snail-pairing-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();

        let mut config =
            SyntheticServerConfig::m7(loopback(), loopback(), Duration::from_secs(30), 10);
        config.source = VideoSourceProfile::PcvrAvcSbs;
        config.handshake_timeout = Duration::from_secs(3);
        config.peer_timeout = Duration::from_secs(10);

        let events = Events::new();
        let codes = Arc::new(Mutex::new(Vec::new()));
        let shown = Arc::clone(&codes);
        let gate = PairingGate::new(SERVER_ID, directory.join("paired_headsets"))
            .allow_unpaired(allow_unpaired)
            // Instead of stderr and notify-send.
            .with_announcer(move |notice| shown.lock().unwrap().push(notice.code.to_owned()))
            .with_events(events.clone());

        let desktop = Arc::new(DesktopLink::default());
        let monitor = |id, name: &str| DesktopSource {
            id,
            width: 1_920,
            height: 1_080,
            refresh_millihz: 144_000,
            name: name.into(),
        };
        desktop.publish(vec![monitor(42, "A"), monitor(43, "B")], Some(42));
        let streamers = StreamersLink::new(ClipService::start(directory.join("clips")).unwrap(), 1);
        let session_active = Arc::new(AtomicBool::new(false));
        let (mut host_link, session_link) = settings_link();
        let server = M7SyntheticServer::bind(config)
            .unwrap()
            .with_settings(session_link)
            .with_desktop(Arc::clone(&desktop))
            .with_streamers(streamers)
            .with_audio_capabilities(true, true)
            .with_session_indicator(Arc::clone(&session_active))
            .with_events(events.clone())
            .with_pairing(gate);
        let endpoints = server.endpoints();
        let mailbox = LiveVideoMailbox::default();
        assert!(mailbox.activate_spatial_revision(1));
        let controller =
            DynamicStreamController::new(SessionId::new(1), 640, 360, REFRESH_MILLIHZ, BITRATE_BPS)
                .unwrap();
        let (live_mailbox, live_controller) = (mailbox.clone(), Arc::clone(&controller));
        let server = thread::spawn(move || {
            server
                .run_with_dynamic_pcvr(&mut NoSink, live_mailbox, live_controller)
                .unwrap()
        });
        let stop_host = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&stop_host);
        let host = thread::spawn(move || {
            let mut applier = ControlApplier::new(ServerSettings::default());
            let mut stream = Stream::default();
            while !stop.load(Ordering::Acquire) {
                host_link.serve(&mut applier, &mut stream);
                thread::sleep(Duration::from_millis(1));
            }
            (applier, stream)
        });
        Self {
            endpoints,
            directory,
            codes,
            events,
            desktop,
            controller,
            session_active,
            mailbox,
            server,
            stop_host,
            host,
        }
    }

    /// A reader of the events socket, as the desktop app would be.
    fn event_reader(&self) -> EventLog {
        self.event_reader_at(snail_server::EVENTS_SOCKET_NAME)
    }

    fn event_reader_at(&self, socket: &str) -> EventLog {
        let dir = self.directory.join("ipc");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.join(socket);
        let guard = self.events.listen(path.clone()).unwrap();
        let stream = snail_server::events::connect(&path).unwrap();
        let lines = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&lines);
        thread::spawn(move || {
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                sink.lock().unwrap().push(line);
            }
        });
        EventLog {
            lines,
            _guard: guard,
        }
    }

    fn secrets(&self) -> PathBuf {
        self.directory.join("paired_headsets")
    }

    fn code(&self) -> String {
        self.codes.lock().unwrap().last().expect("a code").clone()
    }

    fn busy(&self) -> bool {
        self.session_active.load(Ordering::Acquire)
    }

    fn wait_idle(&self) {
        wait_until("the session ends", || !self.busy());
    }

    /// `ServerHello` and, from a headset that offers to pair, the challenge.
    fn greet(&self, features: CapabilityFlags) -> (Headset, ServerHello, Option<PairingChallenge>) {
        let mut headset = Headset::connect(self.endpoints.control);
        headset.hello(current_version(), features, REFRESH_MILLIHZ);
        let Some(Received::Hello(hello)) = headset.receive() else {
            panic!("expected ServerHello");
        };
        headset.session_id = hello.session_id;
        if !features.contains(CapabilityFlags::PAIRING_V1) {
            return (headset, hello, None);
        }
        let Some(Received::Challenge(challenge)) = headset.receive() else {
            panic!("expected PairingChallenge");
        };
        assert_eq!(challenge.server_id, SERVER_ID);
        (headset, hello, Some(challenge))
    }

    /// One pairing exchange of a headset that offers `headset_features()`.
    fn exchange(&self, intent: HeadsetIntent) -> (Headset, HeadsetOutcome) {
        let (mut headset, hello, challenge) = self.greet(headset_features());
        assert!(hello
            .capabilities
            .features
            .contains(CapabilityFlags::PAIRING_V1));
        let (exchange, response) = HeadsetExchange::start(
            &challenge.unwrap(),
            headset.session_id,
            Sequence::new(1),
            CLIENT_ID,
            intent,
            &mut SystemRandom,
        )
        .unwrap();
        headset.send(Message::PairingResponse(response));
        let Some(Received::Pairing(result)) = headset.receive() else {
            panic!("expected PairingResult");
        };
        let outcome = exchange.finish(&result);
        (headset, outcome)
    }

    /// An exchange the PC refuses: it closes and starts no session.
    fn refused(&self, intent: HeadsetIntent) -> HeadsetOutcome {
        let (mut headset, outcome) = self.exchange(intent);
        assert!(!outcome.grants_session(), "{outcome:?}");
        headset.expect_closed();
        assert!(!self.busy());
        assert!(!self.desktop.session_desktop());
        outcome
    }

    /// Pairs from scratch; returns the open connection and the new secret.
    fn pair(&self) -> (Headset, Secret) {
        assert_eq!(
            self.refused(HeadsetIntent::RequestCode),
            HeadsetOutcome::CodeShown
        );
        let code = PairingCode::parse(&self.code()).unwrap();
        let (headset, outcome) = self.exchange(HeadsetIntent::SubmitCode(code));
        let HeadsetOutcome::Paired { secret } = outcome else {
            panic!("not paired: {outcome:?}");
        };
        (headset, secret)
    }

    fn finish(self) -> (SyntheticServerReport, ControlApplier, Stream) {
        self.mailbox.stop();
        let report = self.server.join().unwrap();
        self.stop_host.store(true, Ordering::Release);
        let (applier, stream) = self.host.join().unwrap();
        let _ = std::fs::remove_dir_all(&self.directory);
        (report, applier, stream)
    }
}

/// What an events reader has received so far.
struct EventLog {
    lines: Arc<Mutex<Vec<String>>>,
    _guard: snail_server::EventsSocketGuard,
}

impl EventLog {
    fn all(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }

    /// Waits until a line contains every fragment; returns it.
    fn wait_for(&self, fragments: &[&str]) -> String {
        let mut found = None;
        wait_until(&format!("an event with {fragments:?}"), || {
            found = self
                .all()
                .into_iter()
                .find(|line| fragments.iter().all(|f| line.contains(f)));
            found.is_some()
        });
        found.unwrap()
    }

    fn count(&self, fragment: &str) -> usize {
        self.all().iter().filter(|l| l.contains(fragment)).count()
    }
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "timeout: {what}"
        );
        thread::sleep(Duration::from_millis(2));
    }
}

#[derive(Debug)]
enum Received {
    Hello(ServerHello),
    Challenge(PairingChallenge),
    Pairing(PairingResult),
    StreamStart(StreamStart),
    Settings,
    Sources,
    Streamers,
    Other,
}

struct Headset {
    control: TcpControlStream,
    /// The same socket, for bytes `control` would refuse to frame.
    raw: TcpStream,
    version: ProtocolVersion,
    session_id: SessionId,
}

impl Headset {
    fn connect(target: SocketAddr) -> Self {
        let stream = TcpStream::connect(target).unwrap();
        Self {
            raw: stream.try_clone().unwrap(),
            control: TcpControlStream::from_stream(stream, FRAME_LIMIT).unwrap(),
            version: current_version(),
            session_id: SessionId::new(0),
        }
    }

    fn hello(&mut self, version: ProtocolVersion, features: CapabilityFlags, refresh: u32) {
        self.version = version;
        self.send(Message::ClientHello(ClientHello {
            sequence: Sequence::new(0),
            version,
            client_name: "pairing-test",
            capabilities: EndpointCapabilities {
                limits: Capabilities::new(4_096, 2_160, refresh, 100_000_000).unwrap(),
                codecs: CodecSet::EMPTY.with(CodecId::AVC),
                features,
            },
        }));
    }

    fn send(&mut self, message: Message<'_>) {
        let mut bytes = [0_u8; FRAME_LIMIT];
        let written = encode_message(
            &Envelope {
                version: self.version,
                session_id: self.session_id,
                message,
            },
            &mut bytes,
        )
        .unwrap();
        let mut outcome = self.control.try_send(&bytes[..written]).unwrap();
        while !matches!(outcome, ControlSendOutcome::Sent) {
            thread::sleep(Duration::from_millis(1));
            outcome = self.control.poll_flush().unwrap();
        }
    }

    /// The next message within `wait`; `Err(true)` when the PC closed.
    fn poll(&mut self, wait: Duration) -> Result<Received, bool> {
        let started = Instant::now();
        loop {
            match self.control.try_receive() {
                Ok(ControlReceiveOutcome::Frame(frame)) => {
                    return Ok(match decode_message(frame).unwrap().message {
                        Message::ServerHello(value) => Received::Hello(value),
                        Message::PairingChallenge(value) => Received::Challenge(value),
                        Message::PairingResult(value) => Received::Pairing(value),
                        Message::StreamStart(value) => Received::StreamStart(value),
                        Message::SettingsSnapshot(_) => Received::Settings,
                        Message::SourceList(_) => Received::Sources,
                        Message::StreamersStatus(_) => Received::Streamers,
                        _ => Received::Other,
                    });
                }
                Ok(ControlReceiveOutcome::WouldBlock) => {
                    if started.elapsed() >= wait {
                        return Err(false);
                    }
                    thread::sleep(Duration::from_millis(1));
                }
                Err(_) => return Err(true),
            }
        }
    }

    /// `None` when the PC closed the connection.
    fn receive(&mut self) -> Option<Received> {
        match self.poll(Duration::from_secs(3)) {
            Ok(message) => Some(message),
            Err(true) => None,
            Err(false) => panic!("the server did not answer"),
        }
    }

    fn expect_closed(&mut self) {
        if let Some(message) = self.receive() {
            panic!("expected a closed connection, got {message:?}");
        }
    }

    /// Everything that arrives during `wait` on an open connection.
    fn drain(&mut self, wait: Duration) -> Vec<Received> {
        let started = Instant::now();
        let mut received = Vec::new();
        while let Some(left) = wait.checked_sub(started.elapsed()) {
            match self.poll(left) {
                Ok(message) => received.push(message),
                Err(closed) => {
                    assert!(!closed, "the server closed the session");
                    break;
                }
            }
        }
        received
    }

    fn wait_for(&mut self, wanted: fn(&Received) -> bool) {
        loop {
            let message = self.receive().expect("session open");
            if wanted(&message) {
                return;
            }
        }
    }

    /// Takes `StreamStart` and confirms it.
    fn start_stream(&mut self) {
        let start = loop {
            match self.receive().expect("session open") {
                Received::StreamStart(start) => break start,
                Received::Hello(_) | Received::Challenge(_) | Received::Pairing(_) => {
                    panic!("unexpected handshake message")
                }
                _ => {}
            }
        };
        self.send(Message::StreamReady(StreamReady {
            sequence: start.sequence,
            stream_id: start.stream_id,
            config_revision: start.config_revision,
        }));
    }

    /// One of everything an unpaired headset must not be able to do.
    fn try_privileged_messages(&mut self) {
        let changes = [SettingEntry {
            id: SettingId::BITRATE_KBPS,
            value: SettingValue::U32(30_000),
        }];
        self.send(Message::SettingsQuery(SettingsQuery {
            sequence: Sequence::new(10),
        }));
        self.send(Message::SettingsUpdate(SettingsUpdate {
            sequence: Sequence::new(11),
            base_revision: 1,
            changes: WireList::new(&changes),
        }));
        self.send(Message::SourceSelect(SourceSelect {
            sequence: Sequence::new(12),
            source_id: 43,
        }));
        self.send(Message::DesktopOverlay(overlay(13)));
        self.send(Message::PointerButton(PointerButton {
            sequence: Sequence::new(14),
            button: PointerButtonId::Left,
            pressed: true,
        }));
        self.send(Message::KeyEvent(KeyEvent {
            sequence: Sequence::new(15),
            key: 30,
            pressed: true,
        }));
        self.send(Message::ClipCommand(ClipCommand {
            sequence: Sequence::new(16),
            action: ClipAction::Status,
        }));
    }

    fn disconnect(mut self) {
        self.send(Message::Disconnect(Disconnect {
            sequence: Sequence::new(99),
            reason: DisconnectReason::Requested,
        }));
        // Read until the PC closes, so nothing is lost to a reset.
        while self.receive().is_some() {}
    }
}

fn overlay(sequence: u32) -> DesktopOverlay {
    DesktopOverlay {
        sequence: Sequence::new(sequence),
        source_id: 43,
        visible: true,
        position: [0.0, 0.0, -1.0],
        orientation: [0.0, 0.0, 0.0, 1.0],
        size: [1.0, 0.5],
    }
}

fn send_overlay_datagram(target: SocketAddr, session_id: SessionId) {
    let socket = UdpSocket::bind(loopback()).unwrap();
    let mut bytes = [0_u8; 1_200];
    let written = encode_message(
        &Envelope {
            version: current_version(),
            session_id,
            message: Message::DesktopOverlay(overlay(500)),
        },
        &mut bytes,
    )
    .unwrap();
    socket.send_to(&bytes[..written], target).unwrap();
}

#[test]
fn only_a_paired_headset_gets_a_session_with_everything() {
    let server = Server::start(false);

    // A secret the PC does not know, and a code nobody asked for.
    assert_eq!(
        server.refused(HeadsetIntent::Authenticate(Secret::from_bytes([7; 32]))),
        HeadsetOutcome::NotPaired
    );
    assert_eq!(
        server.refused(HeadsetIntent::SubmitCode(
            PairingCode::parse("0000").unwrap()
        )),
        HeadsetOutcome::NotPaired
    );
    assert!(server.codes.lock().unwrap().is_empty());

    assert_eq!(
        server.refused(HeadsetIntent::RequestCode),
        HeadsetOutcome::CodeShown
    );
    // Asking again keeps the code and does not announce another.
    assert_eq!(
        server.refused(HeadsetIntent::RequestCode),
        HeadsetOutcome::CodeShown
    );
    assert_eq!(server.codes.lock().unwrap().len(), 1);
    let code = server.code();
    let wrong = if code == "0000" { "1111" } else { "0000" };
    assert_eq!(
        server.refused(HeadsetIntent::SubmitCode(
            PairingCode::parse(wrong).unwrap()
        )),
        HeadsetOutcome::WrongCode
    );

    let (mut headset, outcome) = server.exchange(HeadsetIntent::SubmitCode(
        PairingCode::parse(&code).unwrap(),
    ));
    let HeadsetOutcome::Paired { secret } = outcome else {
        panic!("not paired: {outcome:?}");
    };
    headset.start_stream();
    assert!(server.busy());
    wait_until("the desktop is armed", || server.desktop.session_desktop());
    headset.try_privileged_messages();
    let received = headset.drain(Duration::from_millis(300));
    for wanted in [
        |m: &Received| matches!(m, Received::Settings),
        |m: &Received| matches!(m, Received::Sources),
        |m: &Received| matches!(m, Received::Streamers),
    ] {
        assert!(received.iter().any(wanted), "{received:?}");
    }
    assert_eq!(server.desktop.take_request(), Some(43));
    assert!(server.desktop.overlay().visible);
    headset.disconnect();
    server.wait_idle();

    let (mut headset, outcome) = server.exchange(HeadsetIntent::Authenticate(secret));
    assert_eq!(outcome, HeadsetOutcome::Authenticated);
    headset.start_stream();
    headset.disconnect();
    server.wait_idle();

    // `pairings forget` applies to the running server.
    let mut paired = PairedHeadsets::load(&server.secrets()).unwrap();
    assert_eq!(paired.entries().len(), 1);
    assert_eq!(paired.entries()[0].name, "pairing-test");
    paired.clear();
    paired.save(&server.secrets()).unwrap();
    assert_eq!(
        server.refused(HeadsetIntent::Authenticate(secret)),
        HeadsetOutcome::NotPaired
    );

    // A damaged file is neither accepted nor overwritten.
    std::fs::write(server.secrets(), "garbage\n").unwrap();
    let (mut headset, _, challenge) = server.greet(headset_features());
    let (_, response) = HeadsetExchange::start(
        &challenge.unwrap(),
        headset.session_id,
        Sequence::new(1),
        CLIENT_ID,
        HeadsetIntent::Authenticate(secret),
        &mut SystemRandom,
    )
    .unwrap();
    headset.send(Message::PairingResponse(response));
    headset.expect_closed();
    assert_eq!(
        std::fs::read_to_string(server.secrets()).unwrap(),
        "garbage\n"
    );

    let (report, _, _) = server.finish();
    assert_eq!(report.sessions_established, 2);
    assert_eq!(report.handshake_attempts, 9);
    assert_eq!(report.handshake_rejections, 7);
}

#[test]
fn nothing_of_a_session_exists_before_authentication() {
    let server = Server::start(false);

    // Challenged, with a headset that would lower the refresh rate.
    let mut headset = Headset::connect(server.endpoints.control);
    headset.hello(current_version(), headset_features(), 60_000);
    let Some(Received::Hello(hello)) = headset.receive() else {
        panic!("expected ServerHello");
    };
    headset.session_id = hello.session_id;
    assert!(matches!(headset.receive(), Some(Received::Challenge(_))));
    send_overlay_datagram(server.endpoints.realtime, hello.session_id);
    thread::sleep(Duration::from_millis(100));
    assert!(!server.busy());
    assert!(!server.desktop.session_desktop());
    assert!(!server.desktop.overlay().visible);
    assert_eq!(
        server.controller.active_config().refresh_millihz,
        REFRESH_MILLIHZ,
        "the live stream is not touched before authentication"
    );
    // Anything but the response closes the connection, unanswered.
    headset.send(Message::SettingsQuery(SettingsQuery {
        sequence: Sequence::new(10),
    }));
    headset.expect_closed();
    assert!(server.desktop.take_request().is_none());

    // Any other privileged or session message instead of the response, one at a time.
    let changes = [SettingEntry {
        id: SettingId::BITRATE_KBPS,
        value: SettingValue::U32(30_000),
    }];
    for message in [
        Message::SettingsUpdate(SettingsUpdate {
            sequence: Sequence::new(11),
            base_revision: 1,
            changes: WireList::new(&changes),
        }),
        Message::SourceSelect(SourceSelect {
            sequence: Sequence::new(12),
            source_id: 43,
        }),
        Message::DesktopOverlay(overlay(13)),
        Message::PointerButton(PointerButton {
            sequence: Sequence::new(14),
            button: PointerButtonId::Left,
            pressed: true,
        }),
        Message::KeyEvent(KeyEvent {
            sequence: Sequence::new(15),
            key: 30,
            pressed: true,
        }),
        Message::ClipCommand(ClipCommand {
            sequence: Sequence::new(16),
            action: ClipAction::Status,
        }),
        Message::StreamReady(StreamReady {
            sequence: Sequence::new(1),
            stream_id: snail_protocol::StreamId::new(1).unwrap(),
            config_revision: 1,
        }),
    ] {
        let (mut headset, _, _) = server.greet(headset_features());
        headset.send(message);
        headset.expect_closed();
        assert!(server.desktop.take_request().is_none());
    }

    // A response for another session.
    let (mut headset, _, challenge) = server.greet(headset_features());
    let (_, response) = HeadsetExchange::start(
        &challenge.unwrap(),
        headset.session_id,
        Sequence::new(1),
        CLIENT_ID,
        HeadsetIntent::RequestCode,
        &mut SystemRandom,
    )
    .unwrap();
    headset.session_id = SessionId::new(1);
    headset.send(Message::PairingResponse(response));
    headset.expect_closed();
    assert!(server.codes.lock().unwrap().is_empty());

    // Bytes that are not a message, and a frame longer than allowed.
    for garbage in [&[3_u8, 0, 0xff, 0xff, 0xff][..], &[0xff, 0xff, 1, 2][..]] {
        let mut stream = TcpStream::connect(server.endpoints.control).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        stream.write_all(garbage).unwrap();
        let mut answer = [0_u8; 16];
        // Closed (or reset) without a byte.
        assert!(!matches!(stream.read(&mut answer), Ok(read) if read > 0));
    }

    // Pairing versions only: an older hello cannot claim the capability.
    let mut headset = Headset::connect(server.endpoints.control);
    headset.hello(
        ProtocolVersion::new(0, 6),
        headset_features(),
        REFRESH_MILLIHZ,
    );
    headset.expect_closed();

    assert!(!server.busy());
    let (mut headset, _) = server.pair();
    headset.start_stream();
    headset.disconnect();
    let (report, applier, stream) = server.finish();
    assert_eq!(report.sessions_established, 1);
    assert!(report.datagrams_without_active_session >= 1);
    assert_eq!(applier.settings(), &ServerSettings::default());
    assert!(stream.0.is_empty());
}

#[test]
fn silent_connections_do_not_hold_back_a_headset() {
    let server = Server::start(false);
    let silent: Vec<TcpStream> = (0..24)
        .map(|_| TcpStream::connect(server.endpoints.control).unwrap())
        .collect();
    // And one that stops after the challenge.
    let (stalled, _, _) = server.greet(headset_features());

    let started = Instant::now();
    let (mut headset, _) = server.pair();
    headset.start_stream();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the handshake timeout of the others is 3 s"
    );
    headset.disconnect();
    drop((silent, stalled));
    let (report, _, _) = server.finish();
    assert_eq!(report.sessions_established, 1);
    assert_eq!(
        report.handshake_rejections,
        report.handshake_attempts - report.sessions_established
    );
}

#[test]
fn a_running_session_cannot_be_taken_or_ended_by_others() {
    let server = Server::start(false);
    let (mut headset, secret) = server.pair();
    headset.start_stream();

    let mut intruder = Headset::connect(server.endpoints.control);
    intruder.hello(current_version(), headset_features(), REFRESH_MILLIHZ);
    assert!(matches!(
        intruder.poll(Duration::from_millis(300)),
        Err(false)
    ));
    headset.send(Message::SettingsQuery(SettingsQuery {
        sequence: Sequence::new(1),
    }));
    headset.wait_for(|message| matches!(message, Received::Settings));
    drop(intruder);

    // A broken control stream (a frame longer than allowed) ends its
    // session, not the server.
    headset.raw.write_all(&[0xff, 0xff]).unwrap();
    while headset.receive().is_some() {}
    server.wait_idle();

    let (mut headset, outcome) = server.exchange(HeadsetIntent::Authenticate(secret));
    assert_eq!(outcome, HeadsetOutcome::Authenticated);
    headset.start_stream();
    headset.disconnect();
    let (report, _, _) = server.finish();
    assert_eq!(report.sessions_established, 2);
}

#[test]
fn a_headset_that_cannot_pair_is_rejected_by_default() {
    let server = Server::start(false);
    let mut headset = Headset::connect(server.endpoints.control);
    headset.hello(current_version(), legacy_features(), 60_000);
    headset.expect_closed();
    assert!(!server.busy());
    assert_eq!(
        server.controller.active_config().refresh_millihz,
        REFRESH_MILLIHZ
    );
    let (report, _, _) = server.finish();
    assert_eq!(report.sessions_established, 0);
    assert_eq!(report.handshake_rejections, 1);
}

#[test]
fn allow_unpaired_admits_old_headsets_without_privileges() {
    let server = Server::start(true);
    let (mut headset, hello, _) = server.greet(legacy_features());
    for capability in PRIVILEGED {
        assert!(
            !hello.capabilities.features.contains(capability),
            "{capability:?}"
        );
    }
    assert!(!hello
        .capabilities
        .features
        .contains(CapabilityFlags::PAIRING_V1));
    assert!(hello
        .capabilities
        .features
        .contains(CapabilityFlags::AUDIO_V1));
    // The stream starts directly, with no challenge.
    headset.start_stream();
    assert!(server.busy());

    headset.try_privileged_messages();
    send_overlay_datagram(server.endpoints.realtime, headset.session_id);
    let received = headset.drain(Duration::from_millis(300));
    assert!(
        !received.iter().any(|message| matches!(
            message,
            Received::Settings | Received::Sources | Received::Streamers
        )),
        "{received:?}"
    );
    assert!(!server.desktop.session_desktop());
    assert!(!server.desktop.overlay().visible);
    assert!(server.desktop.take_request().is_none());
    headset.disconnect();
    server.wait_idle();

    // The flag changes nothing for a headset that can pair.
    let (mut headset, hello, challenge) = server.greet(headset_features());
    assert!(hello
        .capabilities
        .features
        .contains(CapabilityFlags::SETTINGS_V1));
    assert!(challenge.is_some());
    assert!(matches!(
        headset.poll(Duration::from_millis(200)),
        Err(false)
    ));
    assert!(!server.busy());
    drop(headset);
    assert_eq!(
        server.refused(HeadsetIntent::Authenticate(Secret::from_bytes([7; 32]))),
        HeadsetOutcome::NotPaired
    );

    let (report, applier, stream) = server.finish();
    assert_eq!(report.sessions_established, 1);
    assert_eq!(report.last_session.unwrap().invalid_control_frames, 7);
    assert_eq!(applier.settings(), &ServerSettings::default());
    assert!(stream.0.is_empty());
}

#[test]
fn peer_drop_during_server_control_sends_does_not_crash_serve() {
    let server = Server::start(false);
    assert_eq!(
        server.refused(HeadsetIntent::RequestCode),
        HeadsetOutcome::CodeShown
    );
    let code = PairingCode::parse(&server.code()).unwrap();
    let (mut headset, outcome) = server.exchange(HeadsetIntent::SubmitCode(code));
    let HeadsetOutcome::Paired { secret } = outcome else {
        panic!("{outcome:?}");
    };
    headset.start_stream();
    // Drop TCP immediately after StreamReady so SourceList / StreamersStatus
    // writes hit a closed socket; the server must stay alive for the next peer.
    drop(headset);
    server.wait_idle();

    let (mut headset, outcome) = server.exchange(HeadsetIntent::Authenticate(secret));
    assert_eq!(outcome, HeadsetOutcome::Authenticated);
    headset.start_stream();
    headset.disconnect();
    let (report, _, _) = server.finish();
    assert_eq!(report.sessions_established, 2);
}

#[test]
fn the_events_channel_tells_an_app_what_the_pc_shows_and_what_happens() {
    let server = Server::start(false);
    let log = server.event_reader();
    assert!(log
        .wait_for(&["\"event\":\"hello\""])
        .contains("\"protocol\":1"));

    // The code the person must type appears as an event, once, with the headset's name.
    assert_eq!(
        server.refused(HeadsetIntent::RequestCode),
        HeadsetOutcome::CodeShown
    );
    let code = server.code();
    let line = log.wait_for(&["\"event\":\"pairing_code\""]);
    assert!(line.contains(&format!("\"code\":\"{code}\"")), "{line}");
    assert!(line.contains("\"headset\":\"pairing-test\""), "{line}");
    assert!(line.contains("\"expires_ms\":"), "{line}");
    assert_eq!(
        server.refused(HeadsetIntent::RequestCode),
        HeadsetOutcome::CodeShown
    );
    assert_eq!(
        log.count("pairing_code"),
        1,
        "asking again is not a new code"
    );

    // A wrong code says how many tries are left; the right one pairs.
    let wrong = if code == "0000" { "1111" } else { "0000" };
    assert_eq!(
        server.refused(HeadsetIntent::SubmitCode(
            PairingCode::parse(wrong).unwrap()
        )),
        HeadsetOutcome::WrongCode
    );
    let line = log.wait_for(&["\"result\":\"wrong_code\""]);
    assert!(line.contains("\"attempts_left\":"), "{line}");

    let (mut headset, outcome) = server.exchange(HeadsetIntent::SubmitCode(
        PairingCode::parse(&code).unwrap(),
    ));
    let HeadsetOutcome::Paired { secret } = outcome else {
        panic!("not paired: {outcome:?}");
    };
    log.wait_for(&["\"result\":\"paired\""]);
    headset.start_stream();
    log.wait_for(&[
        "\"event\":\"headset\"",
        "\"state\":\"connected\"",
        "pairing-test",
    ]);
    headset.disconnect();
    log.wait_for(&["\"event\":\"headset\"", "\"state\":\"disconnected\""]);
    server.wait_idle();

    let (mut headset, outcome) = server.exchange(HeadsetIntent::Authenticate(secret));
    assert_eq!(outcome, HeadsetOutcome::Authenticated);
    log.wait_for(&["\"result\":\"authenticated\""]);
    headset.start_stream();
    headset.disconnect();
    server.wait_idle();

    // The code is not repeated after the pairing it was for, and every line is one JSON object.
    assert_eq!(log.count(&code), 1, "{:?}", log.all());
    for line in log.all() {
        assert!(
            line.starts_with("{\"event\":\"") && line.ends_with('}'),
            "{line}"
        );
    }

    // An app that starts late is told the state it missed: no headset now, no old code.
    let late = server.event_reader_at("late.sock");
    late.wait_for(&["\"event\":\"hello\""]);
    thread::sleep(Duration::from_millis(100));
    assert_eq!(late.count("\"event\":\"headset\""), 0, "{:?}", late.all());
    assert_eq!(late.count("pairing_code"), 0, "{:?}", late.all());

    let _ = server.finish();
}
