//! Real headset ↔ PC interoperability over loopback (RFC-0006).
//!
//! The headset side is the production network worker with the product video
//! profile and its pairing files; the PC side is `snail-server` assembled as
//! `serve` does it (dynamic PCVR server, settings, desktop, clips, pairing
//! gate). Nothing in between is a fake: no encoder, capture helper or host
//! audio runtime, so no video frames travel.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use snail_core::{ClockDomain, SessionId, TimestampNs};
use snail_pairing::{PairedHeadsets, PairingCode};
use snail_server::control::{settings_link, ControlApplier, ServerSettings, StreamControl};
use snail_server::games::GamesService;
use snail_server::streamers::{ClipService, StreamersLink};
use snail_server::{
    DesktopLink, DesktopSource, DynamicStreamController, LiveTrackingSink, LiveVideoMailbox,
    M7SyntheticServer, PairingGate, ReceiverConfig, SyntheticServerConfig, SyntheticServerReport,
    VideoSourceProfile,
};

use crate::connection::{ConnectionPhase, ServerTargetHandle};
use crate::network::{spawn_network_worker_with_pairing, NetworkWorkerHandle, NetworkWorkerReport};
use crate::pairing::{PairingCommand, PairingError, PairingHandle, PairingPhase, PairingView};
use crate::settings::{QuestSettings, ServerEndpoints};

const SERVER_ID: [u8; 16] = [0x5a; 16];
const REFRESH_MILLIHZ: u32 = 90_000;
const WAIT: Duration = Duration::from_secs(5);
/// Long enough for several reconnection backoffs of the worker.
const QUIET: Duration = Duration::from_millis(1_500);

struct Directory(PathBuf);

