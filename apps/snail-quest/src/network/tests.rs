use std::net::{TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicU64, Ordering};

use snail_core::{ControllerPoseSample, Pose, PoseSample, PoseValidity, ReferenceSpaceGeneration};
use snail_pairing::{HostEvent, HostReply, PairingCode, PairingHost, SystemRandom};
use snail_protocol::{ClockSyncResponse, ServerHello};
use std::path::PathBuf;

use super::profiles::{capabilities_for_refresh, quest_capabilities};
use super::*;
use crate::pairing::tests::TempDir;
use crate::pairing::{PairingCommand, PairingError, PairingPhase};
use crate::settings::ServerEndpoints;

const IMMERSIVE: snail_protocol::StreamContent = snail_protocol::StreamContent::Immersive;

#[test]
fn recovery_completion_duration_buckets_are_bounded_and_disjoint() {
    let mut report = NetworkWorkerReport::default();
    for millis in [0, 49, 50, 99, 100, 249, 250] {
        record_recovery_duration(&mut report, Duration::from_millis(millis));
    }
    assert_eq!(report.recovery_request_to_idr_buckets, [2, 2, 2, 1]);
    assert_eq!(report.recovery_request_to_idr_max_ns, 250_000_000);
}

#[test]
fn reference_gate_waits_for_independent_frame_then_allows_dependents() {
    let mut awaiting = true;
    assert!(!admit_independent_frame(&mut awaiting, false));
    assert!(awaiting);
    assert!(!admit_independent_frame(&mut awaiting, false));
    assert!(admit_independent_frame(&mut awaiting, true));
    assert!(!awaiting);
    assert!(admit_independent_frame(&mut awaiting, false));
    awaiting = true;
    assert!(!admit_independent_frame(&mut awaiting, false));
}

#[test]
fn completed_frame_id_gap_is_bounded_and_does_not_infer_first_frame() {
    assert_eq!(missing_frame_ids_since(None, 7), 0);
    assert_eq!(missing_frame_ids_since(Some(4), 5), 0);
    assert_eq!(missing_frame_ids_since(Some(4), 6), 1);
    assert_eq!(missing_frame_ids_since(Some(4), 8), 3);
    assert_eq!(missing_frame_ids_since(Some(u64::MAX), u64::MAX), 0);
}

fn snapshot(observed: u64, generation: u32) -> TrackingSnapshot {
    TrackingSnapshot {
        observed_time: TimestampNs::new(ClockDomain::Headset, observed),
        pose_time: TimestampNs::new(ClockDomain::Headset, observed + 1),
        target_display_time: TimestampNs::new(ClockDomain::Headset, observed + 2),
        reference_space_generation: ReferenceSpaceGeneration::new(generation)
            .expect("test generation is nonzero"),
        head: PoseSample {
            pose: Pose::IDENTITY,
            validity: PoseValidity::INVALID,
            predicted: true,
        },
        controllers: [
            Some(ControllerPoseSample {
                controller_id: snail_core::ControllerId::LEFT,
                pose: PoseSample {
                    pose: Pose::IDENTITY,
                    validity: PoseValidity::INVALID,
                    predicted: true,
                },
            }),
            None,
        ],
    }
}

#[test]
fn frame_loss_sends_one_coalesced_keyframe_request() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("localhost TCP binds");
    let client = TcpStream::connect(listener.local_addr().unwrap()).expect("client connects");
    let (server, _) = listener.accept().expect("server accepts");
    let mut server_control =
        TcpControlStream::from_stream(server, CONTROL_FRAME_LIMIT).expect("server control wraps");
    let mut session = NetworkSession {
        version: current_version(),
        control: TcpControlStream::from_stream(client, CONTROL_FRAME_LIMIT)
            .expect("client control wraps"),
        udp: RealtimeTransport::bind("127.0.0.1:0".parse().unwrap(), DATAGRAM_LIMIT)
            .expect("UDP binds"),
        session_id: SessionId::new(88),
        negotiated_features: CapabilityFlags::HEAD_POSE,
        negotiated_codecs: CodecSet::EMPTY.with(CodecId::SYNTHETIC_LAB),
        wired: false,
    };
    let stream_id = snail_protocol::StreamId::new(9).unwrap();
    let start = StreamStart {
        sequence: Sequence::new(1),
        stream_id,
        config_revision: 1,
        initial_frame_id: FrameId::new(1),
        configuration: snail_protocol::StreamProtocolConfiguration {
            stream: snail_core::StreamConfiguration::new(64, 64, 90_000, 1_000_000).unwrap(),
            codec: CodecId::SYNTHETIC_LAB,
            view_layout: ViewLayout::Mono,
        },
        content: snail_protocol::StreamContent::Immersive,
        foveation: None,
        color_depth: snail_protocol::ColorDepth::Bit8,
    };
    let mut assembler = SyntheticAssembler::new(AssemblerConfig {
        maximum_frame_bytes: crate::video::SYNTHETIC_FRAME_BYTES,
        exact_frame_bytes: Some(crate::video::SYNTHETIC_FRAME_BYTES),
        stream_id,
        config_revision: 1,
        initial_frame_id: FrameId::new(1),
        maximum_incomplete_age: DurationNs::new(50_000_000),
        presentation_safety_margin: DurationNs::new(2_000_000),
    })
    .unwrap();
    let fragment_bytes = crate::video::LEGACY_FRAGMENT_DATA_BYTES;
    let packet_count = crate::video::SYNTHETIC_FRAME_BYTES.div_ceil(fragment_bytes);
    let push_fragment = |assembler: &mut SyntheticAssembler,
                         frame_id: FrameId,
                         packet_index: usize,
                         flags: FrameFlags| {
        let offset = packet_index * fragment_bytes;
        let length = fragment_bytes.min(crate::video::SYNTHETIC_FRAME_BYTES - offset);
        let payload = vec![packet_index as u8; length];
        assembler
            .push(
                snail_protocol::VideoPacket {
                    sequence: Sequence::new(
                        ((frame_id.get() - 1) * packet_count as u64 + packet_index as u64) as u32,
                    ),
                    stream_id,
                    metadata: snail_protocol::FrameMetadata {
                        frame_id,
                        config_revision: 1,
                        source_time: TimestampNs::new(ClockDomain::Pc, frame_id.get()),
                        target_display_time: TimestampNs::new(ClockDomain::Headset, 10_000_000_000),
                        render_pose_time: TimestampNs::new(ClockDomain::Headset, 1),
                        render_pose: Pose::IDENTITY,
                        reference_space_generation: 1,
                        flags,
                    },
                    packet_index: packet_index as u16,
                    packet_count: packet_count as u16,
                    fragment_offset: offset as u32,
                    encoded_frame_len: crate::video::SYNTHETIC_FRAME_BYTES as u32,
                    payload: &payload,
                },
                TimestampNs::new(ClockDomain::Headset, 2),
            )
            .expect("fragment is accepted")
    };
    let _ = push_fragment(&mut assembler, FrameId::new(1), 0, FrameFlags::DISCARDABLE);
    for packet_index in 0..packet_count {
        let _ = push_fragment(
            &mut assembler,
            FrameId::new(2),
            packet_index,
            FrameFlags::DISCARDABLE,
        );
    }
    assert_eq!(
        assembler
            .report()
            .incomplete_frames_dropped_after_completion,
        1
    );
    let mut active = ActiveSyntheticStream {
        start,
        assembler,
        recovery_outstanding: false,
        recovery_requested_at: None,
        recovery_first_requested_at: None,
        last_good_frame: FrameId::new(2),
        awaiting_independent_frame: false,
        frame_recovery: false,
        recovery_base: FrameId::new(0),
        next_recovery_sequence: Sequence::new(2),
        packet_tracker: VideoPacketTracker::default(),
        next_feedback_sequence: Sequence::new(0),
        next_telemetry_sequence: Sequence::new(0),
    };
    let handoff = TrackingHandoff::new();
    let config = NetworkWorkerConfig::m6_debug(
        "127.0.0.1:3000".parse().unwrap(),
        "127.0.0.1:3001".parse().unwrap(),
    );
    let mut report = NetworkWorkerReport::default();
    request_recovery_after_drop(
        0,
        0,
        config,
        &handoff,
        &mut session,
        &mut report,
        &mut active,
    )
    .expect("recovery request sends");
    let request = receive_test_control(&mut server_control);
    assert!(matches!(
        request.message,
        Message::KeyframeRequest(KeyframeRequest {
            stream_id: requested_stream,
            reason: KeyframeReason::FrameLoss,
            last_good_frame,
            ..
        }) if requested_stream == stream_id && last_good_frame == FrameId::new(2)
    ));
    request_recovery_after_drop(
        0,
        0,
        config,
        &handoff,
        &mut session,
        &mut report,
        &mut active,
    )
    .expect("additional loss is coalesced");
    assert_eq!(report.keyframe_requests_sent, 1);
    assert_eq!(report.keyframe_requests_coalesced, 1);
    let first_requested_at = active.recovery_first_requested_at;
    active.recovery_requested_at = Some(Instant::now() - RECOVERY_REQUEST_RETRY_INTERVAL);
    request_recovery_after_drop(
        1,
        0,
        config,
        &handoff,
        &mut session,
        &mut report,
        &mut active,
    )
    .expect("timed out recovery request retries");
    let retry = receive_test_control(&mut server_control);
    assert!(matches!(retry.message, Message::KeyframeRequest(_)));
    assert_eq!(report.keyframe_requests_sent, 2);
    assert_eq!(report.keyframe_request_retries, 1);
    assert_eq!(active.recovery_first_requested_at, first_requested_at);
    active.recovery_outstanding = false;
    active.recovery_requested_at = None;
    active.recovery_first_requested_at = None;
    let drops_before = recovery_drop_count(active.assembler.report());
    request_recovery_after_drop(
        drops_before,
        1,
        config,
        &handoff,
        &mut session,
        &mut report,
        &mut active,
    )
    .expect("complete frame-ID gap requests recovery without an assembler drop");
    assert!(matches!(
        receive_test_control(&mut server_control).message,
        Message::KeyframeRequest(_)
    ));
    assert_eq!(report.keyframe_requests_sent, 3);

    // A frame that recovers stands alone only while the decoder keeps the
    // last good one, and then the next request goes out sooner.
    assert!(!active.stands_alone(FrameFlags::RECOVERY));
    active.frame_recovery = true;
    assert!(active.stands_alone(FrameFlags::RECOVERY));
    assert!(!active.stands_alone(FrameFlags::REFERENCE_FRAME));
    active.recovery_requested_at = Some(Instant::now() - LIGHT_RECOVERY_RETRY_INTERVAL);
    // With the decoder emptied, a keyframe is asked for at once, and then only
    // as often as keyframes are.
    for (sent, losses) in [(4, 0), (5, 1), (5, 0)] {
        request_recovery_after_drop(
            drops_before,
            losses,
            config,
            &handoff,
            &mut session,
            &mut report,
            &mut active,
        )
        .unwrap();
        assert_eq!(report.keyframe_requests_sent, sent);
        active.forget_last_good();
        if active.recovery_outstanding {
            active.recovery_requested_at = Some(Instant::now() - LIGHT_RECOVERY_RETRY_INTERVAL);
        }
    }
    assert!(!active.stands_alone(FrameFlags::RECOVERY));
    assert!(active.stands_alone(FrameFlags::KEYFRAME));

    // Frames that come together: the decoder is never emptied, and the one it
    // has not taken yet only gives way to one that does not need it.
    let config = NetworkWorkerConfig {
        avc_fixture_sink: true,
        ..config
    };
    let video = VideoHandoff::new();
    video.begin_generation();
    let plain = FrameFlags::REFERENCE_FRAME;
    let recovery = plain.union(FrameFlags::RECOVERY);
    active.recovery_outstanding = false;
    active.recovery_requested_at = None;
    active.awaiting_independent_frame = false;
    // Id, flags, whether the decoder is ready after it; then the last good
    // frame, the one waiting for the decoder, and whether the chain is broken.
    for (id, flags, taken, last_good, queued, broken) in [
        (10, FrameFlags::KEYFRAME, true, 10, None, false),
        (11, plain, false, 11, Some(11), false),
        (12, plain, true, 11, None, true),
        (13, plain, false, 11, None, true),
        (14, recovery, false, 14, Some(14), false),
        (15, recovery, false, 15, Some(15), false),
        (16, plain, false, 15, Some(15), true),
        (17, recovery, true, 15, None, true),
    ] {
        let update = crate::video::AssemblyUpdate {
            completed: Some(CompleteSyntheticFrame {
                metadata: snail_protocol::FrameMetadata {
                    frame_id: FrameId::new(id),
                    config_revision: 1,
                    source_time: TimestampNs::new(ClockDomain::Pc, id),
                    target_display_time: TimestampNs::new(ClockDomain::Headset, 100 + id),
                    render_pose_time: TimestampNs::new(ClockDomain::Headset, 90 + id),
                    render_pose: Pose::IDENTITY,
                    reference_space_generation: 1,
                    flags,
                },
                bytes: vec![id as u8; 16].into_boxed_slice(),
            }),
            disposition: crate::video::FragmentDisposition::Accepted,
            reassembly_ns: None,
        };
        let before = crate::video::AssemblyReport {
            last_completed_frame_id: Some(id - 1),
            ..active.assembler.report()
        };
        deliver_assembly_update(
            update,
            before,
            TimestampNs::new(ClockDomain::Headset, 2),
            config,
            &handoff,
            &mut session,
            &mut report,
            &mut active,
            &video,
        )
        .unwrap();
        let waiting = taken.then(|| video.try_take()).flatten();
        let waiting = waiting.map(|frame| frame.metadata.frame_id.get());
        assert_eq!(active.last_good_frame.get(), last_good, "frame {id}");
        assert_eq!(active.awaiting_independent_frame, broken, "frame {id}");
        if let Some(queued) = queued {
            let slot = video.shared.slot.lock().unwrap();
            let waiting = slot.as_ref().map(|slot| slot.frame.metadata.frame_id.get());
            assert_eq!(waiting, Some(queued), "frame {id}");
        } else if taken {
            assert_eq!(waiting, Some(last_good), "frame {id}");
        }
        assert_eq!(video.decoder_flush_epoch(), 0, "frame {id}");
    }
}

