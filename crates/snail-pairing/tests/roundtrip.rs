//! Headset ↔ PC exchanges through the real wire bytes.

use std::fs;
use std::io;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use snail_core::SessionId;
use snail_pairing::{
    format_id, load_or_create_client_id, sha256, CodeKey, Exchange, ForgetError, HeadsetExchange,
    HeadsetIntent, HeadsetOutcome, HostEvent, HostReply, PairedHeadsets, PairedServers,
    PairingCode, PairingError, PairingHost, Random, Secret, StoreError, SystemRandom,
    CODE_LIFETIME, MAX_PAIRINGS, MAX_TOTAL_FAILURES, PAIRING_DISABLED_RETRY_SECS,
};
use snail_protocol::{
    decode_message, encode_message, Envelope, Message, PairingResponse, PairingResult,
    PairingStatus, ProtocolVersion, Sequence,
};

const SESSION: SessionId = SessionId::new(0x0123_4567_89ab_cdef_fedc_ba98_7654_3210);
const SERVER_ID: [u8; 16] = [0x5e; 16];
const CLIENT_ID: [u8; 16] = [0xc1; 16];

/// Deterministic, different on every call.
#[derive(Default)]
struct Counter(u64);

impl Random for Counter {
    fn fill(&mut self, bytes: &mut [u8]) -> io::Result<()> {
        for chunk in bytes.chunks_mut(32) {
            self.0 += 1;
            chunk.copy_from_slice(&sha256(&self.0.to_le_bytes())[..chunk.len()]);
        }
        Ok(())
    }
}

struct Broken;

impl Random for Broken {
    fn fill(&mut self, _: &mut [u8]) -> io::Result<()> {
        Err(io::Error::other("broken"))
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "snail-pairing-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn over_the_wire(message: Message<'static>) -> Message<'static> {
    let envelope = Envelope {
        version: ProtocolVersion::new(0, 7),
        session_id: SESSION,
        message,
    };
    let mut bytes = [0; 512];
    let length = encode_message(&envelope, &mut bytes).unwrap();
    match decode_message(&bytes[..length]).unwrap().message {
        Message::PairingChallenge(value) => Message::PairingChallenge(value),
        Message::PairingResponse(value) => Message::PairingResponse(value),
        Message::PairingResult(value) => Message::PairingResult(value),
        other => panic!("not a pairing message: {other:?}"),
    }
}

/// One connection: challenge, response, result. `tamper` sits on the network.
struct Link {
    host: PairingHost,
    random: Counter,
    stored: Option<Secret>,
    start: Instant,
}

impl Link {
    fn new() -> Self {
        Self {
            host: PairingHost::new(SERVER_ID),
            random: Counter::default(),
            stored: None,
            start: Instant::now(),
        }
    }

    fn connect_tampered(
        &mut self,
        intent: HeadsetIntent,
        at: u64,
        tamper: impl FnOnce(&mut PairingResult),
    ) -> (HostReply, HeadsetOutcome) {
        let issued = self
            .host
            .challenge(SESSION, Sequence::new(1), &mut self.random)
            .unwrap();
        let Message::PairingChallenge(challenge) =
            over_the_wire(Message::PairingChallenge(issued.message()))
        else {
            unreachable!()
        };
        assert_eq!(challenge.server_id, SERVER_ID);
        let (exchange, response) = HeadsetExchange::start(
            &challenge,
            SESSION,
            Sequence::new(7),
            CLIENT_ID,
            intent,
            &mut self.random,
        )
        .unwrap();
        let Message::PairingResponse(response) = over_the_wire(Message::PairingResponse(response))
        else {
            unreachable!()
        };
        let reply = self
            .host
            .respond(
                issued,
                &response,
                self.stored.as_ref(),
                self.start + Duration::from_secs(at),
                &mut self.random,
            )
            .unwrap();
        if let HostEvent::Paired { secret } = reply.event {
            self.stored = Some(secret);
        }
        let Message::PairingResult(mut result) =
            over_the_wire(Message::PairingResult(reply.result))
        else {
            unreachable!()
        };
        assert_eq!(result.sequence, Sequence::new(7));
        tamper(&mut result);
        let outcome = exchange.finish(&result);
        (reply, outcome)
    }

