#[test]
fn repeated_frame_errors_are_logged_once_per_interval() {
    let mut log = super::FrameErrorLog::default();
    let start = std::time::Instant::now();
    let first = log.line(start, "compose", &"boom");
    assert_eq!(first.as_deref(), Some("snail-server: compose failed: boom"));
    assert_eq!(log.line(start, "compose", &"boom"), None);
    assert_eq!(log.line(start, "compose", &"boom"), None);
    let later = start + super::FRAME_ERROR_LOG_INTERVAL;
    assert_eq!(
        log.line(later, "compose", &"boom").as_deref(),
        Some("snail-server: compose failed: boom (2 more since the last line)")
    );
}

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::time::{SystemTime, UNIX_EPOCH};

use snail_local_ipc::FrameIpcClient;

use super::*;

struct TempDir(PathBuf);
impl TempDir {
    fn new(name: &str, mode: u32) -> Self {
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("{name}_{}_{}", std::process::id(), suffix));
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(mode)).unwrap();
        Self(dir)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn the_cap_of_sleep_mode_paces_the_game_in_whole_refreshes() {
    let ctrl =
        DynamicStreamController::new(SessionId::new(3), 640, 360, 72_000, 8_000_000).unwrap();
    let divisor = || ctrl.current_feedback(0, 0).pace_divisor;
    assert_eq!(divisor(), 1);
    // 30 fps do not fit 72 Hz: every third refresh, 24 fps.
    for (cap, expected) in [(30, 3), (36, 2), (72, 1), (10, 8)] {
        ctrl.set_vr_fps_cap(Some(cap));
        assert_eq!(divisor(), expected, "{cap} fps");
    }
    // The slower of the two wins, and SSW is back when the cap goes.
    ctrl.set_pace_divisor(2);
    ctrl.set_vr_fps_cap(Some(60));
    assert_eq!(divisor(), 2);
    ctrl.set_vr_fps_cap(Some(20));
    assert_eq!(divisor(), 4);
    ctrl.set_vr_fps_cap(None);
    assert_eq!(divisor(), 2);
    assert!(ctrl.current_feedback(0, 0).is_well_formed());
}

#[test]
fn dynamic_stream_controller_transitions_revisions_without_ending_session() {
    let sid = SessionId::new(17);
    let ctrl = DynamicStreamController::new(sid, 640, 360, 90_000, 8_000_000).expect("init ctrl");
    assert!(ctrl.confirmed_stream().is_none());
    let (init_cfg, init_fid) = ctrl.take_pending_stream_start().expect("initial start");
    assert_eq!(init_cfg.stream_id.get(), 1);
    assert_eq!(init_cfg.config_revision, 1);
    assert_eq!(init_fid.get(), 1);
    assert!(ctrl.confirm_stream_ready(StreamReady {
        sequence: Sequence::new(1),
        stream_id: StreamId::new(1).unwrap(),
        config_revision: 1,
    }));
    assert_eq!(
        ctrl.confirmed_stream(),
        Some((StreamId::new(1).unwrap(), 1))
    );

    let (cfg2, start2, fb2) = ctrl
        .request_reconfigure(1280, 720, 90_000, 14_000_000, FrameId::new(42), false)
        .expect("reconfigure");
    assert_eq!(cfg2.stream_id.get(), 2);
    assert_eq!(cfg2.config_revision, 2);
    assert_eq!(start2.stream_id.get(), 2);
    assert_eq!(start2.config_revision, 2);
    assert_eq!(start2.configuration.stream.width_pixels(), 2560);
    assert_eq!(start2.configuration.stream.height_pixels(), 720);
    assert_eq!(fb2.recommended_eye_width, 1280);
    assert_eq!(fb2.recommended_eye_height, 720);
    assert_eq!(ctrl.session_id(), sid);

    // Prior confirmed revision remains active until matching StreamReady is processed.
    assert!(!ctrl.confirm_stream_ready(StreamReady {
        sequence: Sequence::new(1),
        stream_id: StreamId::new(1).unwrap(),
        config_revision: 1,
    }));
    assert_eq!(
        ctrl.confirmed_stream(),
        Some((StreamId::new(1).unwrap(), 1))
    );
    assert!(ctrl.confirm_stream_ready(StreamReady {
        sequence: Sequence::new(2),
        stream_id: StreamId::new(2).unwrap(),
        config_revision: 2,
    }));
    assert_eq!(
        ctrl.confirmed_stream(),
        Some((StreamId::new(2).unwrap(), 2))
    );
}