#[test]
fn debug_endpoint_configuration_is_explicit_and_bounded() {
    let parsed = parse_debug_endpoints("control=127.0.0.1:3000\nrealtime=127.0.0.1:3001\n")
        .expect("two explicit endpoints are valid");
    assert_eq!(parsed.control_address, "127.0.0.1:3000".parse().unwrap());
    assert_eq!(parsed.realtime_address, "127.0.0.1:3001".parse().unwrap());
    assert!(!parsed.avc_fixture_sink);
    let avc = parse_debug_endpoints(
        "control=127.0.0.1:3000\nrealtime=127.0.0.1:3001\nvideo=avc-fixture-sink",
    )
    .unwrap();
    assert!(avc.avc_fixture_sink);
    assert!(!avc.avc_native_sink);
    let native = parse_debug_endpoints(
        "control=127.0.0.1:3000\nrealtime=127.0.0.1:3001\nvideo=avc-native-sink",
    )
    .unwrap();
    assert!(native.avc_fixture_sink && native.avc_native_sink);
    let mut invalid_native = parsed;
    invalid_native.avc_native_sink = true;
    assert!(invalid_native.validate().is_err());
    assert!(super::capabilities_for(avc).codecs.contains(CodecId::AVC));
    assert!(!super::capabilities_for(avc)
        .codecs
        .contains(CodecId::SYNTHETIC_LAB));
    let pcvr = parse_debug_endpoints(
        "control=127.0.0.1:3000\nrealtime=127.0.0.1:3001\nvideo=pcvr-avc-sbs",
    )
    .unwrap();
    for (eye_w, eye_h, hz, bitrate) in [
        (1_600, 1_792, 90_000, 65_000_000),
        (1_832, 1_920, 72_000, 80_000_000),
    ] {
        let stream = snail_core::StreamConfiguration::new(eye_w * 2, eye_h, hz, bitrate)
            .expect("valid stream cfg");
        assert!(pcvr.accepts_video(
            snail_protocol::StreamProtocolConfiguration {
                stream,
                codec: CodecId::AVC,
                view_layout: ViewLayout::StereoSideBySide,
            },
            IMMERSIVE
        ));
    }
    assert!(parse_debug_endpoints("control=127.0.0.1:3000\nrealtime=127.0.0.1:3001\nvideo=avc-fixture-sink\nvideo=avc-fixture-sink").is_err());
    assert!(
        parse_debug_endpoints("control=127.0.0.1:3000\nrealtime=127.0.0.1:3001\nvideo=hevc")
            .is_err()
    );
    assert!(parse_debug_endpoints("control=127.0.0.1:3000").is_err());
    assert!(parse_debug_endpoints(&"x".repeat(513)).is_err());
    assert!(parse_debug_endpoints("control=0.0.0.0:3000\nrealtime=127.0.0.1:3001").is_err());
}

#[test]
fn tracking_packet_sends_the_space_drag_bits_only_when_negotiated() {
    use snail_core::touch_plus_buttons::{SPACE_DRAG_HOLD, SPACE_DRAG_RESET, X};
    let inputs = [
        Some(ControllerInputSnapshot {
            buttons_pressed: (X | SPACE_DRAG_HOLD | SPACE_DRAG_RESET) as u16,
            buttons_touched: (X | SPACE_DRAG_HOLD | SPACE_DRAG_RESET) as u16,
            ..ControllerInputSnapshot::ZERO
        }),
        None,
    ];
    let base = CapabilityFlags::HEAD_POSE
        .union(CapabilityFlags::PRIMARY_CONTROLLER_POSE)
        .union(CapabilityFlags::CONTROLLER_INPUT_SNAPSHOT);
    let buttons = |features| {
        let packet = tracking_packet(snapshot(10, 1), inputs, Sequence::new(1), features, true);
        let left = packet.controllers[0].expect("left controller present");
        snail_core::touch_plus_buttons::unpack_wire_buttons(left.buttons)
    };
    assert_eq!(buttons(base), (X, X));
    assert_eq!(
        buttons(base.union(CapabilityFlags::SPACE_DRAG_V1)),
        (
            X | SPACE_DRAG_HOLD | SPACE_DRAG_RESET,
            X | SPACE_DRAG_HOLD | SPACE_DRAG_RESET
        )
    );
}

#[test]
fn desktop_mode_hides_the_user_from_the_world_like_an_absent_headset() {
    let handoff = VideoHandoff::new();
    assert!(handoff.in_world());
    handoff.set_desktop_mode(true);
    assert!(!handoff.in_world());
    // The headset still being worn does not matter: the mode freezes the
    // avatar, which the PC reads from `USER_ABSENT` in the tracking.
    assert!(handoff.user_present());
    handoff.set_user_present(false);
    handoff.set_desktop_mode(false);
    assert!(!handoff.in_world(), "headset off the head stays absent");
    handoff.set_user_present(true);
    assert!(handoff.in_world());
}

#[test]
fn tracking_packet_populates_controller_state_and_haptic_handoff_is_bounded() {
    let mut inputs = [None, None];
    inputs[0] = Some(ControllerInputSnapshot {
        buttons_pressed: snail_core::touch_plus_buttons::X as u16,
        buttons_touched: snail_core::touch_plus_buttons::THUMBREST as u16,
        trigger: 0.75,
        grip: 0.5,
        thumbstick: [-0.25, 0.85],
    });
    let snap = snapshot(10, 1);
    let packet_with = tracking_packet(
        snap,
        inputs,
        Sequence::new(1),
        CapabilityFlags::HEAD_POSE
            .union(CapabilityFlags::PRIMARY_CONTROLLER_POSE)
            .union(CapabilityFlags::CONTROLLER_INPUT_SNAPSHOT),
        true,
    );
    let left = packet_with.controllers[0].expect("left controller present");
    let (pressed, touched) = snail_core::touch_plus_buttons::unpack_wire_buttons(left.buttons);
    assert_eq!(pressed, snail_core::touch_plus_buttons::X);
    assert_eq!(
        touched,
        snail_core::touch_plus_buttons::X | snail_core::touch_plus_buttons::THUMBREST
    );
    assert!((left.trigger - 0.75).abs() < 1e-6);
    assert!((left.grip - 0.5).abs() < 1e-6);
    assert_eq!(left.thumbstick, [-0.25, 0.85]);

    let packet_without = tracking_packet(
        snap,
        inputs,
        Sequence::new(2),
        CapabilityFlags::HEAD_POSE.union(CapabilityFlags::PRIMARY_CONTROLLER_POSE),
        true,
    );
    let left_no_input = packet_without.controllers[0].expect("pose still sent");
    assert_eq!(left_no_input.buttons, 0);
    assert_eq!(left_no_input.trigger, 0.0);

    let absent_with_cap = tracking_packet(
        snap,
        inputs,
        Sequence::new(3),
        CapabilityFlags::HEAD_POSE
            .union(CapabilityFlags::PRIMARY_CONTROLLER_POSE)
            .union(CapabilityFlags::CONTROLLER_INPUT_SNAPSHOT)
            .union(CapabilityFlags::USER_PRESENCE_V1),
        false,
    );
    assert!(absent_with_cap.head.flags.contains(PoseFlags::USER_ABSENT));
    let left_absent = absent_with_cap.controllers[0].expect("pose present");
    assert_eq!(left_absent.buttons, 0);
    assert_eq!(left_absent.trigger, 0.0);
    assert_eq!(left_absent.grip, 0.0);
    assert_eq!(left_absent.thumbstick, [0.0, 0.0]);

    let absent_without_cap = tracking_packet(
        snap,
        inputs,
        Sequence::new(4),
        CapabilityFlags::HEAD_POSE
            .union(CapabilityFlags::PRIMARY_CONTROLLER_POSE)
            .union(CapabilityFlags::CONTROLLER_INPUT_SNAPSHOT),
        false,
    );
    assert!(!absent_without_cap
        .head
        .flags
        .contains(PoseFlags::USER_ABSENT));
    assert_eq!(absent_without_cap.controllers[0].unwrap().buttons, 0);

    let haptics = HapticHandoff::default();
    for idx in 0..(super::MAX_PENDING_HAPTICS + 4) {
        assert!(haptics.try_push(HapticPulse {
            controller_id: snail_core::ControllerId::LEFT,
            duration_ns: idx as u64,
            frequency_hz: 160.0,
            amplitude: 0.5,
        }));
    }
    let first = haptics.try_pop().unwrap();
    assert_eq!(first.duration_ns, 4);
}

#[test]
fn one_slot_replaces_stale_state_and_counts_contention() {
    let handoff = TrackingHandoff::new();
    assert_eq!(
        handoff.try_publish(snapshot(1, 1)),
        HandoffPublication::Published
    );
    assert_eq!(
        handoff.try_publish(snapshot(2, 1)),
        HandoffPublication::Replaced
    );
    assert_eq!(handoff.take(), Some(snapshot(2, 1)));

    let guard = handoff.shared.slot.lock().unwrap();
    assert_eq!(
        handoff.try_publish(snapshot(3, 1)),
        HandoffPublication::DroppedContention
    );
    drop(guard);
    assert_eq!(
        handoff.report(),
        HandoffReport {
            published: 2,
            replaced: 1,
            contention_drops: 1,
            taken: 1,
        }
    );
}

#[test]
fn complete_video_handoff_replaces_and_consumes_without_waiting() {
    let handoff = VideoHandoff::new();
    let frame = |id| CompleteSyntheticFrame {
        metadata: snail_protocol::FrameMetadata {
            frame_id: snail_core::FrameId::new(id),
            config_revision: 1,
            source_time: TimestampNs::new(ClockDomain::Pc, id),
            target_display_time: TimestampNs::new(ClockDomain::Headset, 100 + id),
            render_pose_time: TimestampNs::new(ClockDomain::Headset, 90 + id),
            render_pose: Pose::IDENTITY,
            reference_space_generation: 1,
            flags: snail_protocol::FrameFlags::DISCARDABLE,
        },
        bytes: vec![id as u8; crate::video::SYNTHETIC_FRAME_BYTES].into_boxed_slice(),
    };
    handoff.try_publish(frame(1));
    handoff.try_publish(frame(2));
    assert_eq!(handoff.try_take().unwrap().metadata.frame_id.get(), 2);
    assert!(handoff.try_take().is_none());
    let report = handoff.report();
    assert_eq!(report.published, 2);
    assert_eq!(report.replaced, 1);
    assert_eq!(report.taken, 1);
    assert!(!report.retained);

    handoff.try_publish(frame(3));
    let guard = handoff.shared.slot.lock().unwrap();
    handoff.end_generation();
    drop(guard);
    assert!(handoff.try_take().is_none());
    assert_eq!(handoff.report().generation_clears, 1);
}

#[test]
fn presentation_selection_enforces_active_generation_deadline_and_contention() {
    let handoff = VideoHandoff::new();
    assert_eq!(
        handoff.select_for_presentation(TimestampNs::new(ClockDomain::Headset, 1)),
        VideoPresentationSelection::Local
    );
    handoff.begin_generation();
    assert_eq!(
        handoff.select_for_presentation(TimestampNs::new(ClockDomain::Headset, 1)),
        VideoPresentationSelection::ReuseRemote
    );
    let frame = |id, target| CompleteSyntheticFrame {
        metadata: snail_protocol::FrameMetadata {
            frame_id: snail_core::FrameId::new(id),
            config_revision: 1,
            source_time: TimestampNs::new(ClockDomain::Pc, id),
            target_display_time: TimestampNs::new(ClockDomain::Headset, target),
            render_pose_time: TimestampNs::new(ClockDomain::Headset, target),
            render_pose: Pose::IDENTITY,
            reference_space_generation: 1,
            flags: snail_protocol::FrameFlags::DISCARDABLE,
        },
        bytes: vec![0; crate::video::SYNTHETIC_FRAME_BYTES].into_boxed_slice(),
    };
    handoff.try_publish(frame(1, 100));
    assert_eq!(
        handoff.select_for_presentation(TimestampNs::new(ClockDomain::Headset, 99)),
        VideoPresentationSelection::Remote {
            frame_id: snail_core::FrameId::new(1),
            source_time: TimestampNs::new(ClockDomain::Pc, 1),
        }
    );
    // Late, but newer than the one on screen.
    handoff.try_publish(frame(2, 100));
    assert!(matches!(
        handoff.select_for_presentation(TimestampNs::new(ClockDomain::Headset, 101)),
        VideoPresentationSelection::Remote { .. }
    ));
    handoff.try_publish(frame(3, 100));
    let too_late = 100 + snail_protocol::MAX_LATE_FRAME_SHOW_NS;
    assert_eq!(
        handoff.select_for_presentation(TimestampNs::new(ClockDomain::Headset, too_late)),
        VideoPresentationSelection::ReuseRemote
    );
    let guard = handoff.shared.slot.lock().unwrap();
    assert_eq!(
        handoff.select_for_presentation(TimestampNs::new(ClockDomain::Headset, 101)),
        VideoPresentationSelection::ReuseRemote
    );
    drop(guard);
    handoff.end_generation();
    assert_eq!(
        handoff.select_for_presentation(TimestampNs::new(ClockDomain::Headset, 101)),
        VideoPresentationSelection::Local
    );
    let report = handoff.report();
    assert_eq!(report.presentation_selected, 2);
    assert_eq!(report.presentation_late_drops, 1);
    assert_eq!(report.presentation_contention, 1);
}

#[test]
fn expiry_and_generation_accounting_are_explicit() {
    let sample = snapshot(1_000_000, 1);
    assert!(tracking_deadline(
        sample,
        TimestampNs::new(ClockDomain::Headset, 26_000_000),
        Duration::from_millis(25),
    )
    .unwrap()
    .is_some());
    assert!(tracking_deadline(
        sample,
        TimestampNs::new(ClockDomain::Headset, 26_000_001),
        Duration::from_millis(25),
    )
    .unwrap()
    .is_none());

    let mut report = NetworkWorkerReport::default();
    report.record_session();
    report.record_session();
    report.record_tracking_send(SendOutcome::WouldBlock);
    report.record_tracking_send(SendOutcome::DroppedExpired);
    let mut generation = None;
    assert!(!record_generation(&mut generation, 1, &mut report));
    assert!(!record_generation(&mut generation, 1, &mut report));
    assert!(record_generation(&mut generation, 2, &mut report));
    assert_eq!(report.sessions_established, 2);
    assert_eq!(report.reconnects, 1);
    assert_eq!(report.tracking_would_block, 1);
    assert_eq!(report.tracking_expired, 1);
    assert_eq!(report.tracking_generation_changes, 1);
}

#[test]
fn worker_shutdown_is_bounded_while_disconnected() {
    let config = NetworkWorkerConfig {
        connect_timeout: Duration::from_millis(10),
        reconnect_backoff: Duration::from_secs(30),
        ..NetworkWorkerConfig::m6_debug(
            "127.0.0.1:9".parse().unwrap(),
            "127.0.0.1:10".parse().unwrap(),
        )
    };
    let ticks = Arc::new(AtomicU64::new(1));
    let clock_ticks = Arc::clone(&ticks);
    let worker = spawn_network_worker(config, move || {
        Ok(TimestampNs::new(
            ClockDomain::Headset,
            clock_ticks.fetch_add(1, Ordering::Relaxed),
        ))
    })
    .expect("worker starts");
    let handoff = worker.handoff();
    assert_eq!(
        handoff.try_publish(snapshot(1, 1)),
        HandoffPublication::Published
    );
    let report = worker
        .shutdown(Duration::from_secs(1))
        .expect("stop wakes reconnect wait and joins");
    assert!(report.shutdown_elapsed_ns < 1_000_000_000);
}