    fn connect(&mut self, intent: HeadsetIntent, at: u64) -> (HostReply, HeadsetOutcome) {
        let (reply, outcome) = self.connect_tampered(intent, at, |_| {});
        assert_eq!(reply.grants_session(), outcome.grants_session());
        (reply, outcome)
    }

    fn show_code(&mut self, at: u64) -> PairingCode {
        let (reply, outcome) = self.connect(HeadsetIntent::RequestCode, at);
        assert_eq!(outcome, HeadsetOutcome::CodeShown);
        match reply.event {
            HostEvent::CodeShown { code, .. } => code,
            other => panic!("{other:?}"),
        }
    }
}

fn wrong(code: PairingCode) -> HeadsetIntent {
    let value: u32 = code.as_str().parse().unwrap();
    let other = format!("{:04}", (value + 1) % 10_000);
    HeadsetIntent::SubmitCode(PairingCode::parse(&other).unwrap())
}

fn locked_for(seconds: u64) -> HeadsetOutcome {
    HeadsetOutcome::Locked {
        retry_after: Duration::from_secs(seconds),
    }
}

/// Values computed independently with Python's `hmac` module.
#[test]
fn derivations_match_fixed_vectors() {
    fn bytes<const N: usize>(from: u8) -> [u8; N] {
        std::array::from_fn(|index| from + index as u8)
    }
    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }
    let exchange = Exchange {
        nonce: bytes(0x00),
        session_id: SESSION,
        client_id: bytes(0x20),
        client_nonce: bytes(0x30),
    };
    let server_id: [u8; 16] = bytes(0x40);
    let secret = Secret::from_bytes(bytes(0x50));
    let key = CodeKey::derive(&PairingCode::parse("0427").unwrap(), &server_id);
    assert_eq!(
        hex(&exchange.transcript()),
        "000102030405060708090a0b0c0d0e0f1032547698badcfeefcdab8967452301\
         202122232425262728292a2b2c2d2e2f303132333435363738393a3b3c3d3e3f"
    );
    assert_eq!(
        hex(&exchange.auth_client_mac(&secret)),
        "773ee0793deff2a739a1ad02b9b8f8a4ac016b0dc77f82d79db693b9d5a063a7"
    );
    assert_eq!(
        hex(&exchange.auth_server_proof(&secret)),
        "7f1c67e918ab33c535ef4ead6681bb0b478085b23094c32b65a73ee1785ffb21"
    );
    assert_eq!(
        hex(&exchange.pair_client_mac(&key)),
        "62664619bcbb7e4dc4a19b0642172f4b95178d085e0f428c5592b7a2f158e207"
    );
    let wrapped = exchange.wrap_secret(&key, &secret);
    assert_eq!(
        hex(&wrapped),
        "ed47bdf371ed58754716b733a79809e5e95c6f7ba2060f6e49a1c1734f784094"
    );
    assert_eq!(
        hex(&exchange.pair_server_proof(&key, &wrapped)),
        "19e633fbb6e43547252498a46ca8e88d32017efe567583c0a08192161e32113e"
    );

    // T carries the session exactly as the envelope does.
    let envelope = Envelope {
        version: ProtocolVersion::new(0, 7),
        session_id: SESSION,
        message: Message::PairingResult(PairingResult::bare(
            Sequence::new(0),
            PairingStatus::NotPaired,
        )),
    };
    let mut wire = [0; 128];
    encode_message(&envelope, &mut wire).unwrap();
    assert_eq!(wire[16..32], exchange.transcript()[16..32]);
}

