use super::wait_precisely;
use snail_protocol::current_version;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::thread;
use std::time::{Duration, Instant};

use snail_core::{Capabilities, ClockDomain, DurationNs, Pose, SessionId, TimestampNs};
use snail_protocol::{
    decode_message, encode_message, CapabilityFlags, ClientHello, CodecId, CodecSet, Disconnect,
    DisconnectReason, EndpointCapabilities, Envelope, FrameFlags, FrameMetadata, KeyframeReason,
    KeyframeRequest, Message, PoseFlags, Sequence, StreamId, StreamReady, TrackedPose,
    TrackingPacket, VideoPacket,
};
use snail_transport::{ControlReceiveOutcome, TcpControlStream};

use super::{
    apply_pointer_tick, avc_tracking_admission, record_avc_lead_bucket, send_control,
    synthetic_byte, AvcTrackingAdmission, M7SyntheticServer, PointerSink, SyntheticServerConfig,
    CONFIG_REVISION, CONTROL_FRAME_LIMIT, M7_SYNTHETIC_DATAGRAM_BYTES, M7_SYNTHETIC_FRAME_BYTES,
    STREAM_ID,
};
use crate::SessionEndReason;

fn localhost() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)
}

#[test]
fn precise_wait_reaches_its_target() {
    for micros in [40, 400] {
        let target = Instant::now() + Duration::from_micros(micros);
        wait_precisely(target);
        assert!(Instant::now() >= target);
    }
}

#[test]
fn live_source_uses_native_clock_and_drops_expired_or_revoked_fragments() {
    let mut config =
        SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(1), 20);
    config.source = super::VideoSourceProfile::PcvrAvcSbs;
    let mut server = M7SyntheticServer::bind(config).unwrap();
    let native = snail_local_ipc::SystemMonotonicClock.now().unwrap();
    let server_now = server.clock.now().unwrap();
    assert!(server_now.as_nanos().abs_diff(native.as_nanos()) < 100_000_000);
    let receiver = UdpSocket::bind(localhost()).unwrap();
    receiver
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let peer = receiver.local_addr().unwrap();
    let mailbox = crate::LiveVideoMailbox::default();
    assert!(mailbox.activate_spatial_revision(1));
    let mut frame = crate::live_video::tests::frame(29);
    frame.metadata.source_time = server_now;
    let count = frame.bytes.len().div_ceil(super::FRAGMENT_DATA_BYTES) as u64;
    let deadline = server_now
        .checked_add(DurationNs::new(1_000_000_000))
        .unwrap();
    let super::LiveSendOutcome {
        sent,
        abandoned: blocked,
        expired,
        revoked,
        ..
    } = server
        .send_live_frame(
            peer,
            SessionId::new(7),
            STREAM_ID,
            &frame,
            Sequence::new(0),
            deadline,
            &mailbox,
        )
        .unwrap();
    assert_eq!((sent, blocked, expired, revoked), (count, 0, 0, 0));
    let mut bytes = [0u8; M7_SYNTHETIC_DATAGRAM_BYTES];
    let mut reconstructed = Vec::new();
    for _ in 0..count {
        let (len, _) = receiver.recv_from(&mut bytes).unwrap();
        let envelope = decode_message(&bytes[..len]).unwrap();
        let Message::Video(packet) = envelope.message else {
            panic!("not video")
        };
        assert_eq!(packet.metadata, frame.metadata);
        reconstructed.extend_from_slice(packet.payload);
    }
    assert_eq!(reconstructed, frame.bytes);
    let expired_time = TimestampNs::new(ClockDomain::Pc, server_now.as_nanos() - 1);
    let super::LiveSendOutcome {
        sent,
        expired,
        revoked,
        ..
    } = server
        .send_live_frame(
            peer,
            SessionId::new(7),
            STREAM_ID,
            &frame,
            Sequence::new(50),
            expired_time,
            &mailbox,
        )
        .unwrap();
    assert_eq!((sent, expired, revoked), (0, count, 0));
    mailbox.revoke_spatial_revision();
    let super::LiveSendOutcome {
        sent,
        expired,
        revoked,
        ..
    } = server
        .send_live_frame(
            peer,
            SessionId::new(7),
            STREAM_ID,
            &frame,
            Sequence::new(100),
            deadline,
            &mailbox,
        )
        .unwrap();
    assert_eq!((sent, expired, revoked), (0, 0, count));
}

#[test]
fn avc_admission_requires_mapping_and_conservative_target_lead() {
    let received_at = TimestampNs::new(ClockDomain::Pc, 100_000_000);
    let mut latest = crate::LatestTracking {
        packet: tracking(0),
        received_at,
        mapped_observed_at: None,
        estimated_uplink_transit: None,
        target_lead_ns: None,
        mapping_revision: None,
        mapping_uncertainty: None,
    };
    assert_eq!(
        avc_tracking_admission(latest, received_at, 8),
        AvcTrackingAdmission::NoMapping
    );
    latest.target_lead_ns = Some(15_000_000);
    latest.mapping_uncertainty = Some(DurationNs::new(2_000_000));
    assert_eq!(
        avc_tracking_admission(latest, received_at, 8),
        AvcTrackingAdmission::Ready(13_000_000)
    );
    assert_eq!(
        avc_tracking_admission(latest, received_at, 13),
        AvcTrackingAdmission::InsufficientLead(13_000_000)
    );
    assert_eq!(
        avc_tracking_admission(latest, TimestampNs::new(ClockDomain::Pc, 106_000_000), 8),
        AvcTrackingAdmission::InsufficientLead(7_000_000)
    );
    latest.target_lead_ns = Some(-1);
    assert_eq!(
        avc_tracking_admission(latest, received_at, 8),
        AvcTrackingAdmission::InsufficientLead(-2_000_001)
    );
    assert_eq!(
        avc_tracking_admission(latest, TimestampNs::new(ClockDomain::Pc, 99_000_000), 8),
        AvcTrackingAdmission::InvalidAge
    );
}

#[test]
fn avc_conservative_lead_buckets_have_fixed_boundaries() {
    let mut buckets = [0; 5];
    for lead in [
        -1, 7_999_999, 8_000_000, 9_999_999, 10_000_000, 11_999_999, 12_000_000, 15_999_999,
        16_000_000,
    ] {
        record_avc_lead_bucket(&mut buckets, lead);
    }
    assert_eq!(buckets, [2, 2, 2, 2, 1]);
}

#[test]
fn m7_process_requires_ready_rejects_stale_data_and_stops_finitely() {
    let mut config =
        SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_millis(500), 4);
    config.handshake_timeout = Duration::from_millis(200);
    config.peer_timeout = Duration::from_millis(300);
    let server = M7SyntheticServer::bind(config).expect("localhost endpoints bind");
    let endpoints = server.endpoints();
    let server_thread = thread::spawn(move || server.run().expect("M7 server succeeds"));

    let stream = TcpStream::connect(endpoints.control).expect("control connects");
    let mut control =
        TcpControlStream::from_stream(stream, CONTROL_FRAME_LIMIT).expect("client control wraps");
    send_control(
        &mut control,
        Envelope {
            version: current_version(),
            session_id: SessionId::new(0),
            message: Message::ClientHello(ClientHello {
                sequence: Sequence::new(0),
                version: current_version(),
                client_name: "m7-process-test",
                capabilities: synthetic_client_capabilities(),
            }),
        },
        Duration::from_millis(200),
        Duration::from_millis(1),
    )
    .expect("client hello sends");

    let hello = receive_control(&mut control);
    let Message::ServerHello(hello) = hello.message else {
        panic!("expected ServerHello")
    };
    let session_id = hello.session_id;
    assert!(hello.capabilities.codecs.contains(CodecId::SYNTHETIC_LAB));

    let start = receive_control(&mut control);
    let Message::StreamStart(start) = start.message else {
        panic!("expected StreamStart")
    };
    assert_eq!(start.stream_id, STREAM_ID);
    assert_eq!(start.config_revision, CONFIG_REVISION);
    assert_eq!(start.initial_frame_id.get(), 1);
    assert!(synthetic_client_capabilities().supports(start.configuration));

    let wrong_stream = StreamId::new(STREAM_ID.get() + 1).unwrap();
    send_control_message(
        &mut control,
        session_id,
        Message::StreamReady(StreamReady {
            sequence: Sequence::new(1),
            stream_id: wrong_stream,
            config_revision: CONFIG_REVISION,
        }),
    );
    send_control_message(
        &mut control,
        session_id,
        Message::StreamReady(StreamReady {
            sequence: Sequence::new(2),
            stream_id: STREAM_ID,
            config_revision: CONFIG_REVISION,
        }),
    );
    // A repeated readiness message is harmless to the stream but remains
    // observable as unexpected control after the transition completed.
    send_control_message(
        &mut control,
        session_id,
        Message::StreamReady(StreamReady {
            sequence: Sequence::new(2),
            stream_id: STREAM_ID,
            config_revision: CONFIG_REVISION,
        }),
    );

    let udp = UdpSocket::bind(localhost()).expect("client UDP binds");
    udp.set_read_timeout(Some(Duration::from_millis(300)))
        .unwrap();

    // A validly encoded prior-session video datagram cannot establish the
    // UDP peer and cannot trigger a PC frame.
    let stale_session = SessionId::new(session_id.get().wrapping_add(1));
    let stale_payload = [7_u8; 1];
    let stale = VideoPacket {
        sequence: Sequence::new(0),
        stream_id: STREAM_ID,
        metadata: FrameMetadata {
            frame_id: snail_core::FrameId::new(99),
            config_revision: CONFIG_REVISION,
            source_time: TimestampNs::new(ClockDomain::Pc, 1),
            target_display_time: TimestampNs::new(ClockDomain::Headset, 2),
            render_pose_time: TimestampNs::new(ClockDomain::Headset, 2),
            render_pose: Pose::IDENTITY,
            reference_space_generation: 1,
            flags: FrameFlags::DISCARDABLE,
        },
        packet_index: 0,
        packet_count: 1,
        fragment_offset: 0,
        encoded_frame_len: 1,
        payload: &stale_payload,
    };
    send_datagram(
        &udp,
        endpoints.realtime,
        stale_session,
        Message::Video(stale),
    );

    for sequence in 0..3 {
        send_datagram(
            &udp,
            endpoints.realtime,
            session_id,
            Message::Tracking(tracking(sequence)),
        );
    }

    let mut seen_fragments = [[false; 4]; 3];
    let mut received_packets = 0_usize;
    while received_packets < 12 {
        let mut bytes = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
        let (received, peer) = udp.recv_from(&mut bytes).expect("video fragment arrives");
        assert_eq!(peer, endpoints.realtime);
        let envelope = decode_message(&bytes[..received]).expect("video decodes");
        assert_eq!(envelope.session_id, session_id);
        let Message::Video(packet) = envelope.message else {
            panic!("expected video")
        };
        let frame_index = usize::try_from(packet.metadata.frame_id.get() - 1).unwrap();
        assert!(frame_index < 3);
        assert_eq!(packet.stream_id, STREAM_ID);
        assert_eq!(packet.metadata.config_revision, CONFIG_REVISION);
        assert_eq!(packet.encoded_frame_len as usize, M7_SYNTHETIC_FRAME_BYTES);
        assert_eq!(packet.packet_count, 4);
        let packet_index = usize::from(packet.packet_index);
        assert!(!seen_fragments[frame_index][packet_index]);
        seen_fragments[frame_index][packet_index] = true;
        let offset = packet.fragment_offset as usize;
        assert!(
            packet
                .payload
                .iter()
                .enumerate()
                .all(|(index, byte)| *byte
                    == synthetic_byte(packet.metadata.frame_id, offset + index))
        );
        let source_tracking = tracking(u32::try_from(frame_index).unwrap());
        assert_eq!(
            packet.metadata.target_display_time,
            source_tracking.target_display_time
        );
        assert_eq!(packet.metadata.render_pose_time, source_tracking.pose_time);
        assert_eq!(packet.metadata.render_pose, source_tracking.head.pose);
        received_packets += 1;
    }
    assert!(seen_fragments.iter().flatten().all(|seen| *seen));

    send_control_message(
        &mut control,
        session_id,
        Message::KeyframeRequest(KeyframeRequest {
            sequence: Sequence::new(3),
            stream_id: STREAM_ID,
            reason: KeyframeReason::FrameLoss,
            last_good_frame: snail_core::FrameId::new(3),
        }),
    );
    send_datagram(
        &udp,
        endpoints.realtime,
        session_id,
        Message::Tracking(tracking(3)),
    );
    for packet_index in 0..4 {
        let mut bytes = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
        let (received, _) = udp
            .recv_from(&mut bytes)
            .expect("recovery fragment arrives");
        let envelope = decode_message(&bytes[..received]).expect("recovery video decodes");
        let Message::Video(packet) = envelope.message else {
            panic!("expected recovery video")
        };
        assert_eq!(packet.packet_index, packet_index);
        assert_eq!(packet.metadata.frame_id.get(), 4);
        assert!(packet.metadata.flags.contains(FrameFlags::KEYFRAME));
    }

    let stop = receive_control(&mut control);
    assert!(matches!(
        stop.message,
        Message::StreamStop(message)
            if message.stream_id == STREAM_ID
                && message.reason == snail_protocol::StreamStopReason::Requested
    ));
    send_control_message(
        &mut control,
        session_id,
        Message::Disconnect(Disconnect {
            sequence: Sequence::new(3),
            reason: DisconnectReason::Requested,
        }),
    );

    let report = server_thread.join().expect("server joins");
    assert_eq!(report.sessions_established, 1);
    let session = report.last_session.expect("session report exists");
    assert!(session.stream_ready);
    assert_eq!(session.invalid_control_frames, 2);
    assert_eq!(session.frames_attempted, 4);
    assert_eq!(session.frames_sent_complete, 4);
    assert_eq!(session.video_packets_sent, 16);
    assert_eq!(session.video_packet_would_block, 0);
    assert_eq!(session.first_frame_id, Some(1));
    assert_eq!(session.last_frame_id, Some(4));
    assert_eq!(session.keyframe_requests_received, 1);
    assert_eq!(session.recovery_keyframes_sent, 1);
    assert_eq!(session.end_reason, SessionEndReason::PeerRequested);
    assert_eq!(session.receiver.invalid_datagrams, 1);
    assert_eq!(session.receiver.tracking_accepted, 4);
}