#[test]
fn frame_host_requires_0700_dir_and_live_reconfigure_updates_vaapi_and_client_feedback() {
    let bad = TempDir::new("snailxr_fh_bad", 0o755);
    let pose_slot = Arc::new(LatestPoseInputSlot::default());
    let mailbox = LiveVideoMailbox::default();
    let ctrl =
        DynamicStreamController::new_preconfirmed(SessionId::new(9), 640, 360, 90_000, 8_000_000)
            .unwrap();
    assert!(FrameIpcHostService::start(
        FrameHostConfig {
            frame_socket: bad.0.join("frame.sock"),
            render_node: PathBuf::from("/dev/dri/renderD128"),
            initial_eye_width: 640,
            initial_eye_height: 360,
            refresh_millihz: 90_000,
            bitrate_bps: 8_000_000,
            codec: CodecId::AVC,
            min_send_lead_ms: 8,
            standalone_preconfirmed: true,
            auto_drs: false,
            resample_quality: ResampleQuality::Lanczos2Cas,
            auto_drs_min_scale_mille: 500,
            auto_drs_max_scale_mille: 1_000,
            desktop: None,
            streamers: None,
        },
        pose_slot.clone(),
        mailbox.clone(),
        ctrl.clone(),
    )
    .is_err());

    let priv_dir = TempDir::new("snailxr_fh_ok", 0o700);
    let frame_sock = priv_dir.0.join("frame.sock");
    let host = FrameIpcHostService::start(
        FrameHostConfig {
            frame_socket: frame_sock.clone(),
            render_node: PathBuf::from("/dev/dri/renderD128"),
            initial_eye_width: 640,
            initial_eye_height: 360,
            refresh_millihz: 90_000,
            bitrate_bps: 8_000_000,
            codec: CodecId::AVC,
            min_send_lead_ms: 8,
            standalone_preconfirmed: true,
            auto_drs: true,
            resample_quality: ResampleQuality::Lanczos2Cas,
            auto_drs_min_scale_mille: 500,
            auto_drs_max_scale_mille: 1_000,
            desktop: None,
            streamers: None,
        },
        pose_slot,
        mailbox,
        ctrl.clone(),
    )
    .expect("start FrameIpcHostService on VA-API node");

    let client = FrameIpcClient::connect_timeout(&frame_sock, Duration::from_secs(1))
        .expect("connect FrameIpcClient");
    let _ = client.set_nonblocking(false);
    let fb1 = client
        .recv_feedback()
        .expect("recv initial feedback")
        .unwrap();
    assert_eq!(fb1.config_revision, 1);
    let deadline = Instant::now() + Duration::from_secs(2);
    while host.active_client_pid() != Some(std::process::id()) {
        assert!(Instant::now() < deadline, "the client's process is unknown");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(fb1.recommended_eye_width, 640);
    assert_eq!(fb1.recommended_eye_height, 360);

    let start2 = host
        .reconfigure(1280, 720, 90_000, 12_000_000)
        .expect("live reconfigure 1280x720");
    assert_eq!(start2.stream_id.get(), 2);
    assert_eq!(start2.config_revision, 2);
    let fb2 = client.recv_feedback().expect("recv feedback 2").unwrap();
    assert_eq!(fb2.config_revision, 2);
    assert_eq!(fb2.recommended_eye_width, 1280);
    assert_eq!(fb2.recommended_eye_height, 720);

    // Level 2 manual DRS scale keeps config_revision=2 intact while scaling render target + CAS.
    let drs_fb = host
        .set_drs_control(None, Some(700))
        .expect("apply 700‰ manual DRS scale");
    assert_eq!(drs_fb.config_revision, 2);
    assert_eq!(drs_fb.recommended_eye_width, 896);
    assert_eq!(drs_fb.recommended_eye_height, 504);
    assert_eq!(drs_fb.sharpness_mille, 450);
    assert_eq!(drs_fb.mip_lod_bias_mille, -390);
    let fb_drs_wire = client.recv_feedback().expect("recv DRS feedback").unwrap();
    assert_eq!(fb_drs_wire, drs_fb);

    let start3 = host
        .reconfigure(960, 540, 90_000, 10_000_000)
        .expect("live reconfigure 960x540");
    assert_eq!(start3.stream_id.get(), 3);
    assert_eq!(start3.config_revision, 3);
    let fb3 = client.recv_feedback().expect("recv feedback 3").unwrap();
    assert_eq!(fb3.config_revision, 3);
    assert_eq!(fb3.recommended_eye_width, 960);
    assert_eq!(fb3.recommended_eye_height, 540);
    assert_eq!(fb3.sharpness_mille, 0);

    // Narrowing the DRS bounds below 100 % leaves a manual (paused) scale
    // alone, since the manual scale is independent of them; a subsequent
    // stream reconfigure starts at the clamped ceiling (750‰).
    let bounds_fb = host
        .set_drs_bounds(600, 750)
        .expect("set DRS bounds 600..750‰");
    assert_eq!(bounds_fb.recommended_eye_width, 960);
    assert_eq!(bounds_fb.recommended_eye_height, 540);
    assert_eq!(
        client
            .recv_feedback()
            .expect("recv bounds feedback")
            .unwrap(),
        bounds_fb
    );
    let resample_fb = host
        .set_resample_quality(ResampleQuality::BilinearCas)
        .expect("set resample quality");
    assert_eq!(
        client
            .recv_feedback()
            .expect("recv resample feedback")
            .unwrap(),
        resample_fb
    );
    let start4 = host
        .reconfigure(640, 360, 90_000, 8_000_000)
        .expect("live reconfigure 640x360 with 600..750‰ bounds");
    assert_eq!(start4.config_revision, 4);
    let fb4 = client.recv_feedback().expect("recv feedback 4").unwrap();
    assert_eq!(fb4.config_revision, 4);
    assert_eq!(fb4.recommended_eye_width, 480);
    assert_eq!(fb4.recommended_eye_height, 264);

    drop(client);
    let rep = host.shutdown().expect("shutdown host");
    assert_eq!(rep.reconfigurations, 3);
    assert!(!frame_sock.exists());
}

#[test]
fn drs_sample_filter_ignores_startup_warmup_and_loading_stalls_then_enforces_700_floor() {
    let mut drs_cfg = AutoDrsConfig::for_refresh_rate_millihz(72_000).unwrap();
    drs_cfg.min_scale = RenderScaleMille::new(700).unwrap();
    let mut ctrl = AutoDrsController::new(drs_cfg).unwrap();
    let mut filter = DrsSampleFilter::for_refresh_rate_millihz(72_000);
    let budget_ns = drs_cfg.frame_budget_ns;

    // 3s startup warmup at 72 Hz = 216 overloaded/loading frames must not downscale.
    for _ in 0..216 {
        let sample = DrsBudgetSample::new(budget_ns * 2, true);
        if filter.accept(&mut ctrl, sample, sample.work_ns, Some(budget_ns)) {
            let _ = ctrl.observe(sample);
        }
    }
    assert_eq!(ctrl.current_scale().get(), 1_000);

    // One overload window, followed by a loading stall, discards streaks.
    for _ in 0..drs_cfg.window_frames {
        let sample = DrsBudgetSample::new((budget_ns * 95) / 100, false);
        assert!(filter.accept(&mut ctrl, sample, sample.work_ns, Some(budget_ns)));
        let _ = ctrl.observe(sample);
    }
    let stall = DrsBudgetSample::new(budget_ns * 4, true);
    assert!(!filter.accept(&mut ctrl, stall, stall.work_ns, Some(200_000_000)));
    for _ in 0..drs_cfg.window_frames {
        let sample = DrsBudgetSample::new((budget_ns * 95) / 100, false);
        assert!(!filter.accept(&mut ctrl, sample, sample.work_ns, Some(budget_ns)));
    }
    assert_eq!(ctrl.current_scale().get(), 1_000);

    // Sustained genuine GPU saturation after settle steps down 1000 -> 850 -> 700 and holds
    // at 700‰, also when every frame takes several refreshes (a GPU capped at 64 W).
    for _ in 0..(drs_cfg.window_frames * 20) {
        let sample = DrsBudgetSample::new(budget_ns * 5, true);
        if filter.accept(&mut ctrl, sample, sample.work_ns, Some(budget_ns * 5)) {
            let _ = ctrl.observe(sample);
        }
    }
    assert_eq!(ctrl.current_scale().get(), 700);
}

#[test]
fn drs_sample_filter_classifies_locked_half_stalls_using_raw_work_ns() {
    let drs_cfg = AutoDrsConfig::for_refresh_rate_millihz(72_000).unwrap();
    let mut ctrl = AutoDrsController::new(drs_cfg).unwrap();
    let mut filter = DrsSampleFilter::for_refresh_rate_millihz(72_000);
    let budget_ns = drs_cfg.frame_budget_ns;

    for _ in 0..216 {
        let sample = DrsBudgetSample::new(budget_ns / 2, false);
        let _ = filter.accept(&mut ctrl, sample, sample.work_ns, Some(budget_ns));
    }

    // In locked_half, raw_work_ns = 180 ms exceeds STALL_GAP_NS (150 ms) even though
    // drs_work_ns = 90 ms is below STALL_GAP_NS. With inter_frame_gap_ns = None,
    // DrsSampleFilter must still treat it as a stall like SswPacing.
    let raw_work_ns = 180_000_000;
    let halved_sample = DrsBudgetSample::new(raw_work_ns / 2, true);
    assert!(!filter.accept(&mut ctrl, halved_sample, raw_work_ns, None));
}

#[test]
fn manual_scale_spans_20_to_150_percent_outside_the_auto_drs_bounds() {
    let mut drs = HostDrsState::new(&FrameHostConfig {
        frame_socket: PathBuf::from("/tmp/unused.sock"),
        render_node: PathBuf::from("/dev/dri/renderD128"),
        initial_eye_width: 1_600,
        initial_eye_height: 1_792,
        refresh_millihz: 72_000,
        bitrate_bps: 70_000_000,
        codec: CodecId::HEVC,
        min_send_lead_ms: 4,
        standalone_preconfirmed: true,
        auto_drs: true,
        resample_quality: ResampleQuality::Lanczos2Cas,
        auto_drs_min_scale_mille: 700,
        auto_drs_max_scale_mille: 1_000,
        desktop: None,
        streamers: None,
    })
    .expect("init HostDrsState");
    let stream_ctrl =
        DynamicStreamController::new(SessionId::new(1), 1_600, 1_792, 72_000, 70_000_000)
            .expect("DynamicStreamController");

    // Extremes are accepted although Auto-DRS is bounded to 700..1000‰.
    for raw in [200_u16, 450, 1_250, 1_500] {
        let (scale, _) = drs.set_manual_scale(raw).expect("manual scale");
        assert_eq!(scale.get(), raw);
        assert!(drs.controller.is_paused());
        assert_eq!(drs.controller.current_scale().get(), raw);
    }
    assert!(drs.set_manual_scale(199).is_err());
    assert!(drs.set_manual_scale(1_501).is_err());
    assert_eq!(
        drs.controller.current_scale().get(),
        1_500,
        "failed set keeps it"
    );

    // The low sampling recommendation saturates instead of overflowing.
    let (_, rec) = drs.set_manual_scale(200).expect("20 %");
    assert_eq!(rec.filter, SamplingFilter::EdgeAdaptiveCas);
    assert_eq!(rec.sharpness_mille, 800);
    assert_eq!(rec.mip_lod_bias_mille, -650);

    // A mode-switch rebase keeps the out-of-bounds manual scale.
    drs.rebase(1_600, 1_792, 72_000, false, &stream_ctrl)
        .expect("rebase");
    assert_eq!(drs.controller.current_scale().get(), 200);

    // Changing the Auto-DRS bounds does not touch a paused manual scale.
    drs.set_bounds(800, 900).expect("bounds");
    assert_eq!(drs.controller.current_scale().get(), 200);
    assert!(drs.controller.is_paused());

    // Auto-DRS goes back inside its own bounds, and disabling it
    // restores the manual 20 %.
    let (auto_scale, _) = drs.set_auto_enabled(true).expect("auto");
    assert_eq!(auto_scale.get(), 800, "clamped into the Auto-DRS bounds");
    assert!(!drs.controller.is_paused());
    let config = drs.controller.config();
    assert_eq!((config.min_scale.get(), config.max_scale.get()), (800, 900));
    let (restored, _) = drs.set_auto_enabled(false).expect("manual again");
    assert_eq!(restored.get(), 200);
    assert_eq!(drs.controller.current_scale().get(), 200);

    // A stream reconfigure resets to 100 % clamped into the bounds.
    drs.rebase(1_824, 2_048, 90_000, true, &stream_ctrl)
        .expect("reconfigure rebase");
    assert_eq!(drs.controller.current_scale().get(), 900);
}

#[test]
fn disabling_auto_drs_restores_target_scale_and_preserves_manual_scale_on_rebase() {
    let mut drs = HostDrsState::new(&FrameHostConfig {
        frame_socket: PathBuf::from("/tmp/unused.sock"),
        render_node: PathBuf::from("/dev/dri/renderD128"),
        initial_eye_width: 1_600,
        initial_eye_height: 1_792,
        refresh_millihz: 72_000,
        bitrate_bps: 70_000_000,
        codec: CodecId::HEVC,
        min_send_lead_ms: 4,
        standalone_preconfirmed: true,
        auto_drs: true,
        resample_quality: ResampleQuality::Lanczos2Cas,
        auto_drs_min_scale_mille: 700,
        auto_drs_max_scale_mille: 1_000,
        desktop: None,
        streamers: None,
    })
    .expect("init HostDrsState");

    let cfg = drs.controller.config();
    let budget_ns = cfg.frame_budget_ns;
    // Drive Auto-DRS down to the 700‰ floor under sustained overload.
    for _ in 0..(cfg.window_frames * 20) {
        let sample = DrsBudgetSample::new((budget_ns * 105) / 100, false);
        if drs
            .sample_filter
            .accept(&mut drs.controller, sample, sample.work_ns, Some(budget_ns))
        {
            let _ = drs.controller.observe(sample);
        }
    }
    assert_eq!(drs.controller.current_scale().get(), 700);

    // Turning Auto-DRS off must immediately restore the 1000‰ target scale and Bypass filter.
    let (scale, rec) = drs.set_auto_enabled(false).expect("disable Auto-DRS");
    assert!(drs.controller.is_paused());
    assert_eq!(scale.get(), 1_000);
    assert_eq!(drs.controller.current_scale().get(), 1_000);
    assert_eq!(rec.filter, SamplingFilter::Bypass);
    assert_eq!(rec.sharpness_mille, 0);

    let stream_ctrl =
        DynamicStreamController::new(SessionId::new(1), 1_600, 1_792, 72_000, 70_000_000)
            .expect("DynamicStreamController");

    // While paused, setting a manual 850‰ scale persists across a mode-switch rebase
    // (reset_manual_scale = false), while an explicit stream reconfigure resets to 1000‰.
    let (manual, _) = drs.set_manual_scale(850).expect("set manual 850‰");
    assert_eq!(manual.get(), 850);
    drs.rebase(1_600, 1_792, 72_000, false, &stream_ctrl)
        .expect("mode-switch rebase");
    assert!(drs.controller.is_paused());
    assert_eq!(drs.controller.current_scale().get(), 850);

    // Re-enabling Auto-DRS and then disabling it restores the 850‰ user target.
    let _ = drs.set_auto_enabled(true).expect("re-enable Auto-DRS");
    for _ in 0..(cfg.window_frames * 20) {
        let sample = DrsBudgetSample::new((budget_ns * 105) / 100, false);
        if drs
            .sample_filter
            .accept(&mut drs.controller, sample, sample.work_ns, Some(budget_ns))
        {
            let _ = drs.controller.observe(sample);
        }
    }
    assert_eq!(drs.controller.current_scale().get(), 700);
    let (restored, _) = drs.set_auto_enabled(false).expect("disable Auto-DRS again");
    assert_eq!(restored.get(), 850);

    // Explicit stream reconfigure resets target scale back to 1000‰.
    drs.rebase(1_824, 2_048, 90_000, true, &stream_ctrl)
        .expect("reconfigure rebase");
    assert_eq!(drs.controller.current_scale().get(), 1_000);
}

#[test]
fn overlay_transform_composition_resolves_head_controller_and_stage_spaces() {
    let mut hmd = Pose::IDENTITY;
    hmd.position = [0.5, 1.7, -0.2];
    let mut ctrls = [TouchPlusControllerState::DISCONNECTED; 2];
    ctrls[0].connected = true;
    ctrls[0].sample.pose.position = [-0.2, 1.1, -0.4];

    let head_msg = OverlayLayerMsg {
        slot: 0,
        visible: true,
        transform_mode: OVERLAY_TRANSFORM_HEAD_RELATIVE,
        image_id: 1,
        sort_order: 1,
        width_meters: 2.0,
        color_rgba: [1.0; 4],
        uv_bounds: [0.0, 0.0, 1.0, 1.0],
        position: [0.0, 0.0, -1.5],
        orientation: [0.0, 0.0, 0.0, 1.0],
        texel_aspect: 0.5,
        flags: 0,
    };
    let qh = resolve_overlay_quad(&head_msg, &hmd, &ctrls);
    assert_eq!(qh.center, [0.5, 1.7, -1.7]);
    assert!((qh.u_axis[0] - 1.0).abs() < 1e-5); // half_w = 1.0 -> inv = 1.0
    assert!((qh.v_axis[1] - 2.0).abs() < 1e-5); // half_h = 0.5 -> inv = 2.0

    let seated_msg = OverlayLayerMsg {
        transform_mode: OVERLAY_TRANSFORM_ABSOLUTE_SEATED,
        position: [0.0, 0.0, -1.0],
        ..head_msg
    };
    let qs = resolve_overlay_quad(&seated_msg, &hmd, &ctrls);
    assert_eq!(qs.center, [0.0, 1.6, -1.0]);

    let ctrl_msg = OverlayLayerMsg {
        transform_mode: OVERLAY_TRANSFORM_LEFT_CONTROLLER,
        position: [0.0, 0.1, 0.0],
        ..head_msg
    };
    let qc = resolve_overlay_quad(&ctrl_msg, &hmd, &ctrls);
    assert_eq!(qc.center, [-0.2, 1.2, -0.4]);
}

/// A fresh head pose, 70 ms before its display time.
fn test_head_pose(sequence: u32) -> PoseUpdate {
    let now_pc = SystemMonotonicClock.now().unwrap();
    let headset = |ns| TimestampNs::new(snail_core::ClockDomain::Headset, ns);
    PoseUpdate {
        source: snail_local_ipc::PoseSource::QuestM6,
        source_space_id: 1,
        session_id: SessionId::new(1),
        sequence,
        reference_space_generation: snail_core::ReferenceSpaceGeneration::INITIAL,
        clock_mapping_revision: 1,
        spatial_transform_revision: 1,
        observed_at_headset: headset(10_000_000),
        pose_time_headset: headset(10_000_000),
        target_display_time_headset: headset(80_000_000),
        received_at_pc: now_pc,
        observed_at_pc: now_pc,
        pose_time_pc: now_pc,
        target_display_time_pc: TimestampNs::new(
            snail_core::ClockDomain::Pc,
            now_pc.as_nanos() + 70_000_000,
        ),
        mapping_uncertainty: snail_core::DurationNs::new(100_000),
        head: snail_core::PoseSample {
            pose: Pose {
                position: [0.0, 1.6, 0.0],
                ..Pose::IDENTITY
            },
            validity: snail_core::PoseValidity {
                position: snail_core::PoseComponentState::Tracked,
                orientation: snail_core::PoseComponentState::Tracked,
                linear_velocity_valid: false,
                angular_velocity_valid: false,
            },
            predicted: false,
        },
    }
}

/// A stand-in for `snail-capture`: one 640x360 monitor (CRTC 42, 60 Hz)
/// whose linear buffer it registers on `Start` and then shows every
/// 20 ms. Returns every request it received.
fn fake_capture_helper(
    listener: snail_local_ipc::CaptureListener,
) -> thread::JoinHandle<Vec<snail_local_ipc::CaptureRequest>> {
    use snail_local_ipc::{
        BufferInfo, BufferKind, CaptureEvent, CaptureFrame, CaptureRequest, OutputInfo,
    };
    thread::spawn(move || {
        let gpu = snail_gpu::GpuDevice::create_external().unwrap();
        let pixels: Vec<u8> = (0..640 * 360).flat_map(|_| [30_u8, 160, 90, 255]).collect();
        let buffer =
            snail_gpu::ExportedDmaBufRgba::create_and_upload(&gpu, 640, 360, &pixels).unwrap();
        assert!(listener.poll_readable(5_000), "frame host never connected");
        let conn = listener.accept().unwrap();
        let mut requests = Vec::new();
        let mut capturing = false;
        let mut sequence = 0_u64;
        // Sends fail once the frame host has gone; the requests it queued
        // before are still read, so the log is complete.
        let send = |event: &CaptureEvent| {
            let _ = conn.send(event);
        };
        loop {
            match conn.recv_request(true) {
                Ok(Some(request)) => {
                    requests.push(request);
                    match request {
                        CaptureRequest::ListOutputs => {
                            let info = OutputInfo {
                                crtc_id: 42,
                                name: "DP-1".into(),
                                active: true,
                                width: 640,
                                height: 360,
                                refresh_millihz: 60_000,
                            };
                            send(&CaptureEvent::Output {
                                index: 0,
                                count: 1,
                                info,
                            });
                            send(&CaptureEvent::OutputsDone { count: 1 });
                        }
                        CaptureRequest::Start { .. } => {
                            let (msg, fd) = buffer.export_dmabuf(1).unwrap();
                            let info = BufferInfo {
                                buffer_id: 1,
                                kind: BufferKind::Frame,
                                width: 640,
                                height: 360,
                                drm_format: u32::from_le_bytes(*b"AB24"),
                                modifier: 0,
                                plane_count: 1,
                                offsets: msg.offsets,
                                pitches: msg.strides,
                                size: msg.mem_size,
                            };
                            send(&CaptureEvent::Register { info, fd });
                            capturing = true;
                        }
                        CaptureRequest::Stop => capturing = false,
                    }
                }
                // Read every queued request before pacing the next frame.
                Ok(None) => return requests,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(_) => return requests,
            }
            if conn.poll_readable(0) {
                continue;
            }
            if capturing {
                sequence += 1;
                let frame = CaptureFrame {
                    sequence,
                    crtc_id: 42,
                    buffer_id: 1,
                    vblank_ns: sequence * 16_666_667,
                    skipped_vblanks: 0,
                    source: [0, 0, 640, 360],
                    cursor_buffer_id: 0,
                    cursor_position: [0, 0],
                    hidden_overlays: 0,
                    flags: snail_local_ipc::FRAME_FLAG_CONTENT_CHANGED,
                };
                send(&CaptureEvent::Frame(frame));
            }
            thread::sleep(Duration::from_millis(20));
        }
    })
}

#[test]
fn without_a_vr_app_a_desktop_session_streams_the_captured_monitor() {
    let render_node = PathBuf::from("/dev/dri/renderD128");
    if !render_node.exists() || snail_gpu::GpuDevice::create_external().is_err() {
        return;
    }
    let dir = TempDir::new("snailxr_desktop", 0o700);
    let capture_socket = dir.0.join("capture.sock");
    let helper =
        fake_capture_helper(snail_local_ipc::CaptureListener::bind(&capture_socket).unwrap());
    let link = Arc::new(DesktopLink::default());
    let pose_slot = Arc::new(LatestPoseInputSlot::default());
    let mailbox = LiveVideoMailbox::default();
    assert!(mailbox.activate_spatial_revision(1));
    let ctrl =
        DynamicStreamController::new_preconfirmed(SessionId::new(1), 320, 240, 90_000, 4_000_000)
            .unwrap();
    let frame_socket = dir.0.join("frame.sock");
    let host = FrameIpcHostService::start(
        FrameHostConfig {
            frame_socket: frame_socket.clone(),
            render_node,
            initial_eye_width: 320,
            initial_eye_height: 240,
            refresh_millihz: 90_000,
            bitrate_bps: 4_000_000,
            codec: CodecId::AVC,
            min_send_lead_ms: 10,
            standalone_preconfirmed: true,
            auto_drs: false,
            resample_quality: ResampleQuality::BilinearCas,
            auto_drs_min_scale_mille: 700,
            auto_drs_max_scale_mille: 1_000,
            desktop: Some(DesktopHostConfig {
                capture_socket,
                link: Arc::clone(&link),
                vr_disconnect_grace: Duration::from_millis(40),
                dashboard_socket: None,
                dashboard_hub: None,
            }),
            streamers: None,
        },
        pose_slot.clone(),
        mailbox.clone(),
        Arc::clone(&ctrl),
    )
    .unwrap();
    let wait_for = |what: &str, done: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            thread::sleep(Duration::from_millis(10));
        }
    };

    // The monitor is listed, but a headset without DESKTOP_V1 keeps
    // the immersive stream.
    wait_for("the source list", &|| link.listing_since(0).is_some());
    let listing = link.listing_since(0).unwrap();
    assert_eq!(listing.sources.len(), 1);
    assert_eq!(listing.sources[0].name, "DP-1");
    assert_eq!(listing.active, Some(42));
    thread::sleep(Duration::from_millis(100));
    assert_eq!(ctrl.active_config().content, StreamContent::Immersive);

    // A desktop session: mono 640x360 at the monitor's 60 Hz.
    link.set_session_desktop(true);
    wait_for("the desktop stream", &|| {
        ctrl.active_config().content == StreamContent::Desktop { source_id: 42 }
    });
    let active = ctrl.active_config();
    assert_eq!((active.eye_width * 2, active.eye_height), (640, 360));
    assert_eq!(active.refresh_millihz, 60_000);
    assert_eq!(
        active.protocol_configuration().unwrap().view_layout,
        ViewLayout::Mono
    );
    let sequence = std::sync::atomic::AtomicU32::new(1);
    wait_for("a published desktop frame", &|| {
        let next = sequence.fetch_add(1, Ordering::Relaxed);
        pose_slot.try_publish_head(test_head_pose(next)).ok();
        host.report().published_frames > 0
    });
    assert!(link.in_desktop());
    let frame = mailbox.try_take().expect("desktop frame in the mailbox");
    assert_eq!(frame.metadata.config_revision, active.config_revision);

    // A VR app connects: its stream replaces the desktop, and the desktop
    // comes back when it leaves.
    let game = FrameIpcClient::connect_timeout(&frame_socket, Duration::from_secs(1)).unwrap();
    wait_for("the game's stream", &|| {
        ctrl.active_config().content == StreamContent::Immersive
    });
    assert_eq!(ctrl.active_config().eye_width, 320);
    drop(game);
    wait_for("the desktop again", &|| {
        ctrl.active_config().content == StreamContent::Desktop { source_id: 42 }
    });

    // Changing the immersive settings meanwhile is kept for later without
    // restarting the desktop stream.
    let start = host
        .reconfigure_with_codec(400, 300, 72_000, 6_000_000, CodecPreference::Auto)
        .unwrap();
    assert!(start.is_none());
    assert_eq!(
        ctrl.active_config().content,
        StreamContent::Desktop { source_id: 42 }
    );
    assert_eq!(ctrl.active_config().refresh_millihz, 60_000);

    // The session ends: back to the immersive stream it asked for.
    link.set_session_desktop(false);
    wait_for("the immersive stream", &|| {
        ctrl.active_config().content == StreamContent::Immersive
    });
    let active = ctrl.active_config();
    assert_eq!((active.eye_width, active.eye_height), (400, 300));
    assert_eq!(active.refresh_millihz, 72_000);
    assert!(!link.in_desktop());

    let report = host.shutdown().unwrap();
    assert!(report.desktop_frames >= 1);
    assert_eq!(report.desktop_switches, 4);
    assert_eq!(report.encode_errors, 0);
    let requests = helper.join().unwrap();
    use snail_local_ipc::CaptureRequest;
    assert_eq!(requests.first(), Some(&CaptureRequest::ListOutputs));
    let starts = requests
        .iter()
        .filter(|request| {
            **request
                == CaptureRequest::Start {
                    crtc_id: 42,
                    max_fps: 60,
                }
        })
        .count();
    assert_eq!(
        starts, 2,
        "capture stops for the game and resumes: {requests:?}"
    );
    assert_eq!(requests.last(), Some(&CaptureRequest::Stop));
}