impl Directory {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "snail-interop-{label}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Stream;

impl StreamControl for Stream {
    fn restart_stream(
        &mut self,
        _: u32,
        _: u32,
        _: u32,
        _: u32,
        _: snail_server::control::CodecPreference,
    ) -> Result<bool, String> {
        Ok(true)
    }
    fn set_bitrate(&mut self, bps: u32) -> Result<u32, String> {
        Ok(bps)
    }
    fn set_abr(&mut self, _: bool) -> Result<(), String> {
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

/// A launcher over a Steam folder with one VR game; opening it only sets
/// `opened`.
fn games(home: &Path, opened: Arc<AtomicBool>) -> GamesService {
    let steam = home.join(".local/share/Steam");
    let icons = home.join(".local/share/icons/hicolor/256x256/apps");
    std::fs::create_dir_all(steam.join("steamapps/common/One")).unwrap();
    std::fs::create_dir_all(steam.join("config")).unwrap();
    std::fs::create_dir_all(&icons).unwrap();
    std::fs::write(
        steam.join("config/steamapps.vrmanifest"),
        r#""steam.app.11""#,
    )
    .unwrap();
    std::fs::write(
        steam.join("steamapps/appmanifest_11.acf"),
        "\"AppState\"\n{\n\"appid\" \"11\"\n\"name\" \"One\"\n\"StateFlags\" \"4\"\n\
         \"installdir\" \"One\"\n\"LastPlayed\" \"100\"\n}\n",
    )
    .unwrap();
    std::fs::write(
        icons.join("steam_icon_11.png"),
        include_bytes!("../../../tools/dist/snailxr-server.png"),
    )
    .unwrap();
    GamesService::start_with(
        home.to_owned(),
        home.join("vr_games"),
        Box::new(move |_| {
            opened.store(true, Ordering::Release);
            Ok(())
        }),
    )
    .unwrap()
}

/// The PC: what `serve` wires together, minus the hardware.
struct Pc {
    endpoints: ServerEndpoints,
    secrets: PathBuf,
    codes: Arc<Mutex<Vec<String>>>,
    desktop: Arc<DesktopLink>,
    games: GamesService,
    game_opened: Arc<AtomicBool>,
    session_active: Arc<AtomicBool>,
    mailbox: LiveVideoMailbox,
    server: JoinHandle<SyntheticServerReport>,
    stop_host: Arc<AtomicBool>,
    host: JoinHandle<()>,
}

impl Pc {
    fn start(directory: &Path) -> Self {
        let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let mut config = SyntheticServerConfig::m7(loopback, loopback, Duration::from_secs(60), 10);
        config.source = VideoSourceProfile::PcvrAvcSbs;
        config.receiver = ReceiverConfig::pcvr();

        let secrets = directory.join("paired_headsets");
        let codes = Arc::new(Mutex::new(Vec::new()));
        let shown = Arc::clone(&codes);
        let gate = PairingGate::new(SERVER_ID, secrets.clone())
            // Instead of stderr and notify-send.
            .with_announcer(move |notice| shown.lock().unwrap().push(notice.code.to_owned()));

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
        let game_opened = Arc::new(AtomicBool::new(false));
        let games = games(&directory.join("home"), Arc::clone(&game_opened));
        let session_active = Arc::new(AtomicBool::new(false));
        let (mut host_link, session_link) = settings_link();
        let server = M7SyntheticServer::bind(config)
            .unwrap()
            .with_settings(session_link)
            .with_desktop(Arc::clone(&desktop))
            .with_streamers(streamers)
            .with_games(games.link())
            .with_audio_capabilities(true, true)
            .with_session_indicator(Arc::clone(&session_active))
            .with_pairing(gate);
        let bound = server.endpoints();
        let mailbox = LiveVideoMailbox::default();
        assert!(mailbox.activate_spatial_revision(1));
        let controller =
            DynamicStreamController::new(SessionId::new(1), 640, 360, REFRESH_MILLIHZ, 8_000_000)
                .unwrap();
        let live_mailbox = mailbox.clone();
        let server = thread::spawn(move || {
            server
                .run_with_dynamic_pcvr(&mut NoSink, live_mailbox, controller)
                .unwrap()
        });
        let stop_host = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&stop_host);
        let host = thread::spawn(move || {
            let mut applier = ControlApplier::new(ServerSettings::default());
            while !stop.load(Ordering::Acquire) {
                host_link.serve(&mut applier, &mut Stream);
                thread::sleep(Duration::from_millis(1));
            }
        });
        Self {
            endpoints: ServerEndpoints {
                control: bound.control,
                realtime: bound.realtime,
            },
            secrets,
            codes,
            desktop,
            games,
            game_opened,
            session_active,
            mailbox,
            server,
            stop_host,
            host,
        }
    }

    /// Codes shown on the PC so far.
    fn codes(&self) -> Vec<String> {
        self.codes.lock().unwrap().clone()
    }

    fn headsets(&self) -> PairedHeadsets {
        PairedHeadsets::load(&self.secrets).unwrap()
    }

    fn wait_idle(&self) {
        wait_until("the PC session to end", || {
            !self.session_active.load(Ordering::Acquire) && !self.desktop.session_desktop()
        });
    }

    fn finish(self) -> SyntheticServerReport {
        self.mailbox.stop();
        let report = self.server.join().unwrap();
        self.stop_host.store(true, Ordering::Release);
        self.host.join().unwrap();
        report
    }
}

/// The headset app: the production worker over the app's data directory.
struct Headset {
    pairing: PairingHandle,
    target: ServerTargetHandle,
    worker: NetworkWorkerHandle,
}

impl Headset {
    fn launch(data: &Path, pc: ServerEndpoints) -> Self {
        let mut config = QuestSettings::default().worker_profile().unwrap();
        config.headset_refresh_millihz = REFRESH_MILLIHZ;
        // What the app learns from OpenXR on a Quest.
        config.desktop_layer_supported = true;
        let pairing = PairingHandle::new(Some(data.to_path_buf()));
        let target = ServerTargetHandle::new(None);
        // As when discovery found the PC and the user picked it.
        assert!(target.set_with_id(Some(pc), Some(SERVER_ID)));
        let start = Instant::now();
        let worker =
            spawn_network_worker_with_pairing(config, target.clone(), pairing.clone(), move || {
                Ok(TimestampNs::new(
                    ClockDomain::Headset,
                    1_000_000 + start.elapsed().as_nanos() as u64,
                ))
            })
            .unwrap();
        Self {
            pairing,
            target,
            worker,
        }
    }