#[test]
fn deterministic_bytes_depend_on_stable_frame_identity_and_offset() {
    assert_eq!(synthetic_byte(snail_core::FrameId::new(1), 0), 31);
    assert_eq!(synthetic_byte(snail_core::FrameId::new(1), 1), 48);
    assert_ne!(
        synthetic_byte(snail_core::FrameId::new(1), 99),
        synthetic_byte(snail_core::FrameId::new(2), 99)
    );
}

#[test]
fn avc_profile_is_explicit_bounded_and_not_synthetic() {
    let source = super::VideoSourceProfile::AvcFixture;
    assert!(source.capabilities().codecs.contains(CodecId::AVC));
    assert!(!source
        .capabilities()
        .codecs
        .contains(CodecId::SYNTHETIC_LAB));
    assert!(!synthetic_client_capabilities().supports(source.configuration()));
    let mut config = SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(1), 8);
    config.source = source;
    assert!(config.validate().is_ok());
    config.min_avc_send_lead_ms = 7;
    assert!(config.validate().is_err());
    config.min_avc_send_lead_ms = 16;
    assert!(config.validate().is_ok());
    config.min_avc_send_lead_ms = 17;
    assert!(config.validate().is_err());
    config.min_avc_send_lead_ms = 8;

    let mut pcvr_cfg =
        SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(1), 8);
    pcvr_cfg.source = super::VideoSourceProfile::PcvrAvcSbs;
    pcvr_cfg.min_avc_send_lead_ms = 1;
    assert!(pcvr_cfg.validate().is_err());
    pcvr_cfg.min_avc_send_lead_ms = 2;
    assert!(pcvr_cfg.validate().is_ok());
    pcvr_cfg.min_avc_send_lead_ms = 4;
    assert!(pcvr_cfg.validate().is_ok());
    pcvr_cfg.min_avc_send_lead_ms = 17;
    assert!(pcvr_cfg.validate().is_err());
    config.frame_count = 18_000;
    assert!(config.validate().is_ok());
    config.frame_count = 18_001;
    assert!(config.validate().is_err());
    config.frame_count = 8;
    config.impairment = super::SyntheticImpairment::Qualification;
    assert!(config.validate().is_err());
    config.impairment = super::SyntheticImpairment::AvcQualification;
    assert!(config.validate().is_ok());
    config.impairment = super::SyntheticImpairment::AvcLateFrame;
    assert!(config.validate().is_ok());
    config.impairment = super::SyntheticImpairment::AvcDeferredRecovery;
    assert!(config.validate().is_err());
    config.impairment = super::SyntheticImpairment::AvcWholeFrameLoss;
    assert!(config.validate().is_err());
    config.source = super::VideoSourceProfile::AvcDependent;
    assert!(config.validate().is_ok());
    config.frame_count = 7;
    assert!(config.validate().is_err());
    config.frame_count = 8;
    assert!(config.validate().is_ok());
    config.impairment = super::SyntheticImpairment::AvcRecoveryChurn;
    assert!(config.validate().is_err());
    config.frame_count = 13;
    assert!(config.validate().is_err());
    config.frame_count = 14;
    assert!(config.validate().is_err());
    config.frame_count = 15;
    assert!(config.validate().is_ok());
    config.impairment = super::SyntheticImpairment::AvcRecoveryRetry;
    assert!(config.validate().is_err());
    config.frame_count = 23;
    assert!(config.validate().is_err());
    config.frame_count = 24;
    assert!(config.validate().is_ok());
    config.source = super::VideoSourceProfile::AvcFixture;
    assert!(config.validate().is_err());
    config.source = super::VideoSourceProfile::Synthetic;
    assert!(config.validate().is_err());

    // Live PCVR runs continuously (e.g. 1 hour at 90 Hz) without finite 18,000-frame replay bounds.
    let mut live =
        SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(3600), 324_000);
    live.source = super::VideoSourceProfile::PcvrAvcSbs;
    assert!(live.validate().is_ok());
    live.impairment = super::SyntheticImpairment::AvcQualification;
    assert!(live.validate().is_err());
    live.impairment = super::SyntheticImpairment::None;
    live.frame_count = 0;
    assert!(live.validate().is_err());
}

#[test]
fn avc_recovery_retry_faults_are_bounded_and_repeat_requests_do_not_reset_delay() {
    let omitted: Vec<u64> = (1..=20)
        .filter(|frame_id| super::is_recovery_retry_loss_frame(*frame_id))
        .collect();
    assert_eq!(omitted, [5, 7, 9, 11, 13, 15]);

    let mut force_keyframe = false;
    let mut deferred_frames_remaining = 0;
    super::record_keyframe_request(
        super::SyntheticImpairment::AvcRecoveryRetry,
        &mut force_keyframe,
        &mut deferred_frames_remaining,
        0,
    );
    assert!(force_keyframe);
    assert_eq!(
        deferred_frames_remaining,
        super::AVC_RECOVERY_RETRY_DELAYED_P_FRAMES
    );

    let forced_units: Vec<usize> = (0..super::AVC_DEPENDENT_UNIT_COUNT)
        .map(|next_index| {
            super::recovery_retry_unit_index(
                super::SyntheticImpairment::AvcRecoveryRetry,
                force_keyframe,
                deferred_frames_remaining,
                next_index,
            )
        })
        .collect();
    assert!(forced_units.iter().all(|index| (1..=7).contains(index)));

    deferred_frames_remaining = 4;
    super::record_keyframe_request(
        super::SyntheticImpairment::AvcRecoveryRetry,
        &mut force_keyframe,
        &mut deferred_frames_remaining,
        0,
    );
    assert_eq!(deferred_frames_remaining, 4);

    force_keyframe = false;
    deferred_frames_remaining = 0;
    super::record_keyframe_request(
        super::SyntheticImpairment::AvcRecoveryRetry,
        &mut force_keyframe,
        &mut deferred_frames_remaining,
        1,
    );
    assert!(force_keyframe);
    assert_eq!(deferred_frames_remaining, 0);
}

#[test]
fn avc_packetization_preserves_every_fixture_byte_and_frame_identity() {
    let mut config = SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(1), 8);
    config.source = super::VideoSourceProfile::AvcFixture;
    let mut server = M7SyntheticServer::bind(config).unwrap();
    let socket = UdpSocket::bind(localhost()).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_millis(300)))
        .unwrap();
    let units = snail_codec::parse_annex_b_access_units::<8>(super::AVC_BYTES).unwrap();
    let mut sequence = Sequence::new(0);
    for index in 0..16 {
        let unit = units.bytes(super::AVC_BYTES, index % 8).unwrap();
        let frame_id = snail_core::FrameId::new(index as u64 + 1);
        let sent = server
            .send_synthetic_frame(
                socket.local_addr().unwrap(),
                SessionId::new(42),
                frame_id,
                sequence,
                tracking(index as u32),
                index == 15,
                false,
                index % 8,
            )
            .unwrap();
        assert_eq!(sent.packets_would_block, 0);
        let mut reconstructed = Vec::new();
        for packet_index in 0..unit.len().div_ceil(super::FRAGMENT_DATA_BYTES) {
            let mut bytes = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
            let received = socket.recv(&mut bytes).unwrap();
            assert!(received <= 1200);
            let envelope = decode_message(&bytes[..received]).unwrap();
            assert_eq!(envelope.session_id, SessionId::new(42));
            let Message::Video(packet) = envelope.message else {
                panic!("expected video")
            };
            assert_eq!(packet.metadata.frame_id, frame_id);
            assert_eq!(packet.packet_index as usize, packet_index);
            assert_eq!(packet.fragment_offset as usize, reconstructed.len());
            assert_eq!(packet.encoded_frame_len as usize, unit.len());
            assert!(packet.metadata.flags.contains(FrameFlags::KEYFRAME));
            assert_eq!(
                packet.metadata.flags.contains(FrameFlags::END_OF_STREAM),
                index == 15
            );
            reconstructed.extend_from_slice(packet.payload);
        }
        assert_eq!(reconstructed, unit);
        sequence = sent.next_sequence;
    }
}

#[test]
fn dependent_avc_units_have_true_idr_and_reference_flags() {
    let mut config =
        SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(1), 16);
    config.source = super::VideoSourceProfile::AvcDependent;
    let mut server = M7SyntheticServer::bind(config).unwrap();
    let socket = UdpSocket::bind(localhost()).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_millis(300)))
        .unwrap();
    let units = snail_codec::parse_annex_b_access_units::<16>(super::AVC_DEPENDENT_BYTES).unwrap();
    assert_eq!(units.len(), 16);
    for index in 0..16 {
        let unit = units.bytes(super::AVC_DEPENDENT_BYTES, index).unwrap();
        let sent = server
            .send_synthetic_frame(
                socket.local_addr().unwrap(),
                SessionId::new(42),
                snail_core::FrameId::new(index as u64 + 1),
                Sequence::new(0),
                tracking(index as u32),
                index == 15,
                false,
                index,
            )
            .unwrap();
        assert_eq!(sent.packets_would_block, 0);
        let mut reconstructed = Vec::new();
        for _ in 0..unit.len().div_ceil(super::FRAGMENT_DATA_BYTES) {
            let mut bytes = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
            let received = socket.recv(&mut bytes).unwrap();
            let envelope = decode_message(&bytes[..received]).unwrap();
            let Message::Video(packet) = envelope.message else {
                panic!("expected video")
            };
            assert_eq!(
                packet.metadata.flags.contains(FrameFlags::KEYFRAME),
                index.is_multiple_of(8)
            );
            assert!(packet.metadata.flags.contains(FrameFlags::REFERENCE_FRAME));
            reconstructed.extend_from_slice(packet.payload);
        }
        assert_eq!(reconstructed, unit);
    }
}

#[test]
fn whole_reference_frame_fault_sends_no_fragment_of_frame_five() {
    let mut config = SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(1), 8);
    config.source = super::VideoSourceProfile::AvcDependent;
    config.impairment = super::SyntheticImpairment::AvcWholeFrameLoss;
    let mut server = M7SyntheticServer::bind(config).unwrap();
    let socket = UdpSocket::bind(localhost()).unwrap();
    let unit = server
        .avc_units
        .unwrap()
        .bytes(super::AVC_DEPENDENT_BYTES, 4)
        .unwrap();
    let sent = server
        .send_synthetic_frame(
            socket.local_addr().unwrap(),
            SessionId::new(42),
            snail_core::FrameId::new(5),
            Sequence::new(0),
            tracking(5),
            false,
            false,
            4,
        )
        .unwrap();
    assert_eq!(sent.packets_sent, 0);
    assert_eq!(
        sent.packets_omitted as usize,
        unit.len().div_ceil(super::FRAGMENT_DATA_BYTES)
    );
}

#[test]
fn recovery_churn_impairment_repeats_whole_reference_losses_between_idrs() {
    let mut config =
        SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(1), 23);
    config.source = super::VideoSourceProfile::AvcDependent;
    config.impairment = super::SyntheticImpairment::AvcRecoveryChurn;
    let mut server = M7SyntheticServer::bind(config).unwrap();
    let socket = UdpSocket::bind(localhost()).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();

    for (frame_id, unit_index, omit) in [
        (5, 4, true),
        (6, 0, false),
        (13, 7, true),
        (14, 0, false),
        (21, 7, true),
        (22, 0, false),
    ] {
        let unit = server
            .avc_units
            .unwrap()
            .bytes(super::AVC_DEPENDENT_BYTES, unit_index)
            .unwrap();
        let expected_packets = unit.len().div_ceil(super::FRAGMENT_DATA_BYTES);
        let sent = server
            .send_synthetic_frame(
                socket.local_addr().unwrap(),
                SessionId::new(42),
                snail_core::FrameId::new(frame_id),
                Sequence::new(frame_id as u32 * 8),
                tracking(frame_id as u32),
                false,
                !omit,
                unit_index,
            )
            .unwrap();

        if omit {
            assert_eq!(sent.packets_sent, 0, "frame {frame_id} is wholly omitted");
            assert_eq!(sent.packets_omitted as usize, expected_packets);
            assert!(matches!(
                socket.recv_from(&mut [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES]),
                Err(error)
                    if matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)
            ));
        } else {
            assert_eq!(sent.packets_sent as usize, expected_packets);
            assert!(sent.recovery_keyframe_sent);
            for _ in 0..expected_packets {
                let mut bytes = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
                let (received, _) = socket.recv_from(&mut bytes).unwrap();
                let envelope = decode_message(&bytes[..received]).unwrap();
                let Message::Video(packet) = envelope.message else {
                    panic!("expected recovery video")
                };
                assert_eq!(packet.metadata.frame_id.get(), frame_id);
                assert!(packet.metadata.flags.contains(FrameFlags::KEYFRAME));
            }
        }
    }
}

#[test]
fn avc_qualification_omits_one_fragment_and_reorders_without_truncating() {
    let mut config = SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(1), 8);
    config.source = super::VideoSourceProfile::AvcFixture;
    config.impairment = super::SyntheticImpairment::AvcQualification;
    let mut server = M7SyntheticServer::bind(config).unwrap();
    let socket = UdpSocket::bind(localhost()).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_millis(300)))
        .unwrap();
    for frame_number in [5_u64, 8] {
        let unit_index = (frame_number - 1) as usize;
        let unit = server
            .avc_units
            .unwrap()
            .bytes(super::AVC_BYTES, unit_index)
            .unwrap();
        let fragment_count = unit.len().div_ceil(super::FRAGMENT_DATA_BYTES);
        assert!(fragment_count >= 2);
        let sent = server
            .send_synthetic_frame(
                socket.local_addr().unwrap(),
                SessionId::new(42),
                snail_core::FrameId::new(frame_number),
                Sequence::new(100),
                tracking(frame_number as u32),
                false,
                false,
                unit_index,
            )
            .unwrap();
        assert_eq!(sent.packets_would_block, 0);
        let expected: Vec<usize> = if frame_number == 5 {
            (0..fragment_count).filter(|index| *index != 1).collect()
        } else {
            [1, 0, 0].into_iter().chain(2..fragment_count).collect()
        };
        assert_eq!(sent.packets_sent as usize, expected.len());
        assert_eq!(sent.packets_omitted, u64::from(frame_number == 5));
        assert_eq!(sent.duplicate_packets_sent, u64::from(frame_number == 8));
        for expected_index in expected {
            let mut bytes = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
            let received = socket.recv(&mut bytes).unwrap();
            let envelope = decode_message(&bytes[..received]).unwrap();
            let Message::Video(packet) = envelope.message else {
                panic!("expected video")
            };
            assert_eq!(packet.packet_index as usize, expected_index);
            let offset = expected_index * super::FRAGMENT_DATA_BYTES;
            assert_eq!(
                packet.payload,
                &unit[offset..unit.len().min(offset + super::FRAGMENT_DATA_BYTES)]
            );
        }
    }
}