#[test]
fn brief_vr_session_reconnect_stays_immersive_without_flashing_desktop() {
    let render_node = PathBuf::from("/dev/dri/renderD128");
    if !render_node.exists() || snail_gpu::GpuDevice::create_external().is_err() {
        return;
    }
    let dir = TempDir::new("snailxr_vr_grace", 0o700);
    let capture_socket = dir.0.join("capture.sock");
    let helper =
        fake_capture_helper(snail_local_ipc::CaptureListener::bind(&capture_socket).unwrap());
    let link = Arc::new(DesktopLink::default());
    let pose_slot = Arc::new(LatestPoseInputSlot::default());
    let mailbox = LiveVideoMailbox::default();
    assert!(mailbox.activate_spatial_revision(1));
    let ctrl =
        DynamicStreamController::new_preconfirmed(SessionId::new(1), 320, 240, 90_000, 4_000_000)
            .unwrap();
    let frame_socket = dir.0.join("frame.sock");
    let host = FrameIpcHostService::start(
        FrameHostConfig {
            frame_socket: frame_socket.clone(),
            render_node,
            initial_eye_width: 320,
            initial_eye_height: 240,
            refresh_millihz: 90_000,
            bitrate_bps: 4_000_000,
            codec: CodecId::AVC,
            min_send_lead_ms: 10,
            standalone_preconfirmed: true,
            auto_drs: false,
            resample_quality: ResampleQuality::BilinearCas,
            auto_drs_min_scale_mille: 700,
            auto_drs_max_scale_mille: 1_000,
            desktop: Some(DesktopHostConfig {
                capture_socket,
                link: Arc::clone(&link),
                vr_disconnect_grace: Duration::from_millis(350),
                dashboard_socket: None,
                dashboard_hub: None,
            }),
            streamers: None,
        },
        pose_slot.clone(),
        mailbox.clone(),
        Arc::clone(&ctrl),
    )
    .unwrap();
    let wait_for = |what: &str, done: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            thread::sleep(Duration::from_millis(5));
        }
    };

    // Initial connection with no VR app enters desktop immediately.
    link.set_session_desktop(true);
    wait_for("initial desktop", &|| {
        ctrl.active_config().content == StreamContent::Desktop { source_id: 42 }
    });

    // VR app connects -> switches to immersive.
    let game1 = FrameIpcClient::connect_timeout(&frame_socket, Duration::from_secs(1)).unwrap();
    wait_for("immersive mode", &|| {
        ctrl.active_config().content == StreamContent::Immersive
    });
    let switches_before_handoff = host.report().desktop_switches;

    // Brief disconnect + reconnect (e.g. Roblox recreating VkDevice/XrSession
    // on experience join) MUST NOT flash back to desktop mode.
    drop(game1);
    thread::sleep(Duration::from_millis(60));
    assert_eq!(ctrl.active_config().content, StreamContent::Immersive);
    let game2 = FrameIpcClient::connect_timeout(&frame_socket, Duration::from_secs(1)).unwrap();
    wait_for("second VR connection", &|| host.report().connections >= 2);
    thread::sleep(Duration::from_millis(120));
    assert_eq!(ctrl.active_config().content, StreamContent::Immersive);
    assert_eq!(host.report().desktop_switches, switches_before_handoff);

    // Real exit (staying disconnected past grace) returns cleanly to desktop.
    drop(game2);
    wait_for("desktop after grace expires", &|| {
        ctrl.active_config().content == StreamContent::Desktop { source_id: 42 }
    });
    assert_eq!(host.report().desktop_switches, switches_before_handoff + 1);

    let _ = host.shutdown().unwrap();
    let _ = helper.join().unwrap();
}