#[test]
fn reconnect_backoff_does_not_collapse_when_tracking_is_pending() {
    let handoff = TrackingHandoff::new();
    assert_eq!(
        handoff.try_publish(snapshot(1, 1)),
        HandoffPublication::Published
    );
    let started = Instant::now();
    handoff.wait_for_stop_or_timeout(Duration::from_millis(30));
    assert!(started.elapsed() >= Duration::from_millis(25));
}

#[test]
fn localhost_worker_handshakes_reconnects_and_sends_latest_tracking() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("localhost TCP binds");
    let control_address = listener.local_addr().unwrap();
    let udp = UdpSocket::bind("127.0.0.1:0").expect("localhost UDP binds");
    udp.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let realtime_address = udp.local_addr().unwrap();
    let (second_session_tx, second_session_rx) = mpsc::sync_channel(1);

    let server = thread::spawn(move || {
        for session_value in [41_u128, 42] {
            let (stream, _) = listener.accept().expect("worker connects");
            let mut control = TcpControlStream::from_stream(stream, CONTROL_FRAME_LIMIT)
                .expect("accepted stream is valid");
            receive_client_hello(&mut control);
            let session_id = SessionId::new(session_value);
            send_server_hello(&mut control, session_id);
            if session_value == 41 {
                send_test_control(
                    &mut control,
                    Envelope {
                        version: current_version(),
                        session_id,
                        message: Message::Disconnect(Disconnect {
                            sequence: Sequence::new(2),
                            reason: DisconnectReason::Requested,
                        }),
                    },
                );
                drop(control);
                continue;
            }

            second_session_tx.send(()).unwrap();
            let mut received_tracking = None;
            let mut completed_sync = false;
            let mut buffer = [0_u8; DATAGRAM_LIMIT];
            while received_tracking.is_none() || !completed_sync {
                let (bytes, peer) = udp.recv_from(&mut buffer).expect("worker datagram arrives");
                let envelope = decode_message(&buffer[..bytes]).expect("valid worker datagram");
                if envelope.session_id != session_id {
                    continue;
                }
                match envelope.message {
                    Message::ClockSyncRequest(request) => {
                        let response = Envelope {
                            version: current_version(),
                            session_id,
                            message: Message::ClockSyncResponse(ClockSyncResponse {
                                sequence: request.sequence,
                                t1: request.t1,
                                t2: TimestampNs::new(ClockDomain::Pc, 2_000_000),
                                t3: TimestampNs::new(ClockDomain::Pc, 2_001_000),
                            }),
                        };
                        let mut response_bytes = [0_u8; DATAGRAM_LIMIT];
                        let written = encode_message(&response, &mut response_bytes).unwrap();
                        udp.send_to(&response_bytes[..written], peer).unwrap();
                    }
                    Message::ClockSyncComplete(_) => completed_sync = true,
                    Message::Tracking(tracking) => received_tracking = Some(tracking),
                    Message::Heartbeat(_) => {}
                    _ => panic!("unexpected M6 worker datagram"),
                }
            }
            return received_tracking.expect("tracking was received");
        }
        panic!("server did not establish the second session")
    });

    let config = NetworkWorkerConfig {
        connect_timeout: Duration::from_millis(100),
        handshake_timeout: Duration::from_secs(1),
        reconnect_backoff: Duration::from_millis(5),
        maximum_tracking_age: Duration::from_secs(1),
        clock_sync_interval: Duration::from_millis(10),
        clock_sync_timeout: Duration::from_millis(250),
        heartbeat_interval: Duration::from_millis(50),
        ..NetworkWorkerConfig::m6_debug(control_address, realtime_address)
    };
    let ticks = Arc::new(AtomicU64::new(1_000_000));
    let clock_ticks = Arc::clone(&ticks);
    let worker = spawn_network_worker(config, move || {
        Ok(TimestampNs::new(
            ClockDomain::Headset,
            clock_ticks.fetch_add(1_000, Ordering::Relaxed),
        ))
    })
    .expect("worker starts");
    let handoff = worker.handoff();
    second_session_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("worker reconnects after the first server closes");
    handoff.try_publish(snapshot(1_000_000, 1));

    let tracking = server.join().expect("server thread completes");
    assert_eq!(tracking.reference_space_generation, Some(1));
    assert!(tracking.controllers[0].is_some());
    let report = worker
        .shutdown(Duration::from_secs(1))
        .expect("connected worker stops within its bound");
    assert!(report.sessions_established >= 2);
    assert!(report.reconnects >= 1);
    assert!(report.tracking_sent >= 1);
    assert!(report.clock_sync_completions_sent >= 1);
    assert_eq!(report.handoff.taken, 1);
}

#[test]
fn controlled_stereo_is_explicit_and_rejects_other_layouts_and_invalid_sizes() {
    let stereo = parse_debug_endpoints(
        "control=127.0.0.1:3000\nrealtime=127.0.0.1:3001\nvideo=pcvr-avc-sbs",
    )
    .unwrap();
    assert!(stereo.avc_fixture_sink && stereo.avc_native_sink && stereo.pcvr_avc_sbs);
    assert!(!stereo.headset_optics);
    let stereo_headset = parse_debug_endpoints(
        "control=127.0.0.1:3000\nrealtime=127.0.0.1:3001\nvideo=pcvr-avc-sbs\noptics=headset",
    )
    .unwrap();
    assert!(stereo_headset.headset_optics);
    assert!(parse_debug_endpoints(
        "control=127.0.0.1:3000\nrealtime=127.0.0.1:3001\nvideo=pcvr-avc-sbs\noptics=invalid",
    )
    .is_err());
    assert_eq!(stereo.avc_dimensions(), (640, 360));
    assert_eq!(stereo.poll_interval, Duration::from_micros(250));
    assert_eq!(stereo.clock_sync_interval, Duration::from_millis(250));
    let good = snail_protocol::StreamProtocolConfiguration {
        stream: snail_core::StreamConfiguration::new(640, 360, 30_000, 8_000_000).unwrap(),
        codec: CodecId::AVC,
        view_layout: ViewLayout::StereoSideBySide,
    };
    assert!(stereo.accepts_video(good, IMMERSIVE));
    // Desktop content (UX-11) is mono and needs the PCVR build.
    let desktop = snail_protocol::StreamContent::Desktop { source_id: 42 };
    let mono_1080p = snail_protocol::StreamProtocolConfiguration {
        stream: snail_core::StreamConfiguration::new(1_920, 1_080, 60_000, 20_000_000).unwrap(),
        view_layout: ViewLayout::Mono,
        ..good
    };
    assert!(stereo.accepts_video(mono_1080p, desktop));
    assert!(!stereo.accepts_video(mono_1080p, IMMERSIVE));
    assert!(!stereo.accepts_video(good, desktop));
    assert!(stereo.accepts_video(
        snail_protocol::StreamProtocolConfiguration {
            stream: snail_core::StreamConfiguration::new(2_560, 720, 90_000, 12_000_000).unwrap(),
            ..good
        },
        IMMERSIVE
    ));
    for layout in [ViewLayout::Mono, ViewLayout::StereoTopBottom] {
        assert!(!stereo.accepts_video(
            snail_protocol::StreamProtocolConfiguration {
                view_layout: layout,
                ..good
            },
            IMMERSIVE
        ));
    }
    for (w, h, hz) in [(641, 360, 30_000), (640, 361, 30_000), (4_098, 720, 90_000)] {
        assert!(!stereo.accepts_video(
            snail_protocol::StreamProtocolConfiguration {
                stream: snail_core::StreamConfiguration::new(w, h, hz, 8_000_000).unwrap(),
                ..good
            },
            IMMERSIVE
        ));
    }
    let mono = parse_debug_endpoints(
        "control=127.0.0.1:3000\nrealtime=127.0.0.1:3001\nvideo=avc-native-sink",
    )
    .unwrap();
    assert!(!mono.pcvr_avc_sbs && !mono.accepts_video(good, IMMERSIVE));
    assert!(mono.accepts_video(
        snail_protocol::StreamProtocolConfiguration {
            stream: snail_core::StreamConfiguration::new(1_280, 720, 90_000, 8_000_000).unwrap(),
            codec: CodecId::AVC,
            view_layout: ViewLayout::Mono,
        },
        IMMERSIVE
    ));
    assert_eq!(mono.poll_interval, Duration::from_millis(1));
    let mut invalid = stereo;
    invalid.avc_native_sink = false;
    assert!(invalid.validate().is_err());
}

#[test]
fn localhost_worker_readies_assembles_and_releases_m7_stream() {
    exercise_bounded_video_worker(false, false);
}

#[test]
fn localhost_worker_negotiates_and_reassembles_real_avc_replay() {
    exercise_bounded_video_worker(true, false);
}

#[test]
fn localhost_worker_negotiates_sbs_and_keeps_exact_rendered_pose() {
    exercise_bounded_video_worker(true, true);
}

fn exercise_bounded_video_worker(avc: bool, stereo: bool) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("localhost TCP binds");
    let control_address = listener.local_addr().unwrap();
    let udp = UdpSocket::bind("127.0.0.1:0").expect("localhost UDP binds");
    udp.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let realtime_address = udp.local_addr().unwrap();
    let mut config = NetworkWorkerConfig::m6_debug(control_address, realtime_address);
    config.avc_fixture_sink = avc;
    config.avc_native_sink = stereo;
    config.pcvr_avc_sbs = stereo;
    let (allow_stop_tx, allow_stop_rx) = mpsc::sync_channel(1);

    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("worker connects");
        let mut control = TcpControlStream::from_stream(stream, CONTROL_FRAME_LIMIT)
            .expect("accepted stream is valid");
        receive_client_hello(&mut control);
        let session_id = SessionId::new(77);
        send_test_control(
            &mut control,
            Envelope {
                version: current_version(),
                session_id,
                message: Message::ServerHello(ServerHello {
                    sequence: Sequence::new(0),
                    accepted_version: current_version(),
                    session_id,
                    capabilities: super::capabilities_for(config),
                }),
            },
        );
        let stream_id = snail_protocol::StreamId::new(9).unwrap();
        let configuration = snail_protocol::StreamProtocolConfiguration {
            stream: if avc {
                let (w, h) = config.avc_dimensions();
                snail_core::StreamConfiguration::new(
                    w,
                    h,
                    30_000,
                    if stereo { 8_000_000 } else { 1_000_000 },
                )
                .unwrap()
            } else {
                snail_core::StreamConfiguration::new(64, 64, 90_000, 1_000_000).unwrap()
            },
            codec: if avc {
                CodecId::AVC
            } else {
                CodecId::SYNTHETIC_LAB
            },
            view_layout: if stereo {
                ViewLayout::StereoSideBySide
            } else {
                ViewLayout::Mono
            },
        };
        send_test_control(
            &mut control,
            Envelope {
                version: current_version(),
                session_id,
                message: Message::StreamStart(StreamStart {
                    sequence: Sequence::new(1),
                    stream_id,
                    config_revision: 1,
                    initial_frame_id: snail_core::FrameId::new(1),
                    configuration,
                    content: snail_protocol::StreamContent::Immersive,
                    foveation: None,
                    color_depth: snail_protocol::ColorDepth::Bit8,
                }),
            },
        );
        let ready = receive_test_control(&mut control);
        assert!(matches!(
            ready.message,
            Message::StreamReady(StreamReady {
                stream_id: ready_stream,
                config_revision: 1,
                ..
            }) if ready_stream == stream_id
        ));

        let mut buffer = [0_u8; DATAGRAM_LIMIT];
        let (tracking, peer) = loop {
            let (bytes, peer) = udp.recv_from(&mut buffer).expect("worker datagram arrives");
            let envelope = decode_message(&buffer[..bytes]).unwrap();
            if envelope.session_id == session_id {
                if let Message::Tracking(tracking) = envelope.message {
                    break (tracking, peer);
                }
            }
        };
        let frame_id = snail_core::FrameId::new(1);
        let bytes = crate::avc_fixture::startup_bytes(stereo);
        let table = snail_codec::parse_annex_b_access_units::<8>(bytes).unwrap();
        let unit = table.bytes(bytes, 0).unwrap();
        let frame_length = if avc {
            unit.len()
        } else {
            crate::video::SYNTHETIC_FRAME_BYTES
        };
        let fragment_bytes = crate::video::LEGACY_FRAGMENT_DATA_BYTES;
        let packet_count = frame_length.div_ceil(fragment_bytes);
        let order: Vec<usize> = if avc {
            (0..packet_count).rev().chain(std::iter::once(0)).collect()
        } else {
            vec![3, 0, 0, 2, 1]
        };
        for packet_index in order {
            let offset = packet_index * fragment_bytes;
            let length = fragment_bytes.min(frame_length - offset);
            let payload: Vec<u8> = if avc {
                unit[offset..offset + length].to_vec()
            } else {
                (0..length)
                    .map(|relative| {
                        let index = offset + relative;
                        let frame_term = frame_id.get().wrapping_mul(31);
                        let index_term = u64::try_from(index).unwrap().wrapping_mul(17);
                        frame_term.wrapping_add(index_term).rem_euclid(251) as u8
                    })
                    .collect()
            };
            let packet = snail_protocol::VideoPacket {
                sequence: Sequence::new(packet_index as u32),
                stream_id,
                metadata: snail_protocol::FrameMetadata {
                    frame_id,
                    config_revision: 1,
                    source_time: TimestampNs::new(ClockDomain::Pc, 5_000_000),
                    target_display_time: tracking.target_display_time,
                    render_pose_time: tracking.pose_time,
                    render_pose: tracking.head.pose,
                    reference_space_generation: tracking.reference_space_generation.unwrap(),
                    flags: if avc {
                        snail_protocol::FrameFlags::KEYFRAME
                    } else {
                        snail_protocol::FrameFlags::DISCARDABLE
                    },
                },
                packet_index: packet_index as u16,
                packet_count: packet_count as u16,
                fragment_offset: offset as u32,
                encoded_frame_len: frame_length as u32,
                payload: &payload,
            };
            let mut encoded = [0_u8; DATAGRAM_LIMIT];
            let written = encode_message(
                &Envelope {
                    version: current_version(),
                    session_id,
                    message: Message::Video(packet),
                },
                &mut encoded,
            )
            .unwrap();
            udp.send_to(&encoded[..written], peer).unwrap();
        }

        allow_stop_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        send_test_control(
            &mut control,
            Envelope {
                version: current_version(),
                session_id,
                message: Message::StreamStop(snail_protocol::StreamStop {
                    sequence: Sequence::new(2),
                    stream_id,
                    reason: snail_protocol::StreamStopReason::Requested,
                }),
            },
        );
        let disconnect = receive_test_control(&mut control);
        assert!(matches!(disconnect.message, Message::Disconnect(_)));
    });

    let ticks = Arc::new(AtomicU64::new(1_000_000_000));
    let clock_ticks = Arc::clone(&ticks);
    let worker = spawn_network_worker(
        NetworkWorkerConfig {
            connect_timeout: Duration::from_millis(100),
            reconnect_backoff: Duration::from_millis(50),
            peer_timeout: Duration::from_secs(1),
            ..config
        },
        move || {
            Ok(TimestampNs::new(
                ClockDomain::Headset,
                clock_ticks.fetch_add(1_000, Ordering::Relaxed),
            ))
        },
    )
    .expect("worker starts");
    let mut sample = snapshot(1_000_010_000, 1);
    if stereo {
        sample.head.pose.position = [0.1, -0.2, 0.3];
        sample.head.pose.orientation = [0.0, 0.1_f32.sin(), 0.0, 0.1_f32.cos()];
    }
    sample.target_display_time = TimestampNs::new(ClockDomain::Headset, 10_000_000_000);
    worker.handoff().try_publish(sample);
    let video_handoff = worker.video_handoff();
    let started = Instant::now();
    let completed = loop {
        if let Some(frame) = video_handoff.try_take() {
            break frame;
        }
        assert!(started.elapsed() < Duration::from_secs(2));
        thread::sleep(Duration::from_millis(1));
    };
    assert_eq!(completed.metadata.frame_id.get(), 1);
    if avc {
        assert_eq!(
            &*completed.bytes,
            snail_codec::parse_annex_b_access_units::<8>(crate::avc_fixture::startup_bytes(stereo))
                .unwrap()
                .bytes(crate::avc_fixture::startup_bytes(stereo), 0)
                .unwrap()
        );
    }
    assert_eq!(
        completed.metadata.target_display_time,
        sample.target_display_time
    );
    assert_eq!(completed.metadata.render_pose, sample.head.pose);
    assert_eq!(completed.metadata.render_pose_time, sample.pose_time);
    allow_stop_tx.send(()).unwrap();
    thread::sleep(Duration::from_millis(20));
    let report = worker.shutdown(Duration::from_secs(1)).unwrap();
    server.join().unwrap();
    assert_eq!(report.stream_starts, 1);
    assert_eq!(report.stream_ready_sent, 1);
    assert_eq!(report.stream_stops, 1);
    if !avc {
        assert_eq!(report.video_datagrams_received, 5);
    }
    assert_eq!(report.video_assembly.frames_completed, 1);
    if !avc {
        assert_eq!(report.video_assembly.duplicate_fragments, 1);
    }
    assert_eq!(report.video_assembly.retained_storage_bytes, 0);
    assert_eq!(report.video_handoff.published, 1);
    assert_eq!(report.video_handoff.taken, 1);
    assert!(!report.video_handoff.retained);
}