#[test]
fn avc_handshake_rejects_m7_and_advertises_only_avc_to_compatible_peer() {
    let mut config = SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(1), 8);
    config.source = super::VideoSourceProfile::AvcFixture;
    let mut server = M7SyntheticServer::bind(config).unwrap();
    for compatible in [false, true] {
        let stream = TcpStream::connect(server.endpoints().control).unwrap();
        let mut control = TcpControlStream::from_stream(stream, CONTROL_FRAME_LIMIT).unwrap();
        let capabilities = if compatible {
            config.source.capabilities()
        } else {
            synthetic_client_capabilities()
        };
        send_control_message(
            &mut control,
            SessionId::new(0),
            Message::ClientHello(ClientHello {
                sequence: Sequence::new(0),
                version: current_version(),
                client_name: "finite-avc-test",
                capabilities,
            }),
        );
        let (stream, peer) = server.listener.accept().unwrap();
        let result = server.handshake(stream, peer, Instant::now());
        if compatible {
            assert!(result.is_ok());
            let envelope = receive_control(&mut control);
            let Message::ServerHello(hello) = envelope.message else {
                panic!("expected hello")
            };
            assert!(hello.capabilities.codecs.contains(CodecId::AVC));
            assert!(!hello.capabilities.codecs.contains(CodecId::SYNTHETIC_LAB));
        } else {
            assert!(matches!(result, Err(super::HandshakeError::Rejected)));
        }
    }
}

fn synthetic_client_capabilities() -> EndpointCapabilities {
    EndpointCapabilities {
        limits: Capabilities::new(64, 64, 90_000, 1_000_000).unwrap(),
        codecs: CodecSet::EMPTY.with(CodecId::SYNTHETIC_LAB),
        features: CapabilityFlags::HEAD_POSE.union(CapabilityFlags::PRIMARY_CONTROLLER_POSE),
    }
}

fn tracking(sequence: u32) -> TrackingPacket {
    let observed = 1_000_000_000 + u64::from(sequence) * 10_000_000;
    TrackingPacket {
        sequence: Sequence::new(sequence),
        observed_time: TimestampNs::new(ClockDomain::Headset, observed),
        pose_time: TimestampNs::new(ClockDomain::Headset, observed + 1_000_000),
        target_display_time: TimestampNs::new(ClockDomain::Headset, observed + 2_000_000),
        reference_space_generation: Some(1),
        head: TrackedPose {
            pose: Pose {
                position: [sequence as f32, 0.0, 0.0],
                ..Pose::IDENTITY
            },
            flags: PoseFlags::POSITION_VALID.union(PoseFlags::ORIENTATION_VALID),
        },
        controllers: [None, None],
    }
}

fn send_control_message(
    control: &mut TcpControlStream,
    session_id: SessionId,
    message: Message<'_>,
) {
    send_control(
        control,
        Envelope {
            version: current_version(),
            session_id,
            message,
        },
        Duration::from_millis(200),
        Duration::from_millis(1),
    )
    .expect("control message sends");
}

fn receive_control(control: &mut TcpControlStream) -> Envelope<'static> {
    let started = Instant::now();
    loop {
        assert!(started.elapsed() < Duration::from_secs(2));
        match control.try_receive().expect("control receive succeeds") {
            ControlReceiveOutcome::Frame(frame) => {
                let decoded = decode_message(frame).expect("control frame decodes");
                // All control messages used by this test are fully owned.
                return match decoded.message {
                    Message::ServerHello(value) => Envelope {
                        version: decoded.version,
                        session_id: decoded.session_id,
                        message: Message::ServerHello(value),
                    },
                    Message::StreamStart(value) => Envelope {
                        version: decoded.version,
                        session_id: decoded.session_id,
                        message: Message::StreamStart(value),
                    },
                    Message::StreamStop(value) => Envelope {
                        version: decoded.version,
                        session_id: decoded.session_id,
                        message: Message::StreamStop(value),
                    },
                    Message::DesktopLayerStream(value) => Envelope {
                        version: decoded.version,
                        session_id: decoded.session_id,
                        message: Message::DesktopLayerStream(value),
                    },
                    _ => panic!("unexpected control message"),
                };
            }
            ControlReceiveOutcome::WouldBlock => thread::yield_now(),
        }
    }
}

fn send_datagram(
    socket: &UdpSocket,
    target: SocketAddr,
    session_id: SessionId,
    message: Message<'_>,
) {
    let mut bytes = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
    let written = encode_message(
        &Envelope {
            version: current_version(),
            session_id,
            message,
        },
        &mut bytes,
    )
    .expect("datagram encodes");
    assert_eq!(socket.send_to(&bytes[..written], target).unwrap(), written);
}

#[test]
fn dynamic_pcvr_reconfigures_stream_live_without_ending_session() {
    use snail_core::FrameId;
    use snail_protocol::{ClockSyncComplete, ClockSyncRequest, StreamReady};
    use snail_runtime::{RuntimeTracking, TrackingSink, TrackingSubmit};
    use std::sync::{Arc, Condvar, Mutex};

    let mut config =
        SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(5), 10);
    config.source = super::VideoSourceProfile::PcvrAvcSbs;
    config.handshake_timeout = Duration::from_secs(2);
    config.peer_timeout = Duration::from_secs(2);
    let server = M7SyntheticServer::bind(config).unwrap();
    let endpoints = server.endpoints();
    let mailbox = crate::LiveVideoMailbox::default();
    assert!(mailbox.activate_spatial_revision(1));
    let ctrl = crate::DynamicStreamController::new(SessionId::new(1), 640, 360, 90_000, 8_000_000)
        .unwrap();

    let latest_tracking = Arc::new((Mutex::new(None::<RuntimeTracking>), Condvar::new()));
    struct SharedSink(Arc<(Mutex<Option<RuntimeTracking>>, Condvar)>);
    impl TrackingSink for SharedSink {
        fn try_submit_tracking(&mut self, tracking: RuntimeTracking) -> TrackingSubmit {
            let (lock, cvar) = &*self.0;
            *lock.lock().unwrap() = Some(tracking);
            cvar.notify_all();
            TrackingSubmit::Accepted
        }
        fn clear_tracking(&mut self) {}
    }
    impl crate::LiveTrackingSink for SharedSink {}

    let wait_tracking = |seq: u32| {
        let (lock, cvar) = &*latest_tracking;
        let guard = lock.lock().unwrap();
        let (guard, _) = cvar
            .wait_timeout_while(guard, Duration::from_secs(2), |slot| {
                slot.is_none_or(|t| t.sequence != seq)
            })
            .unwrap();
        let track = guard
            .filter(|t| t.sequence == seq)
            .unwrap_or_else(|| panic!("timed out waiting for tracking sequence {seq}"));
        track
    };

    let srv_mailbox = mailbox.clone();
    let srv_ctrl = ctrl.clone();
    let srv_tracking = latest_tracking.clone();
    let server_thread = std::thread::spawn(move || {
        let mut sink = SharedSink(srv_tracking);
        server
            .run_with_dynamic_pcvr(&mut sink, srv_mailbox, srv_ctrl)
            .unwrap()
    });

    let stream = TcpStream::connect(endpoints.control).unwrap();
    let mut control = TcpControlStream::from_stream(stream, CONTROL_FRAME_LIMIT).unwrap();
    send_control_message(
        &mut control,
        SessionId::new(0),
        Message::ClientHello(ClientHello {
            sequence: Sequence::new(0),
            version: current_version(),
            client_name: "dynamic-pcvr-test",
            capabilities: EndpointCapabilities {
                limits: Capabilities::new(4_096, 2_160, 120_000, 100_000_000).unwrap(),
                codecs: CodecSet::EMPTY.with(CodecId::AVC),
                features: CapabilityFlags::HEAD_POSE,
            },
        }),
    );

    let hello = receive_control(&mut control);
    let Message::ServerHello(server_hello) = hello.message else {
        panic!("expected ServerHello");
    };
    let sid = server_hello.session_id;
    assert!(server_hello.capabilities.limits.max_width_pixels() >= 2560);

    let start1_env = receive_control(&mut control);
    assert_eq!(start1_env.session_id, sid);
    let Message::StreamStart(start1) = start1_env.message else {
        panic!("expected StreamStart 1");
    };
    assert_eq!(start1.stream_id.get(), 1);
    assert_eq!(start1.config_revision, 1);
    send_control_message(
        &mut control,
        sid,
        Message::StreamReady(StreamReady {
            sequence: start1.sequence,
            stream_id: start1.stream_id,
            config_revision: start1.config_revision,
        }),
    );

    let udp = UdpSocket::bind(localhost()).unwrap();
    udp.set_read_timeout(Some(Duration::from_secs(2))).unwrap();

    // Calibrate clock sync so live tracking maps into PC clock domain.
    for seq in 0_u32..4 {
        let t1_ns = snail_local_ipc::SystemMonotonicClock
            .now()
            .unwrap()
            .as_nanos();
        let t1 = TimestampNs::new(ClockDomain::Headset, t1_ns);
        send_datagram(
            &udp,
            endpoints.realtime,
            sid,
            Message::ClockSyncRequest(ClockSyncRequest {
                sequence: Sequence::new(seq),
                t1,
            }),
        );
        let mut buf = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
        let resp = loop {
            let (len, _) = udp.recv_from(&mut buf).unwrap();
            let env = decode_message(&buf[..len]).unwrap();
            if let Message::ClockSyncResponse(r) = env.message {
                break r;
            }
        };
        let t4_ns = snail_local_ipc::SystemMonotonicClock
            .now()
            .unwrap()
            .as_nanos();
        send_datagram(
            &udp,
            endpoints.realtime,
            sid,
            Message::ClockSyncComplete(ClockSyncComplete {
                sequence: resp.sequence,
                t1: resp.t1,
                t2: resp.t2,
                t3: resp.t3,
                t4: TimestampNs::new(ClockDomain::Headset, t4_ns),
            }),
        );
    }

    // Send a fresh tracked sample with comfortable lead within live_pcvr_policy (max 200ms).
    let send_track_due_in = |seq: u32, lead_ns: u64| {
        let now_ns = snail_local_ipc::SystemMonotonicClock
            .now()
            .unwrap()
            .as_nanos();
        let mut pkt = tracking(seq);
        pkt.observed_time = TimestampNs::new(ClockDomain::Headset, now_ns);
        pkt.pose_time = TimestampNs::new(ClockDomain::Headset, now_ns);
        pkt.target_display_time = TimestampNs::new(ClockDomain::Headset, now_ns + lead_ns);
        pkt.head.flags = PoseFlags::POSITION_VALID
            .union(PoseFlags::POSITION_TRACKED)
            .union(PoseFlags::ORIENTATION_VALID)
            .union(PoseFlags::ORIENTATION_TRACKED)
            .union(PoseFlags::TRACKED);
        send_datagram(&udp, endpoints.realtime, sid, Message::Tracking(pkt));
    };
    let send_track = |seq: u32| send_track_due_in(seq, 150_000_000);
    send_track(10);

    let rt = wait_tracking(10);

    let make_live_frame = |fid: u64, rev: u32, track: RuntimeTracking| {
        let mut f = crate::live_video::tests::frame(fid);
        f.metadata.config_revision = rev;
        f.metadata.source_time = snail_local_ipc::SystemMonotonicClock.now().unwrap();
        f.metadata.render_pose = track.source.head.pose;
        f.metadata.render_pose_time = track.source.pose_time;
        f.metadata.target_display_time = track.source.target_display_time;
        f.metadata.reference_space_generation = track.reference_space_generation().get();
        f.render_tracking = track;
        f
    };

    // Publish phase-1 frame on rev=1 -> Quest receives VideoPacket with stream_id=1.
    assert!(mailbox.publish_blocking(make_live_frame(1, 1, rt)));
    let mut buf = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
    let pkt1 = loop {
        let (len, _) = udp.recv_from(&mut buf).unwrap();
        let env = decode_message(&buf[..len]).unwrap();
        if let Message::Video(p) = env.message {
            break p;
        }
    };
    assert_eq!(pkt1.stream_id.get(), 1);
    assert_eq!(pkt1.metadata.config_revision, 1);

    // Request live dynamic resize to 1280x720 per eye (2560x720 SBS) on SAME SessionId!
    ctrl.request_reconfigure(1280, 720, 90_000, 12_000_000, FrameId::new(2), false)
        .unwrap();
    let start2_env = receive_control(&mut control);
    assert_eq!(start2_env.session_id, sid);
    let Message::StreamStart(start2) = start2_env.message else {
        panic!("expected StreamStart 2");
    };
    assert_eq!(start2.stream_id.get(), 2);
    assert_eq!(start2.config_revision, 2);
    assert_eq!(start2.configuration.stream.width_pixels(), 2560);
    assert_eq!(start2.configuration.stream.height_pixels(), 720);

    send_control_message(
        &mut control,
        sid,
        Message::StreamReady(StreamReady {
            sequence: start2.sequence,
            stream_id: start2.stream_id,
            config_revision: start2.config_revision,
        }),
    );
    assert!(
        ctrl.wait_confirmed_stream((start2.stream_id, 2), Duration::from_secs(2)),
        "timed out waiting for stream revision 2 confirmation"
    );

    // Refresh tracking sample & verify stale rev=1 frame is dropped while rev=2 succeeds!
    send_track(11);
    let rt2 = wait_tracking(11);
    assert!(mailbox.publish_blocking(make_live_frame(2, 1, rt2)));
    assert!(
        mailbox.wait_until_taken(2, Duration::from_secs(2)),
        "timed out waiting for server to consume stale rev=1 frame"
    );
    send_track(12);
    let rt3 = wait_tracking(12);
    assert!(mailbox.publish_blocking(make_live_frame(3, 2, rt3)));

    let pkt2 = loop {
        let (len, _) = udp.recv_from(&mut buf).unwrap();
        let env = decode_message(&buf[..len]).unwrap();
        if let Message::Video(p) = env.message {
            if p.metadata.frame_id.get() == 3 {
                break p;
            }
        }
    };
    assert_eq!(pkt2.stream_id.get(), 2);
    assert_eq!(pkt2.metadata.config_revision, 2);

    // A lagging game: the frame leaves after its display time, whole.
    send_track_due_in(13, 20_000_000);
    let rt4 = wait_tracking(13);
    std::thread::sleep(Duration::from_millis(40));
    assert!(mailbox.publish_blocking(make_live_frame(4, 2, rt4)));
    let mut late_packets = 0;
    loop {
        let (len, _) = udp.recv_from(&mut buf).unwrap();
        let env = decode_message(&buf[..len]).unwrap();
        if let Message::Video(p) = env.message {
            if p.metadata.frame_id.get() == 4 {
                late_packets += 1;
                if late_packets == p.packet_count {
                    break;
                }
            }
        }
    }
    // With the switch off it is dropped, as it used to be.
    mailbox.set_late_frames(false);
    assert!(mailbox.publish_blocking(make_live_frame(5, 2, rt4)));
    assert!(mailbox.wait_until_taken(5, Duration::from_secs(2)));

    send_control_message(
        &mut control,
        sid,
        Message::Disconnect(Disconnect {
            sequence: Sequence::new(99),
            reason: DisconnectReason::Requested,
        }),
    );
    // Wait for the server to process Disconnect and close the control stream
    // before stopping the mailbox to exit the outer accept loop.
    let disconnect_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < disconnect_deadline {
        match control.try_receive() {
            Ok(ControlReceiveOutcome::WouldBlock) => thread::yield_now(),
            Ok(ControlReceiveOutcome::Frame(_)) => {}
            Err(_) => break,
        }
    }
    mailbox.stop();
    let report = server_thread.join().unwrap();
    assert_eq!(report.sessions_established, 1);
    let ses = report.last_session.unwrap();
    assert_eq!(ses.live_video.invalid_drops, 1);
    assert_eq!(ses.live_video.late_drops, 1);
    assert_eq!(ses.frames_sent_complete, 3);
}