#[test]
fn pairs_then_authenticates() {
    let mut link = Link::new();
    let code = link.show_code(0);
    let (reply, outcome) = link.connect(HeadsetIntent::SubmitCode(code), 30);
    assert_eq!(reply.result.status, PairingStatus::Paired);
    let HeadsetOutcome::Paired { secret } = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(Some(secret), link.stored);
    assert_ne!(secret.as_bytes(), &reply.result.wrapped_secret);

    let (reply, outcome) = link.connect(HeadsetIntent::Authenticate(secret), 31);
    assert_eq!(reply.result.status, PairingStatus::Authenticated);
    assert_eq!(reply.result.wrapped_secret, [0; 32]);
    assert_eq!(outcome, HeadsetOutcome::Authenticated);

    // The code was single use.
    let (_, outcome) = link.connect(HeadsetIntent::SubmitCode(code), 32);
    assert_eq!(outcome, HeadsetOutcome::NotPaired);
}

#[test]
fn unknown_clients_and_wrong_secrets_are_not_paired() {
    let mut link = Link::new();
    let secret = Secret::from_bytes([9; 32]);
    let (reply, outcome) = link.connect(HeadsetIntent::Authenticate(secret), 0);
    assert_eq!(reply.event, HostEvent::NotPaired);
    assert_eq!(outcome, HeadsetOutcome::NotPaired);

    link.stored = Some(Secret::from_bytes([8; 32]));
    let (_, outcome) = link.connect(HeadsetIntent::Authenticate(secret), 1);
    assert_eq!(outcome, HeadsetOutcome::NotPaired);
}

#[test]
fn asking_again_keeps_the_code_and_the_attempts() {
    let mut link = Link::new();
    let code = link.show_code(0);
    let (reply, outcome) = link.connect(wrong(code), 1);
    assert_eq!(reply.event, HostEvent::WrongCode { attempts_left: 2 });
    assert_eq!(outcome, HeadsetOutcome::WrongCode);

    let (reply, _) = link.connect(HeadsetIntent::RequestCode, 100);
    assert_eq!(
        reply.event,
        HostEvent::CodeShown {
            code,
            expires_in: Duration::from_secs(20),
            newly_generated: false,
        }
    );
    let (reply, _) = link.connect(wrong(code), 101);
    assert_eq!(reply.event, HostEvent::WrongCode { attempts_left: 1 });
}

#[test]
fn codes_expire() {
    let mut link = Link::new();
    let code = link.show_code(0);
    let lifetime = CODE_LIFETIME.as_secs();
    let (reply, outcome) = link.connect(HeadsetIntent::SubmitCode(code), lifetime);
    assert_eq!(reply.event, HostEvent::NotPaired);
    assert_eq!(outcome, HeadsetOutcome::NotPaired);
    assert_eq!(link.stored, None);

    let (reply, _) = link.connect(HeadsetIntent::RequestCode, lifetime);
    assert!(matches!(
        reply.event,
        HostEvent::CodeShown {
            newly_generated: true,
            ..
        }
    ));
    // One second before the end it still works.
    let code = link.show_code(lifetime);
    let (_, outcome) = link.connect(HeadsetIntent::SubmitCode(code), 2 * lifetime - 1);
    assert!(outcome.grants_session());
}

#[test]
fn waiting_for_a_new_code_earns_no_attempts() {
    let mut link = Link::new();
    let code = link.show_code(0);
    link.connect(wrong(code), 1);
    link.connect(wrong(code), 2);
    let code = link.show_code(1_000);
    let (_, outcome) = link.connect(wrong(code), 1_001);
    assert_eq!(outcome, locked_for(60));
}