fn receive_client_hello(control: &mut TcpControlStream) {
    let started = Instant::now();
    loop {
        match control.try_receive().expect("control receive succeeds") {
            ControlReceiveOutcome::Frame(frame) => {
                let envelope = decode_message(frame).expect("valid ClientHello");
                assert!(matches!(envelope.message, Message::ClientHello(_)));
                assert_eq!(envelope.session_id.get(), 0);
                return;
            }
            ControlReceiveOutcome::WouldBlock => {
                assert!(started.elapsed() < Duration::from_secs(1));
                thread::yield_now();
            }
        }
    }
}

fn receive_test_control(control: &mut TcpControlStream) -> Envelope<'static> {
    let started = Instant::now();
    loop {
        match control.try_receive().expect("control receive succeeds") {
            ControlReceiveOutcome::Frame(frame) => {
                let envelope = decode_message(frame).expect("valid control message");
                return match envelope.message {
                    Message::StreamReady(value) => Envelope {
                        version: envelope.version,
                        session_id: envelope.session_id,
                        message: Message::StreamReady(value),
                    },
                    Message::Disconnect(value) => Envelope {
                        version: envelope.version,
                        session_id: envelope.session_id,
                        message: Message::Disconnect(value),
                    },
                    Message::KeyframeRequest(value) => Envelope {
                        version: envelope.version,
                        session_id: envelope.session_id,
                        message: Message::KeyframeRequest(value),
                    },
                    // These fake PCs echo SETTINGS_V1 but have no settings.
                    Message::SettingsQuery(_) => continue,
                    _ => panic!("unexpected test control message"),
                };
            }
            ControlReceiveOutcome::WouldBlock => {
                assert!(started.elapsed() < Duration::from_secs(1));
                thread::yield_now();
            }
        }
    }
}

fn send_server_hello(control: &mut TcpControlStream, session_id: SessionId) {
    send_test_control(
        control,
        Envelope {
            version: current_version(),
            session_id,
            message: Message::ServerHello(ServerHello {
                sequence: Sequence::new(1),
                accepted_version: current_version(),
                session_id,
                capabilities: quest_capabilities(),
            }),
        },
    );
}

/// What a server without pairing, and without USB lanes, would echo of
/// the headset's features.
fn unpaired(features: CapabilityFlags) -> CapabilityFlags {
    let omitted = CapabilityFlags::PAIRING_V1.bits() | CapabilityFlags::WIRED_TCP_V1.bits();
    CapabilityFlags::from_bits(features.bits() & !omitted)
}

const PAIRING_PC: [u8; 16] = [9; 16];

/// A PC for the pairing tests: real sockets and the real `PairingHost`.
struct PairingPc {
    listener: TcpListener,
    udp: UdpSocket,
    host: PairingHost,
    store: PathBuf,
    sessions: u128,
}

impl PairingPc {
    fn new(directory: &std::path::Path) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
        udp.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        Self {
            listener,
            udp,
            host: PairingHost::new(PAIRING_PC),
            store: directory.join("paired_headsets"),
            sessions: 100,
        }
    }

    fn endpoints(&self) -> ServerEndpoints {
        ServerEndpoints {
            control: self.listener.local_addr().unwrap(),
            realtime: self.udp.local_addr().unwrap(),
        }
    }

    /// The worker stays away for a while.
    fn assert_left_alone(&self) {
        thread::sleep(Duration::from_millis(60));
        let error = self.listener.accept().expect_err("no new connection");
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    }

    /// Accepts one connection and answers its `ClientHello`.
    fn accept(&mut self, pairing: bool) -> (TcpControlStream, SessionId) {
        let started = Instant::now();
        let stream = loop {
            match self.listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) => {
                    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
                    assert!(started.elapsed() < Duration::from_secs(2), "no connection");
                    thread::sleep(Duration::from_millis(1));
                }
            }
        };
        stream.set_nonblocking(false).unwrap();
        let mut control = TcpControlStream::from_stream(stream, CONTROL_FRAME_LIMIT).unwrap();
        let announced = loop {
            match control.try_receive().unwrap() {
                ControlReceiveOutcome::Frame(frame) => {
                    let Message::ClientHello(hello) = decode_message(frame).unwrap().message else {
                        panic!("expected ClientHello");
                    };
                    break hello.capabilities.features;
                }
                ControlReceiveOutcome::WouldBlock => thread::sleep(Duration::from_millis(1)),
            }
        };
        assert!(announced.contains(CapabilityFlags::PAIRING_V1));
        self.sessions += 1;
        let session_id = SessionId::new(self.sessions);
        let mut capabilities = quest_capabilities();
        if pairing {
            capabilities.features = capabilities.features.union(CapabilityFlags::PAIRING_V1);
        }
        send_test_control(
            &mut control,
            Envelope {
                version: current_version(),
                session_id,
                message: Message::ServerHello(ServerHello {
                    sequence: Sequence::new(1),
                    accepted_version: current_version(),
                    session_id,
                    capabilities,
                }),
            },
        );
        (control, session_id)
    }

    /// A PC with a damaged pairing file: it reads the response and
    /// closes without a result.
    fn hang_up_after_response(&mut self) {
        let (mut control, session_id) = self.accept(true);
        let issued = self
            .host
            .challenge(session_id, Sequence::new(2), &mut SystemRandom)
            .unwrap();
        send_test_control(
            &mut control,
            Envelope {
                version: current_version(),
                session_id,
                message: Message::PairingChallenge(issued.message()),
            },
        );
        let started = Instant::now();
        loop {
            match control.try_receive().unwrap() {
                ControlReceiveOutcome::Frame(frame) => {
                    assert!(matches!(
                        decode_message(frame).unwrap().message,
                        Message::PairingResponse(_)
                    ));
                    return;
                }
                ControlReceiveOutcome::WouldBlock => {
                    assert!(started.elapsed() < Duration::from_secs(2));
                    thread::sleep(Duration::from_millis(1));
                }
            }
        }
    }

    /// Challenges the headset; `None` when it hangs up without answering.
    fn exchange(&mut self) -> (TcpControlStream, Option<HostReply>) {
        let (mut control, session_id) = self.accept(true);
        let issued = self
            .host
            .challenge(session_id, Sequence::new(2), &mut SystemRandom)
            .unwrap();
        send_test_control(
            &mut control,
            Envelope {
                version: current_version(),
                session_id,
                message: Message::PairingChallenge(issued.message()),
            },
        );
        let started = Instant::now();
        let response = loop {
            match control.try_receive() {
                Ok(ControlReceiveOutcome::Frame(frame)) => {
                    let Message::PairingResponse(response) = decode_message(frame).unwrap().message
                    else {
                        panic!("expected PairingResponse");
                    };
                    break response;
                }
                Ok(ControlReceiveOutcome::WouldBlock) => {
                    assert!(started.elapsed() < Duration::from_secs(2));
                    thread::sleep(Duration::from_millis(1));
                }
                Err(_) => return (control, None),
            }
        };
        let reply = self
            .host
            .respond_with_store(
                issued,
                &response,
                &self.store,
                "Quest",
                Instant::now(),
                &mut SystemRandom,
            )
            .unwrap();
        send_test_control(
            &mut control,
            Envelope {
                version: current_version(),
                session_id,
                message: Message::PairingResult(reply.result),
            },
        );
        (control, Some(reply))
    }

    /// The session is in use: its first clock sync request arrives.
    fn expect_session(&self, session_id: u128) {
        let started = Instant::now();
        let mut buffer = [0_u8; DATAGRAM_LIMIT];
        loop {
            assert!(started.elapsed() < Duration::from_secs(2));
            let (bytes, _) = self.udp.recv_from(&mut buffer).expect("datagram");
            let envelope = decode_message(&buffer[..bytes]).unwrap();
            if envelope.session_id.get() == session_id {
                return;
            }
        }
    }
}

fn pairing_worker(endpoints: ServerEndpoints, pairing: PairingHandle) -> NetworkWorkerHandle {
    let config = NetworkWorkerConfig {
        connect_timeout: Duration::from_millis(100),
        handshake_timeout: Duration::from_secs(2),
        reconnect_backoff: Duration::from_millis(5),
        clock_sync_interval: Duration::from_millis(10),
        heartbeat_interval: Duration::from_millis(50),
        ..NetworkWorkerConfig::m6_debug(endpoints.control, endpoints.realtime)
    };
    let ticks = AtomicU64::new(1_000_000);
    spawn_network_worker_with_pairing(
        config,
        ServerTargetHandle::new(Some(endpoints)),
        pairing,
        move || {
            Ok(TimestampNs::new(
                ClockDomain::Headset,
                ticks.fetch_add(1_000, Ordering::Relaxed),
            ))
        },
    )
    .expect("worker starts")
}

fn wait_for_phase(pairing: &PairingHandle, phase: PairingPhase) {
    let started = Instant::now();
    while pairing.view().phase != phase {
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?} instead of {phase:?}",
            pairing.view().phase
        );
        thread::sleep(Duration::from_millis(1));
    }
}

fn shown_code(reply: Option<HostReply>) -> PairingCode {
    let Some(HostReply {
        event: HostEvent::CodeShown { code, .. },
        ..
    }) = reply
    else {
        panic!("expected a code");
    };
    code
}

#[test]
fn worker_pairs_only_on_request_and_then_authenticates_by_itself() {
    let directory = TempDir::new("net-pairing");
    let mut pc = PairingPc::new(&directory.0);
    let pairing = PairingHandle::new(Some(directory.0.clone()));
    let worker = pairing_worker(pc.endpoints(), pairing.clone());

    // Unpaired: nothing is sent and the worker does not come back.
    let (_control, reply) = pc.exchange();
    assert!(reply.is_none());
    wait_for_phase(&pairing, PairingPhase::Required(None));
    pc.assert_left_alone();
    assert_eq!(
        worker.connection_status().snapshot().phase,
        ConnectionPhase::AwaitingPairing
    );

    pairing.send(PairingCommand::RequestCode);
    let (_control, reply) = pc.exchange();
    let code = shown_code(reply);
    wait_for_phase(&pairing, PairingPhase::EnterCode(None));
    pc.assert_left_alone();

    let wrong = if code.as_str() == "0000" {
        "1111"
    } else {
        "0000"
    };
    pairing.send(PairingCommand::SubmitCode(
        PairingCode::parse(wrong).unwrap(),
    ));
    let (_control, reply) = pc.exchange();
    assert!(matches!(reply.unwrap().event, HostEvent::WrongCode { .. }));
    wait_for_phase(
        &pairing,
        PairingPhase::EnterCode(Some(PairingError::WrongCode)),
    );
    pc.assert_left_alone();

    pairing.send(PairingCommand::SubmitCode(code));
    let (control, reply) = pc.exchange();
    assert!(matches!(reply.unwrap().event, HostEvent::Paired { .. }));
    wait_for_phase(&pairing, PairingPhase::Paired);
    assert!(pairing.view().stored);
    // The session continues on that connection.
    pc.expect_session(pc.sessions);

    // The next connection needs nothing from the user.
    drop(control);
    let (control, reply) = pc.exchange();
    assert_eq!(reply.unwrap().event, HostEvent::Authenticated);
    pc.expect_session(pc.sessions);

    // The same PC without pairing is refused.
    drop(control);
    let (_control, _) = pc.accept(false);
    wait_for_phase(&pairing, PairingPhase::Downgrade);
    pc.assert_left_alone();

    // Until the user forgets it.
    pairing.send(PairingCommand::Forget);
    let (control, _) = pc.accept(false);
    pc.expect_session(pc.sessions);
    assert!(!pairing.view().stored);

    drop(control);
    worker
        .shutdown(Duration::from_secs(1))
        .expect("worker stops");
}