/// Owned copy of a received settings message.
fn receive_settings(control: &mut TcpControlStream) -> crate::control::SettingsReply {
    use crate::control::SettingsReply;
    let started = Instant::now();
    loop {
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "no settings reply"
        );
        match control.try_receive().expect("control receive succeeds") {
            ControlReceiveOutcome::Frame(frame) => {
                match decode_message(frame)
                    .expect("control frame decodes")
                    .message
                {
                    Message::SettingsSnapshot(snapshot) => {
                        return SettingsReply::Snapshot {
                            revision: snapshot.revision,
                            settings: snapshot.settings.iter().collect(),
                        }
                    }
                    Message::SettingsResult(result) => {
                        return SettingsReply::Result {
                            update_sequence: result.update_sequence,
                            revision: result.revision,
                            results: result.results.iter().collect(),
                        }
                    }
                    other => panic!("unexpected control message {other:?}"),
                }
            }
            ControlReceiveOutcome::WouldBlock => thread::sleep(Duration::from_millis(1)),
        }
    }
}

/// Records stream changes; the settings tests only need the outcome.
#[derive(Default)]
struct SettingsRecorder(Vec<String>);

impl crate::control::StreamControl for SettingsRecorder {
    fn restart_stream(
        &mut self,
        w: u32,
        h: u32,
        mhz: u32,
        bps: u32,
        codec: crate::control::CodecPreference,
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
    fn set_resample(&mut self, _: crate::ResampleQuality) -> Result<(), String> {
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
    fn set_ssw(&mut self, _: crate::SswMode, _: u32) -> Result<(), String> {
        Ok(())
    }
}

/// A dynamic PCVR server with a settings link, and the applier thread
/// that serves it (what `pcvr-zero-copy` runs, minus the encoder).
struct SettingsLoopback {
    endpoints: super::SyntheticBoundEndpoints,
    server: thread::JoinHandle<super::SyntheticServerReport>,
    host: thread::JoinHandle<(crate::control::ControlApplier, SettingsRecorder)>,
    stop_host: std::sync::Arc<std::sync::atomic::AtomicBool>,
    change_abr: std::sync::Arc<std::sync::atomic::AtomicBool>,
    session_active: std::sync::Arc<std::sync::atomic::AtomicBool>,
    mailbox: crate::LiveVideoMailbox,
}

impl SettingsLoopback {
    fn start() -> Self {
        Self::start_with(None)
    }

    fn start_with(desktop: Option<std::sync::Arc<crate::DesktopLink>>) -> Self {
        Self::start_full(desktop, None)
    }

    fn start_full(
        desktop: Option<std::sync::Arc<crate::DesktopLink>>,
        body: Option<std::sync::Arc<crate::BodyControl>>,
    ) -> Self {
        Self::start_tracking(desktop, body, None)
    }

    fn start_tracking(
        desktop: Option<std::sync::Arc<crate::DesktopLink>>,
        body: Option<std::sync::Arc<crate::BodyControl>>,
        tracking: Option<std::sync::Arc<crate::tracking::TrackingControl>>,
    ) -> Self {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let mut config =
            SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(2), 10);
        config.source = super::VideoSourceProfile::PcvrAvcSbs;
        config.handshake_timeout = Duration::from_millis(800);
        config.peer_timeout = Duration::from_secs(2);
        let (mut host, session) = crate::control::settings_link();
        let session_active = Arc::new(AtomicBool::new(false));
        let mut server = M7SyntheticServer::bind(config)
            .unwrap()
            .with_settings(session)
            .with_session_indicator(Arc::clone(&session_active));
        if let Some(desktop) = desktop {
            server = server.with_desktop(desktop);
        }
        if let Some(body) = body {
            server = server.with_body(body);
        }
        if let Some(tracking) = tracking {
            server = server.with_tracking(tracking);
        }
        let endpoints = server.endpoints();
        let mailbox = crate::LiveVideoMailbox::default();
        assert!(mailbox.activate_spatial_revision(1));
        let live = mailbox.clone();
        let ctrl =
            crate::DynamicStreamController::new(SessionId::new(1), 640, 360, 90_000, 8_000_000)
                .unwrap();
        let server = thread::spawn(move || {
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
            impl crate::LiveTrackingSink for NoSink {}
            server
                .run_with_dynamic_pcvr(&mut NoSink, mailbox, ctrl)
                .unwrap()
        });
        let stop_host = Arc::new(AtomicBool::new(false));
        let change_abr = Arc::new(AtomicBool::new(false));
        let (stop, abr) = (Arc::clone(&stop_host), Arc::clone(&change_abr));
        let host = thread::spawn(move || {
            let mut applier =
                crate::control::ControlApplier::new(crate::control::ServerSettings::default());
            let mut stream = SettingsRecorder::default();
            while !stop.load(Ordering::Acquire) {
                // Stands in for an operator typing `abr off` on stdin.
                if abr.swap(false, Ordering::AcqRel) {
                    applier.apply(
                        &[crate::control::SettingChange::new(
                            crate::control::SettingKey::Abr,
                            crate::control::SettingValue::Bool(false),
                        )],
                        &mut stream,
                    );
                }
                host.serve(&mut applier, &mut stream);
                thread::sleep(Duration::from_millis(1));
            }
            (applier, stream)
        });
        Self {
            mailbox: live,
            endpoints,
            server,
            host,
            stop_host,
            change_abr,
            session_active,
        }
    }

    /// Handshakes at `version` with `features` and confirms the stream.
    fn connect(
        &self,
        version: snail_protocol::ProtocolVersion,
        features: CapabilityFlags,
    ) -> (TcpControlStream, SessionId, CapabilityFlags) {
        let stream = TcpStream::connect(self.endpoints.control).unwrap();
        let mut control = TcpControlStream::from_stream(stream, CONTROL_FRAME_LIMIT).unwrap();
        send_versioned(
            &mut control,
            version,
            SessionId::new(0),
            Message::ClientHello(ClientHello {
                sequence: Sequence::new(0),
                version,
                client_name: "settings-test",
                capabilities: EndpointCapabilities {
                    limits: Capabilities::new(4_096, 2_160, 120_000, 100_000_000).unwrap(),
                    codecs: CodecSet::EMPTY.with(CodecId::AVC),
                    features,
                },
            }),
        );
        let Message::ServerHello(hello) = receive_control(&mut control).message else {
            panic!("expected ServerHello");
        };
        assert_eq!(hello.accepted_version, version);
        let session_id = hello.session_id;
        let negotiated = features.intersection(hello.capabilities.features);
        let Message::StreamStart(start) = receive_control(&mut control).message else {
            panic!("expected StreamStart");
        };
        send_versioned(
            &mut control,
            version,
            session_id,
            Message::StreamReady(StreamReady {
                sequence: start.sequence,
                stream_id: start.stream_id,
                config_revision: start.config_revision,
            }),
        );
        (control, session_id, negotiated)
    }

    fn finish(
        self,
        mut control: TcpControlStream,
        version: snail_protocol::ProtocolVersion,
        session_id: SessionId,
    ) -> (
        super::SyntheticSessionReport,
        crate::control::ControlApplier,
        SettingsRecorder,
    ) {
        send_versioned(
            &mut control,
            version,
            session_id,
            Message::Disconnect(Disconnect {
                sequence: Sequence::new(99),
                reason: DisconnectReason::Requested,
            }),
        );
        let report = self.server.join().unwrap();
        self.stop_host
            .store(true, std::sync::atomic::Ordering::Release);
        let (applier, stream) = self.host.join().unwrap();
        (report.last_session.unwrap(), applier, stream)
    }
}

fn send_versioned(
    control: &mut TcpControlStream,
    version: snail_protocol::ProtocolVersion,
    session_id: SessionId,
    message: Message<'_>,
) {
    send_control(
        control,
        Envelope {
            version,
            session_id,
            message,
        },
        Duration::from_millis(200),
        Duration::from_millis(1),
    )
    .expect("control message sends");
}

#[test]
fn session_indicator_follows_the_headset_session() {
    use std::sync::atomic::Ordering;

    let loopback = SettingsLoopback::start();
    let active = std::sync::Arc::clone(&loopback.session_active);
    assert!(!active.load(Ordering::Acquire));
    let version = current_version();
    let (control, sid, _) = loopback.connect(version, CapabilityFlags::HEAD_POSE);
    assert!(active.load(Ordering::Acquire), "busy while streaming");
    let (report, _, _) = loopback.finish(control, version, sid);
    assert!(report.stream_ready);
    assert!(!active.load(Ordering::Acquire), "idle after the session");
}

#[test]
fn desktop_sessions_list_monitors_and_take_source_selections() {
    use snail_protocol::SourceSelect;
    use std::sync::Arc;

    let link = Arc::new(crate::DesktopLink::default());
    let monitor = |id, name: &str| crate::DesktopSource {
        id,
        width: 1_920,
        height: 1_080,
        refresh_millihz: 144_000,
        name: name.into(),
    };
    link.publish(vec![monitor(42, "DP-1"), monitor(43, "HDMI-A-1")], Some(42));
    let loopback = SettingsLoopback::start_with(Some(Arc::clone(&link)));
    let version = current_version();
    let (mut control, sid, negotiated) = loopback.connect(
        version,
        CapabilityFlags::HEAD_POSE.union(CapabilityFlags::DESKTOP_V1),
    );
    assert!(snail_protocol::capability_negotiated(
        version,
        negotiated,
        CapabilityFlags::DESKTOP_V1
    ));
    let started = Instant::now();
    let names: Vec<String> = loop {
        assert!(started.elapsed() < Duration::from_secs(1), "no SourceList");
        if let ControlReceiveOutcome::Frame(frame) = control.try_receive().unwrap() {
            match decode_message(frame).unwrap().message {
                Message::SourceList(list) => {
                    break list
                        .sources
                        .iter()
                        .map(|source| source.name.to_owned())
                        .collect()
                }
                other => panic!("expected SourceList, got {other:?}"),
            }
        }
        thread::sleep(Duration::from_millis(1));
    };
    assert_eq!(names, ["DP-1", "HDMI-A-1"]);
    assert!(
        link.session_desktop(),
        "the frame host may show the desktop"
    );
    for source_id in [43, 7] {
        send_versioned(
            &mut control,
            version,
            sid,
            Message::SourceSelect(SourceSelect {
                sequence: Sequence::new(source_id),
                source_id,
            }),
        );
    }
    let started = Instant::now();
    while link.take_request() != Some(43) {
        assert!(started.elapsed() < Duration::from_secs(1), "no selection");
        thread::sleep(Duration::from_millis(2));
    }
    thread::sleep(Duration::from_millis(30));
    let (session, _, _) = loopback.finish(control, version, sid);
    assert_eq!(session.invalid_control_frames, 1, "source 7 is not listed");
    assert!(!link.session_desktop(), "immersive again after the session");

    // A headset without DESKTOP_V1 gets neither the list nor desktop content.
    let loopback = SettingsLoopback::start_with(Some(Arc::clone(&link)));
    let (mut control, sid, _) = loopback.connect(version, CapabilityFlags::HEAD_POSE);
    assert!(!link.session_desktop());
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(100) {
        if let ControlReceiveOutcome::Frame(frame) = control.try_receive().unwrap() {
            panic!("unexpected {:?}", decode_message(frame));
        }
        thread::sleep(Duration::from_millis(2));
    }
    let (session, _, _) = loopback.finish(control, version, sid);
    assert!(session.stream_ready);
}

#[test]
fn headset_settings_round_trip_through_the_applier() {
    use crate::control::SettingsReply;
    use snail_protocol::{
        SettingEntry, SettingId, SettingOutcome, SettingResult, SettingValue, SettingsQuery,
        SettingsUpdate, WireList,
    };

    let loopback = SettingsLoopback::start();
    let version = current_version();
    let (mut control, sid, negotiated) = loopback.connect(
        version,
        CapabilityFlags::HEAD_POSE.union(CapabilityFlags::SETTINGS_V1),
    );
    assert!(negotiated.contains(CapabilityFlags::SETTINGS_V1));

    send_versioned(
        &mut control,
        version,
        sid,
        Message::SettingsQuery(SettingsQuery {
            sequence: Sequence::new(1),
        }),
    );
    let SettingsReply::Snapshot { revision, settings } = receive_settings(&mut control) else {
        panic!("a query is answered with a snapshot");
    };
    assert_eq!(revision, 1);
    // 11 ungated settings plus CONTROLLER_SAFEGUARDS (37), SHARPNESS_PERCENT (40) and
    // the two of sleep mode (41, 42), none of which has a capability bit.
    assert_eq!(settings.len(), 15);
    assert!(settings
        .iter()
        .any(|descriptor| descriptor.id == SettingId::BITRATE_KBPS
            && descriptor.value == SettingValue::U32(8_000)));

    let changes = [
        SettingEntry {
            id: SettingId::BITRATE_KBPS,
            value: SettingValue::U32(30_000),
        },
        SettingEntry {
            id: SettingId::FEC_MODE,
            value: SettingValue::Enum(1),
        },
    ];
    send_versioned(
        &mut control,
        version,
        sid,
        Message::SettingsUpdate(SettingsUpdate {
            sequence: Sequence::new(2),
            base_revision: revision,
            changes: WireList::new(&changes),
        }),
    );
    assert_eq!(
        receive_settings(&mut control),
        SettingsReply::Result {
            update_sequence: Sequence::new(2),
            revision: 2,
            results: vec![
                SettingResult {
                    id: SettingId::BITRATE_KBPS,
                    outcome: SettingOutcome::Applied,
                },
                SettingResult {
                    id: SettingId::FEC_MODE,
                    outcome: SettingOutcome::Unsupported,
                },
            ],
        }
    );
    let SettingsReply::Snapshot { revision, settings } = receive_settings(&mut control) else {
        panic!("the new revision is published");
    };
    assert_eq!(revision, 2);
    assert!(settings
        .iter()
        .any(|descriptor| descriptor.id == SettingId::BITRATE_KBPS
            && descriptor.value == SettingValue::U32(30_000)));

    // An update on an old revision changes nothing.
    send_versioned(
        &mut control,
        version,
        sid,
        Message::SettingsUpdate(SettingsUpdate {
            sequence: Sequence::new(3),
            base_revision: 1,
            changes: WireList::new(&changes[..1]),
        }),
    );
    let SettingsReply::Result { results, .. } = receive_settings(&mut control) else {
        panic!("expected a result");
    };
    assert_eq!(results[0].outcome, SettingOutcome::Stale);

    // A change made on the PC reaches the headset unrequested.
    loopback
        .change_abr
        .store(true, std::sync::atomic::Ordering::Release);
    let SettingsReply::Snapshot { revision, settings } = receive_settings(&mut control) else {
        panic!("expected the PC change");
    };
    assert_eq!(revision, 3);
    assert!(settings
        .iter()
        .any(|descriptor| descriptor.id == SettingId::ABR
            && descriptor.value == SettingValue::Bool(false)));

    let (session, applier, stream) = loopback.finish(control, version, sid);
    assert_eq!(session.invalid_control_frames, 0);
    assert_eq!(applier.settings().bitrate_kbps, 30_000);
    assert_eq!(stream.0, ["bitrate 30000000", "abr false"]);
}

#[test]
fn sessions_without_settings_v1_never_see_settings_messages() {
    use snail_protocol::{ProtocolVersion, SettingsQuery};

    // v0.6 headset: the server's SETTINGS_V1 bit means nothing there.
    let loopback = SettingsLoopback::start();
    let v06 = ProtocolVersion::new(0, 6);
    let (mut control, sid, negotiated) = loopback.connect(
        v06,
        CapabilityFlags::HEAD_POSE.union(CapabilityFlags::SETTINGS_V1),
    );
    assert!(!snail_protocol::capability_negotiated(
        v06,
        negotiated,
        CapabilityFlags::SETTINGS_V1
    ));
    loopback
        .change_abr
        .store(true, std::sync::atomic::Ordering::Release);
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(150) {
        match control.try_receive().unwrap() {
            ControlReceiveOutcome::Frame(frame) => {
                panic!("unexpected {:?}", decode_message(frame))
            }
            ControlReceiveOutcome::WouldBlock => thread::sleep(Duration::from_millis(2)),
        }
    }
    let (_, applier, _) = loopback.finish(control, v06, sid);
    assert_eq!(applier.revision(), 2, "the PC change was applied");

    // v0.7 headset that did not ask for SETTINGS_V1: a query is invalid.
    let loopback = SettingsLoopback::start();
    let version = current_version();
    let (mut control, sid, _) = loopback.connect(version, CapabilityFlags::HEAD_POSE);
    send_versioned(
        &mut control,
        version,
        sid,
        Message::SettingsQuery(SettingsQuery {
            sequence: Sequence::new(1),
        }),
    );
    thread::sleep(Duration::from_millis(50));
    let (session, _, _) = loopback.finish(control, version, sid);
    assert_eq!(session.invalid_control_frames, 1);
}

#[test]
fn negotiate_controller_codec_prioritizes_hevc_and_falls_back_to_avc() {
    let hevc_and_avc = CodecSet::EMPTY.with(CodecId::HEVC).with(CodecId::AVC);
    let avc_only = CodecSet::EMPTY.with(CodecId::AVC);
    let hevc_only = CodecSet::EMPTY.with(CodecId::HEVC);

    assert_eq!(
        super::negotiate_controller_codec(CodecId::HEVC, hevc_and_avc, hevc_and_avc),
        Some(CodecId::HEVC)
    );
    assert_eq!(
        super::negotiate_controller_codec(CodecId::HEVC, hevc_and_avc, avc_only),
        Some(CodecId::AVC)
    );
    assert_eq!(
        super::negotiate_controller_codec(CodecId::AVC, hevc_and_avc, hevc_and_avc),
        Some(CodecId::AVC)
    );
    assert_eq!(
        super::negotiate_controller_codec(CodecId::HEVC, hevc_only, avc_only),
        None
    );
}

#[test]
fn answer_hello_uses_codec_preference_on_reconnect_and_explicit_hevc() {
    let both = CodecSet::EMPTY.with(CodecId::HEVC).with(CodecId::AVC);
    let avc_only = CodecSet::EMPTY.with(CodecId::AVC);
    let ctrl = crate::frame_host::DynamicStreamController::new_with_codec(
        SessionId::new(1),
        1280,
        1280,
        90_000,
        40_000_000,
        CodecId::HEVC,
        both,
    )
    .unwrap();

    let mut server = M7SyntheticServer::bind(SyntheticServerConfig::m7(
        localhost(),
        localhost(),
        Duration::from_millis(500),
        8,
    ))
    .unwrap();

    // Helper to drive answer_hello via a real local TCP pair.
    let run_hello = |srv: &mut M7SyntheticServer, codecs: CodecSet| {
        let listener = std::net::TcpListener::bind(localhost()).unwrap();
        let addr = listener.local_addr().unwrap();
        let mut client =
            TcpControlStream::from_stream(TcpStream::connect(addr).unwrap(), CONTROL_FRAME_LIMIT)
                .unwrap();
        let (server_stream, peer) = listener.accept().unwrap();
        let mut caps = synthetic_client_capabilities();
        caps.limits = Capabilities::new(4096, 4096, 120_000, 100_000_000).unwrap();
        caps.codecs = codecs;
        send_control(
            &mut client,
            Envelope {
                version: current_version(),
                session_id: SessionId::new(0),
                message: Message::ClientHello(ClientHello {
                    sequence: Sequence::new(0),
                    version: current_version(),
                    client_name: "codec-pref-test",
                    capabilities: caps,
                }),
            },
            Duration::from_millis(200),
            Duration::from_millis(1),
        )
        .unwrap();
        let Ok(mut pending) = srv.begin_handshake(server_stream, peer) else {
            panic!("begin_handshake failed");
        };
        let deadline = Instant::now() + Duration::from_millis(500);
        loop {
            match srv.advance_handshake(pending, Some(&ctrl)) {
                Ok(super::HandshakeStep::Waiting(next)) => {
                    assert!(
                        Instant::now() < deadline,
                        "timed out waiting for ClientHello"
                    );
                    pending = *next;
                    std::thread::sleep(Duration::from_millis(1));
                }
                other => break other,
            }
        }
    };

    // 1. Auto preference: AVC-only headset falls back to AVC and sets active codec to AVC.
    let step = run_hello(&mut server, avc_only);
    assert!(matches!(step, Ok(super::HandshakeStep::Done(_))));
    assert_eq!(ctrl.active_config().codec, CodecId::AVC);
    assert_eq!(ctrl.headset_codecs(), Some(avc_only));

    // Disconnect clears headset session, keeping preference = Auto.
    ctrl.clear_headset_session();

    // 2. Subsequent HEVC+AVC headset must re-select HEVC (not get stuck on AVC).
    let step2 = run_hello(&mut server, both);
    assert!(matches!(step2, Ok(super::HandshakeStep::Done(_))));
    assert_eq!(ctrl.active_config().codec, CodecId::HEVC);
    assert_eq!(ctrl.headset_codecs(), Some(both));

    // 3. Explicit HEVC preference rejects an AVC-only headset.
    ctrl.clear_headset_session();
    ctrl.set_codec_preference(crate::control::CodecPreference::Hevc);
    assert!(matches!(
        run_hello(&mut server, avc_only),
        Err(super::HandshakeError::Rejected)
    ));
}

#[test]
fn peer_timeout_sends_stream_stop_before_disconnect() {
    let mut config =
        SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_millis(800), 8);
    config.handshake_timeout = Duration::from_millis(200);
    config.peer_timeout = Duration::from_millis(120);
    let server = M7SyntheticServer::bind(config).expect("localhost endpoints bind");
    let endpoints = server.endpoints();
    let server_thread = thread::spawn(move || server.run().expect("M7 server succeeds"));