#[test]
fn three_wrong_codes_lock_and_each_lockout_doubles() {
    let mut link = Link::new();
    let mut now = 0;
    // The third round of wrong codes disables pairing instead (see below).
    for lockout in [60, 120] {
        let code = link.show_code(now);
        for _ in 0..2 {
            let (_, outcome) = link.connect(wrong(code), now);
            assert_eq!(outcome, HeadsetOutcome::WrongCode);
        }
        let (reply, outcome) = link.connect(wrong(code), now);
        assert_eq!(outcome, locked_for(lockout), "{reply:?}");
        // While locked: no new code, and the old one is gone.
        let later = now + 10;
        for intent in [HeadsetIntent::RequestCode, HeadsetIntent::SubmitCode(code)] {
            let (_, outcome) = link.connect(intent, later);
            assert_eq!(outcome, locked_for(lockout - 10));
        }
        let (_, outcome) = link.connect(HeadsetIntent::RequestCode, now + lockout - 1);
        assert_eq!(outcome, locked_for(1));
        now += lockout;
        let (_, outcome) = link.connect(HeadsetIntent::SubmitCode(code), now);
        assert_eq!(outcome, HeadsetOutcome::NotPaired);
    }

    // A paired headset is not affected by the lockout of others.
    let mut link = Link::new();
    let secret = Secret::from_bytes([3; 32]);
    let code = link.show_code(now);
    for _ in 0..3 {
        link.connect(wrong(code), now);
    }
    link.stored = Some(secret);
    let (_, outcome) = link.connect(HeadsetIntent::Authenticate(secret), now);
    assert_eq!(outcome, HeadsetOutcome::Authenticated);

    // A successful pairing starts over at one minute.
    let mut link = Link::new();
    let code = link.show_code(now);
    for _ in 0..3 {
        link.connect(wrong(code), now);
    }
    now += 60;
    let code = link.show_code(now);
    let (_, outcome) = link.connect(HeadsetIntent::SubmitCode(code), now);
    assert!(outcome.grants_session());
    let code = link.show_code(now);
    link.connect(wrong(code), now);
    link.connect(wrong(code), now);
    let (_, outcome) = link.connect(wrong(code), now);
    assert_eq!(outcome, locked_for(60));
}

/// Shows a code and answers it wrong `times` times, returning the last outcome.
fn guess(link: &mut Link, at: u64, times: usize) -> HeadsetOutcome {
    let code = link.show_code(at);
    let mut outcome = HeadsetOutcome::CodeShown;
    for _ in 0..times {
        outcome = link.connect(wrong(code), at).1;
    }
    outcome
}

#[test]
fn nine_wrong_codes_disable_pairing_until_restart() {
    let disabled = locked_for(u64::from(PAIRING_DISABLED_RETRY_SECS));
    let mut link = Link::new();
    assert_eq!(guess(&mut link, 0, 3), locked_for(60));
    assert_eq!(guess(&mut link, 60, 3), locked_for(120));
    let code = link.show_code(180);
    link.connect(wrong(code), 180);
    link.connect(wrong(code), 180);
    assert!(!link.host.pairing_disabled());
    let (reply, outcome) = link.connect(wrong(code), 180);
    assert_eq!(outcome, disabled);
    assert_eq!(reply.result.retry_after_secs, u16::MAX);
    assert_eq!(MAX_TOTAL_FAILURES, 9);
    assert!(link.host.pairing_disabled());

    // Waiting does not help, and the code that was active is gone.
    for at in [181, 10_000, 1_000_000] {
        for intent in [HeadsetIntent::RequestCode, HeadsetIntent::SubmitCode(code)] {
            let (reply, outcome) = link.connect(intent, at);
            assert_eq!(outcome, disabled, "{reply:?}");
        }
    }
    // Paired headsets keep working.
    let secret = Secret::from_bytes([3; 32]);
    link.stored = Some(secret);
    let (_, outcome) = link.connect(HeadsetIntent::Authenticate(secret), 200);
    assert_eq!(outcome, HeadsetOutcome::Authenticated);
    assert!(link.host.pairing_disabled());
    // A restart is a new host.
    assert!(!PairingHost::new(SERVER_ID).pairing_disabled());
}

#[test]
fn a_successful_pairing_clears_the_total_of_wrong_codes() {
    let mut link = Link::new();
    let mut now = 0;
    for _ in 0..2 {
        // Eight wrong codes, then the right one.
        assert_eq!(guess(&mut link, now, 3), locked_for(60));
        assert_eq!(guess(&mut link, now + 60, 3), locked_for(120));
        assert_eq!(guess(&mut link, now + 180, 2), HeadsetOutcome::WrongCode);
        let code = link.show_code(now + 181);
        let (_, outcome) = link.connect(HeadsetIntent::SubmitCode(code), now + 181);
        assert!(outcome.grants_session());
        now += 1_000;
    }
    assert!(!link.host.pairing_disabled());
}