#[test]
fn the_desktop_layer_waits_ready_and_each_opening_starts_from_a_fresh_keyframe() {
    use snail_local_ipc::CaptureRequest;
    let render_node = PathBuf::from("/dev/dri/renderD128");
    if !render_node.exists() || snail_gpu::GpuDevice::create_external().is_err() {
        return;
    }
    let dir = TempDir::new("snailxr_warm_layer", 0o700);
    let capture_socket = dir.0.join("capture.sock");
    let helper =
        fake_capture_helper(snail_local_ipc::CaptureListener::bind(&capture_socket).unwrap());
    let link = Arc::new(DesktopLink::default());
    let pose_slot = Arc::new(LatestPoseInputSlot::default());
    let mailbox = LiveVideoMailbox::default();
    assert!(mailbox.activate_spatial_revision(1));
    let ctrl =
        DynamicStreamController::new_preconfirmed(SessionId::new(1), 320, 240, 90_000, 4_000_000)
            .unwrap();
    let frame_socket = dir.0.join("frame.sock");
    let host = FrameIpcHostService::start(
        FrameHostConfig {
            frame_socket: frame_socket.clone(),
            render_node,
            initial_eye_width: 320,
            initial_eye_height: 240,
            refresh_millihz: 90_000,
            bitrate_bps: 4_000_000,
            codec: CodecId::AVC,
            min_send_lead_ms: 10,
            standalone_preconfirmed: true,
            auto_drs: false,
            resample_quality: ResampleQuality::BilinearCas,
            auto_drs_min_scale_mille: 700,
            auto_drs_max_scale_mille: 1_000,
            desktop: Some(DesktopHostConfig {
                capture_socket,
                link: Arc::clone(&link),
                vr_disconnect_grace: Duration::from_millis(40),
                dashboard_socket: None,
                dashboard_hub: None,
            }),
            streamers: None,
        },
        pose_slot.clone(),
        mailbox.clone(),
        Arc::clone(&ctrl),
    )
    .unwrap();
    let sequence = std::sync::atomic::AtomicU32::new(1);
    let wait_for = |what: &str, done: &mut dyn FnMut() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            let next = sequence.fetch_add(1, Ordering::Relaxed);
            pose_slot.try_publish_head(test_head_pose(next)).ok();
            thread::sleep(Duration::from_millis(5));
        }
    };

    let game = FrameIpcClient::connect_timeout(&frame_socket, Duration::from_secs(1)).unwrap();
    wait_for("the game", &mut || host.report().connections > 0);
    link.set_session_desktop(true);
    link.set_session_layer(true);
    // Nobody opened the desktop: the encoder gets ready, nothing is shown.
    wait_for("the layer stream", &mut || link.layer().is_some());
    let config = link.layer().unwrap();
    assert!(link.layer_frames().take().is_none());

    let overlay = |visible| crate::desktop::DesktopOverlayState {
        visible,
        ..Default::default()
    };
    let mut last_id = 0;
    for opening in 1..=3 {
        link.set_overlay(overlay(true));
        let mut first = None;
        wait_for("a layer frame", &mut || {
            first = link.layer_frames().take();
            first.is_some()
        });
        let first = first.unwrap();
        assert!(
            first.metadata.flags.contains(FrameFlags::KEYFRAME),
            "opening {opening} starts with a keyframe"
        );
        assert_eq!(first.stream_id, config.stream_id);
        assert!(first.metadata.frame_id.get() > last_id);
        link.set_overlay(overlay(false));
        thread::sleep(Duration::from_millis(60));
        if let Some(late) = link.layer_frames().take() {
            last_id = late.metadata.frame_id.get();
        }
        thread::sleep(Duration::from_millis(100));
        assert!(
            link.layer_frames().take().is_none(),
            "a hidden desktop sends nothing"
        );
        assert_eq!(link.layer(), Some(config), "the stream outlives {opening}");
    }
    drop(game);
    wait_for("the layer to close with the game", &mut || {
        link.layer().is_none()
    });

    link.set_session_desktop(false);
    host.shutdown().unwrap();
    let requests = helper.join().unwrap();
    // The desktop stream that follows the game runs at the monitor's own
    // rate too, so only the openings are counted: those before the close.
    let starts = requests
        .iter()
        .filter(|request| matches!(request, CaptureRequest::Start { .. }))
        .count();
    assert!(
        (3..=4).contains(&starts),
        "one capture start per opening, never two: {requests:?}"
    );
}