#[test]
fn forgetting_the_pc_ends_the_session_and_asks_to_pair_again() {
    let directory = TempDir::new("net-forget");
    let mut pc = PairingPc::new(&directory.0);
    let pairing = PairingHandle::new(Some(directory.0.clone()));
    let worker = pairing_worker(pc.endpoints(), pairing.clone());

    let (_control, _) = pc.exchange();
    wait_for_phase(&pairing, PairingPhase::Required(None));
    pairing.send(PairingCommand::RequestCode);
    let (_control, reply) = pc.exchange();
    pairing.send(PairingCommand::SubmitCode(shown_code(reply)));
    let (_control, _) = pc.exchange();
    wait_for_phase(&pairing, PairingPhase::Paired);
    pc.expect_session(pc.sessions);

    pairing.send(PairingCommand::Forget);
    let (_control, reply) = pc.exchange();
    assert!(reply.is_none(), "a forgotten PC gets no proof");
    wait_for_phase(&pairing, PairingPhase::Required(None));
    pc.assert_left_alone();
    assert!(!pairing.view().stored);

    worker
        .shutdown(Duration::from_secs(1))
        .expect("worker stops");
}

#[test]
fn a_pc_that_hangs_up_instead_of_answering_is_shown_not_looped() {
    let directory = TempDir::new("net-hang-up");
    let mut pc = PairingPc::new(&directory.0);
    let pairing = PairingHandle::new(Some(directory.0.clone()));
    let worker = pairing_worker(pc.endpoints(), pairing.clone());

    let (_control, _) = pc.exchange();
    wait_for_phase(&pairing, PairingPhase::Required(None));
    pairing.send(PairingCommand::RequestCode);
    pc.hang_up_after_response();
    wait_for_phase(&pairing, PairingPhase::HostError);
    pc.assert_left_alone();

    // A paired headset authenticates without an order: a few closes in
    // a row stop it too.
    pairing.send(PairingCommand::Retry);
    let (_control, _) = pc.exchange();
    wait_for_phase(&pairing, PairingPhase::Required(None));
    pairing.send(PairingCommand::RequestCode);
    let (_control, reply) = pc.exchange();
    pairing.send(PairingCommand::SubmitCode(shown_code(reply)));
    let (control, _) = pc.exchange();
    wait_for_phase(&pairing, PairingPhase::Paired);
    pc.expect_session(pc.sessions);
    drop(control);
    for _ in 0..3 {
        pc.hang_up_after_response();
    }
    wait_for_phase(&pairing, PairingPhase::HostError);
    pc.assert_left_alone();
    assert!(pairing.view().stored);

    worker
        .shutdown(Duration::from_secs(1))
        .expect("worker stops");
}

fn send_test_control(control: &mut TcpControlStream, envelope: Envelope<'_>) {
    let mut bytes = [0_u8; CONTROL_FRAME_LIMIT];
    let written = encode_message(&envelope, &mut bytes).unwrap();
    let started = Instant::now();
    let mut outcome = control.try_send(&bytes[..written]).unwrap();
    while outcome == ControlSendOutcome::Pending {
        assert!(started.elapsed() < Duration::from_secs(1));
        thread::yield_now();
        outcome = control.poll_flush().unwrap();
    }
}

#[test]
fn m10_clock_mapper_and_latency_hooks_record_pose_age_and_mapped_e2e() {
    use snail_timing::{ClockOffsetNs, ClockSyncEstimate};

    let handoff = VideoHandoff::new();
    handoff.begin_generation();
    let session = SessionId::new(42);
    let estimate = ClockSyncEstimate {
        offset_pc_to_headset: ClockOffsetNs::new(10_000_000),
        best_rtt: DurationNs::new(1_000_000),
        uncertainty: DurationNs::new(500_000),
        updated_at: TimestampNs::new(ClockDomain::Headset, 25_000_000),
        revision: 4,
        samples_used: 4,
    };
    let mapper = ClockMapper::new(session, estimate, QUEST_MAPPING_MAX_AGE).expect("valid mapper");
    handoff.publish_clock_mapper(session, mapper);

    handoff.observe_present_timing(
        TimestampNs::new(ClockDomain::Headset, 30_000_000),
        TimestampNs::new(ClockDomain::Headset, 10_000_000),
        TimestampNs::new(ClockDomain::Pc, 1_000),
        Some(TimestampNs::new(ClockDomain::Headset, 51_000_000)),
    );

    let report = handoff.report();
    let ahead = report.e2e_latency.selected_to_display.expect("display");
    assert_eq!(ahead.p50_ns, 21_000_000);
    let pose = report
        .e2e_latency
        .pose_age_at_present
        .expect("pose age sampled");
    assert_eq!(pose.p50_ns, 20_000_000);
    let mapped = report
        .e2e_latency
        .source_mapped_to_present
        .expect("mapped e2e sampled via ClockMapper");
    // mapped(source) = 1_000 + 10_000_000; present - mapped = 19_999_000
    assert_eq!(mapped.p50_ns, 19_999_000);
    assert_eq!(report.clock_mapper_revisions, 4);

    handoff.clear_clock_mapper();
    assert_eq!(handoff.report().clock_mapper_revisions, 0);
}

#[test]
fn negotiated_geometry_updates_atomically_and_clears_on_end() {
    let handoff = VideoHandoff::new();
    assert_eq!(handoff.negotiated_geometry(), None);
    handoff.set_negotiated_geometry(1_280, 720);
    handoff.begin_generation();
    assert_eq!(handoff.negotiated_geometry(), Some((1_280, 720)));
    handoff.set_negotiated_geometry(2_560, 720);
    assert_eq!(handoff.negotiated_geometry(), Some((2_560, 720)));
    handoff.end_generation();
    assert_eq!(handoff.negotiated_geometry(), None);
    assert_eq!(handoff.negotiated_codec(), None);

    handoff.set_negotiated_stream(3_664, 1_920, CodecId::HEVC);
    handoff.begin_generation();
    assert_eq!(handoff.negotiated_geometry(), Some((3_664, 1_920)));
    assert_eq!(
        handoff.negotiated_codec(),
        Some(snail_codec::VideoCodec::Hevc)
    );
    handoff.set_negotiated_stream(3_664, 1_920, CodecId::AV1);
    assert_eq!(
        handoff.negotiated_codec(),
        Some(snail_codec::VideoCodec::Av1)
    );
    handoff.set_negotiated_stream(3_664, 1_920, CodecId::SYNTHETIC_LAB);
    assert_eq!(handoff.negotiated_codec(), None);
    handoff.end_generation();
    assert_eq!(handoff.negotiated_geometry(), None);
    assert_eq!(handoff.negotiated_codec(), None);

    let pcvr = parse_debug_endpoints(
        "control=127.0.0.1:3000\nrealtime=127.0.0.1:3001\nvideo=pcvr-avc-sbs",
    )
    .unwrap();
    let caps = super::capabilities_for(pcvr);
    assert!(caps.codecs.contains(CodecId::HEVC));
    assert!(caps.codecs.contains(CodecId::AVC));
    let stream = snail_core::StreamConfiguration::new(3_664, 1_920, 72_000, 65_000_000).unwrap();
    assert!(pcvr.accepts_video(
        snail_protocol::StreamProtocolConfiguration {
            stream,
            codec: CodecId::HEVC,
            view_layout: ViewLayout::StereoSideBySide,
        },
        IMMERSIVE
    ));
}

#[test]
fn dynamic_stream_start_updates_geometry_and_generation_within_same_session() {
    let config = NetworkWorkerConfig {
        avc_fixture_sink: true,
        avc_native_sink: true,
        pcvr_avc_sbs: true,
        ..NetworkWorkerConfig::m6_debug(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 39451),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 39452),
        )
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client_stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (server_stream, _) = listener.accept().unwrap();
    let client_ctl = TcpControlStream::from_stream(client_stream, CONTROL_FRAME_LIMIT).unwrap();
    let server_ctl = TcpControlStream::from_stream(server_stream, CONTROL_FRAME_LIMIT).unwrap();
    let session_id = SessionId::new(99);
    let mut session = NetworkSession {
        version: current_version(),
        control: client_ctl,
        udp: RealtimeTransport::bind(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            DATAGRAM_LIMIT,
        )
        .unwrap(),
        session_id,
        negotiated_features: CapabilityFlags::HEAD_POSE,
        negotiated_codecs: CodecSet::EMPTY.with(CodecId::AVC),
        wired: false,
    };
    let handoff = TrackingHandoff::new();
    let video_handoff = VideoHandoff::new();
    let desktop = DesktopHandle::default();
    let mut report = NetworkWorkerReport::default();
    let mut active_stream = None;

    let make_start = |seq, sid, rev, w, h, first_fid| StreamStart {
        sequence: Sequence::new(seq),
        stream_id: snail_protocol::StreamId::new(sid).unwrap(),
        config_revision: rev,
        initial_frame_id: FrameId::new(first_fid),
        configuration: snail_protocol::StreamProtocolConfiguration {
            stream: snail_core::StreamConfiguration::new(w, h, 90_000, 8_000_000).unwrap(),
            codec: CodecId::AVC,
            view_layout: ViewLayout::StereoSideBySide,
        },
        content: snail_protocol::StreamContent::Immersive,
        foveation: None,
        color_depth: snail_protocol::ColorDepth::Bit8,
    };

    handle_session_control(
        SessionControl::StreamStart(make_start(1, 1, 1, 1_280, 360, 1)),
        config,
        &handoff,
        &video_handoff,
        &desktop,
        &mut session,
        &mut report,
        &mut active_stream,
    )
    .unwrap();
    let gen1 = video_handoff.shared.generation.load(Ordering::Acquire);
    assert_eq!(video_handoff.negotiated_geometry(), Some((1_280, 360)));

    // Reconfigure on same SessionId (new stream_id + higher config_revision).
    handle_session_control(
        SessionControl::StreamStart(make_start(2, 2, 2, 2_560, 720, 5)),
        config,
        &handoff,
        &video_handoff,
        &desktop,
        &mut session,
        &mut report,
        &mut active_stream,
    )
    .unwrap();
    let gen2 = video_handoff.shared.generation.load(Ordering::Acquire);
    assert!(gen2 > gen1);
    assert_eq!(video_handoff.negotiated_geometry(), Some((2_560, 720)));
    assert_eq!(report.stream_starts, 2);
    assert_eq!(report.stream_ready_sent, 2);

    // Stale same-stream lower revision is rejected.
    handle_session_control(
        SessionControl::StreamStart(make_start(3, 2, 1, 1_280, 360, 6)),
        config,
        &handoff,
        &video_handoff,
        &desktop,
        &mut session,
        &mut report,
        &mut active_stream,
    )
    .unwrap();
    assert_eq!(report.invalid_control_frames, 1);
    assert_eq!(video_handoff.negotiated_geometry(), Some((2_560, 720)));
    assert_eq!(video_handoff.desktop_source(), None);

    // The PC switches to its desktop (UX-11): a mono stream of monitor 42.
    handle_session_control(
        SessionControl::StreamStart(StreamStart {
            configuration: snail_protocol::StreamProtocolConfiguration {
                stream: snail_core::StreamConfiguration::new(1_920, 1_080, 60_000, 8_000_000)
                    .unwrap(),
                codec: CodecId::AVC,
                view_layout: ViewLayout::Mono,
            },
            content: snail_protocol::StreamContent::Desktop { source_id: 42 },
            ..make_start(4, 4, 3, 1_920, 1_080, 9)
        }),
        config,
        &handoff,
        &video_handoff,
        &desktop,
        &mut session,
        &mut report,
        &mut active_stream,
    )
    .unwrap();
    assert_eq!(video_handoff.desktop_source(), Some(42));
    assert_eq!(desktop.view().showing, Some(42));
    assert_eq!(video_handoff.negotiated_geometry(), Some((1_920, 1_080)));

    let mut server_ctl = server_ctl;
    let r1 = receive_test_control(&mut server_ctl);
    let r2 = receive_test_control(&mut server_ctl);
    assert!(matches!(
        r1.message,
        Message::StreamReady(StreamReady {
            config_revision: 1,
            ..
        })
    ));
    assert!(matches!(
        r2.message,
        Message::StreamReady(StreamReady {
            config_revision: 2,
            ..
        })
    ));
}

/// Settings messages the worker sent, owned; other control frames are
/// skipped.
#[derive(Debug, PartialEq)]
enum SentSettings {
    Query(Sequence),
    Update {
        sequence: Sequence,
        base_revision: u32,
        changes: Vec<snail_protocol::SettingEntry>,
    },
}

fn receive_sent_settings(
    control: &mut TcpControlStream,
    within: Duration,
) -> Option<(ProtocolVersion, SentSettings)> {
    let started = Instant::now();
    while started.elapsed() < within {
        match control.try_receive().expect("control receive succeeds") {
            ControlReceiveOutcome::Frame(frame) => {
                let envelope = decode_message(frame).expect("valid control message");
                let sent = match envelope.message {
                    Message::SettingsQuery(query) => SentSettings::Query(query.sequence),
                    Message::SettingsUpdate(update) => SentSettings::Update {
                        sequence: update.sequence,
                        base_revision: update.base_revision,
                        changes: update.changes.iter().collect(),
                    },
                    _ => continue,
                };
                return Some((envelope.version, sent));
            }
            ControlReceiveOutcome::WouldBlock => thread::sleep(Duration::from_millis(1)),
        }
    }
    None
}

/// Starts a PCVR worker against a fake PC that answers in `version` with
/// every feature the headset asked for. Returns the worker, the PC end of
/// the control stream and the session.
fn settings_session(
    version: ProtocolVersion,
) -> (NetworkWorkerHandle, TcpControlStream, SessionId) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut config =
        NetworkWorkerConfig::m6_debug(listener.local_addr().unwrap(), udp.local_addr().unwrap());
    config.pcvr_avc_sbs = true;
    config.avc_native_sink = true;
    config.avc_fixture_sink = true;
    config.connect_timeout = Duration::from_millis(200);
    config.peer_timeout = Duration::from_secs(2);
    let ticks = Arc::new(AtomicU64::new(1_000_000_000));
    let worker = spawn_network_worker(config, move || {
        Ok(TimestampNs::new(
            ClockDomain::Headset,
            ticks.fetch_add(1_000, Ordering::Relaxed),
        ))
    })
    .expect("worker spawns");
    let (stream, _) = listener.accept().unwrap();
    let mut control = TcpControlStream::from_stream(stream, CONTROL_FRAME_LIMIT).unwrap();
    let started = Instant::now();
    let features = loop {
        match control.try_receive().unwrap() {
            ControlReceiveOutcome::Frame(frame) => {
                let Message::ClientHello(hello) = decode_message(frame).unwrap().message else {
                    panic!("expected ClientHello");
                };
                break unpaired(hello.capabilities.features);
            }
            ControlReceiveOutcome::WouldBlock => {
                assert!(started.elapsed() < Duration::from_secs(1));
                thread::yield_now();
            }
        }
    };
    assert!(features.contains(CapabilityFlags::SETTINGS_V1));
    let session_id = SessionId::new(77);
    send_test_control(
        &mut control,
        Envelope {
            version,
            session_id,
            message: Message::ServerHello(ServerHello {
                sequence: Sequence::new(1),
                accepted_version: version,
                session_id,
                capabilities: EndpointCapabilities {
                    limits: Capabilities::new(2560, 1440, 90_000, 100_000_000).unwrap(),
                    codecs: CodecSet::EMPTY.with(CodecId::AVC),
                    features,
                },
            }),
        },
    );
    (worker, control, session_id)
}