#[test]
fn the_headset_rejects_false_or_altered_proofs() {
    // Pairing: altered proof, altered wrapped secret.
    for tamper in [
        (|result: &mut PairingResult| result.server_proof[0] ^= 1) as fn(&mut PairingResult),
        |result| result.wrapped_secret[31] ^= 1,
    ] {
        let mut link = Link::new();
        let code = link.show_code(0);
        let (_, outcome) = link.connect_tampered(HeadsetIntent::SubmitCode(code), 1, tamper);
        assert_eq!(outcome, HeadsetOutcome::UntrustedServer);
    }
    // Authentication: a server without the secret.
    let mut link = Link::new();
    let secret = Secret::from_bytes([4; 32]);
    link.stored = Some(secret);
    let (_, outcome) = link.connect_tampered(HeadsetIntent::Authenticate(secret), 0, |result| {
        result.server_proof = [0xaa; 32];
    });
    assert_eq!(outcome, HeadsetOutcome::UntrustedServer);
}

#[test]
fn the_headset_rejects_answers_that_do_not_fit_its_request() {
    let secret = Secret::from_bytes([4; 32]);
    let code = PairingCode::parse("0000").unwrap();
    for (intent, status) in [
        (HeadsetIntent::Authenticate(secret), PairingStatus::Paired),
        (
            HeadsetIntent::Authenticate(secret),
            PairingStatus::CodeShown,
        ),
        (HeadsetIntent::RequestCode, PairingStatus::Authenticated),
        (HeadsetIntent::RequestCode, PairingStatus::Paired),
        (
            HeadsetIntent::SubmitCode(code),
            PairingStatus::Authenticated,
        ),
        (HeadsetIntent::SubmitCode(code), PairingStatus::CodeShown),
    ] {
        let mut link = Link::new();
        let (_, outcome) = link.connect_tampered(intent, 0, |result| {
            *result = PairingResult::bare(result.sequence, status);
        });
        assert_eq!(outcome, HeadsetOutcome::UntrustedServer, "{status:?}");
    }
}

#[test]
fn a_response_does_not_work_for_another_challenge_or_session() {
    let mut host = PairingHost::new(SERVER_ID);
    let mut random = Counter::default();
    let secret = Secret::from_bytes([4; 32]);
    let now = Instant::now();
    let first = host
        .challenge(SESSION, Sequence::new(1), &mut random)
        .unwrap();
    let (_, response) = HeadsetExchange::start(
        &first.message(),
        SESSION,
        Sequence::new(1),
        CLIENT_ID,
        HeadsetIntent::Authenticate(secret),
        &mut random,
    )
    .unwrap();
    let mut status = |issued, response: &PairingResponse| {
        host.respond(issued, response, Some(&secret), now, &mut Counter(1_000))
            .unwrap()
            .result
            .status
    };
    let second = PairingHost::new(SERVER_ID)
        .challenge(SESSION, Sequence::new(1), &mut random)
        .unwrap();
    assert_eq!(status(second, &response), PairingStatus::NotPaired);
    assert_eq!(status(first, &response), PairingStatus::Authenticated);
}

#[test]
fn a_failing_random_source_changes_nothing() {
    let mut link = Link::new();
    let code = link.show_code(0);
    let issued = link
        .host
        .challenge(SESSION, Sequence::new(1), &mut link.random)
        .unwrap();
    let (_, response) = HeadsetExchange::start(
        &issued.message(),
        SESSION,
        Sequence::new(1),
        CLIENT_ID,
        HeadsetIntent::SubmitCode(code),
        &mut link.random,
    )
    .unwrap();
    assert!(link
        .host
        .respond(issued, &response, None, link.start, &mut Broken)
        .is_err());
    // The code is still there.
    let (_, outcome) = link.connect(HeadsetIntent::SubmitCode(code), 1);
    assert!(outcome.grants_session());
}