    let stream = TcpStream::connect(endpoints.control).expect("control connects");
    let mut control =
        TcpControlStream::from_stream(stream, CONTROL_FRAME_LIMIT).expect("client control wraps");
    send_control(
        &mut control,
        Envelope {
            version: current_version(),
            session_id: SessionId::new(0),
            message: Message::ClientHello(ClientHello {
                sequence: Sequence::new(0),
                version: current_version(),
                client_name: "timeout-stop-test",
                capabilities: synthetic_client_capabilities(),
            }),
        },
        Duration::from_millis(200),
        Duration::from_millis(1),
    )
    .expect("client hello sends");
    let hello = receive_control(&mut control);
    let Message::ServerHello(hello) = hello.message else {
        panic!("expected ServerHello")
    };
    let session_id = hello.session_id;
    let _start = receive_control(&mut control);
    send_control_message(
        &mut control,
        session_id,
        Message::StreamReady(StreamReady {
            sequence: Sequence::new(1),
            stream_id: STREAM_ID,
            config_revision: CONFIG_REVISION,
        }),
    );
    let udp = UdpSocket::bind(localhost()).expect("client UDP binds");
    send_datagram(
        &udp,
        endpoints.realtime,
        session_id,
        Message::Tracking(tracking(0)),
    );
    let mut saw_stream_stop = false;
    let mut saw_disconnect = false;
    let deadline = Instant::now() + Duration::from_millis(700);
    while Instant::now() < deadline && !(saw_stream_stop && saw_disconnect) {
        match control.try_receive() {
            Ok(ControlReceiveOutcome::Frame(frame)) => {
                let envelope = decode_message(frame).expect("control decodes");
                match envelope.message {
                    Message::StreamStop(_) => saw_stream_stop = true,
                    Message::Disconnect(_) => saw_disconnect = true,
                    _ => {}
                }
            }
            Ok(ControlReceiveOutcome::WouldBlock) => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(_) => break,
        }
    }
    assert!(
        saw_stream_stop,
        "timeout teardown must send StreamStop before Disconnect"
    );
    assert!(saw_disconnect, "timeout teardown must send Disconnect");
    let _ = server_thread.join().expect("server joins");
}