fn wait_for_settings(
    handle: &RemoteSettingsHandle,
    done: impl Fn(&crate::remote_settings::RemoteSettings) -> bool,
) -> crate::remote_settings::RemoteSettings {
    let started = Instant::now();
    loop {
        let state = handle.snapshot();
        if done(&state) {
            return state;
        }
        assert!(started.elapsed() < Duration::from_secs(2), "{state:?}");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn worker_reads_and_changes_pc_settings_over_control() {
    use crate::remote_settings::{UpdateRefused, UpdateResult};
    use snail_protocol::{
        SettingApply, SettingDescriptor, SettingEntry, SettingId, SettingOutcome, SettingRange,
        SettingResult, SettingValue, SettingsResult, SettingsSnapshot,
    };

    let version = current_version();
    let (worker, mut control, sid) = settings_session(version);
    let settings = worker.remote_settings();

    // The worker asks right after the handshake, before any stream.
    let (sent_version, query) =
        receive_sent_settings(&mut control, Duration::from_secs(2)).expect("query sent");
    assert_eq!(sent_version, version);
    assert!(matches!(query, SentSettings::Query(_)));
    let descriptors = [SettingDescriptor {
        id: SettingId::BITRATE_KBPS,
        value: SettingValue::U32(8_000),
        range: SettingRange::U32 {
            minimum: 1_000,
            maximum: 100_000,
            step: 1_000,
        },
        apply: SettingApply::Live,
    }];
    send_test_control(
        &mut control,
        Envelope {
            version,
            session_id: sid,
            message: Message::SettingsSnapshot(SettingsSnapshot {
                sequence: Sequence::new(2),
                revision: 1,
                settings: WireList::new(&descriptors),
            }),
        },
    );
    let state = wait_for_settings(&settings, |state| state.snapshot.is_some());
    assert!(state.available);
    assert_eq!(state.snapshot.unwrap().settings, descriptors);

    let change = SettingEntry {
        id: SettingId::BITRATE_KBPS,
        value: SettingValue::U32(20_000),
    };
    let request = settings.request_update(&[change]).unwrap();
    assert_eq!(settings.request_update(&[change]), Err(UpdateRefused::Busy));
    let Some((
        _,
        SentSettings::Update {
            sequence,
            base_revision,
            changes,
        },
    )) = receive_sent_settings(&mut control, Duration::from_secs(2))
    else {
        panic!("expected the update");
    };
    assert_eq!((base_revision, changes), (1, vec![change]));
    let results = [SettingResult {
        id: SettingId::BITRATE_KBPS,
        outcome: SettingOutcome::Applied,
    }];
    send_test_control(
        &mut control,
        Envelope {
            version,
            session_id: sid,
            message: Message::SettingsResult(SettingsResult {
                sequence: Sequence::new(3),
                update_sequence: sequence,
                revision: 2,
                results: WireList::new(&results),
            }),
        },
    );
    let state = wait_for_settings(&settings, |state| state.last_result.is_some());
    assert_eq!(state.pending, None);
    assert_eq!(
        state.last_result,
        Some(UpdateResult {
            request,
            revision: 2,
            results: results.to_vec(),
        })
    );

    let report = worker.shutdown(Duration::from_secs(2)).unwrap();
    assert_eq!(report.invalid_control_frames, 0);
    assert!(
        !settings.snapshot().available,
        "cleared when the session ends"
    );
}

#[test]
fn worker_sends_body_requests_and_reads_body_status() {
    use crate::remote_settings::{BodyOutcome, BodyRefused};
    use snail_protocol::{BodyPosture, BodyRequest, BodyResult, BodyStatus};

    let version = current_version();
    let (worker, mut control, sid) = settings_session(version);
    let settings = worker.remote_settings();
    let state = wait_for_settings(&settings, |state| state.body.available);
    assert_eq!(state.body.status, None);
    let status = |sequence: u32, result| BodyStatus {
        sequence: Sequence::new(sequence),
        result,
        calibrated: result == BodyResult::Done,
        calibrating_percent: None,
        posture: BodyPosture::Standing,
        trackers: 6,
        publishing: 6,
        height_mm: 1_750,
    };
    let send = |control: &mut TcpControlStream, value: BodyStatus| {
        send_test_control(
            control,
            Envelope {
                version,
                session_id: sid,
                message: Message::BodyStatus(value),
            },
        );
    };
    send(&mut control, status(0, BodyResult::Report));
    wait_for_settings(&settings, |state| state.body.status.is_some());

    settings.request_body(BodyRequest::Calibrate).unwrap();
    assert_eq!(
        settings.request_body(BodyRequest::ResetFeet),
        Err(BodyRefused::Busy)
    );
    let started = Instant::now();
    let command = loop {
        assert!(started.elapsed() < Duration::from_secs(2), "no BodyCommand");
        match control.try_receive().unwrap() {
            ControlReceiveOutcome::Frame(frame) => match decode_message(frame).unwrap().message {
                Message::BodyCommand(command) => break command,
                Message::SettingsQuery(_) => {}
                other => panic!("unexpected {other:?}"),
            },
            ControlReceiveOutcome::WouldBlock => thread::sleep(Duration::from_millis(1)),
        }
    };
    assert_eq!(command.request, BodyRequest::Calibrate);
    assert_ne!(command.sequence.get(), 0);
    send(
        &mut control,
        status(command.sequence.get(), BodyResult::Report),
    );
    wait_for_settings(&settings, |state| {
        state.body.pending.is_some_and(|pending| pending.accepted)
    });
    send(
        &mut control,
        status(command.sequence.get(), BodyResult::Done),
    );
    let state = wait_for_settings(&settings, |state| state.body.last_outcome.is_some());
    assert_eq!(
        state.body.last_outcome,
        Some(BodyOutcome {
            request: BodyRequest::Calibrate,
            result: BodyResult::Done
        })
    );
    assert!(state.body.status.unwrap().calibrated);

    let report = worker.shutdown(Duration::from_secs(2)).unwrap();
    assert_eq!(report.invalid_control_frames, 0);
    assert!(!settings.snapshot().body.available);
}

#[test]
fn worker_lists_pc_monitors_and_sends_the_users_pick() {
    use snail_protocol::{Source, SourceKind, SourceList};

    let version = current_version();
    let (worker, mut control, sid) = settings_session(version);
    let desktop = worker.desktop();
    let monitor = |id, name| Source {
        id,
        kind: SourceKind::Monitor,
        width: 1_920,
        height: 1_080,
        refresh_millihz: 144_000,
        name,
    };
    let sources = [monitor(80, "DP-1"), monitor(81, "HDMI-A-1")];
    send_test_control(
        &mut control,
        Envelope {
            version,
            session_id: sid,
            message: Message::SourceList(SourceList {
                sequence: Sequence::new(2),
                sources: WireList::new(&sources),
            }),
        },
    );
    let started = Instant::now();
    while desktop.view().monitors.len() != 2 {
        assert!(started.elapsed() < Duration::from_secs(2), "no monitors");
        thread::sleep(Duration::from_millis(1));
    }
    let view = desktop.view();
    assert!(view.available);
    assert_eq!(view.monitors[1].name, "HDMI-A-1");

    assert!(desktop.select(81));
    let started = Instant::now();
    let picked = loop {
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "no SourceSelect"
        );
        match control.try_receive().unwrap() {
            ControlReceiveOutcome::Frame(frame) => match decode_message(frame).unwrap().message {
                Message::SourceSelect(select) => break select.source_id,
                // The settings query sent after the handshake.
                Message::SettingsQuery(_) => {}
                other => panic!("unexpected {other:?}"),
            },
            ControlReceiveOutcome::WouldBlock => thread::sleep(Duration::from_millis(1)),
        }
    };
    assert_eq!(picked, 81);

    let report = worker.shutdown(Duration::from_secs(2)).unwrap();
    assert_eq!(report.invalid_control_frames, 0);
    assert!(!desktop.view().available, "cleared when the session ends");
}

#[test]
fn worker_never_sends_settings_to_a_v06_pc() {
    use crate::remote_settings::UpdateRefused;
    use snail_protocol::{SettingEntry, SettingId, SettingValue};

    let (worker, mut control, _) = settings_session(ProtocolVersion::new(0, 6));
    let settings = worker.remote_settings();
    // `begin_session` has run once the handle changed.
    let started = Instant::now();
    while settings.revision() == 0 {
        assert!(started.elapsed() < Duration::from_secs(2));
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(
        receive_sent_settings(&mut control, Duration::from_millis(150)),
        None
    );
    assert!(!settings.snapshot().available);
    settings.request_refresh();
    assert_eq!(
        settings.request_update(&[SettingEntry {
            id: SettingId::ABR,
            value: SettingValue::Bool(false),
        }]),
        Err(UpdateRefused::Unavailable)
    );
    assert_eq!(
        receive_sent_settings(&mut control, Duration::from_millis(50)),
        None
    );
    worker.shutdown(Duration::from_secs(2)).unwrap();
}

#[test]
fn worker_dispatches_compact_video_shards_and_recovers_with_fec() {
    compact_video_session_recovers_with_fec(current_version());
}

/// A v0.6 PC that negotiates (RFC-0006) answers this build's newer hello in
/// v0.6; its `StreamStart` has no content suffix and is still immersive.
#[test]
fn worker_streams_from_a_v06_server_that_negotiates() {
    compact_video_session_recovers_with_fec(ProtocolVersion::new(0, 6));
}

/// The last version before Reed-Solomon parity sends XOR.
#[test]
fn worker_recovers_with_the_xor_parity_of_a_v032_server() {
    compact_video_session_recovers_with_fec(ProtocolVersion::new(0, 32));
}

fn compact_video_session_recovers_with_fec(version: ProtocolVersion) {
    let server_ctl_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let server_udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    server_udp
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let control_addr = server_ctl_listener.local_addr().unwrap();
    let udp_addr = server_udp.local_addr().unwrap();
    let mut config = NetworkWorkerConfig::m6_debug(control_addr, udp_addr);
    config.pcvr_avc_sbs = true;
    config.avc_native_sink = true;
    config.avc_fixture_sink = true;
    config.connect_timeout = Duration::from_millis(200);
    config.reconnect_backoff = Duration::from_millis(50);
    config.peer_timeout = Duration::from_secs(2);

    let ticks = Arc::new(AtomicU64::new(1_000_000_000));
    let clock_ticks = Arc::clone(&ticks);
    let worker = spawn_network_worker(config, move || {
        Ok(TimestampNs::new(
            ClockDomain::Headset,
            clock_ticks.fetch_add(1_000, Ordering::Relaxed),
        ))
    })
    .expect("worker spawns");

    let (stream, _) = server_ctl_listener.accept().unwrap();
    let mut server_ctl = TcpControlStream::from_stream(stream, CONTROL_FRAME_LIMIT).unwrap();
    let started = Instant::now();
    let client_hello_features = loop {
        match server_ctl.try_receive().unwrap() {
            ControlReceiveOutcome::Frame(frame) => {
                let env = decode_message(frame).unwrap();
                let Message::ClientHello(ch) = env.message else {
                    panic!("expected ClientHello");
                };
                break unpaired(ch.capabilities.features);
            }
            ControlReceiveOutcome::WouldBlock => {
                assert!(started.elapsed() < Duration::from_secs(1));
                thread::yield_now();
            }
        }
    };
    assert!(client_hello_features.contains(CapabilityFlags::COMPACT_VIDEO_FEC));

    let sid = SessionId::new(91);
    let caps = EndpointCapabilities {
        limits: Capabilities::new(2560, 1440, 90_000, 100_000_000).unwrap(),
        codecs: CodecSet::EMPTY.with(CodecId::AVC),
        features: client_hello_features,
    };
    send_test_control(
        &mut server_ctl,
        Envelope {
            version,
            session_id: sid,
            message: Message::ServerHello(ServerHello {
                sequence: Sequence::new(1),
                accepted_version: version,
                session_id: sid,
                capabilities: caps,
            }),
        },
    );
    let stream_id = snail_protocol::StreamId::new(1).unwrap();
    send_test_control(
        &mut server_ctl,
        Envelope {
            version,
            session_id: sid,
            message: Message::StreamStart(StreamStart {
                sequence: Sequence::new(2),
                stream_id,
                config_revision: 1,
                initial_frame_id: FrameId::new(1),
                configuration: snail_protocol::StreamProtocolConfiguration {
                    stream: snail_core::StreamConfiguration::new(1280, 720, 90_000, 50_000_000)
                        .unwrap(),
                    codec: CodecId::AVC,
                    view_layout: ViewLayout::StereoSideBySide,
                },
                content: snail_protocol::StreamContent::Immersive,
                foveation: None,
                color_depth: snail_protocol::ColorDepth::Bit8,
            }),
        },
    );
    let ready = receive_test_control(&mut server_ctl);
    assert!(matches!(ready.message, Message::StreamReady(_)));
    assert_eq!(
        ready.version, version,
        "the session keeps the server's minor"
    );

    let mut snap = snapshot(1_000_010_000, 1);
    snap.target_display_time = TimestampNs::new(ClockDomain::Headset, 10_000_000_000);
    let _ = worker.handoff().try_publish(snap);
    let mut buf = [0_u8; DATAGRAM_LIMIT];
    let client_udp = loop {
        let (len, peer) = server_udp.recv_from(&mut buf).unwrap();
        if let Ok(env) = decode_message(&buf[..len]) {
            if env.session_id == sid && matches!(env.message, Message::Tracking(_)) {
                break peer;
            }
        }
    };

    // Construct a 15 KB encoded frame, encode via compact VideoShard + XOR FEC,
    // intentionally drop shard 0 (containing FrameMetadata), and verify Quest
    // completes the exact frame in VideoHandoff via XOR parity recovery.
    let frame_bytes: Vec<u8> = (0..15_000).map(|i| (i % 251) as u8).collect();
    let meta = snail_protocol::FrameMetadata {
        frame_id: FrameId::new(1),
        config_revision: 1,
        source_time: TimestampNs::new(ClockDomain::Pc, 555_000),
        target_display_time: TimestampNs::new(ClockDomain::Headset, 9_000_000_000),
        render_pose_time: TimestampNs::new(ClockDomain::Headset, 900_000_000),
        render_pose: snail_core::Pose::IDENTITY,
        reference_space_generation: 1,
        flags: FrameFlags::KEYFRAME,
    };
    let mut meta_bytes = [0_u8; snail_protocol::FRAME_METADATA_LEN];
    snail_protocol::encode_frame_metadata(meta, &mut meta_bytes).unwrap();
    let mut logical = Vec::with_capacity(snail_protocol::FRAME_METADATA_LEN + frame_bytes.len());
    logical.extend_from_slice(&meta_bytes);
    logical.extend_from_slice(&frame_bytes);
    let shard_bytes = snail_protocol::MAX_VIDEO_SHARD_BYTES;
    let data_shards = logical.len().div_ceil(shard_bytes) as u16;
    let parity_shards = 1_u16;
    let group_size = snail_protocol::fec::max_group_size(data_shards, parity_shards);

    let mut parity = vec![0_u8; shard_bytes];
    for idx in 0..data_shards {
        let off = usize::from(idx) * shard_bytes;
        let end = (off + shard_bytes).min(logical.len());
        if version.minor >= snail_protocol::REED_SOLOMON_FEC_MINOR {
            snail_protocol::fec_rs::add_to_parity(
                &mut parity,
                shard_bytes,
                (1, parity_shards),
                idx,
                &logical[off..end],
            );
        } else {
            snail_protocol::fec::xor_into(&mut parity, &logical[off..end]);
        }
    }

    let mut datagram = [0_u8; DATAGRAM_LIMIT];
    for idx in 1..data_shards {
        let off = usize::from(idx) * shard_bytes;
        let end = (off + shard_bytes).min(logical.len());
        let len = encode_message(
            &Envelope {
                version,
                session_id: sid,
                message: Message::VideoShard(snail_protocol::VideoShardPacket {
                    sequence: Sequence::new(u32::from(idx)),
                    stream_id,
                    frame_id: meta.frame_id,
                    config_revision: meta.config_revision,
                    target_display_time: meta.target_display_time,
                    flags: meta.flags,
                    payload_total_len: logical.len() as u32,
                    shard_bytes: shard_bytes as u16,
                    data_shards,
                    parity_shards,
                    group_size,
                    shard_index: idx,
                    payload: &logical[off..end],
                }),
            },
            &mut datagram,
        )
        .unwrap();
        server_udp.send_to(&datagram[..len], client_udp).unwrap();
    }
    let parity_len = encode_message(
        &Envelope {
            version,
            session_id: sid,
            message: Message::VideoShard(snail_protocol::VideoShardPacket {
                sequence: Sequence::new(u32::from(data_shards)),
                stream_id,
                frame_id: meta.frame_id,
                config_revision: meta.config_revision,
                target_display_time: meta.target_display_time,
                flags: meta.flags,
                payload_total_len: logical.len() as u32,
                shard_bytes: shard_bytes as u16,
                data_shards,
                parity_shards,
                group_size,
                shard_index: data_shards,
                payload: &parity,
            }),
        },
        &mut datagram,
    )
    .unwrap();
    server_udp
        .send_to(&datagram[..parity_len], client_udp)
        .unwrap();

    let video_handoff = worker.video_handoff();
    let deadline = Instant::now() + Duration::from_secs(2);
    let recovered = loop {
        if let Some(f) = video_handoff.try_take() {
            break f;
        }
        assert!(
            Instant::now() < deadline,
            "FEC frame must arrive in VideoHandoff"
        );
        thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(recovered.metadata, meta);
    assert_eq!(&*recovered.bytes, &frame_bytes[..]);

    let report = worker.shutdown(Duration::from_secs(1)).unwrap();
    assert_eq!(report.video_assembly.fec_recovered_shards, 1);
    assert_eq!(report.video_assembly.fec_recovered_frames, 1);
}

#[test]
fn worker_retries_v05_against_exact_version_server_and_ignores_its_parity() {
    // Emulates a pre-RFC-0006 server: it closes any hello that is not exactly
    // v0.5, and its v0.5 parity may use the legacy contiguous grouping.
    let v05 = ProtocolVersion::new(0, 5);
    let server_ctl_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let server_udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    server_udp
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let control_addr = server_ctl_listener.local_addr().unwrap();
    let udp_addr = server_udp.local_addr().unwrap();
    let mut config = NetworkWorkerConfig::m6_debug(control_addr, udp_addr);
    config.pcvr_avc_sbs = true;
    config.avc_native_sink = true;
    config.avc_fixture_sink = true;
    config.connect_timeout = Duration::from_millis(200);
    config.reconnect_backoff = Duration::from_millis(20);
    config.peer_timeout = Duration::from_secs(2);

    let ticks = Arc::new(AtomicU64::new(1_000_000_000));
    let clock_ticks = Arc::clone(&ticks);
    let worker = spawn_network_worker(config, move || {
        Ok(TimestampNs::new(
            ClockDomain::Headset,
            clock_ticks.fetch_add(1_000, Ordering::Relaxed),
        ))
    })
    .expect("worker spawns");

    let receive_hello = |server_ctl: &mut TcpControlStream| {
        let started = Instant::now();
        loop {
            match server_ctl.try_receive().unwrap() {
                ControlReceiveOutcome::Frame(frame) => {
                    let env = decode_message(frame).unwrap();
                    let Message::ClientHello(ch) = env.message else {
                        panic!("expected ClientHello");
                    };
                    assert_eq!(env.version, ch.version);
                    break (ch.version, unpaired(ch.capabilities.features));
                }
                ControlReceiveOutcome::WouldBlock => {
                    assert!(started.elapsed() < Duration::from_secs(1));
                    thread::yield_now();
                }
            }
        }
    };

    // The first attempt proposes the newest version and each retry one
    // minor less; the old server hangs up on everything above v0.5.
    let mut expected = current_version();
    while expected != v05 {
        let (stream, _) = server_ctl_listener.accept().unwrap();
        let mut rejected = TcpControlStream::from_stream(stream, CONTROL_FRAME_LIMIT).unwrap();
        let (proposed, _) = receive_hello(&mut rejected);
        assert_eq!(proposed, expected);
        drop(rejected);
        expected = snail_protocol::next_older_proposal(expected).unwrap();
    }

    // The last retry proposes v0.5 and the old server accepts it.
    let (stream, _) = server_ctl_listener.accept().unwrap();
    let mut server_ctl = TcpControlStream::from_stream(stream, CONTROL_FRAME_LIMIT).unwrap();
    let (proposed, client_features) = receive_hello(&mut server_ctl);
    assert_eq!(proposed, v05);

    let sid = SessionId::new(92);
    send_test_control(
        &mut server_ctl,
        Envelope {
            version: v05,
            session_id: sid,
            message: Message::ServerHello(ServerHello {
                sequence: Sequence::new(1),
                accepted_version: v05,
                session_id: sid,
                capabilities: EndpointCapabilities {
                    limits: Capabilities::new(2560, 1440, 90_000, 100_000_000).unwrap(),
                    codecs: CodecSet::EMPTY.with(CodecId::AVC),
                    features: client_features,
                },
            }),
        },
    );
    let stream_id = snail_protocol::StreamId::new(1).unwrap();
    send_test_control(
        &mut server_ctl,
        Envelope {
            version: v05,
            session_id: sid,
            message: Message::StreamStart(StreamStart {
                sequence: Sequence::new(2),
                stream_id,
                config_revision: 1,
                initial_frame_id: FrameId::new(1),
                configuration: snail_protocol::StreamProtocolConfiguration {
                    stream: snail_core::StreamConfiguration::new(1280, 720, 90_000, 50_000_000)
                        .unwrap(),
                    codec: CodecId::AVC,
                    view_layout: ViewLayout::StereoSideBySide,
                },
                content: snail_protocol::StreamContent::Immersive,
                foveation: None,
                color_depth: snail_protocol::ColorDepth::Bit8,
            }),
        },
    );
    let ready = receive_test_control(&mut server_ctl);
    assert_eq!(
        ready.version, v05,
        "the whole session uses the negotiated version"
    );
    assert!(matches!(ready.message, Message::StreamReady(_)));

    let mut snap = snapshot(1_000_010_000, 1);
    snap.target_display_time = TimestampNs::new(ClockDomain::Headset, 10_000_000_000);
    let _ = worker.handoff().try_publish(snap);
    let mut buf = [0_u8; DATAGRAM_LIMIT];
    let client_udp = loop {
        let (len, peer) = server_udp.recv_from(&mut buf).unwrap();
        if let Ok(env) = decode_message(&buf[..len]) {
            if env.session_id == sid && matches!(env.message, Message::Tracking(_)) {
                assert_eq!(env.version, v05);
                break peer;
            }
        }
    };

    let frame_bytes: Vec<u8> = (0..15_000).map(|i| (i % 247) as u8).collect();
    let meta = snail_protocol::FrameMetadata {
        frame_id: FrameId::new(1),
        config_revision: 1,
        source_time: TimestampNs::new(ClockDomain::Pc, 555_000),
        target_display_time: TimestampNs::new(ClockDomain::Headset, 9_000_000_000),
        render_pose_time: TimestampNs::new(ClockDomain::Headset, 900_000_000),
        render_pose: snail_core::Pose::IDENTITY,
        reference_space_generation: 1,
        flags: FrameFlags::KEYFRAME,
    };
    let mut meta_bytes = [0_u8; snail_protocol::FRAME_METADATA_LEN];
    snail_protocol::encode_frame_metadata(meta, &mut meta_bytes).unwrap();
    let mut logical = meta_bytes.to_vec();
    logical.extend_from_slice(&frame_bytes);
    let shard_bytes = snail_protocol::MAX_VIDEO_SHARD_BYTES;
    let data_shards = logical.len().div_ceil(shard_bytes) as u16;
    // Legacy contiguous v0.5 shape: groups of 5 consecutive shards. It is not a
    // valid interleaved shape, so this also exercises lenient v0.5 validation.
    let group_size = 5_u8;
    let parity_shards = data_shards.div_ceil(u16::from(group_size));
    assert_ne!(
        group_size,
        snail_protocol::fec::max_group_size(data_shards, parity_shards)
    );
    let junk_parity = vec![0xA5_u8; shard_bytes];

    let mut datagram = [0_u8; DATAGRAM_LIMIT];
    // Parity first, so it reaches the assembler while the frame is incomplete.
    let order = (data_shards..data_shards + parity_shards).chain(0..data_shards);
    for idx in order {
        let payload = if idx < data_shards {
            let off = usize::from(idx) * shard_bytes;
            &logical[off..(off + shard_bytes).min(logical.len())]
        } else {
            &junk_parity[..]
        };
        let len = encode_message(
            &Envelope {
                version: v05,
                session_id: sid,
                message: Message::VideoShard(snail_protocol::VideoShardPacket {
                    sequence: Sequence::new(u32::from(idx)),
                    stream_id,
                    frame_id: meta.frame_id,
                    config_revision: meta.config_revision,
                    target_display_time: meta.target_display_time,
                    flags: meta.flags,
                    payload_total_len: logical.len() as u32,
                    shard_bytes: shard_bytes as u16,
                    data_shards,
                    parity_shards,
                    group_size,
                    shard_index: idx,
                    payload,
                }),
            },
            &mut datagram,
        )
        .unwrap();
        server_udp.send_to(&datagram[..len], client_udp).unwrap();
    }

    let video_handoff = worker.video_handoff();
    let deadline = Instant::now() + Duration::from_secs(2);
    let frame = loop {
        if let Some(f) = video_handoff.try_take() {
            break f;
        }
        assert!(
            Instant::now() < deadline,
            "v0.5 frame must arrive in VideoHandoff"
        );
        thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(frame.metadata, meta);
    assert_eq!(&*frame.bytes, &frame_bytes[..]);

    let connection = worker.connection_status();
    let status = connection.snapshot();
    assert_eq!(status.phase, crate::connection::ConnectionPhase::Streaming);
    assert_eq!(status.negotiated, Some(v05));
    assert!(status.compatibility_mode, "older PC is reported");
    assert_eq!(status.issue, None, "a session clears the downgrade issue");
    assert!(status.attempt > u64::from(current_version().minor - v05.minor));

    let report = worker.shutdown(Duration::from_secs(1)).unwrap();
    assert_eq!(
        connection.snapshot().phase,
        crate::connection::ConnectionPhase::Stopped
    );
    assert_eq!(
        report.version_downgrades,
        u64::from(current_version().minor - v05.minor)
    );
    assert_eq!(report.negotiated_minor, Some(5));
    assert_eq!(
        report.video_assembly.fec_parity_ignored,
        u64::from(parity_shards)
    );
    assert_eq!(report.video_assembly.fec_recovered_shards, 0);
}
#[test]
fn worker_idles_without_a_target_and_follows_changes() {
    use crate::connection::ConnectionPhase;
    let refused = |_: ()| {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let control = listener.local_addr().unwrap();
        drop(listener);
        ServerEndpoints {
            control,
            realtime: "127.0.0.1:9".parse().unwrap(),
        }
    };
    let mut config = product_profile(None, false).unwrap();
    config.reconnect_backoff = Duration::from_millis(10);
    let target = ServerTargetHandle::new(None);
    let worker = spawn_network_worker_with_target(config, target.clone(), || {
        Ok(TimestampNs::new(ClockDomain::Headset, 1_000_000_000))
    })
    .expect("worker spawns without endpoints");
    let connection = worker.connection_status();
    let wait = |want: &dyn Fn(&crate::connection::ConnectionStatus) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let status = connection.snapshot();
            if want(&status) {
                return status;
            }
            assert!(Instant::now() < deadline, "{status:?}");
            thread::sleep(Duration::from_millis(2));
        }
    };
    let idle = wait(&|status| status.phase == ConnectionPhase::Idle);
    assert_eq!((idle.server, idle.attempt), (None, 0));

    let first = refused(());
    assert!(worker.server_target().set(Some(first)));
    let failing = wait(&|status| status.phase == ConnectionPhase::Retrying);
    assert_eq!(failing.server, Some(first.control));
    assert!(failing.issue.is_some());

    let second = refused(());
    target.set(Some(second));
    let moved = wait(&|status| status.server == Some(second.control));
    assert!(moved.issue.is_none() || moved.phase == ConnectionPhase::Retrying);

    target.set(None);
    let idle = wait(&|status| status.phase == ConnectionPhase::Idle);
    assert_eq!((idle.server, idle.issue), (None, None));
    worker.shutdown(Duration::from_secs(1)).unwrap();
    assert!(product_profile(Some("bogus"), false).is_err());
}

#[test]
fn refused_connection_is_reported_as_server_not_running() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let control_addr = listener.local_addr().unwrap();
    drop(listener);
    let mut config = NetworkWorkerConfig::m6_debug(control_addr, "127.0.0.1:9".parse().unwrap());
    config.reconnect_backoff = Duration::from_millis(10);
    let worker = spawn_network_worker(config, || {
        Ok(TimestampNs::new(ClockDomain::Headset, 1_000_000_000))
    })
    .expect("worker spawns");
    let connection = worker.connection_status();
    let deadline = Instant::now() + Duration::from_secs(2);
    let status = loop {
        let status = connection.snapshot();
        if status.attempt >= 2 && status.phase == crate::connection::ConnectionPhase::Retrying {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "worker keeps retrying: {status:?}"
        );
        thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(
        status.issue,
        Some(crate::connection::ConnectionIssue::ServerNotRunning)
    );
    assert_eq!(status.server, Some(control_addr));
    assert!(status.summary().contains("is snail-server running?"));
    worker.shutdown(Duration::from_secs(1)).unwrap();
}

#[test]
fn video_handoff_protects_unread_keyframe_and_tracks_flush_and_recovery() {
    let handoff = VideoHandoff::new();
    handoff.begin_generation();
    let make = |id, flags| CompleteSyntheticFrame {
        metadata: snail_protocol::FrameMetadata {
            frame_id: snail_core::FrameId::new(id),
            config_revision: 1,
            source_time: TimestampNs::new(ClockDomain::Pc, id),
            target_display_time: TimestampNs::new(ClockDomain::Headset, 100 + id),
            render_pose_time: TimestampNs::new(ClockDomain::Headset, 90 + id),
            render_pose: Pose::IDENTITY,
            reference_space_generation: 1,
            flags,
        },
        bytes: vec![id as u8; 16].into_boxed_slice(),
    };

    assert_eq!(
        handoff.try_publish(make(1, FrameFlags::KEYFRAME)),
        VideoPublishOutcome::Published
    );
    assert!(handoff.has_pending_keyframe());
    // Dependent frame must never overwrite an unread keyframe.
    assert_eq!(
        handoff.try_publish(make(2, FrameFlags::REFERENCE_FRAME)),
        VideoPublishOutcome::DependentDroppedBehindKeyframe
    );
    assert_eq!(handoff.report().dependent_dropped_behind_keyframe, 1);
    assert!(handoff.has_pending_keyframe());

    // Flush keeps a pending keyframe intact while bumping the flush epoch.
    let epoch_before = handoff.decoder_flush_epoch();
    handoff.request_decoder_flush();
    assert_eq!(handoff.decoder_flush_epoch(), epoch_before + 1);
    assert!(handoff.has_pending_keyframe());

    // A newer keyframe may supersede an older unread keyframe.
    assert_eq!(
        handoff.try_publish(make(3, FrameFlags::KEYFRAME)),
        VideoPublishOutcome::Replaced
    );
    assert_eq!(handoff.try_take().unwrap().metadata.frame_id.get(), 3);
    assert!(!handoff.has_pending_keyframe());

    // Flush clears an unread dependent frame.
    assert_eq!(
        handoff.try_publish(make(4, FrameFlags::REFERENCE_FRAME)),
        VideoPublishOutcome::Published
    );
    handoff.request_decoder_flush();
    assert!(handoff.try_take().is_none());

    // Sink recovery counter round-trips cleanly.
    handoff.request_decoder_recovery();
    handoff.request_decoder_recovery();
    assert_eq!(handoff.report().decoder_recovery_requests, 2);
    assert_eq!(handoff.take_decoder_recovery_requests(), 2);
    assert_eq!(handoff.take_decoder_recovery_requests(), 0);
}

#[test]
fn decoder_recovery_signal_triggers_keyframe_request_over_control() {
    let version = current_version();
    let (worker, mut control, sid) = settings_session(version);
    // Consume initial SettingsQuery sent on connect.
    let _ = receive_sent_settings(&mut control, Duration::from_secs(2));

    let stream_id = snail_protocol::StreamId::new(1).unwrap();
    send_test_control(
        &mut control,
        Envelope {
            version,
            session_id: sid,
            message: Message::StreamStart(StreamStart {
                sequence: Sequence::new(2),
                stream_id,
                config_revision: 1,
                initial_frame_id: FrameId::new(1),
                configuration: snail_protocol::StreamProtocolConfiguration {
                    stream: snail_core::StreamConfiguration::new(1280, 720, 90_000, 50_000_000)
                        .unwrap(),
                    codec: CodecId::AVC,
                    view_layout: ViewLayout::StereoSideBySide,
                },
                content: snail_protocol::StreamContent::Immersive,
                foveation: None,
                color_depth: snail_protocol::ColorDepth::Bit8,
            }),
        },
    );
    let ready = receive_test_control(&mut control);
    assert!(matches!(ready.message, Message::StreamReady(_)));

    // Simulate decode_sink breaking chain / tripping watchdog.
    worker.video_handoff().request_decoder_recovery();
    let req = receive_test_control(&mut control);
    assert!(matches!(
        req.message,
        Message::KeyframeRequest(KeyframeRequest {
            stream_id: req_stream,
            reason: KeyframeReason::FrameLoss,
            ..
        }) if req_stream == stream_id
    ));
    let report = worker.shutdown(Duration::from_secs(1)).unwrap();
    assert!(report.keyframe_requests_sent >= 1);
    assert_eq!(report.video_handoff.decoder_recovery_requests, 1);
}

#[test]
fn capabilities_for_refresh_advertises_observed_headset_rate() {
    let config = product_profile(Some("pcvr-avc-sbs"), true).unwrap();
    assert_eq!(
        capabilities_for_refresh(config, 0)
            .limits
            .max_refresh_rate_millihz(),
        120_000
    );
    assert_eq!(
        capabilities_for_refresh(config, 72_000)
            .limits
            .max_refresh_rate_millihz(),
        72_000
    );
    assert_eq!(
        capabilities_for_refresh(config, 90_000)
            .limits
            .max_refresh_rate_millihz(),
        90_000
    );
    let handoff = VideoHandoff::new();
    assert_eq!(handoff.headset_refresh_millihz(), 0);
    handoff.set_headset_refresh_millihz(72_000);
    assert_eq!(handoff.headset_refresh_millihz(), 72_000);
    // Out-of-range values are ignored.
    handoff.set_headset_refresh_millihz(10_000);
    assert_eq!(handoff.headset_refresh_millihz(), 72_000);
    let caps = capabilities_for_refresh(config, 90_000);
    assert!(caps.features.contains(CapabilityFlags::AUDIO_V1));
    assert!(caps.features.contains(CapabilityFlags::MIC_V1));
}

#[test]
fn worker_accepts_downlink_audio_packets_in_v09_session() {
    let server_ctl_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let server_udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    server_udp
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let control_addr = server_ctl_listener.local_addr().unwrap();
    let udp_addr = server_udp.local_addr().unwrap();
    let mut config = NetworkWorkerConfig::m6_debug(control_addr, udp_addr);
    config.pcvr_avc_sbs = true;
    config.avc_native_sink = true;
    config.avc_fixture_sink = true;
    config.connect_timeout = Duration::from_millis(200);
    config.reconnect_backoff = Duration::from_millis(50);
    config.peer_timeout = Duration::from_secs(2);

    let ticks = Arc::new(AtomicU64::new(1_000_000_000));
    let clock_ticks = Arc::clone(&ticks);
    let worker = spawn_network_worker(config, move || {
        Ok(TimestampNs::new(
            ClockDomain::Headset,
            clock_ticks.fetch_add(1_000, Ordering::Relaxed),
        ))
    })
    .unwrap();
    let (stream, _) = server_ctl_listener.accept().unwrap();
    let mut control = TcpControlStream::from_stream(stream, MAX_RELIABLE_MESSAGE_BYTES).unwrap();
    let version = current_version();
    let sid = SessionId::new(99);
    let started = Instant::now();
    let features = loop {
        match control.try_receive().unwrap() {
            ControlReceiveOutcome::Frame(frame) => {
                let env = decode_message(frame).unwrap();
                let Message::ClientHello(hello) = env.message else {
                    panic!("expected ClientHello");
                };
                break unpaired(hello.capabilities.features);
            }
            ControlReceiveOutcome::WouldBlock => {
                assert!(started.elapsed() < Duration::from_secs(2));
                thread::sleep(Duration::from_millis(1));
            }
        }
    };
    send_test_control(
        &mut control,
        Envelope {
            version,
            session_id: sid,
            message: Message::ServerHello(ServerHello {
                sequence: Sequence::new(1),
                accepted_version: version,
                session_id: sid,
                capabilities: EndpointCapabilities {
                    limits: Capabilities::new(2560, 1440, 90_000, 100_000_000).unwrap(),
                    codecs: CodecSet::EMPTY.with(CodecId::AVC),
                    features,
                },
            }),
        },
    );
    let _ = receive_sent_settings(&mut control, Duration::from_secs(2));

    let stream_id = snail_protocol::StreamId::new(1).unwrap();
    send_test_control(
        &mut control,
        Envelope {
            version,
            session_id: sid,
            message: Message::StreamStart(StreamStart {
                sequence: Sequence::new(2),
                stream_id,
                config_revision: 1,
                initial_frame_id: FrameId::new(1),
                configuration: snail_protocol::StreamProtocolConfiguration {
                    stream: snail_core::StreamConfiguration::new(1280, 720, 90_000, 50_000_000)
                        .unwrap(),
                    codec: CodecId::AVC,
                    view_layout: ViewLayout::StereoSideBySide,
                },
                content: snail_protocol::StreamContent::Immersive,
                foveation: None,
                color_depth: snail_protocol::ColorDepth::Bit8,
            }),
        },
    );
    let ready = receive_test_control(&mut control);
    assert!(matches!(ready.message, Message::StreamReady(_)));

    // Wait for the client's first UDP datagram (clock sync) to discover its UDP port.
    let mut rx_buf = [0_u8; DATAGRAM_LIMIT];
    let (_, client_udp_addr) = server_udp.recv_from(&mut rx_buf).unwrap();

    // Send 3 downlink PCM16 AudioPackets over UDP and verify the worker receives them.
    let pcm = [0_u8; snail_audio::DOWNLINK_FRAME_BYTES];
    let mut tx_buf = [0_u8; DATAGRAM_LIMIT];
    for seq in 1..=3_u32 {
        let len = encode_message(
            &Envelope {
                version,
                session_id: sid,
                message: Message::AudioPacket(AudioPacket {
                    sequence: Sequence::new(seq),
                    stream_id,
                    direction: AudioDirection::Downlink,
                    codec: AudioCodecId::PcmS16Le,
                    channels: snail_audio::DOWNLINK_CHANNELS,
                    sample_rate_hz: DEFAULT_AUDIO_SAMPLE_RATE_HZ,
                    frame_samples: DEFAULT_AUDIO_FRAME_SAMPLES,
                    payload: &pcm,
                }),
            },
            &mut tx_buf,
        )
        .unwrap();
        server_udp.send_to(&tx_buf[..len], client_udp_addr).unwrap();
    }
    thread::sleep(Duration::from_millis(60));
    let report = worker.shutdown(Duration::from_secs(2)).unwrap();
    assert_eq!(report.negotiated_minor, Some(version.minor));
    assert!(
        report.downlink_audio_packets_received >= 3,
        "expected >= 3 downlink audio packets, got {}",
        report.downlink_audio_packets_received
    );
    assert_eq!(report.invalid_datagrams, 0);
}

#[test]
fn desktop_layer_capability_is_gated_by_surface_swapchain_support() {
    let mut config = NetworkWorkerConfig::m6_debug(
        "127.0.0.1:39451".parse().unwrap(),
        "127.0.0.1:39452".parse().unwrap(),
    );
    config.avc_fixture_sink = true;
    config.avc_native_sink = true;
    config.pcvr_avc_sbs = true;

    config.desktop_layer_supported = true;
    assert!(capabilities_for_refresh(config, 72_000)
        .features
        .contains(CapabilityFlags::DESKTOP_LAYER_V1));

    config.desktop_layer_supported = false;
    let features = capabilities_for_refresh(config, 72_000).features;
    assert!(!features.contains(CapabilityFlags::META_BODY_V1));
    assert!(!features.contains(CapabilityFlags::DESKTOP_LAYER_V1));
    assert!(features.contains(CapabilityFlags::DESKTOP_OVERLAY_V1));
    assert!(features.contains(CapabilityFlags::BODY_V1));
    assert!(features.contains(CapabilityFlags::TRACKING_V1));
    assert!(features.contains(CapabilityFlags::HAND_TRACKING_V1));
    assert!(features.contains(CapabilityFlags::FAST_NACK_V1));
    assert!(features.contains(CapabilityFlags::WORKSPACES_V1));
}

#[test]
fn meta_body_capability_follows_the_runtime_pre_check() {
    let mut config = NetworkWorkerConfig::m6_debug(
        "127.0.0.1:39451".parse().unwrap(),
        "127.0.0.1:39452".parse().unwrap(),
    );
    config.avc_fixture_sink = true;
    config.avc_native_sink = true;
    config.pcvr_avc_sbs = true;
    assert!(!capabilities_for_refresh(config, 72_000)
        .features
        .contains(CapabilityFlags::META_BODY_V1));
    config.meta_body_supported = true;
    assert!(capabilities_for_refresh(config, 72_000)
        .features
        .contains(CapabilityFlags::META_BODY_V1));
}

#[test]
fn av1_capabilities_and_d5_fallback_gate() {
    let mut config = NetworkWorkerConfig::m6_debug(
        "127.0.0.1:39451".parse().unwrap(),
        "127.0.0.1:39452".parse().unwrap(),
    );
    config.avc_fixture_sink = true;
    config.avc_native_sink = true;
    config.pcvr_avc_sbs = true;

    config.av1_decode_supported = false;
    assert!(!capabilities_for(config).codecs.contains(CodecId::AV1));

    config.av1_decode_supported = true;
    assert!(capabilities_for(config).codecs.contains(CodecId::AV1));
    let av1_stream = snail_protocol::StreamProtocolConfiguration {
        stream: snail_core::StreamConfiguration::new(1920, 1080, 90_000, 50_000_000).unwrap(),
        codec: CodecId::AV1,
        view_layout: ViewLayout::StereoSideBySide,
    };
    assert!(config.accepts_video(av1_stream, snail_protocol::StreamContent::Immersive));

    let handoff = VideoHandoff::new();
    handoff.set_av1_decode_supported(true);
    assert!(handoff.av1_available());
    handoff.disable_av1_and_request_reconnect();
    assert!(!handoff.av1_available());
    assert!(handoff.is_av1_runtime_disabled());
    assert!(handoff.take_av1_fallback_reconnect());
    assert!(!handoff.take_av1_fallback_reconnect());
    assert!(
        !capabilities_for_refresh_with_av1(config, 90_000, !handoff.is_av1_runtime_disabled())
            .codecs
            .contains(CodecId::AV1)
    );
}