/// The whole flow with both secrets files, as the applications use it.
#[test]
fn the_files_of_both_ends_survive_a_restart() {
    let directory = TempDir::new();
    let pc_file = directory.file("config/snailxr/paired_headsets");
    let id_file = directory.file("headset/snailxr_client_id");
    let quest_file = directory.file("headset/snailxr_pairings");
    let address: IpAddr = "192.0.2.10".parse().unwrap();
    let mut random = SystemRandom;
    let client_id = load_or_create_client_id(&id_file, &mut random).unwrap();
    assert_eq!(
        load_or_create_client_id(&id_file, &mut Broken).unwrap(),
        client_id
    );

    let now = Instant::now();
    let connect = |host: &mut PairingHost, intent| -> (HostReply, HeadsetOutcome) {
        let mut random = SystemRandom;
        let issued = host
            .challenge(SESSION, Sequence::new(1), &mut random)
            .unwrap();
        let (exchange, response) = HeadsetExchange::start(
            &issued.message(),
            SESSION,
            Sequence::new(1),
            client_id,
            intent,
            &mut random,
        )
        .unwrap();
        let reply = host
            .respond_with_store(issued, &response, &pc_file, "Quest 3\n", now, &mut random)
            .unwrap();
        let outcome = exchange.finish(&reply.result);
        (reply, outcome)
    };

    let mut host = PairingHost::new(SERVER_ID);
    let (reply, _) = connect(&mut host, HeadsetIntent::RequestCode);
    let HostEvent::CodeShown { code, .. } = reply.event else {
        panic!("{reply:?}");
    };
    assert!(!pc_file.exists());
    let (reply, outcome) = connect(&mut host, HeadsetIntent::SubmitCode(code));
    let HeadsetOutcome::Paired { secret } = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(reply.evicted, None);
    let mut servers = PairedServers::load(&quest_file).unwrap();
    assert!(!servers.requires_pairing(Some(&SERVER_ID), address));
    servers.insert(SERVER_ID, secret, Some(address));
    servers.save(&quest_file).unwrap();

    // Both restart.
    let mut host = PairingHost::new(SERVER_ID);
    let servers = PairedServers::load(&quest_file).unwrap();
    assert!(servers.requires_pairing(None, address));
    let stored = *servers.secret(&SERVER_ID).unwrap();
    let (_, outcome) = connect(&mut host, HeadsetIntent::Authenticate(stored));
    assert_eq!(outcome, HeadsetOutcome::Authenticated);

    let mut headsets = PairedHeadsets::load(&pc_file).unwrap();
    assert_eq!(headsets.entries()[0].name, "Quest 3");
    #[cfg(unix)]
    for path in [&pc_file, &quest_file, &id_file] {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{path:?}");
    }
    for folder in ["config/snailxr", "headset"] {
        for entry in fs::read_dir(directory.file(folder)).unwrap() {
            let name = entry.unwrap().file_name();
            assert!(!name.to_string_lossy().ends_with(".tmp"), "{name:?}");
        }
    }

    // `pairings forget` applies to the running server.
    let prefix = format_id(&client_id)[..6].to_uppercase();
    headsets.forget_prefix(&prefix).unwrap();
    headsets.save(&pc_file).unwrap();
    let (_, outcome) = connect(&mut host, HeadsetIntent::Authenticate(stored));
    assert_eq!(outcome, HeadsetOutcome::NotPaired);
}