#[test]
fn dynamic_pcvr_forwards_controller_inputs_and_udp_haptics() {
    use crate::{LiveVideoMailbox, VideoSourceProfile};
    use snail_core::{touch_plus_buttons, ControllerId, ReferenceSpaceGeneration};
    use snail_local_ipc::{
        HapticPulseCmd, LatestPoseInputSlot, PoseCursor, PoseReplyState, PoseV2Client,
    };
    use snail_protocol::{ClockSyncComplete, ClockSyncRequest, ControllerState};
    use std::os::unix::fs::PermissionsExt;

    let priv_dir = std::env::temp_dir().join(format!(
        "snailxr_dyn_p3_{}_{}",
        std::process::id(),
        snail_local_ipc::SystemMonotonicClock
            .now()
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&priv_dir).unwrap();
    std::fs::set_permissions(&priv_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let pose_sock = priv_dir.join("pose.sock");
    let pose_service = crate::PoseInputIpcService::bind(&pose_sock).unwrap();
    let mut sink = crate::PoseInputTrackingSink::new(
        pose_service.slot(),
        crate::PoseSourceBinding {
            source_space_id: 1,
            generation: ReferenceSpaceGeneration::INITIAL,
            spatial_transform_revision: 1,
        },
    )
    .with_udp_haptics();
    let mut cfg = SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(3), 100);
    cfg.source = VideoSourceProfile::PcvrAvcSbs;
    cfg.handshake_timeout = Duration::from_secs(2);
    cfg.peer_timeout = Duration::from_secs(2);
    let server = M7SyntheticServer::bind(cfg).unwrap();
    let endpoints = server.endpoints();
    let mailbox = LiveVideoMailbox::default();
    assert!(mailbox.activate_spatial_revision(1));
    let ctrl = crate::DynamicStreamController::new(SessionId::new(1), 640, 360, 90_000, 8_000_000)
        .unwrap();

    let srv_mailbox = mailbox.clone();
    let srv_ctrl = ctrl.clone();
    let server_thread = std::thread::spawn(move || {
        server
            .run_with_dynamic_pcvr(&mut sink, srv_mailbox, srv_ctrl)
            .unwrap()
    });

    let stream = TcpStream::connect(endpoints.control).unwrap();
    let mut control = TcpControlStream::from_stream(stream, CONTROL_FRAME_LIMIT).unwrap();
    send_control_message(
        &mut control,
        SessionId::new(0),
        Message::ClientHello(ClientHello {
            sequence: Sequence::new(0),
            version: current_version(),
            client_name: "p3-ctrl-haptic-test",
            capabilities: EndpointCapabilities {
                limits: Capabilities::new(4_096, 2_160, 120_000, 100_000_000).unwrap(),
                codecs: CodecSet::EMPTY.with(CodecId::AVC),
                features: CapabilityFlags::HEAD_POSE
                    .union(CapabilityFlags::PRIMARY_CONTROLLER_POSE)
                    .union(CapabilityFlags::CONTROLLER_INPUT_SNAPSHOT),
            },
        }),
    );
    let Message::ServerHello(server_hello) = receive_control(&mut control).message else {
        panic!("expected ServerHello");
    };
    assert!(server_hello
        .capabilities
        .features
        .contains(CapabilityFlags::CONTROLLER_INPUT_SNAPSHOT));
    let sid = server_hello.session_id;
    let Message::StreamStart(start) = receive_control(&mut control).message else {
        panic!("expected StreamStart");
    };
    send_control_message(
        &mut control,
        sid,
        Message::StreamReady(StreamReady {
            sequence: start.sequence,
            stream_id: start.stream_id,
            config_revision: start.config_revision,
        }),
    );

    let udp = UdpSocket::bind(localhost()).unwrap();
    udp.set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    for seq in 0_u32..4 {
        let t1_ns = snail_local_ipc::SystemMonotonicClock
            .now()
            .unwrap()
            .as_nanos();
        send_datagram(
            &udp,
            endpoints.realtime,
            sid,
            Message::ClockSyncRequest(ClockSyncRequest {
                sequence: Sequence::new(seq),
                t1: TimestampNs::new(ClockDomain::Headset, t1_ns),
            }),
        );
        let mut buf = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
        let resp = loop {
            let (len, _) = udp.recv_from(&mut buf).unwrap();
            let env = decode_message(&buf[..len]).unwrap();
            if let Message::ClockSyncResponse(r) = env.message {
                break r;
            }
        };
        let t4_ns = snail_local_ipc::SystemMonotonicClock
            .now()
            .unwrap()
            .as_nanos();
        send_datagram(
            &udp,
            endpoints.realtime,
            sid,
            Message::ClockSyncComplete(ClockSyncComplete {
                sequence: resp.sequence,
                t1: resp.t1,
                t2: resp.t2,
                t3: resp.t3,
                t4: TimestampNs::new(ClockDomain::Headset, t4_ns),
            }),
        );
    }

    let tracked = PoseFlags::POSITION_VALID
        .union(PoseFlags::POSITION_TRACKED)
        .union(PoseFlags::ORIENTATION_VALID)
        .union(PoseFlags::ORIENTATION_TRACKED)
        .union(PoseFlags::TRACKED);
    let now_ns = snail_local_ipc::SystemMonotonicClock
        .now()
        .unwrap()
        .as_nanos();
    let mut pkt = tracking(10);
    pkt.observed_time = TimestampNs::new(ClockDomain::Headset, now_ns);
    pkt.pose_time = TimestampNs::new(ClockDomain::Headset, now_ns);
    pkt.target_display_time = TimestampNs::new(ClockDomain::Headset, now_ns + 25_000_000);
    pkt.head.flags = tracked;
    pkt.controllers = [
        Some(ControllerState {
            controller_id: ControllerId::LEFT,
            tracked_pose: TrackedPose {
                pose: Pose::IDENTITY,
                flags: tracked,
            },
            buttons: touch_plus_buttons::pack_wire_buttons(
                touch_plus_buttons::X as u16,
                touch_plus_buttons::THUMBREST as u16,
            ),
            trigger: 0.65,
            grip: 0.90,
            thumbstick: [-0.4, 0.7],
        }),
        None,
    ];
    send_datagram(&udp, endpoints.realtime, sid, Message::Tracking(pkt));

    let mut client = PoseV2Client::connect_timeout(&pose_sock, Duration::from_secs(1)).unwrap();
    let mut cursor = PoseCursor::EMPTY;
    let deadline = Instant::now() + Duration::from_secs(1);
    let reply = loop {
        let r = client
            .request_latest_timeout(cursor, Duration::from_millis(100))
            .unwrap();
        cursor = cursor.after(r.head);
        if matches!(r.head.state, PoseReplyState::Updated(_)) && r.left.connected {
            break r;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for left controller"
        );
        std::thread::sleep(Duration::from_millis(2));
    };
    assert!((reply.left.trigger - 0.65).abs() < 1e-4);
    assert!((reply.left.grip - 0.90).abs() < 1e-4);
    assert!((reply.left.thumbstick[0] + 0.4).abs() < 1e-4);
    assert!((reply.left.thumbstick[1] - 0.7).abs() < 1e-4);
    assert_eq!(reply.left.buttons_pressed, touch_plus_buttons::X);
    assert_eq!(
        reply.left.buttons_touched,
        touch_plus_buttons::X | touch_plus_buttons::THUMBREST
    );

    // Send haptic via Canal A v2 and verify Quest UDP socket receives Message::HapticFeedback.
    client
        .send_haptic_timeout(
            cursor,
            HapticPulseCmd {
                controller: 1,
                start_offset_s: 0.0,
                duration_s: 0.02,
                frequency_hz: 200.0,
                amplitude: 0.8,
            },
            Duration::from_secs(1),
        )
        .unwrap();
    let mut got_haptic = None;
    let haptic_deadline = Instant::now() + Duration::from_secs(1);
    let mut buf = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
    while Instant::now() < haptic_deadline && got_haptic.is_none() {
        if let Ok((len, _)) = udp.recv_from(&mut buf) {
            if let Ok(env) = decode_message(&buf[..len]) {
                if let Message::HapticFeedback(h) = env.message {
                    got_haptic = Some(h);
                }
            }
        }
    }
    let h = got_haptic.expect("UDP client must receive HapticFeedback");
    assert_eq!(h.controller_id, ControllerId::RIGHT);
    assert_eq!(h.duration_ns, 20_000_000);
    assert!((h.frequency_hz - 200.0).abs() < 1e-3);
    assert!((h.amplitude - 0.8).abs() < 1e-3);

    mailbox.stop();
    let _ = server_thread.join().unwrap();
    let _ = pose_service.shutdown().unwrap();
    let _ = std::fs::remove_dir_all(&priv_dir);
    let _: LatestPoseInputSlot = LatestPoseInputSlot::default();
}

#[test]
fn compact_video_fec_sends_1420b_shards_and_recovers_shard_zero_metadata() {
    for reed_solomon in [false, true] {
        burst_is_recovered_with(reed_solomon);
    }
}

fn burst_is_recovered_with(reed_solomon: bool) {
    let mut config = SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(1), 4);
    config.source = super::VideoSourceProfile::PcvrAvcSbs;
    let mut server = M7SyntheticServer::bind(config).unwrap();
    let server_now = server.clock.now().unwrap();
    let receiver = UdpSocket::bind(localhost()).unwrap();
    receiver
        .set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    let peer = receiver.local_addr().unwrap();
    let mailbox = crate::LiveVideoMailbox::default();
    assert!(mailbox.activate_spatial_revision(1));

    let mut frame = crate::live_video::tests::frame(55);
    frame.bytes = (0..18_000).map(|i| (i % 251) as u8).collect();
    frame.metadata.source_time = server_now;
    frame.metadata.flags = FrameFlags::KEYFRAME;
    let deadline = server_now
        .checked_add(DurationNs::new(1_000_000_000))
        .unwrap();

    // 5 % loss: 20 % of XOR parity => 3 parity shards for 14 data shards.
    let mut lossy = crate::FecPolicy::new();
    for (sequence, lost) in [(0, 0), (1, 67)] {
        lossy.observe(snail_protocol::VideoFeedback {
            sequence: Sequence::new(sequence),
            stream_id: STREAM_ID,
            observed_time: TimestampNs::new(ClockDomain::Headset, 1),
            expected_packets: u64::from(sequence) * 1_000,
            received_packets: u64::from(sequence) * 1_000 - lost,
            packet_shortfall: lost,
            duplicate_packets: 0,
            reordered_packets: 0,
            completed_frames: 0,
            dropped_frames: 0,
            maximum_sequence_gap: 0,
        });
    }

    let super::LiveSendOutcome {
        sent,
        abandoned,
        expired,
        revoked,
        ..
    } = server
        .send_live_frame_compact(
            peer,
            SessionId::new(11),
            STREAM_ID,
            &frame,
            Sequence::new(0),
            deadline,
            Some(lossy.plan(reed_solomon)),
            &mailbox,
        )
        .unwrap();
    assert!(sent > 14);
    assert_eq!((abandoned, expired, revoked), (0, 0, 0));

    // Drop a consecutive burst of `parity_shards` shards starting at shard 0
    // (including FrameMetadata) and verify the parity recovers all of them.
    let mut buf = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
    let mut payload_total_len = 0_usize;
    let mut shard_bytes = 0_usize;
    let mut data_shards = 0_u16;
    let mut parity_shards = 0_u16;
    let mut shards: Vec<Option<Vec<u8>>> = Vec::new();
    let mut parities: Vec<Option<Vec<u8>>> = Vec::new();
    for i in 0..sent {
        let (len, _) = receiver.recv_from(&mut buf).unwrap();
        assert!(len <= M7_SYNTHETIC_DATAGRAM_BYTES);
        let env = decode_message(&buf[..len]).unwrap();
        let snail_protocol::Message::VideoShard(pkt) = env.message else {
            panic!("expected compact VideoShard message");
        };
        if i == 0 {
            payload_total_len = pkt.payload_total_len as usize;
            shard_bytes = usize::from(pkt.shard_bytes);
            data_shards = pkt.data_shards;
            parity_shards = pkt.parity_shards;
            assert!(parity_shards >= 2);
            shards = vec![None; usize::from(pkt.data_shards)];
            parities = vec![None; usize::from(pkt.parity_shards)];
        }
        if pkt.shard_index < parity_shards {
            continue; // Intentionally drop `parity_shards` consecutive data shards (0..P)
        }
        if pkt.is_parity() {
            parities[usize::from(pkt.shard_index - pkt.data_shards)] = Some(pkt.payload.to_vec());
        } else {
            shards[usize::from(pkt.shard_index)] = Some(pkt.payload.to_vec());
        }
    }
    if reed_solomon {
        let blocks = snail_protocol::fec_rs::blocks(data_shards, parity_shards).unwrap();
        let mut data: Vec<u8> = shards
            .iter()
            .flat_map(|shard| shard.clone().unwrap_or_else(|| vec![0; shard_bytes]))
            .collect();
        let parity: Vec<u8> = parities.iter().flatten().flatten().copied().collect();
        for block in 0..blocks {
            snail_protocol::fec_rs::repair_block(
                block,
                (blocks, data_shards, parity_shards),
                shard_bytes,
                &mut data,
                &parity,
                |index| index >= parity_shards,
                |_| true,
            );
        }
        shards = data
            .chunks(shard_bytes)
            .map(|shard| Some(shard.to_vec()))
            .collect();
    }
    for missing in 0..if reed_solomon { 0 } else { parity_shards } {
        assert!(shards[usize::from(missing)].is_none());
        let group = snail_protocol::fec::parity_group(missing, parity_shards);
        let mut recovered = vec![0_u8; shard_bytes];
        assert!(snail_protocol::fec::recover_single_missing_shard(
            group,
            data_shards,
            parity_shards,
            missing,
            shard_bytes,
            parities[usize::from(group)].as_deref().unwrap(),
            &mut recovered,
            |idx| shards[usize::from(idx)].as_deref(),
        ));
        shards[usize::from(missing)] = Some(recovered);
    }

    let mut logical = Vec::with_capacity(payload_total_len);
    for s in shards {
        logical.extend_from_slice(&s.unwrap());
    }
    logical.truncate(payload_total_len);
    let decoded_meta =
        snail_protocol::decode_frame_metadata(&logical[..snail_protocol::FRAME_METADATA_LEN])
            .unwrap();
    assert_eq!(decoded_meta, frame.metadata);
    assert_eq!(
        &logical[snail_protocol::FRAME_METADATA_LEN..],
        &frame.bytes[..]
    );
}

#[test]
fn compact_video_without_negotiated_fec_sends_v05_data_shards_only() {
    // RFC-0006: a v0.5 peer may expect contiguous or interleaved parity, so
    // the session carries none and is encoded entirely in the negotiated v0.5.
    let mut config = SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(1), 4);
    config.source = super::VideoSourceProfile::PcvrAvcSbs;
    let mut server = M7SyntheticServer::bind(config).unwrap();
    server.session_version = snail_protocol::ProtocolVersion::new(0, 5);
    let server_now = server.clock.now().unwrap();
    let receiver = UdpSocket::bind(localhost()).unwrap();
    receiver
        .set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    let peer = receiver.local_addr().unwrap();
    let mailbox = crate::LiveVideoMailbox::default();
    assert!(mailbox.activate_spatial_revision(1));

    let mut frame = crate::live_video::tests::frame(56);
    frame.bytes = (0..18_000).map(|i| (i % 249) as u8).collect();
    frame.metadata.source_time = server_now;
    frame.metadata.flags = FrameFlags::KEYFRAME;
    let deadline = server_now
        .checked_add(DurationNs::new(1_000_000_000))
        .unwrap();

    let outcome = server
        .send_live_frame_compact(
            peer,
            SessionId::new(12),
            STREAM_ID,
            &frame,
            Sequence::new(0),
            deadline,
            None,
            &mailbox,
        )
        .unwrap();
    assert_eq!(outcome.sent, 14);

    let mut buf = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
    for _ in 0..outcome.sent {
        let (len, _) = receiver.recv_from(&mut buf).unwrap();
        let env = decode_message(&buf[..len]).unwrap();
        assert_eq!(env.version, snail_protocol::ProtocolVersion::new(0, 5));
        let snail_protocol::Message::VideoShard(pkt) = env.message else {
            panic!("expected compact VideoShard message");
        };
        assert_eq!((pkt.parity_shards, pkt.group_size), (0, 0));
        assert!(!pkt.is_parity());
    }
}