#[test]
fn host_service_renders_idle_fade_skybox_and_overlay_without_scene_submit() {
    let render_node = PathBuf::from("/dev/dri/renderD128");
    if !render_node.exists() || snail_gpu::GpuDevice::create_external().is_err() {
        return;
    }
    let dir = TempDir::new("snailxr_idle_ov", 0o700);
    let frame_sock = dir.0.join("frame.sock");
    let pose_slot = Arc::new(LatestPoseInputSlot::default());
    let mailbox = LiveVideoMailbox::default();
    assert!(mailbox.activate_spatial_revision(1));
    let cfg = FrameHostConfig {
        frame_socket: frame_sock.clone(),
        render_node,
        initial_eye_width: 320,
        initial_eye_height: 240,
        refresh_millihz: 90_000,
        bitrate_bps: 4_000_000,
        codec: CodecId::AVC,
        auto_drs: false,
        auto_drs_min_scale_mille: 700,
        auto_drs_max_scale_mille: 1_000,
        desktop: None,
        min_send_lead_ms: 10,
        resample_quality: ResampleQuality::BilinearCas,
        standalone_preconfirmed: true,
        streamers: None,
    };
    let ctrl =
        DynamicStreamController::new_preconfirmed(SessionId::new(1), 320, 240, 90_000, 4_000_000)
            .unwrap();
    let host = FrameIpcHostService::start(cfg, pose_slot.clone(), mailbox.clone(), ctrl)
        .expect("start FrameIpcHostService");

    let now_pc = SystemMonotonicClock.now().unwrap();
    let head = PoseUpdate {
        source: snail_local_ipc::PoseSource::QuestM6,
        source_space_id: 1,
        session_id: SessionId::new(1),
        sequence: 1,
        reference_space_generation: snail_core::ReferenceSpaceGeneration::INITIAL,
        clock_mapping_revision: 1,
        spatial_transform_revision: 1,
        observed_at_headset: TimestampNs::new(snail_core::ClockDomain::Headset, 10_000_000),
        pose_time_headset: TimestampNs::new(snail_core::ClockDomain::Headset, 10_000_000),
        target_display_time_headset: TimestampNs::new(snail_core::ClockDomain::Headset, 80_000_000),
        received_at_pc: now_pc,
        observed_at_pc: now_pc,
        pose_time_pc: now_pc,
        target_display_time_pc: TimestampNs::new(
            snail_core::ClockDomain::Pc,
            now_pc.as_nanos() + 70_000_000,
        ),
        mapping_uncertainty: snail_core::DurationNs::new(100_000),
        head: snail_core::PoseSample {
            pose: Pose {
                position: [0.0, 1.6, 0.0],
                ..Pose::IDENTITY
            },
            validity: snail_core::PoseValidity {
                position: snail_core::PoseComponentState::Tracked,
                orientation: snail_core::PoseComponentState::Tracked,
                linear_velocity_valid: false,
                angular_velocity_valid: false,
            },
            predicted: false,
        },
    };
    pose_slot.try_publish_head(head).unwrap();

    let client = FrameIpcClient::connect_timeout(&frame_sock, Duration::from_secs(1)).unwrap();
    let _ = client.recv_feedback().unwrap();

    let rgba = vec![240_u8; 8 * 8 * 4];
    let fd = snail_local_ipc::create_raw_rgba_memfd(&rgba).unwrap();
    let img_id = 0x8000_0000_0000_0010_u64;
    client
        .upload_raw_image(
            snail_local_ipc::UploadRawImageMsg {
                image_id: img_id,
                width: 8,
                height: 8,
                mem_size: rgba.len() as u64,
            },
            &fd,
            false,
        )
        .unwrap();
    client
        .update_overlay_layer(
            OverlayLayerMsg {
                slot: 0,
                visible: true,
                transform_mode: OVERLAY_TRANSFORM_HEAD_RELATIVE,
                image_id: img_id,
                sort_order: 1,
                width_meters: 1.5,
                color_rgba: [1.0, 1.0, 1.0, 1.0],
                uv_bounds: [0.0, 0.0, 1.0, 1.0],
                position: [0.0, 0.0, -1.5],
                orientation: [0.0, 0.0, 0.0, 1.0],
                texel_aspect: 1.0,
                flags: 0,
            },
            false,
        )
        .unwrap();
    client
        .update_compositor_visuals(
            CompositorVisualsMsg {
                skybox_count: 0,
                rendering_suspended: true,
                scene_fade_rgba: [0.0, 0.0, 0.0, 0.9],
                bg_fade_rgba: [0.0; 4],
                grid_alpha: 0.7,
                skybox_image_ids: [0; 6],
            },
            false,
        )
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if host.report().published_frames > 0 {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    let rep = host.shutdown().unwrap();
    assert!(rep.registered_images >= 1);
    assert!(rep.encoded_frames >= 1);
    assert!(rep.published_frames >= 1);
    assert_eq!(rep.encode_errors, 0);
    assert!(mailbox.try_take().is_some());
}

#[test]
fn the_bitrate_follows_what_the_headset_accepts() {
    let session = SessionId::new(1);
    let ctrl = DynamicStreamController::new(session, 640, 640, 90_000, 200_000_000).unwrap();
    // An older headset tops out at 100 Mbps and would refuse the stream.
    let preview = ctrl
        .preview_for_headset(CodecId::AVC, 90_000, 100_000_000)
        .unwrap();
    assert_eq!(preview.bitrate_bps, 100_000_000);
    assert_eq!(ctrl.active_config().bitrate_bps, 200_000_000);
    assert_eq!(ctrl.negotiate_bitrate_bps(100_000_000), Some(100_000_000));
    assert_eq!(ctrl.clamp_bitrate_bps(180_000_000), 100_000_000);
    // A live change keeps the request but stays under the limit.
    ctrl.set_bitrate_bps(160_000_000).unwrap();
    assert_eq!(ctrl.active_config().bitrate_bps, 100_000_000);
    // A newer headset gets the requested bitrate back.
    ctrl.clear_headset_session();
    assert_eq!(ctrl.negotiate_bitrate_bps(250_000_000), Some(160_000_000));

    // Ending a foveated session clears active foveation for the next peer.
    ctrl.set_foveation_percent(50);
    ctrl.set_foveation_peer(true);
    assert!(ctrl.active_config().foveation.is_some());
    ctrl.clear_headset_session();
    assert!(ctrl.active_config().foveation.is_none());
}

/// Every step of the slider asks for a new stream and the headset gets its
/// ratio in `StreamStart`.
#[test]
fn each_foveation_step_reaches_the_headset() {
    let ctrl =
        DynamicStreamController::new(SessionId::new(1), 1600, 1792, 72_000, 30_000_000).unwrap();
    ctrl.set_foveation_peer(true);
    let mut last = 1.0;
    for percent in (5..=snail_core::FOVEATION_PERCENT_MAX).step_by(5) {
        ctrl.set_foveation_percent(percent);
        assert!(ctrl.foveation_stale(), "{percent} %");
        let (_, start, _) = ctrl
            .request_reconfigure_with_content(
                1600,
                1792,
                72_000,
                30_000_000,
                FrameId::new(1),
                false,
                StreamContent::Immersive,
                CodecId::AVC,
            )
            .unwrap();
        let ratio = start.foveation.unwrap().edge_ratio;
        assert_eq!(ratio, [snail_core::foveation_edge_ratio(percent); 2]);
        assert!(ratio[0] < last, "{percent} %");
        last = ratio[0];
        assert!(!ctrl.foveation_stale(), "{percent} %");
    }
}

/// Strong foveation encodes fewer pixels; the game keeps drawing as many.
#[test]
fn foveation_shrinks_only_what_is_encoded() {
    let ctrl =
        DynamicStreamController::new(SessionId::new(1), 1600, 1792, 72_000, 30_000_000).unwrap();
    let encoded = || {
        let stream = ctrl
            .active_config()
            .protocol_configuration()
            .unwrap()
            .stream;
        (stream.width_pixels(), stream.height_pixels())
    };
    let restart = |content| {
        ctrl.request_reconfigure_with_content(
            1600,
            1792,
            72_000,
            30_000_000,
            FrameId::new(1),
            false,
            content,
            CodecId::AVC,
        )
        .unwrap()
    };

    // A headset that cannot undo the warp keeps the whole picture.
    ctrl.set_foveation_percent(snail_core::FOVEATION_PERCENT_MAX);
    ctrl.set_foveation_peer(false);
    assert!(!ctrl.foveation_stale());
    assert_eq!(encoded(), (3200, 1792));

    // One that can gets the small one in its first StreamStart.
    ctrl.set_foveation_peer(true);
    assert!(!ctrl.foveation_stale());
    assert_eq!(encoded(), (2272, 1280));
    let (pending, _) = ctrl.take_pending_stream_start().unwrap();
    assert_eq!(pending.coded_eye(), (1136, 1280));
    let feedback = ctrl.current_feedback(0, 0);
    assert_eq!(feedback.recommended_eye_width, 1600);
    assert_eq!(feedback.recommended_eye_height, 1792);

    // Weak foveation has no pixels to spare, and the desktop is never touched.
    ctrl.set_foveation_percent(20);
    assert!(ctrl.foveation_stale());
    let (config, start, feedback) = restart(StreamContent::Immersive);
    assert_eq!(config.coded_eye(), (1600, 1792));
    assert_eq!(start.configuration.stream.width_pixels(), 3200);
    assert_eq!(start.foveation.unwrap().edge_ratio[0], 0.8125);
    assert_eq!(feedback.recommended_eye_width, 1600);
    ctrl.set_foveation_percent(snail_core::FOVEATION_PERCENT_MAX);
    restart(StreamContent::Desktop { source_id: 1 });
    assert_eq!(encoded(), (3200, 1792));
    assert!(!ctrl.foveation_stale());
}

#[test]
fn controller_negotiates_refresh_down_and_restores_on_higher_headset_limit() {
    let ctrl =
        DynamicStreamController::new(SessionId::new(1), 1280, 1280, 90_000, 30_000_000).unwrap();
    assert_eq!(ctrl.active_config().refresh_millihz, 90_000);

    // Quest 3S defaults to 72 Hz: controller clamps active & pending StreamStart.
    assert_eq!(
        ctrl.negotiate_refresh_millihz(72_000).unwrap(),
        Some(72_000)
    );
    assert_eq!(ctrl.active_config().refresh_millihz, 72_000);
    assert_eq!(ctrl.current_feedback(0, 0).active_refresh_millihz, 72_000);

    // Live Desktop & Immersive reconfigures at 90 Hz stay clamped to the 72 Hz headset ceiling.
    let (desk_cfg, _, _) = ctrl
        .request_reconfigure_with_content(
            960,
            1080,
            90_000,
            50_000_000,
            FrameId::new(10),
            false,
            StreamContent::Desktop { source_id: 1 },
            CodecId::AVC,
        )
        .unwrap();
    assert_eq!(desk_cfg.refresh_millihz, 72_000);
    let (imm_cfg, _, _) = ctrl
        .request_reconfigure_with_content(
            1280,
            1280,
            90_000,
            70_000_000,
            FrameId::new(20),
            false,
            StreamContent::Immersive,
            CodecId::AVC,
        )
        .unwrap();
    assert_eq!(imm_cfg.refresh_millihz, 72_000);

    // Reconnecting with a 120 Hz headset restores only up to server ceiling (90 Hz).
    assert_eq!(
        ctrl.negotiate_refresh_millihz(120_000).unwrap(),
        Some(90_000)
    );
    assert_eq!(ctrl.active_config().refresh_millihz, 90_000);
    // Live refresh rate selection from the headset itself raises the ceiling.
    assert_eq!(
        ctrl.negotiate_refresh_millihz(72_000).unwrap(),
        Some(72_000)
    );
    ctrl.raise_headset_refresh_ceiling(120_000);
    let (raised_cfg, _, raised_fb) = ctrl
        .request_reconfigure_with_content(
            1280,
            1280,
            120_000,
            70_000_000,
            FrameId::new(30),
            false,
            StreamContent::Immersive,
            CodecId::AVC,
        )
        .unwrap();
    assert_eq!(raised_cfg.refresh_millihz, 120_000);
    assert_eq!(raised_fb.active_refresh_millihz, 120_000);
}

#[test]
fn latest_frame_drain_drops_stale_eye_pairs_and_preserves_control_order() {
    let dir = TempDir::new("snailxr_fx3_drain", 0o700);
    let sock = dir.0.join("frame.sock");
    let listener = FrameIpcListener::bind(&sock).unwrap();
    let client = FrameIpcClient::connect_timeout(&sock, Duration::from_secs(1)).unwrap();
    let server_conn = listener.accept().unwrap();
    server_conn.set_nonblocking(true).unwrap();

    let make_eye = |frame_id: u64, eye: u8, image_id: u64| SubmitEyeMsg {
        frame_id,
        eye,
        image_id,
        uv_bounds: [0.0, 0.0, 1.0, 1.0],
        pose_sequence: frame_id as u32,
        submitted_at_pc_ns: 1_000_000 + frame_id as i64,
        has_acquire_sync_fd: false,
        render_work_ns: 0,
        deadline_missed: false,
        jitter_mode: JitterMode::Off,
        jitter_data: [0.0; 4],
        color_space: snail_local_ipc::ColorSpace::Auto,
    };

    // Send a burst of 3 complete stereo pairs interleaved with control updates.
    client
        .update_overlay_layer(
            OverlayLayerMsg {
                slot: 0,
                visible: true,
                transform_mode: OVERLAY_TRANSFORM_HEAD_RELATIVE,
                image_id: 99,
                sort_order: 1,
                width_meters: 1.0,
                color_rgba: [1.0; 4],
                uv_bounds: [0.0, 0.0, 1.0, 1.0],
                position: [0.0, 0.0, -1.0],
                orientation: [0.0, 0.0, 0.0, 1.0],
                texel_aspect: 1.0,
                flags: 0,
            },
            false,
        )
        .unwrap();
    client.submit_eye(make_eye(1, 0, 10), None, false).unwrap();
    client.submit_eye(make_eye(1, 1, 11), None, false).unwrap();
    client.submit_eye(make_eye(2, 0, 20), None, false).unwrap();
    client.submit_eye(make_eye(2, 1, 21), None, false).unwrap();
    client
        .update_compositor_visuals(
            CompositorVisualsMsg {
                skybox_count: 0,
                rendering_suspended: false,
                scene_fade_rgba: [0.0; 4],
                bg_fade_rgba: [0.0; 4],
                grid_alpha: 0.25,
                skybox_image_ids: [0; 6],
            },
            false,
        )
        .unwrap();
    client.submit_eye(make_eye(3, 0, 30), None, false).unwrap();
    client.submit_eye(make_eye(3, 1, 31), None, false).unwrap();

    let mut pending_left = None;
    let mut pending_right = None;
    let mut controls = Vec::new();
    let batch =
        drain_frame_ipc_messages(&server_conn, &mut pending_left, &mut pending_right, |msg| {
            controls.push(match msg {
                FrameClientMessage::OverlayLayer(_) => "overlay",
                FrameClientMessage::CompositorVisuals(_) => "visuals",
                _ => "other",
            });
        });

    assert!(batch.progressed);
    assert!(!batch.disconnected);
    assert_eq!(controls, vec!["overlay", "visuals"]);
    assert_eq!(batch.submitted_eyes, 6);
    assert_eq!(batch.stale_pairs_dropped, 2);
    assert_eq!(batch.released_stale_image_ids, vec![11, 21]);
    let ((l_msg, _), (r_msg, _)) = batch.latest_pair.expect("latest pair present");
    assert_eq!((l_msg.image_id, r_msg.image_id), (30, 31));
    assert!(pending_left.is_none() && pending_right.is_none());
}

#[test]
fn lookup_render_pose_checks_slot_history_before_falling_back() {
    let make_pose = |seq: u32, x: f32| PoseUpdate {
        source: snail_local_ipc::PoseSource::SyntheticAppSpace,
        source_space_id: 1,
        session_id: snail_core::SessionId::new(7),
        sequence: seq,
        reference_space_generation: snail_core::ReferenceSpaceGeneration::INITIAL,
        clock_mapping_revision: 1,
        spatial_transform_revision: 1,
        observed_at_headset: TimestampNs::new(snail_core::ClockDomain::Headset, 1_000),
        pose_time_headset: TimestampNs::new(snail_core::ClockDomain::Headset, 2_000),
        target_display_time_headset: TimestampNs::new(snail_core::ClockDomain::Headset, 12_000),
        received_at_pc: TimestampNs::new(snail_core::ClockDomain::Pc, 10_000),
        observed_at_pc: TimestampNs::new(snail_core::ClockDomain::Pc, 10_100),
        pose_time_pc: TimestampNs::new(snail_core::ClockDomain::Pc, 11_000),
        target_display_time_pc: TimestampNs::new(snail_core::ClockDomain::Pc, 22_000),
        mapping_uncertainty: snail_core::DurationNs::new(100_000),
        head: snail_core::PoseSample {
            pose: snail_core::Pose {
                position: [x, 0.0, 0.0],
                ..snail_core::Pose::IDENTITY
            },
            validity: snail_core::PoseValidity {
                position: snail_core::PoseComponentState::Tracked,
                orientation: snail_core::PoseComponentState::Tracked,
                linear_velocity_valid: true,
                angular_velocity_valid: true,
            },
            predicted: false,
        },
    };

    let slot = LatestPoseInputSlot::default();
    for seq in 1..=4 {
        slot.try_publish_head(make_pose(seq, seq as f32)).unwrap();
    }
    // Local history only sampled sequence 1 and 4 (missed 2 and 3).
    let mut local: [Option<PoseUpdate>; POSE_HISTORY_LEN] = [None; POSE_HISTORY_LEN];
    local[0] = Some(make_pose(1, 1.0));
    local[1] = Some(make_pose(4, 4.0));

    // Exact hit in local history.
    let (found, fb) = lookup_render_pose(&local, 1, |s| slot.head_pose_by_sequence(s));
    assert!(!fb);
    assert_eq!(found.unwrap().head.pose.position[0], 1.0);

    // Missed locally, recovered exactly from the slot's ring without fallback.
    let (found, fb) = lookup_render_pose(&local, 3, |s| slot.head_pose_by_sequence(s));
    assert!(!fb);
    assert_eq!(found.unwrap().head.pose.position[0], 3.0);

    // Unknown sequence falls back to latest cached pose and flags fallback.
    let (found, fb) = lookup_render_pose(&local, 99, |s| slot.head_pose_by_sequence(s));
    assert!(fb);
    assert_eq!(found.unwrap().sequence, 4);

    // Sequence 0 stamps Identity without fallback.
    let (found, fb) = lookup_render_pose(&local, 0, |s| slot.head_pose_by_sequence(s));
    assert!(!fb);
    assert_eq!(found.unwrap().head.pose, snail_core::Pose::IDENTITY);
}

#[test]
fn controller_resolves_codecs_and_clears_headset_session() {
    let both = CodecSet::EMPTY.with(CodecId::AVC).with(CodecId::HEVC);
    let avc_only = CodecSet::EMPTY.with(CodecId::AVC);
    let ctrl = DynamicStreamController::new_with_codec(
        SessionId::new(1),
        1280,
        1280,
        90_000,
        40_000_000,
        CodecId::AVC,
        both,
    )
    .unwrap();
    // Without a connected headset, Auto resolves to HEVC when PC supports it.
    assert_eq!(
        ctrl.resolve_codec_preference(CodecPreference::Auto)
            .unwrap(),
        CodecId::HEVC
    );

    // Headset only supports AVC: Auto falls back to AVC, explicit HEVC rejects cleanly.
    ctrl.set_headset_codecs(Some(avc_only));
    assert_eq!(
        ctrl.resolve_codec_preference(CodecPreference::Auto)
            .unwrap(),
        CodecId::AVC
    );
    assert!(ctrl
        .resolve_codec_preference(CodecPreference::Hevc)
        .is_err());

    // Session teardown clears headset constraints.
    ctrl.clear_headset_session();
    assert_eq!(ctrl.headset_codecs(), None);
    assert_eq!(
        ctrl.resolve_codec_preference(CodecPreference::Hevc)
            .unwrap(),
        CodecId::HEVC
    );

    // AV1 resolution (D1: Auto stays HEVC; D4: Av1 falls back to Auto if headset lacks AV1).
    let with_av1 = both.with(CodecId::AV1);
    assert_eq!(
        resolve_codec_for_caps(CodecPreference::Auto, with_av1, Some(with_av1)).unwrap(),
        CodecId::HEVC
    );
    assert_eq!(
        resolve_codec_for_caps(CodecPreference::Av1, with_av1, Some(with_av1)).unwrap(),
        CodecId::AV1
    );
    assert_eq!(
        resolve_codec_for_caps(CodecPreference::Av1, with_av1, Some(both)).unwrap(),
        CodecId::HEVC
    );
    assert_eq!(
        resolve_codec_for_caps(CodecPreference::Av1, with_av1, Some(avc_only)).unwrap(),
        CodecId::AVC
    );
    assert!(resolve_codec_for_caps(CodecPreference::Av1, both, Some(with_av1)).is_err());
}

#[test]
fn controller_tracks_has_pending_reconfigure_across_reconfigure_and_ready() {
    let both = CodecSet::EMPTY.with(CodecId::AVC).with(CodecId::HEVC);
    let ctrl = DynamicStreamController::new_with_codec(
        SessionId::new(1),
        1280,
        1280,
        90_000,
        40_000_000,
        CodecId::HEVC,
        both,
    )
    .unwrap();
    assert!(!ctrl.has_pending_reconfigure());
    assert!(ctrl.confirm_stream_ready(StreamReady {
        sequence: Sequence::new(1),
        stream_id: StreamId::new(1).unwrap(),
        config_revision: 1,
    }));
    assert!(!ctrl.has_pending_reconfigure());

    let (cfg, _start, _fb) = ctrl
        .request_reconfigure_with_content(
            1280,
            1280,
            90_000,
            40_000_000,
            FrameId::new(10),
            false,
            StreamContent::Immersive,
            CodecId::AVC,
        )
        .unwrap();
    assert!(ctrl.has_pending_reconfigure());
    assert!(ctrl.confirm_stream_ready(StreamReady {
        sequence: Sequence::new(cfg.config_revision),
        stream_id: cfg.stream_id,
        config_revision: cfg.config_revision,
    }));
    assert!(!ctrl.has_pending_reconfigure());
}

#[test]
fn jitter_stops_only_after_a_run_of_frames_without_hsaa() {
    let mut streak = 0;
    for _ in 1..JITTER_UNRECONSTRUCTED_LIMIT {
        assert!(!jitter_must_stop(&mut streak, true, true));
    }
    assert!(!jitter_must_stop(&mut streak, true, false));
    for _ in 1..JITTER_UNRECONSTRUCTED_LIMIT {
        assert!(!jitter_must_stop(&mut streak, true, true));
    }
    assert!(jitter_must_stop(&mut streak, true, true));
    assert!(!jitter_must_stop(&mut streak, false, true));
}

#[test]
fn effective_jitter_requires_hsaa_and_sub_native_scale() {
    assert_eq!(
        effective_jitter_mode(
            JitterMode::Projection,
            ResampleQuality::Hsaa,
            320,
            358,
            1600,
            1792,
        ),
        JitterMode::Projection
    );
    assert_eq!(
        effective_jitter_mode(
            JitterMode::Rotation,
            ResampleQuality::Hsaa,
            1600,
            1792,
            1600,
            1792,
        ),
        JitterMode::Rotation
    );
    // Oversampling (> 100% on either axis) or non-HSAA filters keep jitter Off.
    assert_eq!(
        effective_jitter_mode(
            JitterMode::Projection,
            ResampleQuality::Hsaa,
            1601,
            1792,
            1600,
            1792,
        ),
        JitterMode::Off
    );
    assert_eq!(
        effective_jitter_mode(
            JitterMode::Rotation,
            ResampleQuality::Lanczos2Cas,
            320,
            358,
            1600,
            1792,
        ),
        JitterMode::Off
    );
    assert_eq!(
        effective_jitter_mode(JitterMode::Off, ResampleQuality::Hsaa, 320, 358, 1600, 1792,),
        JitterMode::Off
    );
}

#[test]
fn ten_bit_policy_gates_hevc_and_av1_never_avc_and_supports_fallback() {
    assert!(!parse_ten_bit_env(None));
    assert!(!parse_ten_bit_env(Some("0")));
    assert!(!parse_ten_bit_env(Some("false")));
    assert!(parse_ten_bit_env(Some("1")));
    assert!(parse_ten_bit_env(Some("true")));
    assert!(parse_ten_bit_env(Some("P010")));

    let codecs = CodecSet::EMPTY
        .with(CodecId::AVC)
        .with(CodecId::HEVC)
        .with(CodecId::AV1);
    let ctrl = DynamicStreamController::new_with_codec(
        SessionId::new(1),
        1600,
        1792,
        90_000,
        100_000_000,
        CodecId::HEVC,
        codecs,
    )
    .unwrap();
    // Hardware claims all three, but AVC is always sanitized out.
    ctrl.set_hardware_10bit_codecs(codecs);
    assert_eq!(
        ctrl.advertised_ten_bit_features(),
        CapabilityFlags::COLOR_DEPTH_10BIT_HEVC_V1.union(CapabilityFlags::COLOR_DEPTH_10BIT_AV1_V1)
    );
    // Peer negotiates v0.25 10-bit for HEVC + AV1.
    let v25 = ProtocolVersion::new(
        snail_protocol::PROTOCOL_MAJOR,
        snail_protocol::TEN_BIT_MINOR,
    );
    ctrl.set_session_ten_bit_caps(
        v25,
        CapabilityFlags::COLOR_DEPTH_10BIT_HEVC_V1.union(CapabilityFlags::COLOR_DEPTH_10BIT_AV1_V1),
    );
    // Setting 55 is off by default: stays 8-bit.
    assert_eq!(ctrl.color_depth_for(CodecId::HEVC), ColorDepth::Bit8);
    assert_eq!(ctrl.color_depth_for(CodecId::AV1), ColorDepth::Bit8);
    assert_eq!(ctrl.color_depth_for(CodecId::AVC), ColorDepth::Bit8);

    // Opt-in enabled: HEVC and AV1 promote to 10-bit; AVC stays 8-bit.
    ctrl.set_ten_bit_requested(true);
    assert_eq!(ctrl.color_depth_for(CodecId::HEVC), ColorDepth::Bit10);
    assert_eq!(ctrl.color_depth_for(CodecId::AV1), ColorDepth::Bit10);
    assert_eq!(ctrl.color_depth_for(CodecId::AVC), ColorDepth::Bit8);
    // The active revision keeps the depth its headset was told until the next.
    assert_eq!(ctrl.active_config().color_depth, ColorDepth::Bit8);
    assert!(ctrl.color_depth_stale());
    let (_, start, _) = ctrl
        .request_reconfigure(1600, 1792, 90_000, 100_000_000, FrameId::new(1), true)
        .unwrap();
    assert_eq!(start.color_depth, ColorDepth::Bit10);
    assert_eq!(ctrl.active_config().color_depth, ColorDepth::Bit10);
    assert!(!ctrl.color_depth_stale());
    // Off again: 8 bits with the next one.
    ctrl.set_ten_bit_requested(false);
    assert!(ctrl.color_depth_stale());
    ctrl.set_ten_bit_requested(true);
    assert!(!ctrl.color_depth_stale());

    // Runtime fallback disables only the failing codec.
    ctrl.force_eight_bit_fallback(CodecId::HEVC);
    assert_eq!(ctrl.color_depth_for(CodecId::HEVC), ColorDepth::Bit8);
    assert_eq!(ctrl.color_depth_for(CodecId::AV1), ColorDepth::Bit10);
    assert_eq!(ctrl.active_config().color_depth, ColorDepth::Bit8);

    // Older v0.24 peers never negotiate 10-bit even if bits were set.
    let v24 = ProtocolVersion::new(
        snail_protocol::PROTOCOL_MAJOR,
        snail_protocol::PERF_TELEMETRY_MINOR,
    );
    ctrl.set_session_ten_bit_caps(
        v24,
        CapabilityFlags::COLOR_DEPTH_10BIT_HEVC_V1.union(CapabilityFlags::COLOR_DEPTH_10BIT_AV1_V1),
    );
    assert_eq!(ctrl.color_depth_for(CodecId::AV1), ColorDepth::Bit8);
}

/// A game at 30 fps on a 72 Hz stream gets the bytes of the frames it does not send, and turning
/// the budget off gives them back.
#[test]
fn a_slow_game_fills_its_bitrate_through_the_whole_host() {
    let render_node = PathBuf::from("/dev/dri/renderD128");
    if !render_node.exists() {
        return;
    }
    let Ok(gpu) = snail_gpu::GpuDevice::create_external() else {
        return;
    };
    if gpu.is_nvidia() {
        return;
    }
    let dir = TempDir::new("snailxr_budget", 0o700);
    let frame_sock = dir.0.join("frame.sock");
    let pose_slot = Arc::new(LatestPoseInputSlot::default());
    let mailbox = LiveVideoMailbox::default();
    assert!(mailbox.activate_spatial_revision(1));
    let cfg = FrameHostConfig {
        frame_socket: frame_sock.clone(),
        render_node,
        initial_eye_width: 320,
        initial_eye_height: 240,
        refresh_millihz: 72_000,
        bitrate_bps: 4_000_000,
        codec: CodecId::AVC,
        auto_drs: false,
        auto_drs_min_scale_mille: 700,
        auto_drs_max_scale_mille: 1_000,
        desktop: None,
        min_send_lead_ms: 10,
        resample_quality: ResampleQuality::BilinearCas,
        standalone_preconfirmed: true,
        streamers: None,
    };
    let ctrl =
        DynamicStreamController::new_preconfirmed(SessionId::new(1), 320, 240, 72_000, 4_000_000)
            .unwrap();
    let host =
        FrameIpcHostService::start(cfg, pose_slot.clone(), mailbox.clone(), ctrl.clone()).unwrap();
    let client = FrameIpcClient::connect_timeout(&frame_sock, Duration::from_secs(1)).unwrap();
    let eye = snail_gpu::ExportedDmaBufRgba::create_and_upload(
        &gpu,
        320,
        240,
        &[90_u8, 140, 60, 255].repeat(320 * 240),
    )
    .unwrap();
    for image_id in [1, 2] {
        let (register, fd) = eye.export_dmabuf(image_id).unwrap();
        client.register_image(register, &fd, false).unwrap();
    }
    client.set_nonblocking(true).unwrap();
    let mut sequence = 0;
    let mut play = |frames: u32| {
        for _ in 0..frames {
            sequence += 1;
            // Busy only while the host reads the slot.
            while pose_slot
                .try_publish_head(test_head_pose(sequence))
                .is_err()
            {
                thread::yield_now();
            }
            for eye in [0_u8, 1] {
                client
                    .submit_eye(
                        SubmitEyeMsg {
                            frame_id: u64::from(sequence),
                            eye,
                            image_id: u64::from(eye) + 1,
                            uv_bounds: [0.0, 0.0, 1.0, 1.0],
                            pose_sequence: sequence,
                            submitted_at_pc_ns: SystemMonotonicClock.now().unwrap().as_nanos()
                                as i64,
                            has_acquire_sync_fd: false,
                            render_work_ns: 5_000_000,
                            deadline_missed: false,
                            jitter_mode: JitterMode::Off,
                            jitter_data: [0.0; 4],
                            color_space: snail_local_ipc::ColorSpace::Auto,
                        },
                        None,
                        false,
                    )
                    .unwrap();
            }
            while matches!(client.recv_feedback(), Ok(Some(_))) {}
            let _ = mailbox.try_take();
            thread::sleep(Duration::from_millis(33));
        }
        host.report()
    };

    let report = play(50);
    assert_eq!(report.encode_errors, 0);
    let video = report.video;
    assert!(video.active && !video.capped, "{video:?}");
    // A busy machine may only make the game slower.
    let fps = f64::from(video.game_millifps) / 1_000.0;
    assert!((10.0..=30.5).contains(&fps), "{video:?}");
    let share = 4_000_000.0 / 8.0 / fps;
    assert!(
        (f64::from(video.budget_bytes) / share - 1.0).abs() < 0.1,
        "{video:?}"
    );
    assert!(video.frame_bytes.is_some());

    host.set_frame_budget(false).unwrap();
    let video = play(40).video;
    assert!(!video.active);
    assert_eq!(video.budget_bytes, 4_000_000 / 8 / 72);

    // Fine colour switches live too, and frames keep coming.
    for fine in [true, false] {
        let before = host.report().encoded_frames;
        host.set_fine_chroma(fine).unwrap();
        let report = play(8);
        assert_eq!(report.encode_errors, 0);
        assert!(report.encoded_frames > before, "fine chroma {fine}");
    }

    // So does strong foveation, without touching the game's size or its scale.
    host.set_drs_control(Some(false), Some(1_500)).unwrap();
    let full = ctrl.active_config();
    let game = ctrl.current_feedback(0, 0).recommended_eye_width;
    ctrl.set_foveation_peer(true);
    for percent in [snail_core::FOVEATION_PERCENT_MAX, 0] {
        let before = host.report().encoded_frames;
        host.set_foveation(percent);
        host.reconfigure_with_codec(
            full.eye_width,
            full.eye_height,
            full.refresh_millihz,
            full.bitrate_bps,
            CodecPreference::Auto,
        )
        .unwrap()
        .expect("a new stream");
        let coded = ctrl.active_config().coded_eye();
        assert_eq!(coded.0 < full.eye_width, percent > 0, "{coded:?}");
        assert_eq!(ctrl.current_feedback(0, 0).recommended_eye_width, game);
        let report = play(8);
        assert_eq!(report.encode_errors, 0);
        assert!(report.encoded_frames > before, "foveation {percent} %");
    }

    // And 10-bit color: on with a new stream, nothing when it is already so.
    if crate::supports_zero_copy_codec_with_format(
        "/dev/dri/renderD128",
        crate::VaapiCodec::Hevc,
        PixelFormat::P010,
    ) {
        // The fixture starts with H.264 alone.
        ctrl.inner.lock().unwrap().supported_codecs =
            CodecSet::EMPTY.with(CodecId::AVC).with(CodecId::HEVC);
        ctrl.set_hardware_10bit_codecs(CodecSet::EMPTY.with(CodecId::HEVC));
        ctrl.set_session_ten_bit_caps(
            ProtocolVersion::new(
                snail_protocol::PROTOCOL_MAJOR,
                snail_protocol::TEN_BIT_MINOR,
            ),
            CapabilityFlags::COLOR_DEPTH_10BIT_HEVC_V1,
        );
        let reconfigure = || {
            host.reconfigure_with_codec(
                full.eye_width,
                full.eye_height,
                full.refresh_millihz,
                full.bitrate_bps,
                CodecPreference::Hevc,
            )
            .unwrap()
        };
        reconfigure();
        for (on, depth) in [(true, ColorDepth::Bit10), (false, ColorDepth::Bit8)] {
            let before = host.report().encoded_frames;
            host.set_ten_bit_color(on);
            let start = reconfigure().expect("a new stream");
            assert_eq!(start.color_depth, depth);
            assert!(reconfigure().is_none(), "already {depth:?}");
            assert_eq!(ctrl.current_feedback(0, 0).recommended_eye_width, game);
            let report = play(8);
            assert_eq!(report.encode_errors, 0);
            assert!(report.encoded_frames > before, "{depth:?}");
            // No fallback on the way.
            assert_eq!(ctrl.active_config().color_depth, depth);
        }
    }
    drop(client);
    host.shutdown().unwrap();
}

/// Two frames answer a loss; a keyframe answers everything, and is what is left
/// when the encoder no longer has the last good picture.
#[test]
fn a_loss_is_answered_twice_without_a_keyframe() {
    let good = FrameId::new(7);
    let mut answer = super::LossAnswer(Some((good, super::RECOVERY_FRAMES)));
    let recovers = |last_good| {
        assert_eq!(last_good, good);
        true
    };
    assert_eq!(answer.step(false, recovers), super::Answer::Recovery);
    assert_eq!(answer.step(false, recovers), super::Answer::Recovery);
    assert_eq!(answer.step(false, recovers), super::Answer::None);

    let mut answer = super::LossAnswer(Some((good, 2)));
    assert_eq!(answer.step(true, recovers), super::Answer::Keyframe);
    assert_eq!(answer.step(false, recovers), super::Answer::None);

    let mut answer = super::LossAnswer(Some((good, 2)));
    assert_eq!(answer.step(false, |_| false), super::Answer::Keyframe);
    assert_eq!(answer.step(false, recovers), super::Answer::None);
}