#[test]
fn damaged_files_are_errors_and_stay_untouched() {
    let directory = TempDir::new();
    let path = directory.file("pairings");
    let secret = "ab".repeat(32);
    let id = "01".repeat(16);
    let good_headset = format!("version=1\nheadset={id} {secret} Quest\n");
    let good_server = format!("version=1\nserver={id} {secret} -\n");
    fs::write(&path, &good_headset).unwrap();
    assert_eq!(PairedHeadsets::load(&path).unwrap().entries().len(), 1);
    fs::write(&path, &good_server).unwrap();
    assert_eq!(PairedServers::load(&path).unwrap().entries().len(), 1);

    let broken = |text: &str| -> Vec<String> {
        vec![
            String::new(),
            text[..text.len() - 1].to_owned(),
            text.replace("version=1", "version=2"),
            text.replace(&id, &id[1..]),
            text.replace(&secret, &"zz".repeat(32)),
            text.replace("version=1\n", ""),
            format!("{text}{}", &text["version=1\n".len()..]),
            format!("{text}extra=1\n"),
        ]
    };
    for text in broken(&good_headset) {
        fs::write(&path, &text).unwrap();
        let error = PairedHeadsets::load(&path).unwrap_err();
        assert!(matches!(error, StoreError::Damaged { .. }), "{text:?}");
        assert!(!error.to_string().contains(&secret));
    }
    for text in broken(&good_server) {
        fs::write(&path, &text).unwrap();
        assert!(PairedServers::load(&path).is_err(), "{text:?}");
    }
    for text in [
        good_server.replace(" -\n", " nowhere\n"),
        good_server.replace(" -\n", " - more\n"),
        good_server.replace(" -\n", "\n"),
    ] {
        fs::write(&path, &text).unwrap();
        assert!(PairedServers::load(&path).is_err(), "{text:?}");
    }
    fs::write(&path, vec![b'\n'; 9_000]).unwrap();
    assert!(matches!(
        PairedHeadsets::load(&path),
        Err(StoreError::TooLarge)
    ));
    assert!(matches!(
        PairedHeadsets::load(&directory.0),
        Err(StoreError::Io(_))
    ));
    assert!(load_or_create_client_id(&path, &mut SystemRandom).is_err());
    assert_eq!(fs::read(&path).unwrap().len(), 9_000);

    // A server never overwrites a damaged file, not even to pair.
    fs::write(&path, "garbage\n").unwrap();
    let mut host = PairingHost::new(SERVER_ID);
    let issued = host
        .challenge(SESSION, Sequence::new(1), &mut SystemRandom)
        .unwrap();
    let (_, response) = HeadsetExchange::start(
        &issued.message(),
        SESSION,
        Sequence::new(1),
        CLIENT_ID,
        HeadsetIntent::RequestCode,
        &mut SystemRandom,
    )
    .unwrap();
    let error = host.respond_with_store(
        issued,
        &response,
        &path,
        "Quest",
        Instant::now(),
        &mut SystemRandom,
    );
    assert!(matches!(
        error,
        Err(PairingError::Store(StoreError::Damaged { .. }))
    ));
    assert_eq!(fs::read_to_string(&path).unwrap(), "garbage\n");
}