#[test]
fn a_frame_crosses_the_wired_lanes_without_touching_udp() {
    let mut config = SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(1), 4);
    config.source = super::VideoSourceProfile::PcvrAvcSbs;
    let mut server = M7SyntheticServer::bind(config).unwrap();
    let session = SessionId::new(13);
    server.wired_session = true;
    server.udp.expect_wired(Some(session));
    let mut headset =
        snail_transport::RealtimeTransport::bind(localhost(), M7_SYNTHETIC_DATAGRAM_BYTES).unwrap();
    headset
        .connect_wired(server.endpoints.realtime, session, Duration::from_secs(1))
        .unwrap();
    // The lanes are accepted by the session's receive loop.
    let mut buf = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
    headset
        .try_send_to(
            snail_transport::RealtimePacket {
                channel: super::Channel::Tracking,
                session_id: session,
                sequence: 1,
                frame_id: None,
                deadline: None,
                bytes: b"hello",
            },
            server.endpoints.realtime,
            server.clock.now().unwrap(),
        )
        .unwrap();
    let started = Instant::now();
    let peer = loop {
        if let super::ReceiveOutcome::Received { peer, .. } =
            server.udp.try_receive_from(&mut buf).unwrap()
        {
            break peer;
        }
        assert!(started.elapsed() < Duration::from_secs(2));
    };

    let server_now = server.clock.now().unwrap();
    let mailbox = crate::LiveVideoMailbox::default();
    assert!(mailbox.activate_spatial_revision(1));
    let mut frame = crate::live_video::tests::frame(57);
    frame.bytes = (0..18_000).map(|i| (i % 249) as u8).collect();
    frame.metadata.source_time = server_now;
    frame.metadata.flags = FrameFlags::KEYFRAME;
    let deadline = server_now
        .checked_add(DurationNs::new(1_000_000_000))
        .unwrap();
    let outcome = server
        .send_live_frame_compact(
            peer,
            session,
            STREAM_ID,
            &frame,
            Sequence::new(0),
            deadline,
            None,
            &mailbox,
        )
        .unwrap();
    assert_eq!((outcome.sent, outcome.pacing_sleeps), (14, 0));

    let mut received = 0;
    while received < outcome.sent {
        server.udp.try_receive_from(&mut buf).unwrap();
        let mut datagram = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
        if let super::ReceiveOutcome::Received { bytes, .. } =
            headset.try_receive_from(&mut datagram).unwrap()
        {
            let env = decode_message(&datagram[..bytes]).unwrap();
            assert!(matches!(
                env.message,
                snail_protocol::Message::VideoShard(_)
            ));
            received += 1;
        }
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}

#[test]
fn keyframe_request_is_suppressed_only_while_newer_idr_is_in_flight() {
    use super::{FrameId, LIVE_IDR_IN_FLIGHT_WINDOW};
    let idr_already_in_flight =
        |sent, last_good| super::idr_already_in_flight(sent, last_good, LIVE_IDR_IN_FLIGHT_WINDOW);
    let now = Instant::now();
    // No IDR yet: always honour.
    assert!(!idr_already_in_flight(None, FrameId::new(9)));
    // IDR 10 just left; request reports last good 9 -> it predates the IDR.
    assert!(idr_already_in_flight(
        Some((FrameId::new(10), now)),
        FrameId::new(9)
    ));
    // Loss after the IDR (last good >= IDR) is a new loss: honour.
    assert!(!idr_already_in_flight(
        Some((FrameId::new(10), now)),
        FrameId::new(10)
    ));
    assert!(!idr_already_in_flight(
        Some((FrameId::new(10), now)),
        FrameId::new(14)
    ));
    // Old IDR (likely lost, headset retried): honour.
    let old = now - LIVE_IDR_IN_FLIGHT_WINDOW - Duration::from_millis(1);
    assert!(!idr_already_in_flight(
        Some((FrameId::new(10), old)),
        FrameId::new(9)
    ));
}