    fn view(&self) -> PairingView {
        self.pairing.view()
    }

    fn wait_pairing(&self, phase: PairingPhase) {
        let started = Instant::now();
        while self.view().phase != phase {
            assert!(
                started.elapsed() < WAIT,
                "pairing is {:?} instead of {phase:?}; connection {:?}",
                self.view().phase,
                self.worker.connection_status().snapshot()
            );
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn connection_phase(&self) -> ConnectionPhase {
        self.worker.connection_status().snapshot().phase
    }

    /// Everything that follows `PairingResult` on the same connection:
    /// `StreamStart` answered with `StreamReady`, then the privileged data.
    fn wait_session(&self, pc: &Pc) {
        self.wait_pairing(PairingPhase::Paired);
        assert!(self.view().stored);
        wait_until("the headset to get StreamStart", || {
            self.connection_phase() == ConnectionPhase::Streaming
        });
        wait_until("the PC to get StreamReady", || pc.desktop.session_desktop());
        wait_until("the monitor list", || {
            self.worker.desktop().view().monitors.len() == 2
        });
        wait_until("the settings snapshot", || {
            self.worker.remote_settings().snapshot().snapshot.is_some()
        });
    }

    /// The user has to act: no session, and the worker stays away.
    fn assert_waits(&self, pc: &Pc, phase: PairingPhase) {
        self.wait_pairing(phase);
        let codes = pc.codes().len();
        thread::sleep(QUIET);
        assert_eq!(self.view().phase, phase);
        assert_eq!(self.connection_phase(), ConnectionPhase::AwaitingPairing);
        assert_eq!(pc.codes().len(), codes, "a code nobody asked for");
        assert!(!pc.desktop.session_desktop());
        assert!(self.worker.desktop().view().monitors.is_empty());
        assert!(self.worker.remote_settings().snapshot().snapshot.is_none());
    }

    /// Request a code and wait until the PC shows it.
    fn request_code(&self, pc: &Pc) -> String {
        let shown = pc.codes().len();
        self.pairing.send(PairingCommand::RequestCode);
        self.wait_pairing(PairingPhase::EnterCode(None));
        let codes = pc.codes();
        assert_eq!(codes.len(), shown + 1);
        codes[shown].clone()
    }

    fn submit(&self, code: &str) {
        self.pairing.send(PairingCommand::SubmitCode(
            PairingCode::parse(code).expect("four digits"),
        ));
    }

    fn close(self) -> NetworkWorkerReport {
        self.worker.shutdown(Duration::from_secs(2)).unwrap()
    }
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < WAIT, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(1));
    }
}

fn other_code(code: &str) -> &'static str {
    if code == "0000" {
        "1111"
    } else {
        "0000"
    }
}

#[test]
fn headset_and_pc_pair_reconnect_and_forget_over_loopback() {
    let pc_directory = Directory::new("pc");
    let data = Directory::new("headset");
    let pc = Pc::start(&pc_directory.0);

    // Unknown headset: no code and nothing from the PC until the user asks.
    let headset = Headset::launch(&data.0, pc.endpoints);
    headset.assert_waits(&pc, PairingPhase::Required(None));
    assert!(pc.codes().is_empty());
    assert!(!headset.view().stored);

    // A wrong code leaves the same code valid.
    let code = headset.request_code(&pc);
    headset.submit(other_code(&code));
    let wrong = PairingPhase::EnterCode(Some(PairingError::WrongCode));
    headset.assert_waits(&pc, wrong);
    assert!(pc.headsets().entries().is_empty());

    // The right one pairs and the session goes on.
    headset.submit(&code);
    headset.wait_session(&pc);
    assert_eq!(pc.headsets().entries().len(), 1);

    // Leaving the PC and coming back authenticates by itself.
    assert!(headset.target.set(None));
    pc.wait_idle();
    wait_until("the headset to leave", || {
        headset.connection_phase() == ConnectionPhase::Idle
    });
    assert!(headset
        .target
        .set_with_id(Some(pc.endpoints), Some(SERVER_ID)));
    headset.wait_session(&pc);
    let report = headset.close();
    assert_eq!(report.stream_starts, 2, "{report:?}");
    assert_eq!(report.stream_ready_sent, 2, "{report:?}");
    assert_eq!(report.invalid_control_frames, 0, "{report:?}");
    pc.wait_idle();

    // So does the app after a restart, from its files.
    let headset = Headset::launch(&data.0, pc.endpoints);
    headset.wait_session(&pc);
    assert_eq!(headset.close().stream_starts, 1);
    pc.wait_idle();
    assert_eq!(pc.codes().len(), 1);

    // `pairings forget` on the PC while the server keeps running.
    let mut paired = pc.headsets();
    let id = paired.entries()[0].client_id;
    let prefix: String = id.iter().map(|byte| format!("{byte:02x}")).collect();
    paired.forget_prefix(&prefix).unwrap();
    paired.save(&pc.secrets).unwrap();

    let headset = Headset::launch(&data.0, pc.endpoints);
    let rejected = PairingPhase::Required(Some(PairingError::Rejected));
    headset.assert_waits(&pc, rejected);
    // The secret stays until a new pairing replaces it.
    assert!(headset.view().stored);

    // Pairing again works, with the same identity.
    let code = headset.request_code(&pc);
    headset.submit(&code);
    headset.wait_session(&pc);
    assert_eq!(pc.headsets().entries().len(), 1);
    assert_eq!(pc.headsets().entries()[0].client_id, id);
    assert_eq!(headset.close().stream_starts, 1);
    pc.wait_idle();

    // And the new secret is the one that authenticates.
    let headset = Headset::launch(&data.0, pc.endpoints);
    headset.wait_session(&pc);
    assert_eq!(headset.close().stream_starts, 1);
    pc.wait_idle();

    // A damaged file on the PC: it hangs up without a result and the headset
    // shows it instead of insisting.
    std::fs::write(&pc.secrets, "damaged\n").unwrap();
    let headset = Headset::launch(&data.0, pc.endpoints);
    headset.wait_pairing(PairingPhase::HostError);
    assert!(headset.view().stored);
    thread::sleep(QUIET);
    assert_eq!(headset.view().phase, PairingPhase::HostError);
    let report = headset.close();
    assert_eq!(report.stream_starts, 0);
    assert_eq!(report.connection_attempts, 3, "{report:?}");

    // Sessions: the first pairing, its reconnection, one restart, the new
    // pairing and one more restart.
    assert_eq!(pc.finish().sessions_established, 5);
}

#[test]
fn the_headset_gets_the_pc_games_and_opens_one() {
    use snail_protocol::{GameLaunchFailure, GameLaunchState};

    let pc_directory = Directory::new("games-pc");
    let data = Directory::new("games-headset");
    let mut pc = Pc::start(&pc_directory.0);
    let headset = Headset::launch(&data.0, pc.endpoints);
    headset.wait_pairing(PairingPhase::Required(None));
    let desktop = headset.worker.desktop();
    let games = desktop.games();
    assert!(games.view().listed_at.is_none(), "nothing before pairing");
    let code = headset.request_code(&pc);
    headset.submit(&code);
    headset.wait_session(&pc);

    wait_until("the game and its icon", || {
        games.view().games.iter().any(|game| game.icon.is_some())
    });
    let view = games.view();
    assert_eq!((view.connection, view.vr_active), (1, false));
    assert_eq!((view.games[0].app_id, &*view.games[0].name), (11, "One"));
    let icon = view.games[0].icon.clone().unwrap();
    assert_eq!(icon[..4], *b"\x89PNG");

    // Another VR game connects while this one opens.
    assert!(games.launch(11));
    wait_until("the PC to open it", || {
        pc.game_opened.load(Ordering::Acquire)
    });
    pc.games.set_client(Some(0));
    wait_until("the PC to report the other game", || {
        let view = games.view();
        view.vr_active && view.launch == GameLaunchState::Failed(11, GameLaunchFailure::OtherGame)
    });
    assert!(!games.launch(11));
    pc.games.set_client(None);
    wait_until("that game to close", || !games.view().vr_active);

    headset.close();
    assert!(games.view().games.is_empty());
    pc.finish();
}