#[test]
fn files_keep_sixteen_entries_and_forget_by_prefix() {
    let directory = TempDir::new();
    let path = directory.file("paired_headsets");
    let secret = Secret::from_bytes([1; 32]);
    let mut headsets = PairedHeadsets::default();
    let long_name = "ñ".repeat(100);
    for index in 1..=MAX_PAIRINGS as u8 {
        assert_eq!(headsets.insert([index; 16], secret, &long_name), None);
    }
    // Pairing again refreshes the entry instead of adding one.
    assert_eq!(headsets.insert([1; 16], secret, "\u{1b}\n  "), None);
    assert_eq!(headsets.entries().last().unwrap().name, "headset");
    let evicted = headsets.insert([0xfe; 16], secret, "new").unwrap();
    assert_eq!(evicted.client_id, [2; 16]);
    assert_eq!(headsets.entries().len(), MAX_PAIRINGS);
    headsets.save(&path).unwrap();
    assert_eq!(PairedHeadsets::load(&path).unwrap(), headsets);
    assert_eq!(headsets.entries()[0].name, "ñ".repeat(32));

    // Control characters around whitespace and zero client_id are rejected/sanitized.
    headsets.insert([0x0f; 16], secret, "\x1b   \x1b");
    assert_eq!(headsets.entries().last().unwrap().name, "headset");
    let zero_id = "00".repeat(16);
    let zero_text = format!("version=1\nheadset={zero_id} {} Quest\n", "aa".repeat(32));
    fs::write(&path, &zero_text).unwrap();
    assert!(matches!(
        PairedHeadsets::load(&path),
        Err(StoreError::Damaged { .. })
    ));
    let space_text = format!(
        "version=1\nheadset={} {}    \n",
        "11".repeat(16),
        "aa".repeat(32)
    );
    fs::write(&path, &space_text).unwrap();
    assert!(matches!(
        PairedHeadsets::load(&path),
        Err(StoreError::Damaged { .. })
    ));
    headsets.save(&path).unwrap();

    assert_eq!(headsets.forget_prefix(""), Err(ForgetError::NotFound));
    assert_eq!(headsets.forget_prefix("xy"), Err(ForgetError::NotFound));
    assert_eq!(headsets.forget_prefix("0"), Err(ForgetError::Ambiguous));
    assert_eq!(headsets.forget_prefix("fe").unwrap().name, "new");
    headsets.clear();
    headsets.save(&path).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "version=1\n");

    let mut servers = PairedServers::default();
    let address: IpAddr = "192.0.2.1".parse().unwrap();
    let mapped: IpAddr = "::ffff:192.0.2.1".parse().unwrap();
    for index in 0..=MAX_PAIRINGS as u8 {
        let evicted = servers.insert([index; 16], secret, Some(address));
        assert_eq!(evicted.is_some(), index == MAX_PAIRINGS as u8);
    }
    // An address belongs to the last PC seen there.
    let known = servers.entries().iter().filter(|e| e.address.is_some());
    assert_eq!(known.count(), 1);
    assert!(servers.requires_pairing(None, mapped));
    assert!(!servers.note_address(&[0xaa; 16], address));
    assert!(!servers.note_address(&[MAX_PAIRINGS as u8; 16], mapped));
    assert!(servers.note_address(&[2; 16], address));
    let other: IpAddr = "192.0.2.2".parse().unwrap();
    assert!(!servers.requires_pairing(None, other));
    assert!(servers.requires_pairing(Some(&[2; 16]), other));
    servers.save(&path).unwrap();
    assert_eq!(PairedServers::load(&path).unwrap(), servers);

    // IPv4-mapped IPv6 addresses in snailxr_pairings are canonicalized on load.
    let mapped_file = format!(
        "version=1\nserver={} {} ::ffff:192.0.2.1\n",
        "12".repeat(16),
        "bb".repeat(32)
    );
    fs::write(&path, mapped_file).unwrap();
    let loaded_mapped = PairedServers::load(&path).unwrap();
    assert!(loaded_mapped.requires_pairing(None, address));
    assert!(loaded_mapped.requires_pairing(None, mapped));

    assert!(servers.forget(&[2; 16]));
    assert!(!servers.requires_pairing(None, address));

    // Evicting the oldest entry preserves its address in the returned record
    // even if the new entry claims the same IP.
    let mut cap = PairedServers::default();
    for index in 0..MAX_PAIRINGS as u8 {
        let ip: IpAddr = format!("192.0.2.{}", index + 10).parse().unwrap();
        assert_eq!(cap.insert([index; 16], secret, Some(ip)), None);
    }
    let claimed: IpAddr = "192.0.2.10".parse().unwrap();
    let evicted = cap.insert([0xaa; 16], secret, Some(claimed)).unwrap();
    assert_eq!(evicted.server_id, [0; 16]);
    assert_eq!(evicted.address, Some(claimed));
}

#[test]
fn mismatched_result_sequence_is_untrusted() {
    let mut link = Link::new();
    let (_, outcome) = link.connect_tampered(HeadsetIntent::RequestCode, 0, |result| {
        result.sequence = Sequence::new(99);
    });
    assert_eq!(outcome, HeadsetOutcome::UntrustedServer);
}