#[test]
fn handshake_with_controller_clamps_stream_refresh_to_headset_limit() {
    let controller = crate::frame_host::DynamicStreamController::new_with_codec(
        SessionId::new(1),
        1280,
        1280,
        90_000,
        30_000_000,
        CodecId::HEVC,
        CodecSet::EMPTY.with(CodecId::HEVC).with(CodecId::AVC),
    )
    .unwrap();
    let config = SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(2), 1);
    let mut server = M7SyntheticServer::bind(config).unwrap();
    let control_addr = server.listener.local_addr().unwrap();
    let ctrl_clone = std::sync::Arc::clone(&controller);

    let client = std::thread::spawn(move || {
        let mut stream = TcpControlStream::connect_timeout(
            control_addr,
            CONTROL_FRAME_LIMIT,
            Duration::from_secs(1),
        )
        .unwrap();
        let caps = EndpointCapabilities {
            limits: Capabilities::new(4_096, 2_160, 72_000, 100_000_000).unwrap(),
            codecs: CodecSet::EMPTY.with(CodecId::HEVC).with(CodecId::AVC),
            features: CapabilityFlags::HEAD_POSE.union(CapabilityFlags::CONTROLLER_INPUT_SNAPSHOT),
        };
        send_control(
            &mut stream,
            Envelope {
                version: current_version(),
                session_id: SessionId::new(0),
                message: Message::ClientHello(ClientHello {
                    sequence: Sequence::new(0),
                    version: current_version(),
                    client_name: "quest-3s-72hz",
                    capabilities: caps,
                }),
            },
            Duration::from_secs(1),
            Duration::from_millis(1),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            match stream.try_receive().unwrap() {
                ControlReceiveOutcome::Frame(frame) => {
                    let env = decode_message(frame).unwrap();
                    let Message::ServerHello(reply) = env.message else {
                        panic!("expected ServerHello");
                    };
                    return reply;
                }
                ControlReceiveOutcome::WouldBlock => {
                    assert!(Instant::now() < deadline);
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }
    });

    let deadline = Instant::now() + Duration::from_secs(2);
    let (stream, peer) = loop {
        match server.listener.accept() {
            Ok(pair) => break pair,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(e) => panic!("accept failed: {e}"),
        }
    };
    let Ok(handshake) =
        server.handshake_with_controller(stream, peer, Instant::now(), Some(&ctrl_clone))
    else {
        panic!("72 Hz headset should clamp 90 Hz controller instead of rejecting");
    };
    let reply = client.join().unwrap();
    assert_eq!(reply.session_id, handshake.session_id);
    assert_eq!(controller.active_config().refresh_millihz, 72_000);
    let (pending, _) = controller.take_pending_stream_start().unwrap();
    assert_eq!(pending.refresh_millihz, 72_000);
}

#[test]
fn desktop_layer_session_sends_stream_control_shards_and_routes_keyframe_requests() {
    use snail_core::FrameId;
    use snail_protocol::ClockSyncRequest;
    use std::sync::Arc;
    let desktop = Arc::new(crate::DesktopLink::default());
    let server = SettingsLoopback::start_with(Some(Arc::clone(&desktop)));
    let version = current_version();
    let features = CapabilityFlags::HEAD_POSE
        .union(CapabilityFlags::COMPACT_VIDEO_FEC)
        .union(CapabilityFlags::INTERLEAVED_VIDEO_FEC)
        .union(CapabilityFlags::SETTINGS_V1)
        .union(CapabilityFlags::DESKTOP_V1)
        .union(CapabilityFlags::DESKTOP_OVERLAY_V1)
        .union(CapabilityFlags::DESKTOP_LAYER_V1);
    let (mut control, session_id, negotiated) = server.connect(version, features);
    assert!(negotiated.contains(CapabilityFlags::DESKTOP_LAYER_V1));

    // Establish UDP realtime peer by sending one heartbeat/clock-sync packet.
    let udp = UdpSocket::bind(localhost()).unwrap();
    udp.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let mut sync_buf = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
    let sync_len = encode_message(
        &Envelope {
            version,
            session_id,
            message: Message::ClockSyncRequest(ClockSyncRequest {
                sequence: Sequence::new(1),
                t1: TimestampNs::new(ClockDomain::Headset, 1_000_000),
            }),
        },
        &mut sync_buf,
    )
    .unwrap();
    udp.send_to(&sync_buf[..sync_len], server.endpoints.realtime)
        .unwrap();
    let mut rx_buf = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
    let _ = udp.recv_from(&mut rx_buf).unwrap();

    // Wait until the server loop has armed session_desktop + session_layer.
    let arm_deadline = Instant::now() + Duration::from_secs(1);
    while !desktop.session_desktop() {
        assert!(Instant::now() < arm_deadline);
        thread::sleep(Duration::from_millis(2));
    }

    // Start a layer stream on stream_id 42 and confirm the client receives DesktopLayerStream.
    let layer_cfg = snail_protocol::DesktopLayerConfig {
        stream_id: StreamId::new(42).unwrap(),
        config_revision: 1,
        initial_frame_id: FrameId::new(1),
        codec: CodecId::AVC,
        width: 1280,
        height: 720,
        source_id: 7,
    };
    desktop.set_layer(Some(layer_cfg));
    let received = receive_control(&mut control);
    let Message::DesktopLayerStream(announced) = received.message else {
        panic!("expected DesktopLayerStream, got {:?}", received.message);
    };
    assert_eq!(announced.stream, Some(layer_cfg));

    // Publish one encoded layer frame and verify a compact VideoShard arrives on stream_id 42.
    let metadata = FrameMetadata {
        frame_id: FrameId::new(1),
        config_revision: 1,
        source_time: TimestampNs::new(ClockDomain::Pc, 1_000_000),
        target_display_time: TimestampNs::new(ClockDomain::Headset, 500_000_000),
        render_pose_time: TimestampNs::new(ClockDomain::Headset, 1_000_000),
        render_pose: Pose::IDENTITY,
        reference_space_generation: 1,
        flags: FrameFlags::KEYFRAME.union(FrameFlags::REFERENCE_FRAME),
    };
    let published = desktop.layer_frames().publish(crate::LayerFrame {
        stream_id: layer_cfg.stream_id,
        metadata,
        bytes: vec![0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x21],
    });
    assert!(published);
    let shard_deadline = Instant::now() + Duration::from_secs(1);
    loop {
        assert!(
            Instant::now() < shard_deadline,
            "timed out waiting for layer VideoShard"
        );
        let (len, _) = udp.recv_from(&mut rx_buf).unwrap();
        let env = decode_message(&rx_buf[..len]).unwrap();
        if let Message::VideoShard(pkt) = env.message {
            if pkt.stream_id == layer_cfg.stream_id {
                assert_eq!(pkt.frame_id, FrameId::new(1));
                assert_eq!(pkt.config_revision, 1);
                break;
            }
        }
    }

    // On a narrow network a big keyframe is spread, and asking for another one
    // meanwhile does nothing.
    server.mailbox.set_bitrate_limit(Some(8_000_000));
    let request = |control: &mut TcpControlStream, sequence| {
        send_versioned(
            control,
            version,
            session_id,
            Message::KeyframeRequest(KeyframeRequest {
                sequence: Sequence::new(sequence),
                stream_id: layer_cfg.stream_id,
                reason: KeyframeReason::FrameLoss,
                last_good_frame: FrameId::new(1),
            }),
        );
    };
    let mut big = metadata;
    big.frame_id = FrameId::new(2);
    assert!(desktop.layer_frames().publish(crate::LayerFrame {
        stream_id: layer_cfg.stream_id,
        metadata: big,
        bytes: vec![7; 150_000],
    }));
    let mut shards = std::collections::HashSet::new();
    let mut first = None;
    loop {
        let (len, _) = udp.recv_from(&mut rx_buf).unwrap();
        let env = decode_message(&rx_buf[..len]).unwrap();
        let Message::VideoShard(pkt) = env.message else {
            continue;
        };
        if pkt.frame_id != FrameId::new(2) {
            continue;
        }
        if first.is_none() {
            first = Some(Instant::now());
            request(&mut control, 1);
        }
        assert!(shards.insert(pkt.shard_index));
        if shards.len() == usize::from(pkt.data_shards + pkt.parity_shards) {
            break;
        }
        assert!(desktop.layer_frames().is_busy());
    }
    assert!(first.unwrap().elapsed() > Duration::from_millis(120));
    while desktop.layer_frames().is_busy() {
        thread::sleep(Duration::from_millis(1));
    }
    server.mailbox.set_bitrate_limit(None);

    // KeyframeRequest for the layer's stream_id must trigger layer_frames().take_idr_request().
    assert!(!desktop.layer_frames().take_idr_request());
    request(&mut control, 2);
    let idr_deadline = Instant::now() + Duration::from_secs(1);
    while !desktop.layer_frames().take_idr_request() {
        assert!(
            Instant::now() < idr_deadline,
            "layer KeyframeRequest was not routed"
        );
        thread::sleep(Duration::from_millis(2));
    }

    // Stopping the layer stream sends DesktopLayerStream(None).
    desktop.set_layer(None);
    let stopped = receive_control(&mut control);
    let Message::DesktopLayerStream(stop_msg) = stopped.message else {
        panic!(
            "expected DesktopLayerStream stop, got {:?}",
            stopped.message
        );
    };
    assert_eq!(stop_msg.stream, None);

    let _ = server.finish(control, version, session_id);
}

/// Next message the test cares about, skipping the others.
fn receive_matching<T>(
    control: &mut TcpControlStream,
    mut pick: impl FnMut(&Message<'_>) -> Option<T>,
) -> T {
    let started = Instant::now();
    loop {
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "no matching message"
        );
        match control.try_receive().expect("control receive succeeds") {
            ControlReceiveOutcome::Frame(frame) => {
                let decoded = decode_message(frame).expect("control frame decodes");
                if let Some(value) = pick(&decoded.message) {
                    return value;
                }
            }
            ControlReceiveOutcome::WouldBlock => thread::sleep(Duration::from_millis(1)),
        }
    }
}

fn body_status(control: &mut TcpControlStream) -> snail_protocol::BodyStatus {
    receive_matching(control, |m| match m {
        Message::BodyStatus(status) => Some(*status),
        _ => None,
    })
}

fn snapshot_ids(
    control: &mut TcpControlStream,
    version: snail_protocol::ProtocolVersion,
    sid: SessionId,
) -> Vec<u16> {
    send_versioned(
        control,
        version,
        sid,
        Message::SettingsQuery(snail_protocol::SettingsQuery {
            sequence: Sequence::new(1),
        }),
    );
    receive_matching(control, |m| match m {
        Message::SettingsSnapshot(snapshot) => {
            Some(snapshot.settings.iter().map(|d| d.id.get()).collect())
        }
        _ => None,
    })
}

#[test]
fn tracking_session_answers_requests_and_lists_settings_38_39() {
    use crate::tracking::{TrackingAnswer, TrackingControl};
    use snail_protocol::{
        ProportionSource, SlimeLink, TrackingCommand, TrackingRequest, TrackingResult,
    };
    use std::sync::Arc;
    let tracking = Arc::new(TrackingControl::new());
    tracking.update_state(|s| s.link = SlimeLink::NoServer);
    let loopback = SettingsLoopback::start_tracking(None, None, Some(Arc::clone(&tracking)));
    let version = current_version();
    let features = CapabilityFlags::HEAD_POSE
        .union(CapabilityFlags::SETTINGS_V1)
        .union(CapabilityFlags::TRACKING_V1);
    let (mut control, sid, negotiated) = loopback.connect(version, features);
    assert!(negotiated.contains(CapabilityFlags::TRACKING_V1));

    // The session opens with the state.
    let first = receive_matching(&mut control, |m| match m {
        Message::TrackingStatus(s) => Some(*s),
        _ => None,
    });
    assert_eq!(
        (first.sequence.get(), first.result, first.link),
        (0, TrackingResult::Report, SlimeLink::NoServer)
    );
    let send = |control: &mut TcpControlStream, sequence: u32, request| {
        send_versioned(
            control,
            version,
            sid,
            Message::TrackingCommand(TrackingCommand {
                sequence: Sequence::new(sequence),
                request,
            }),
        );
    };
    // A status request is answered by the network thread itself.
    send(&mut control, 4, TrackingRequest::Status);
    let report = receive_matching(&mut control, |m| match m {
        Message::TrackingStatus(s) if s.sequence.get() == 4 => Some(*s),
        _ => None,
    });
    assert_eq!(report.result, TrackingResult::Report);
    // Others wait for the main loop, which answers through the control.
    send(
        &mut control,
        5,
        TrackingRequest::ProportionsGet(ProportionSource::SlimeVr),
    );
    let started = Instant::now();
    let queued = loop {
        let requests = tracking.take_requests();
        if !requests.is_empty() {
            break requests;
        }
        assert!(started.elapsed() < Duration::from_secs(2), "not queued");
        thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(
        queued,
        vec![(
            5,
            TrackingRequest::ProportionsGet(ProportionSource::SlimeVr)
        )]
    );
    tracking.answer(TrackingAnswer::Proportions(
        snail_protocol::BodyProportions::empty(
            Sequence::new(5),
            TrackingResult::Unavailable,
            ProportionSource::SlimeVr,
        ),
    ));
    let answer = receive_matching(&mut control, |m| match m {
        Message::BodyProportions(p) => Some(*p),
        _ => None,
    });
    assert_eq!(
        (answer.sequence.get(), answer.result),
        (5, TrackingResult::Unavailable)
    );

    let ids = snapshot_ids(&mut control, version, sid);
    assert!(ids.contains(&38) && ids.contains(&39), "{ids:?}");
    let (session, _, _) = loopback.finish(control, version, sid);
    assert_eq!(session.invalid_control_frames, 0);

    // Without TRACKING_V1: no settings 38–39, commands are invalid.
    let loopback = SettingsLoopback::start_tracking(None, None, Some(Arc::clone(&tracking)));
    let (mut control, sid, negotiated) = loopback.connect(
        version,
        CapabilityFlags::HEAD_POSE.union(CapabilityFlags::SETTINGS_V1),
    );
    assert!(!negotiated.contains(CapabilityFlags::TRACKING_V1));
    let ids = snapshot_ids(&mut control, version, sid);
    assert!(!ids.contains(&38) && !ids.contains(&39), "{ids:?}");
    send_versioned(
        &mut control,
        version,
        sid,
        Message::TrackingCommand(TrackingCommand {
            sequence: Sequence::new(1),
            request: TrackingRequest::Status,
        }),
    );
    thread::sleep(Duration::from_millis(50));
    let (session, _, _) = loopback.finish(control, version, sid);
    assert_eq!(session.invalid_control_frames, 1);
}

#[test]
fn meta_source_is_only_shown_to_headsets_that_can_feed_it() {
    use crate::body_source::BodySource;
    use crate::tracking::TrackingControl;
    use std::sync::Arc;
    let body = Arc::new(crate::BodyControl::new(None));
    let tracking = Arc::new(TrackingControl::new());
    tracking.update_state(|s| {
        s.source = BodySource::Meta;
        s.set_trackers(&[snail_protocol::TrackerEntry {
            role: 5,
            health: snail_protocol::TrackerHealth::Held,
            battery_percent: None,
            tps: 0,
        }]);
    });
    let version = current_version();
    let old = CapabilityFlags::HEAD_POSE
        .union(CapabilityFlags::SETTINGS_V1)
        .union(CapabilityFlags::BODY_V1)
        .union(CapabilityFlags::TRACKING_V1);
    for (features, meta) in [
        (old, false),
        (old.union(CapabilityFlags::META_BODY_V1), true),
    ] {
        let loopback = SettingsLoopback::start_tracking(
            None,
            Some(Arc::clone(&body)),
            Some(Arc::clone(&tracking)),
        );
        let (mut control, sid, negotiated) = loopback.connect(version, features);
        assert_eq!(negotiated.contains(CapabilityFlags::META_BODY_V1), meta);
        let state = receive_matching(&mut control, |m| match m {
            Message::TrackingStatus(s) => Some(*s),
            _ => None,
        });
        assert_eq!(
            (state.source, state.count),
            if meta { (4, 1) } else { (0, 0) }
        );
        let ids = snapshot_ids(&mut control, version, sid);
        assert_eq!(ids.contains(&45) && ids.contains(&46), meta, "{ids:?}");
        assert_eq!(ids.contains(&45) || ids.contains(&46), meta, "{ids:?}");
        let (session, _, _) = loopback.finish(control, version, sid);
        assert_eq!(session.invalid_control_frames, 0);
    }
}

#[test]
fn settings_hide_the_meta_source_from_older_headsets() {
    use crate::body_source::BodySource;
    use crate::control::{ControlApplier, ServerSettings};
    use snail_protocol::{SettingId, SettingRange, SettingValue};
    let described = |source| {
        let applier = ControlApplier::new(ServerSettings {
            body_source: source,
            ..ServerSettings::default()
        });
        let mut settings = crate::control::snapshot_to_wire(&applier.snapshot());
        for desc in &mut settings {
            super::hide_meta_source(desc, source == BodySource::Meta);
        }
        let find = |id| *settings.iter().find(|d| d.id == id).unwrap();
        (find(SettingId::BODY_SOURCE), find(SettingId::BODY_TRACKING))
    };
    let (source, set) = described(BodySource::Meta);
    assert_eq!(source.range, SettingRange::Enum { options: 4 });
    assert_eq!(source.value, SettingValue::Enum(0));
    assert_eq!(set.value, SettingValue::Enum(0));
    let (source, set) = described(BodySource::Estimated);
    assert_eq!(source.value, SettingValue::Enum(1));
    assert_eq!(set.value, SettingValue::Enum(2));
}

#[test]
fn body_session_answers_commands_reports_state_and_lists_body_settings() {
    use snail_protocol::{BodyCommand, BodyRequest, BodyResult};
    use std::sync::Arc;
    let body = Arc::new(crate::BodyControl::new(None));
    let loopback = SettingsLoopback::start_full(None, Some(Arc::clone(&body)));
    let version = current_version();
    let features = CapabilityFlags::HEAD_POSE
        .union(CapabilityFlags::SETTINGS_V1)
        .union(CapabilityFlags::BODY_V1);
    let (mut control, sid, negotiated) = loopback.connect(version, features);
    assert!(negotiated.contains(CapabilityFlags::BODY_V1));

    // The session opens with the current state.
    let first = body_status(&mut control);
    assert_eq!(first.sequence.get(), 0);
    assert_eq!(first.result, BodyResult::Report);
    assert_eq!(first.trackers, 0);

    let command = |control: &mut TcpControlStream, sequence: u32, request| {
        send_versioned(
            control,
            version,
            sid,
            Message::BodyCommand(BodyCommand {
                sequence: Sequence::new(sequence),
                request,
            }),
        );
        body_status(control)
    };
    let off = command(&mut control, 5, BodyRequest::Calibrate);
    assert_eq!((off.sequence.get(), off.result), (5, BodyResult::Off));
    let report = command(&mut control, 6, BodyRequest::Status);
    assert_eq!(
        (report.sequence.get(), report.result),
        (6, BodyResult::Report)
    );

    // On: the request is queued, its outcome follows with the same sequence.
    body.set_config(Some(snail_body::BodyConfig::default()));
    let queued = receive_matching(&mut control, |m| match m {
        Message::BodyStatus(s) if s.trackers == 6 => Some(*s),
        _ => None,
    });
    assert_eq!(
        queued.sequence.get(),
        0,
        "unsolicited: the trackers turned on"
    );
    let accepted = command(&mut control, 7, BodyRequest::Calibrate);
    assert_eq!(
        (accepted.sequence.get(), accepted.result),
        (7, BodyResult::Report)
    );
    assert_eq!(
        body.take_requests_for_test(),
        vec![(crate::control::BodyAction::Calibrate, 7)]
    );
    body.finish_request_for_test(7, true);
    let done = receive_matching(&mut control, |m| match m {
        Message::BodyStatus(s) if s.sequence.get() == 7 && s.result != BodyResult::Report => {
            Some(*s)
        }
        _ => None,
    });
    assert_eq!(done.result, BodyResult::Done);

    let ids = snapshot_ids(&mut control, version, sid);
    for id in 24..=28 {
        assert!(
            ids.contains(&id),
            "setting {id} listed to a BODY_V1 headset"
        );
    }
    let (session, _, _) = loopback.finish(control, version, sid);
    assert_eq!(session.invalid_control_frames, 0);

    // A headset without BODY_V1 sees no body settings and may not send
    // BodyCommand.
    let loopback = SettingsLoopback::start_full(None, Some(Arc::clone(&body)));
    let (mut control, sid, negotiated) = loopback.connect(
        version,
        CapabilityFlags::HEAD_POSE.union(CapabilityFlags::SETTINGS_V1),
    );
    assert!(!negotiated.contains(CapabilityFlags::BODY_V1));
    let ids = snapshot_ids(&mut control, version, sid);
    assert!(ids.iter().all(|id| !(24..=28).contains(id)));
    send_versioned(
        &mut control,
        version,
        sid,
        Message::BodyCommand(BodyCommand {
            sequence: Sequence::new(1),
            request: BodyRequest::Status,
        }),
    );
    thread::sleep(Duration::from_millis(50));
    let (session, _, _) = loopback.finish(control, version, sid);
    assert_eq!(session.invalid_control_frames, 1);
}

#[derive(Default)]
struct MockPointerSink {
    ops: Vec<String>,
}

impl PointerSink for MockPointerSink {
    fn move_abs(&mut self, u: f32, v: f32) {
        self.ops.push(format!("move:{u:.2},{v:.2}"));
    }

    fn button(&mut self, button: snail_protocol::PointerButtonId, pressed: bool) {
        self.ops.push(format!("btn:{button:?}:{pressed}"));
    }

    fn scroll(&mut self, dx: f32, dy: f32) {
        self.ops.push(format!("scroll:{dx:.1},{dy:.1}"));
    }

    fn release_all(&mut self) {
        self.ops.push("release_all".to_string());
    }
}

#[test]
fn pointer_tick_applies_motion_before_button_and_scroll() {
    let mut sink = MockPointerSink::default();
    apply_pointer_tick(
        &mut sink,
        true,
        Some(snail_protocol::PointerMotion {
            sequence: Sequence::new(1),
            source_id: 1,
            u: 0.25,
            v: 0.75,
        }),
        Some(snail_protocol::PointerButton {
            sequence: Sequence::new(1),
            button: snail_protocol::PointerButtonId::Left,
            pressed: true,
        }),
        Some(snail_protocol::PointerScroll {
            sequence: Sequence::new(2),
            dx: 0.0,
            dy: 1.0,
        }),
        None,
    );
    assert_eq!(
        sink.ops,
        vec!["move:0.25,0.75", "btn:Left:true", "scroll:0.0,1.0"]
    );
}

#[test]
fn pointer_tick_maps_multi_monitor_coordinates() {
    let link = crate::desktop::DesktopLink::default();
    link.publish(
        vec![
            crate::DesktopSource {
                id: 201,
                width: 1920,
                height: 1080,
                refresh_millihz: 60_000,
                name: "HDMI-A-1".into(),
            },
            crate::DesktopSource {
                id: 378,
                width: 1920,
                height: 1080,
                refresh_millihz: 240_000,
                name: "DP-1".into(),
            },
        ],
        Some(378),
    );
    link.set_monitor_layout(crate::monitor_layout::MonitorLayout::from_rects(vec![
        crate::monitor_layout::MonitorRect {
            name: "HDMI-A-1".into(),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        },
        crate::monitor_layout::MonitorRect {
            name: "DP-1".into(),
            x: 1920,
            y: 0,
            width: 1920,
            height: 1080,
        },
    ]));
    let mut sink = MockPointerSink::default();
    apply_pointer_tick(
        &mut sink,
        true,
        Some(snail_protocol::PointerMotion {
            sequence: Sequence::new(1),
            source_id: 201, // Even if client fell back to first monitor, active=378 maps to DP-1
            u: 0.5,
            v: 0.5,
        }),
        None,
        None,
        Some(&link),
    );
    assert_eq!(sink.ops, vec!["move:0.75,0.50"]);
}

#[test]
fn pointer_tick_releases_all_when_inactive() {
    let mut sink = MockPointerSink::default();
    apply_pointer_tick(
        &mut sink,
        false,
        Some(snail_protocol::PointerMotion {
            sequence: Sequence::new(1),
            source_id: 1,
            u: 0.5,
            v: 0.5,
        }),
        Some(snail_protocol::PointerButton {
            sequence: Sequence::new(1),
            button: snail_protocol::PointerButtonId::Left,
            pressed: true,
        }),
        Some(snail_protocol::PointerScroll {
            sequence: Sequence::new(2),
            dx: 1.0,
            dy: 0.0,
        }),
        None,
    );
    assert_eq!(sink.ops, vec!["release_all"]);
}
