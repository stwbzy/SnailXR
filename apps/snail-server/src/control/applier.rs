//! The single place where setting changes are validated and applied.

use snail_gpu::ResampleQuality;

use super::settings::{
    ApplyClass, CodecPreference, RejectReason, ServerSettings, SettingChange, SettingKey,
    SettingRange, SettingValue, SettingsSnapshot, SswEstimator,
};
use crate::ssw_send::SswMode;

/// The live stream pipeline the applier drives. `pcvr-zero-copy` implements
/// it over the frame host and the ABR controller; tests use a recorder.
///
/// Each method either applies the change or returns why it could not; on
/// error the applier keeps the previous value.
pub trait StreamControl {
    /// The headset itself explicitly asked for a new display refresh rate
    /// during a live session, confirming it supports at least `hz`.
    fn note_headset_refresh_hz(&mut self, hz: u32) {
        let _ = hz;
    }
    /// New eye size, refresh, bitrate and/or codec: returns `Ok(true)` if a
    /// new `StreamStart` and IDR were emitted, or `Ok(false)` if only the
    /// preference changed while keeping the same active codec. ABR re-anchors
    /// on `bitrate_bps` when restarted.
    fn restart_stream(
        &mut self,
        eye_width: u32,
        eye_height: u32,
        refresh_millihz: u32,
        bitrate_bps: u32,
        codec: CodecPreference,
    ) -> Result<bool, String>;
    /// New target bitrate without restarting; ABR re-anchors on it. Returns
    /// the bitrate the encoder accepted.
    fn set_bitrate(&mut self, bitrate_bps: u32) -> Result<u32, String>;
    fn set_abr(&mut self, enabled: bool) -> Result<(), String>;
    fn set_resample(&mut self, quality: ResampleQuality) -> Result<(), String>;
    /// Explicit CAS sharpening strength (`0..=100%`), applied immediately on the next frame.
    fn set_sharpness(&mut self, percent: u8) -> Result<(), String>;
    /// New Auto-DRS bounds; the current scale is clamped into them.
    fn set_drs_bounds(&mut self, min_mille: u16, max_mille: u16) -> Result<(), String>;
    /// Fixed render scale; pauses Auto-DRS.
    fn set_manual_scale(&mut self, scale_mille: u16) -> Result<(), String>;
    fn set_auto_drs(&mut self, enabled: bool) -> Result<(), String>;
    /// SSW mode and motion-field budget (settings 15 and 16), read by the
    /// frame thread on its next frame.
    fn set_ssw(&mut self, mode: SswMode, budget_kbps: u32) -> Result<(), String>;
    /// Phase Sync (setting 53).
    fn set_phase_sync(&mut self, on: bool) {
        let _ = on;
    }
    /// Frame cap of VR games (setting 42); `None` lifts it.
    fn set_vr_fps_cap(&mut self, fps: Option<u16>) -> Result<(), String> {
        let _ = fps;
        Ok(())
    }
    /// The wearer sleeps (or woke up): the desktop video slows down.
    fn set_resting(&mut self, resting: bool) {
        let _ = resting;
    }
    /// Bidirectional audio and microphone configuration (settings 18..=21).
    fn set_audio(
        &mut self,
        audio_enabled: bool,
        audio_volume_percent: u16,
        mic_enabled: bool,
        mic_gain_percent: u16,
    ) -> Result<(), String> {
        let _ = (
            audio_enabled,
            audio_volume_percent,
            mic_enabled,
            mic_gain_percent,
        );
        Ok(())
    }
    /// Size and bitrate of the desktop video (settings 22 and 23): desktop
    /// mode and the native desktop layer pick them up on their next frame.
    fn set_desktop_video(&mut self, resolution: u8, bitrate_kbps: u32) -> Result<(), String> {
        let _ = (resolution, bitrate_kbps);
        Ok(())
    }
    /// Estimated body trackers (settings 24..=28); `None` switches them off.
    fn set_body(&mut self, config: Option<snail_body::BodyConfig>) -> Result<(), String> {
        let _ = config;
        Ok(())
    }
    /// Meta body trackers (settings 24, 38 and 46); `None` switches them off.
    fn set_meta_body(
        &mut self,
        config: Option<crate::meta_body::MetaBodyConfig>,
    ) -> Result<(), String> {
        let _ = config;
        Ok(())
    }
    /// Who feeds the body trackers (setting 38): only that source may write
    /// the body block.
    fn set_body_source(&mut self, source: crate::body_source::BodySource) -> Result<(), String> {
        let _ = source;
        Ok(())
    }
    /// Clips and OBS mirror (settings 29–36, RFC-0010). Fails for a clip
    /// codec the PC cannot encode.
    fn set_streamers(
        &mut self,
        settings: crate::streamers::StreamersSettings,
    ) -> Result<(), String> {
        let _ = settings;
        Ok(())
    }
    /// Controller tracking-loss safeguards (setting 37, MB-4), read by the
    /// pose sink on its next publish.
    fn set_controller_safeguards(&mut self, enabled: bool) -> Result<(), String> {
        let _ = enabled;
        Ok(())
    }
    /// Optical hand tracking (setting 43), read by the pose sink on its next
    /// publish and pushed to the headset over control settings sync.
    fn set_hand_tracking(&mut self, enabled: bool) -> Result<(), String> {
        let _ = enabled;
        Ok(())
    }
    /// Foveated encoding (setting 44). Only stores the preset; the change
    /// reaches the headset with the next [`Self::restart_stream`].
    fn set_foveation(&mut self, percent: u8) -> Result<(), String> {
        let _ = percent;
        Ok(())
    }
    /// 10-bit video (setting 55). Only stores the wish, like
    /// [`Self::set_foveation`].
    fn set_ten_bit_color(&mut self, on: bool) {
        let _ = on;
    }
    /// Space Drag movement speed multiplier in percent (`100..=1000`, setting 56),
    /// published lock-free to the pose IPC slot so both OpenVR and OpenXR pick it up live.
    fn set_space_drag_speed(&mut self, percent: u16) -> Result<(), String> {
        let _ = percent;
        Ok(())
    }
}

/// What happened to one requested change.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingOutcome {
    /// In effect now, stream uninterrupted.
    Applied,
    /// In effect now, after a new `StreamStart`.
    RestartsStream,
    /// Stored; used the next time the server starts (after `save`).
    NextLaunch,
    Rejected(RejectReason),
}

/// Result for one key of a batch, in request order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SettingResult {
    pub key: SettingKey,
    pub outcome: SettingOutcome,
}

/// Outcome of [`ControlApplier::apply`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ApplyReport {
    /// Settings revision after the batch.
    pub revision: u32,
    pub results: Vec<SettingResult>,
    /// One line per result for the operator log.
    pub messages: Vec<String>,
}

impl ApplyReport {
    pub fn outcome(&self, key: SettingKey) -> Option<SettingOutcome> {
        self.results
            .iter()
            .find(|result| result.key == key)
            .map(|result| result.outcome)
    }
}

/// Owns the server settings and applies changes to them and to the stream.
#[derive(Clone, Debug)]
pub struct ControlApplier {
    settings: ServerSettings,
    revision: u32,
    /// The stream runs at [`ServerSettings::sleep_eye`] instead of the
    /// user's eye size.
    small_stream: bool,
}

impl ControlApplier {
    /// Starts at revision 1 with `settings`, which must already be in effect.
    pub const fn new(settings: ServerSettings) -> Self {
        Self {
            settings,
            revision: 1,
            small_stream: false,
        }
    }

    pub const fn settings(&self) -> &ServerSettings {
        &self.settings
    }

    pub const fn revision(&self) -> u32 {
        self.revision
    }

    pub fn snapshot(&self) -> SettingsSnapshot {
        self.settings.snapshot(self.revision)
    }

    /// New hand-set estimator proportions (Tracking bubble): applied to the
    /// running estimator first, kept only if it accepts them. They are not
    /// a wire setting, so the revision does not change.
    pub fn set_body_proportions(
        &mut self,
        proportions: crate::body_proportions::BodyProportionsMm,
        stream: &mut impl StreamControl,
    ) -> Result<(), String> {
        let mut proposed = self.settings;
        proposed.body_proportions = proportions;
        if proposed == self.settings {
            return Ok(());
        }
        if !proportions.to_overrides().in_range() {
            return Err("body proportion out of range".to_owned());
        }
        stream.set_body(proposed.body_config())?;
        self.settings = proposed;
        Ok(())
    }

    /// The snapshot as an operator table (stdin `settings`).
    pub fn settings_table(&self) -> String {
        let mut table = format!("SETTINGS revision={}\n", self.revision);
        for entry in self.snapshot().entries {
            let range = match entry.range {
                SettingRange::Bool => "on|off".to_owned(),
                SettingRange::U32 { min, max, .. } => range_text(entry.key, min, max),
                SettingRange::Choice { options } => options.join("|"),
            };
            let apply = match entry.apply {
                ApplyClass::Live => "live",
                ApplyClass::RestartsStream => "restarts stream",
                ApplyClass::NextLaunch => "next launch",
            };
            table.push_str(&format!(
                "  {:<14} {:<12} {:<30} {apply}\n",
                entry.key.name(),
                self.settings.display(entry.key),
                range,
            ));
        }
        table
    }

    /// The headset's session ended or another begins: what its sleep mode
    /// asked for goes with it. Returns lines for the operator log.
    pub fn end_sleep(&mut self, stream: &mut impl StreamControl) -> Vec<String> {
        let changes: Vec<SettingChange> = SettingKey::ALL
            .into_iter()
            .filter(|key| key.session_only() && self.settings.value(*key) != SettingValue::U32(0))
            .map(|key| SettingChange::new(key, SettingValue::U32(0)))
            .collect();
        if changes.is_empty() {
            return Vec::new();
        }
        self.apply(&changes, stream).messages
    }

    /// Validates the whole batch, then applies what is valid in a fixed
    /// order: stream restart (eye size, refresh, plus bitrate if present),
    /// bitrate, resampling, DRS bounds, manual scale, Auto-DRS, ABR, codec.
    /// A repeated key keeps its last value. The revision grows once if
    /// anything changed.
    pub fn apply(
        &mut self,
        changes: &[SettingChange],
        stream: &mut impl StreamControl,
    ) -> ApplyReport {
        let mut batch: Vec<SettingChange> = Vec::with_capacity(changes.len());
        for change in changes {
            match batch.iter_mut().find(|queued| queued.key == change.key) {
                Some(queued) => queued.value = change.value,
                None => batch.push(*change),
            }
        }
        let mut outcomes: Vec<Option<SettingOutcome>> = vec![None; batch.len()];
        let mut errors: Vec<String> = Vec::new();

        // Validate. The manual scale is checked against the bounds after
        // the batch, and the bounds against each other.
        let mut proposed = self.settings;
        for (index, change) in batch.iter().enumerate() {
            if change.key == SettingKey::RenderScalePercent {
                continue;
            }
            match proposed.check(*change) {
                Ok(()) => proposed.store(*change),
                Err(reason) => outcomes[index] = Some(SettingOutcome::Rejected(reason)),
            }
        }
        if proposed.drs_min_percent > proposed.drs_max_percent {
            proposed.drs_min_percent = self.settings.drs_min_percent;
            proposed.drs_max_percent = self.settings.drs_max_percent;
            for (index, change) in batch.iter().enumerate() {
                if matches!(
                    change.key,
                    SettingKey::DrsMinPercent | SettingKey::DrsMaxPercent
                ) && outcomes[index].is_none()
                {
                    outcomes[index] = Some(SettingOutcome::Rejected(RejectReason::Conflict));
                }
            }
        }
        let geometry = [
            SettingKey::EyeWidth,
            SettingKey::EyeHeight,
            SettingKey::RefreshHz,
        ];
        let geometry_rejected = batch
            .iter()
            .zip(&outcomes)
            .any(|(change, outcome)| geometry.contains(&change.key) && outcome.is_some());
        if geometry_rejected {
            proposed.eye_width = self.settings.eye_width;
            proposed.eye_height = self.settings.eye_height;
            proposed.refresh_hz = self.settings.refresh_hz;
            for (index, change) in batch.iter().enumerate() {
                if geometry.contains(&change.key) && outcomes[index].is_none() {
                    outcomes[index] = Some(SettingOutcome::Rejected(RejectReason::Conflict));
                }
            }
        }
        if let Some(index) = position(&batch, SettingKey::RenderScalePercent) {
            match proposed.check(batch[index]) {
                Ok(()) => proposed.store(batch[index]),
                Err(reason) => outcomes[index] = Some(SettingOutcome::Rejected(reason)),
            }
        }
        let accepted = |key: SettingKey, outcomes: &[Option<SettingOutcome>]| {
            position(&batch, key).filter(|&index| outcomes[index].is_none())
        };
        let mut finish = |keys: &[SettingKey],
                          result: Result<SettingOutcome, String>,
                          outcomes: &mut [Option<SettingOutcome>],
                          settings: &mut ServerSettings| {
            let indices: Vec<usize> = keys
                .iter()
                .filter_map(|&key| accepted(key, outcomes))
                .collect();
            let outcome = match result {
                Ok(outcome) => {
                    for &index in &indices {
                        settings.store(batch[index]);
                    }
                    outcome
                }
                Err(error) => {
                    let names: Vec<&str> = indices
                        .iter()
                        .map(|&index| batch[index].key.name())
                        .collect();
                    errors.push(format!("{}: {error}", names.join(", ")));
                    SettingOutcome::Rejected(RejectReason::Failed)
                }
            };
            for index in indices {
                outcomes[index] = Some(outcome);
            }
        };

        // A sleeping headset keeps its scale whatever else changes it.
        let scale_moves = [
            SettingKey::EyeWidth,
            SettingKey::EyeHeight,
            SettingKey::RefreshHz,
            SettingKey::Codec,
            SettingKey::FoveationPercent,
            SettingKey::TenBitColor,
            SettingKey::DrsMinPercent,
            SettingKey::DrsMaxPercent,
            SettingKey::RenderScalePercent,
            SettingKey::AutoDrs,
        ]
        .iter()
        .any(|&key| accepted(key, &outcomes).is_some());

        let mut current = self.settings;
        let mut small = self.small_stream;
        let mut sleep_error = None;
        if accepted(SettingKey::FoveationPercent, &outcomes).is_some() {
            if let Err(error) = stream.set_foveation(proposed.foveation_percent) {
                finish(
                    &[SettingKey::FoveationPercent],
                    Err(error),
                    &mut outcomes,
                    &mut current,
                );
            }
        }
        let ten_bit = accepted(SettingKey::TenBitColor, &outcomes).is_some();
        if ten_bit {
            stream.set_ten_bit_color(proposed.ten_bit_color);
        }
        let restart_keys = [
            SettingKey::EyeWidth,
            SettingKey::EyeHeight,
            SettingKey::RefreshHz,
            SettingKey::Codec,
            SettingKey::FoveationPercent,
            SettingKey::TenBitColor,
        ];
        if restart_keys
            .iter()
            .any(|&key| accepted(key, &outcomes).is_some())
        {
            let mut restarted = false;
            let asleep = proposed.sleep_scale_percent != 0;
            let result = restart(stream, &proposed, asleep)
                .inspect(|_| small = asleep)
                .map(|did_restart| {
                    restarted = did_restart;
                    if did_restart {
                        SettingOutcome::RestartsStream
                    } else {
                        SettingOutcome::Applied
                    }
                });
            if ten_bit && result.is_err() {
                stream.set_ten_bit_color(self.settings.ten_bit_color);
            }
            if restarted {
                let keys = [
                    SettingKey::EyeWidth,
                    SettingKey::EyeHeight,
                    SettingKey::RefreshHz,
                    SettingKey::Codec,
                    SettingKey::BitrateKbps,
                    SettingKey::FoveationPercent,
                    SettingKey::TenBitColor,
                ];
                finish(&keys, result, &mut outcomes, &mut current);
                // A new stream starts Auto-DRS over at 100 % (clamped). With
                // only another codec, warp or depth the game goes on at its
                // manual scale.
                let same_picture = proposed.eye() == self.settings.eye()
                    && proposed.refresh_hz == self.settings.refresh_hz
                    && proposed.bitrate_kbps == self.settings.bitrate_kbps;
                if current.auto_drs || !same_picture {
                    current.render_scale_percent =
                        100.clamp(current.drs_min_percent, current.drs_max_percent);
                }
            } else {
                finish(&restart_keys, result, &mut outcomes, &mut current);
            }
        }
        if accepted(SettingKey::BitrateKbps, &outcomes).is_some() {
            let mut applied_kbps = None;
            let wanted_bps = if small {
                proposed.sleep_bitrate_bps()
            } else {
                proposed.bitrate_bps()
            };
            let result = stream.set_bitrate(wanted_bps).map(|applied| {
                applied_kbps = (!small).then_some(applied / 1_000);
                SettingOutcome::Applied
            });
            finish(
                &[SettingKey::BitrateKbps],
                result,
                &mut outcomes,
                &mut current,
            );
            // The encoder may round the request; keep what it runs at.
            if let Some(kbps) = applied_kbps {
                current.bitrate_kbps = kbps;
            }
        }
        if accepted(SettingKey::Resample, &outcomes).is_some() {
            let result = stream
                .set_resample(proposed.resample)
                .map(|()| SettingOutcome::Applied);
            finish(&[SettingKey::Resample], result, &mut outcomes, &mut current);
        }
        if accepted(SettingKey::SharpnessPercent, &outcomes).is_some() {
            let result = stream
                .set_sharpness(proposed.sharpness_percent)
                .map(|()| SettingOutcome::Applied);
            finish(
                &[SettingKey::SharpnessPercent],
                result,
                &mut outcomes,
                &mut current,
            );
        }
        let bounds = [SettingKey::DrsMinPercent, SettingKey::DrsMaxPercent];
        if bounds.iter().any(|&key| accepted(key, &outcomes).is_some()) {
            let result = stream
                .set_drs_bounds(proposed.drs_min_mille(), proposed.drs_max_mille())
                .map(|()| SettingOutcome::Applied);
            finish(&bounds, result, &mut outcomes, &mut current);
        }
        if accepted(SettingKey::RenderScalePercent, &outcomes).is_some() {
            let result = stream
                .set_manual_scale(proposed.render_scale_mille())
                .map(|()| SettingOutcome::Applied);
            let paused = result.is_ok();
            finish(
                &[SettingKey::RenderScalePercent],
                result,
                &mut outcomes,
                &mut current,
            );
            if paused {
                current.auto_drs = false;
            }
        }
        if accepted(SettingKey::AutoDrs, &outcomes).is_some() {
            let result = stream
                .set_auto_drs(proposed.auto_drs)
                .map(|()| SettingOutcome::Applied);
            finish(&[SettingKey::AutoDrs], result, &mut outcomes, &mut current);
        }
        let sleep_changes = accepted(SettingKey::SleepScalePercent, &outcomes).is_some();
        if sleep_changes || (scale_moves && current.sleep_scale_percent != 0) {
            let mut wanted = current;
            wanted.sleep_scale_percent = proposed.sleep_scale_percent;
            let asleep = wanted.sleep_scale_percent != 0;
            // The headset decodes and draws what it is sent, whatever the
            // game renders: asleep it is sent a smaller picture.
            let resized = if asleep != small && wanted.sleep_eye() != wanted.eye() {
                restart(stream, &wanted, asleep).map(|_| small = asleep)
            } else {
                Ok(())
            };
            let result = match (wanted.sleep_scale_mille(), resized) {
                (Some(mille), resized) => {
                    // The scale alone still rests the PC.
                    sleep_error = resized.err();
                    stream.set_manual_scale(if small {
                        wanted.scale_of_sleep_eye(mille)
                    } else {
                        mille
                    })
                }
                // Back to what the user had, Auto-DRS included. Refused, the
                // headset asks again.
                (None, resized) => resized
                    .and_then(|()| stream.set_manual_scale(wanted.render_scale_mille()))
                    .and_then(|()| match wanted.auto_drs {
                        true => stream.set_auto_drs(true),
                        false => Ok(()),
                    }),
            };
            if sleep_changes && result.is_ok() {
                stream.set_resting(asleep);
            }
            finish(
                &[SettingKey::SleepScalePercent],
                result.map(|()| SettingOutcome::Applied),
                &mut outcomes,
                &mut current,
            );
        }
        if accepted(SettingKey::SleepFpsCap, &outcomes).is_some() {
            let result = stream
                .set_vr_fps_cap((proposed.sleep_fps_cap != 0).then_some(proposed.sleep_fps_cap))
                .map(|()| SettingOutcome::Applied);
            finish(
                &[SettingKey::SleepFpsCap],
                result,
                &mut outcomes,
                &mut current,
            );
        }
        if accepted(SettingKey::Abr, &outcomes).is_some() {
            let result = stream
                .set_abr(proposed.abr)
                .map(|()| SettingOutcome::Applied);
            finish(&[SettingKey::Abr], result, &mut outcomes, &mut current);
        }
        let ssw = [SettingKey::SswMode, SettingKey::SswMotionBudgetKbps];
        if ssw.iter().any(|&key| accepted(key, &outcomes).is_some()) {
            let result = stream
                .set_ssw(proposed.ssw_mode, proposed.ssw_budget_kbps)
                .map(|()| SettingOutcome::Applied);
            finish(&ssw, result, &mut outcomes, &mut current);
        }
        if accepted(SettingKey::SswEstimator, &outcomes).is_some() {
            let result = match proposed.ssw_estimator {
                SswEstimator::Pc => Ok(SettingOutcome::Applied),
                SswEstimator::Headset => {
                    Err("estimation on the headset is not available yet (SSW plan PR-12)".into())
                }
            };
            finish(
                &[SettingKey::SswEstimator],
                result,
                &mut outcomes,
                &mut current,
            );
        }
        // The headset does these.
        for key in [SettingKey::SswReflex2, SettingKey::SswReflex2Hands] {
            if accepted(key, &outcomes).is_some() {
                finish(
                    &[key],
                    Ok(SettingOutcome::Applied),
                    &mut outcomes,
                    &mut current,
                );
            }
        }
        if accepted(SettingKey::PhaseSync, &outcomes).is_some() {
            stream.set_phase_sync(proposed.phase_sync);
            finish(
                &[SettingKey::PhaseSync],
                Ok(SettingOutcome::Applied),
                &mut outcomes,
                &mut current,
            );
        }
        let audio = [
            SettingKey::AudioEnabled,
            SettingKey::AudioVolumePercent,
            SettingKey::MicEnabled,
            SettingKey::MicGainPercent,
        ];
        if audio.iter().any(|&key| accepted(key, &outcomes).is_some()) {
            let result = stream
                .set_audio(
                    proposed.audio_enabled,
                    proposed.audio_volume_percent,
                    proposed.mic_enabled,
                    proposed.mic_gain_percent,
                )
                .map(|()| SettingOutcome::Applied);
            finish(&audio, result, &mut outcomes, &mut current);
        }
        let desktop = [
            SettingKey::DesktopResolution,
            SettingKey::DesktopBitrateKbps,
        ];
        if desktop
            .iter()
            .any(|&key| accepted(key, &outcomes).is_some())
        {
            let result = stream
                .set_desktop_video(proposed.desktop_resolution, proposed.desktop_bitrate_kbps)
                .map(|()| SettingOutcome::Applied);
            finish(&desktop, result, &mut outcomes, &mut current);
        }
        let body = [
            SettingKey::BodySource,
            SettingKey::BodyTracking,
            SettingKey::BodyHeightCm,
            SettingKey::BodySmoothingPercent,
            SettingKey::BodyStepLengthPercent,
            SettingKey::BodySitMode,
            SettingKey::BodyMetaSupervisor,
            SettingKey::BodyMetaLegLock,
            SettingKey::BodyProfile,
            SettingKey::BodyFloorStanding,
            SettingKey::BodyFloorSeated,
        ];
        if body.iter().any(|&key| accepted(key, &outcomes).is_some()) {
            let result = stream
                .set_body_source(proposed.body_source)
                .and_then(|()| stream.set_body(proposed.body_config()))
                .and_then(|()| stream.set_meta_body(proposed.meta_body_config()))
                .map(|()| SettingOutcome::Applied);
            finish(&body, result, &mut outcomes, &mut current);
        }

        let streamers = [
            SettingKey::ClipsEnabled,
            SettingKey::ClipSeconds,
            SettingKey::ClipQuality,
            SettingKey::ClipMic,
            SettingKey::MirrorEnabled,
            SettingKey::SpectatorResolution,
            SettingKey::SpectatorView,
            SettingKey::ClipCodec,
        ];
        if streamers
            .iter()
            .any(|&key| accepted(key, &outcomes).is_some())
        {
            let result = stream
                .set_streamers(proposed.streamers)
                .map(|()| SettingOutcome::Applied);
            finish(&streamers, result, &mut outcomes, &mut current);
        }

        if accepted(SettingKey::ControllerSafeguards, &outcomes).is_some() {
            let result = stream
                .set_controller_safeguards(proposed.controller_safeguards)
                .map(|()| SettingOutcome::Applied);
            finish(
                &[SettingKey::ControllerSafeguards],
                result,
                &mut outcomes,
                &mut current,
            );
        }

        if accepted(SettingKey::HandTracking, &outcomes).is_some() {
            let result = stream
                .set_hand_tracking(proposed.hand_tracking)
                .map(|()| SettingOutcome::Applied);
            finish(
                &[SettingKey::HandTracking],
                result,
                &mut outcomes,
                &mut current,
            );
        }

        if accepted(SettingKey::SpaceDragSpeedPercent, &outcomes).is_some() {
            let result = stream
                .set_space_drag_speed(proposed.space_drag_speed_percent)
                .map(|()| SettingOutcome::Applied);
            finish(
                &[SettingKey::SpaceDragSpeedPercent],
                result,
                &mut outcomes,
                &mut current,
            );
        }

        // Read by the main loop's physical tracker detector and by the
        // headset: nothing to apply.
        finish(
            &[SettingKey::BodyAutoReal, SettingKey::BodyMetaFidelity],
            Ok(SettingOutcome::Applied),
            &mut outcomes,
            &mut current,
        );

        let results: Vec<SettingResult> = batch
            .iter()
            .zip(&outcomes)
            .map(|(change, outcome)| SettingResult {
                key: change.key,
                outcome: outcome.unwrap_or(SettingOutcome::Rejected(RejectReason::Failed)),
            })
            .collect();
        if current != self.settings {
            self.revision = self.revision.wrapping_add(1).max(1);
        }
        let before = self.settings;
        self.settings = current;
        self.small_stream = small;
        let mut messages: Vec<String> = results
            .iter()
            .map(|result| self.describe(*result, &before))
            .collect();
        messages.extend(errors.into_iter().map(|error| format!("  failed: {error}")));
        messages
            .extend(sleep_error.map(|error| format!("  asleep at the usual stream size: {error}")));
        ApplyReport {
            revision: self.revision,
            results,
            messages,
        }
    }

    fn describe(&self, result: SettingResult, before: &ServerSettings) -> String {
        let name = result.key.name();
        let value = self.settings.display(result.key);
        match result.outcome {
            SettingOutcome::Applied => format!("SET {name} = {value}"),
            SettingOutcome::RestartsStream => format!("SET {name} = {value} (stream restarted)"),
            SettingOutcome::NextLaunch => {
                format!("SET {name} = {value} (takes effect next launch; 'save' to keep it)")
            }
            SettingOutcome::Rejected(reason) => {
                let range = match before.range(result.key) {
                    SettingRange::U32 { min, max, .. } if reason == RejectReason::OutOfRange => {
                        format!(", valid {}", range_text(result.key, min, max))
                    }
                    _ => String::new(),
                };
                format!("REJECTED {name}: {}{range}; keeps {value}", reason.as_str())
            }
        }
    }
}

/// A stream of the size the user chose or, asleep, of the sleeping one.
fn restart(
    stream: &mut impl StreamControl,
    settings: &ServerSettings,
    asleep: bool,
) -> Result<bool, String> {
    let ((width, height), bitrate_bps) = if asleep {
        (settings.sleep_eye(), settings.sleep_bitrate_bps())
    } else {
        (settings.eye(), settings.bitrate_bps())
    };
    stream.restart_stream(
        width,
        height,
        settings.refresh_millihz(),
        bitrate_bps,
        settings.codec,
    )
}

fn range_text(key: SettingKey, min: u32, max: u32) -> String {
    match key {
        SettingKey::BitrateKbps | SettingKey::DesktopBitrateKbps => {
            format!("{}..{} Mbps", min / 1_000, max / 1_000)
        }
        SettingKey::RenderScalePercent
        | SettingKey::DrsMinPercent
        | SettingKey::DrsMaxPercent
        | SettingKey::AudioVolumePercent
        | SettingKey::MicGainPercent => {
            format!("{min}..{max} %")
        }
        SettingKey::RefreshHz => format!("{min}..{max} Hz"),
        SettingKey::SswMotionBudgetKbps => format!("{min}..{max} kbps"),
        _ => format!("{min}..{max}"),
    }
}

fn position(batch: &[SettingChange], key: SettingKey) -> Option<usize> {
    batch.iter().position(|change| change.key == key)
}

#[cfg(test)]
mod tests {
    use super::super::settings::CodecPreference;
    use super::*;

    /// Records calls; fails the ones listed in `fail`.
    #[derive(Default)]
    struct Recorder {
        calls: Vec<String>,
        fail: Vec<&'static str>,
    }

    impl Recorder {
        fn call(&mut self, name: &'static str, detail: String) -> Result<(), String> {
            self.calls.push(format!("{name} {detail}"));
            if self.fail.contains(&name) {
                Err(format!("{name} refused"))
            } else {
                Ok(())
            }
        }
    }

    impl StreamControl for Recorder {
        fn restart_stream(
            &mut self,
            w: u32,
            h: u32,
            mhz: u32,
            bps: u32,
            codec: CodecPreference,
        ) -> Result<bool, String> {
            self.call("restart", format!("{w}x{h}@{mhz} {bps} {}", codec.name()))
                .map(|()| true)
        }
        fn set_bitrate(&mut self, bps: u32) -> Result<u32, String> {
            self.call("bitrate", bps.to_string()).map(|()| bps)
        }
        fn set_abr(&mut self, enabled: bool) -> Result<(), String> {
            self.call("abr", enabled.to_string())
        }
        fn set_resample(&mut self, quality: ResampleQuality) -> Result<(), String> {
            self.call("resample", quality.as_str().to_owned())
        }
        fn set_sharpness(&mut self, percent: u8) -> Result<(), String> {
            self.call("sharpness", percent.to_string())
        }
        fn set_drs_bounds(&mut self, min: u16, max: u16) -> Result<(), String> {
            self.call("bounds", format!("{min}..{max}"))
        }
        fn set_manual_scale(&mut self, mille: u16) -> Result<(), String> {
            self.call("scale", mille.to_string())
        }
        fn set_auto_drs(&mut self, enabled: bool) -> Result<(), String> {
            self.call("drs", enabled.to_string())
        }
        fn set_ssw(&mut self, mode: SswMode, budget_kbps: u32) -> Result<(), String> {
            self.call("ssw", format!("{} {budget_kbps}", mode.name()))
        }
        fn set_vr_fps_cap(&mut self, fps: Option<u16>) -> Result<(), String> {
            self.call("cap", fps.map_or("off".to_owned(), |fps| fps.to_string()))
        }
        fn set_resting(&mut self, resting: bool) {
            self.calls.push(format!("resting {resting}"));
        }
        fn set_audio(
            &mut self,
            audio_enabled: bool,
            audio_volume_percent: u16,
            mic_enabled: bool,
            mic_gain_percent: u16,
        ) -> Result<(), String> {
            self.call(
                "audio",
                format!("{audio_enabled} {audio_volume_percent} {mic_enabled} {mic_gain_percent}"),
            )
        }
        fn set_controller_safeguards(&mut self, enabled: bool) -> Result<(), String> {
            self.call("safeguards", enabled.to_string())
        }
        fn set_hand_tracking(&mut self, enabled: bool) -> Result<(), String> {
            self.call("hand_tracking", enabled.to_string())
        }
        fn set_foveation(&mut self, percent: u8) -> Result<(), String> {
            self.call("foveation", percent.to_string())
        }
        fn set_ten_bit_color(&mut self, on: bool) {
            self.calls.push(format!("ten_bit {on}"));
        }
        fn set_body_source(
            &mut self,
            source: crate::body_source::BodySource,
        ) -> Result<(), String> {
            self.call("source", source.name().to_owned())
        }
        fn set_body(&mut self, config: Option<snail_body::BodyConfig>) -> Result<(), String> {
            self.call(
                "body",
                config.map_or("off".to_owned(), |c| c.trackers.count().to_string()),
            )
        }
        fn set_meta_body(
            &mut self,
            config: Option<crate::meta_body::MetaBodyConfig>,
        ) -> Result<(), String> {
            // Only the active case: every other source test stays readable.
            match config {
                Some(c) => self.call("meta", format!("{} {:?}", c.trackers.count(), c.profile)),
                None => Ok(()),
            }
        }
    }

    fn change(key: SettingKey, value: SettingValue) -> SettingChange {
        SettingChange::new(key, value)
    }

    fn u32_change(key: SettingKey, value: u32) -> SettingChange {
        change(key, SettingValue::U32(value))
    }

    #[test]
    fn ssw_mode_and_budget_apply_together_and_headset_is_refused() {
        let mut applier = ControlApplier::new(ServerSettings::default());
        assert_eq!(applier.settings().ssw_mode, SswMode::Off);
        assert!(!applier.settings().ssw_reflex2);
        let mut stream = Recorder::default();
        let report = applier.apply(
            &[
                change(
                    SettingKey::SswMode,
                    SettingValue::Choice(SswMode::LockedHalf.index()),
                ),
                u32_change(SettingKey::SswMotionBudgetKbps, 3_000),
            ],
            &mut stream,
        );
        assert_eq!(stream.calls, ["ssw locked-half 3000"]);
        assert_eq!(
            report.outcome(SettingKey::SswMode),
            Some(SettingOutcome::Applied)
        );
        assert_eq!(applier.settings().ssw_budget_kbps, 3_000);
        let report = applier.apply(
            &[u32_change(SettingKey::SswMotionBudgetKbps, 9_000)],
            &mut stream,
        );
        assert_eq!(
            report.outcome(SettingKey::SswMotionBudgetKbps),
            Some(SettingOutcome::Rejected(RejectReason::OutOfRange))
        );
        let report = applier.apply(
            &[change(SettingKey::SswEstimator, SettingValue::Choice(1))],
            &mut stream,
        );
        assert_eq!(
            report.outcome(SettingKey::SswEstimator),
            Some(SettingOutcome::Rejected(RejectReason::Failed))
        );
        assert_eq!(applier.settings().ssw_estimator, SswEstimator::Pc);
        assert_eq!(stream.calls.len(), 1, "no stream call for the estimator");
    }

    #[test]
    fn body_source_drives_the_estimator_and_setting_24_stays_compatible() {
        use crate::body_source::BodySource;
        let mut applier = ControlApplier::new(ServerSettings::default());
        assert_eq!(applier.settings().body_source, BodySource::Off);
        assert!(applier.settings().body_auto_real);
        assert_eq!(
            applier.settings().value(SettingKey::BodyTracking),
            SettingValue::Choice(0)
        );
        let mut stream = Recorder::default();

        // The Tracking bubble picks the estimator: its last set (six) runs.
        let report = applier.apply(
            &[change(SettingKey::BodySource, SettingValue::Choice(1))],
            &mut stream,
        );
        assert_eq!(
            report.outcome(SettingKey::BodySource),
            Some(SettingOutcome::Applied)
        );
        assert_eq!(stream.calls, ["source estimated", "body 6"]);
        assert_eq!(
            applier.settings().value(SettingKey::BodyTracking),
            SettingValue::Choice(2)
        );

        // SlimeVR: the estimator stops, setting 24 reads off for old headsets.
        stream.calls.clear();
        applier.apply(
            &[change(SettingKey::BodySource, SettingValue::Choice(2))],
            &mut stream,
        );
        assert_eq!(stream.calls, ["source slimevr", "body off"]);
        assert_eq!(
            applier.settings().value(SettingKey::BodyTracking),
            SettingValue::Choice(0)
        );

        // An old headset (or `fbt 8`) turns the estimator on with 8...
        stream.calls.clear();
        applier.apply(
            &[change(SettingKey::BodyTracking, SettingValue::Choice(3))],
            &mut stream,
        );
        assert_eq!(stream.calls, ["source estimated", "body 8"]);
        assert_eq!(applier.settings().body_source, BodySource::Estimated);
        // ...and `fbt off` stops it, keeping the set for next time.
        applier.apply(
            &[change(SettingKey::BodyTracking, SettingValue::Choice(0))],
            &mut stream,
        );
        assert_eq!(applier.settings().body_source, BodySource::Off);
        assert_eq!(applier.settings().body_tracking, 3);

        // Setting 24 = off does not touch a SlimeVR source.
        applier.apply(
            &[change(SettingKey::BodySource, SettingValue::Choice(2))],
            &mut stream,
        );
        applier.apply(
            &[change(SettingKey::BodyTracking, SettingValue::Choice(0))],
            &mut stream,
        );
        assert_eq!(applier.settings().body_source, BodySource::SlimeVr);

        // The detector switch is plain state.
        let report = applier.apply(
            &[change(SettingKey::BodyAutoReal, SettingValue::Bool(false))],
            &mut stream,
        );
        assert_eq!(
            report.outcome(SettingKey::BodyAutoReal),
            Some(SettingOutcome::Applied)
        );
        assert!(!applier.settings().body_auto_real);
    }

    #[test]
    fn meta_source_configures_its_supervisor_and_shares_setting_24() {
        use crate::body_source::BodySource;
        let mut applier = ControlApplier::new(ServerSettings::default());
        let mut stream = Recorder::default();
        let apply = |applier: &mut ControlApplier, stream: &mut Recorder, key, value| {
            stream.calls.clear();
            let report = applier.apply(&[change(key, value)], stream);
            assert_eq!(report.outcome(key), Some(SettingOutcome::Applied));
        };
        apply(
            &mut applier,
            &mut stream,
            SettingKey::BodySource,
            SettingValue::Choice(4),
        );
        assert_eq!(
            stream.calls,
            ["source meta", "body off", "meta 6 Some(Balanced)"]
        );
        // The number of trackers keeps the source.
        apply(
            &mut applier,
            &mut stream,
            SettingKey::BodyTracking,
            SettingValue::Choice(3),
        );
        assert_eq!(applier.settings().body_source, BodySource::Meta);
        assert!(stream.calls.contains(&"meta 8 Some(Balanced)".to_owned()));
        apply(
            &mut applier,
            &mut stream,
            SettingKey::BodyMetaSupervisor,
            SettingValue::Choice(0),
        );
        assert!(stream.calls.contains(&"meta 8 None".to_owned()));
        // The headset acts on the fidelity; here it is plain state.
        apply(
            &mut applier,
            &mut stream,
            SettingKey::BodyMetaFidelity,
            SettingValue::Bool(false),
        );
        assert!(stream.calls.is_empty());
        apply(
            &mut applier,
            &mut stream,
            SettingKey::BodyTracking,
            SettingValue::Choice(0),
        );
        assert_eq!(applier.settings().body_source, BodySource::Off);
    }

    #[test]
    fn body_proportions_reach_the_estimator_only_when_accepted() {
        use crate::body_proportions::BodyProportionsMm;
        use snail_protocol::BodyPart;
        let mut applier = ControlApplier::new(ServerSettings {
            body_source: crate::body_source::BodySource::Estimated,
            ..ServerSettings::default()
        });
        let revision = applier.revision();
        let mut stream = Recorder::default();
        let mut next = BodyProportionsMm::default();
        next.set(BodyPart::UpperArm, Some(310));
        applier.set_body_proportions(next, &mut stream).unwrap();
        assert_eq!(stream.calls, ["body 6"]);
        assert_eq!(applier.settings().body_proportions, next);
        let config = applier.settings().body_config().unwrap();
        assert_eq!(config.proportions.upper_arm, Some(0.31));
        assert_eq!(applier.revision(), revision, "not a wire setting");

        // Same value: nothing to do. Estimator refuses: kept as before.
        applier.set_body_proportions(next, &mut stream).unwrap();
        assert_eq!(stream.calls.len(), 1);
        stream.fail.push("body");
        let mut other = next;
        other.set(BodyPart::LowerArm, Some(250));
        assert!(applier.set_body_proportions(other, &mut stream).is_err());
        assert_eq!(applier.settings().body_proportions, next);
    }

    #[test]
    fn controller_safeguards_are_off_by_default_and_apply_live() {
        let mut applier = ControlApplier::new(ServerSettings::default());
        assert!(!applier.settings().controller_safeguards);
        let mut stream = Recorder::default();
        let report = applier.apply(
            &[change(
                SettingKey::ControllerSafeguards,
                SettingValue::Bool(true),
            )],
            &mut stream,
        );
        assert_eq!(
            report.outcome(SettingKey::ControllerSafeguards),
            Some(SettingOutcome::Applied)
        );
        assert_eq!(stream.calls, ["safeguards true"]);
        assert!(applier.settings().controller_safeguards);

        stream.fail.push("safeguards");
        let report = applier.apply(
            &[change(
                SettingKey::ControllerSafeguards,
                SettingValue::Bool(false),
            )],
            &mut stream,
        );
        assert_eq!(
            report.outcome(SettingKey::ControllerSafeguards),
            Some(SettingOutcome::Rejected(RejectReason::Failed))
        );
        assert!(applier.settings().controller_safeguards, "kept on failure");
    }

    #[test]
    fn foveated_encoding_is_50_percent_by_default_and_restarts_the_stream() {
        let mut applier = ControlApplier::new(ServerSettings::default());
        let mut stream = Recorder::default();
        assert_eq!(applier.settings().foveation_percent, 50);

        let report = applier.apply(
            &[change(SettingKey::FoveationPercent, SettingValue::U32(80))],
            &mut stream,
        );

        assert_eq!(
            report.outcome(SettingKey::FoveationPercent),
            Some(SettingOutcome::RestartsStream)
        );
        assert_eq!(stream.calls[0], "foveation 80");
        assert!(stream.calls[1].starts_with("restart"));
        assert_eq!(applier.settings().foveation_percent, 80);
    }

    #[test]
    fn ten_bit_color_restarts_the_stream_and_keeps_the_manual_scale() {
        let mut applier = ControlApplier::new(ServerSettings {
            auto_drs: false,
            render_scale_percent: 60,
            ..ServerSettings::default()
        });
        let mut stream = Recorder::default();
        assert!(!applier.settings().ten_bit_color);
        let on = [change(SettingKey::TenBitColor, SettingValue::Bool(true))];

        let report = applier.apply(&on, &mut stream);

        assert_eq!(
            report.outcome(SettingKey::TenBitColor),
            Some(SettingOutcome::RestartsStream)
        );
        assert_eq!(stream.calls[0], "ten_bit true");
        assert!(stream.calls[1].starts_with("restart"));
        assert!(applier.settings().ten_bit_color);
        assert_eq!(applier.settings().render_scale_percent, 60);

        // A refused restart leaves the wish as it was.
        let mut failing = Recorder {
            fail: vec!["restart"],
            ..Recorder::default()
        };
        let off = [change(SettingKey::TenBitColor, SettingValue::Bool(false))];
        let report = applier.apply(&off, &mut failing);
        assert_eq!(
            report.outcome(SettingKey::TenBitColor),
            Some(SettingOutcome::Rejected(RejectReason::Failed))
        );
        assert_eq!(failing.calls.first().unwrap(), "ten_bit false");
        assert_eq!(failing.calls.last().unwrap(), "ten_bit true");
        assert!(applier.settings().ten_bit_color);
    }

    #[test]
    fn hand_tracking_is_off_by_default_and_applies_live() {
        let mut applier = ControlApplier::new(ServerSettings::default());
        assert!(!applier.settings().hand_tracking);
        let mut stream = Recorder::default();
        let report = applier.apply(
            &[change(SettingKey::HandTracking, SettingValue::Bool(true))],
            &mut stream,
        );
        assert_eq!(
            report.outcome(SettingKey::HandTracking),
            Some(SettingOutcome::Applied)
        );
        assert_eq!(stream.calls, ["hand_tracking true"]);
        assert!(applier.settings().hand_tracking);

        let report = applier.apply(
            &[change(SettingKey::HandTracking, SettingValue::Bool(false))],
            &mut stream,
        );
        assert_eq!(
            report.outcome(SettingKey::HandTracking),
            Some(SettingOutcome::Applied)
        );
        assert_eq!(stream.calls, ["hand_tracking true", "hand_tracking false"]);
        assert!(!applier.settings().hand_tracking);
    }

    #[test]
    fn live_bitrate_change_bumps_the_revision() {
        let mut applier = ControlApplier::new(ServerSettings::default());
        let mut stream = Recorder::default();
        let report = applier.apply(&[u32_change(SettingKey::BitrateKbps, 45_000)], &mut stream);
        assert_eq!(
            report.outcome(SettingKey::BitrateKbps),
            Some(SettingOutcome::Applied)
        );
        assert_eq!(stream.calls, ["bitrate 45000000"]);
        assert_eq!(applier.settings().bitrate_kbps, 45_000);
        assert_eq!((report.revision, applier.revision()), (2, 2));
        assert_eq!(report.messages, ["SET bitrate_mbps = 45 Mbps"]);
    }

    #[test]
    fn resize_with_bitrate_is_one_stream_restart() {
        let mut applier = ControlApplier::new(ServerSettings::default());
        let mut stream = Recorder::default();
        let report = applier.apply(
            &[
                u32_change(SettingKey::EyeWidth, 1_600),
                u32_change(SettingKey::EyeHeight, 1_792),
                u32_change(SettingKey::BitrateKbps, 70_000),
            ],
            &mut stream,
        );
        assert_eq!(stream.calls, ["restart 1600x1792@90000 70000000 auto"]);
        for key in [
            SettingKey::EyeWidth,
            SettingKey::EyeHeight,
            SettingKey::BitrateKbps,
        ] {
            assert_eq!(report.outcome(key), Some(SettingOutcome::RestartsStream));
        }
        assert_eq!(applier.settings().eye_width, 1_600);
    }

    #[test]
    fn out_of_range_values_are_rejected_without_touching_the_stream() {
        let mut applier = ControlApplier::new(ServerSettings::default());
        let mut stream = Recorder::default();
        let report = applier.apply(
            &[
                u32_change(SettingKey::RenderScalePercent, 160),
                u32_change(SettingKey::RefreshHz, 240),
            ],
            &mut stream,
        );
        assert!(stream.calls.is_empty());
        assert_eq!(
            report.outcome(SettingKey::RenderScalePercent),
            Some(SettingOutcome::Rejected(RejectReason::OutOfRange))
        );
        assert_eq!(report.revision, 1, "nothing changed");
        assert_eq!(
            report.messages[0],
            "REJECTED render_scale: out of range, valid 20..150 %; keeps 100 %"
        );
    }

    #[test]
    fn manual_scale_ranges_over_20_to_150_regardless_of_the_drs_bounds() {
        for percent in [20, 45, 70, 100, 125, 150] {
            let mut applier = ControlApplier::new(ServerSettings {
                auto_drs: true,
                ..ServerSettings::default()
            });
            let mut stream = Recorder::default();
            let report = applier.apply(
                &[u32_change(SettingKey::RenderScalePercent, percent)],
                &mut stream,
            );
            assert_eq!(stream.calls, [format!("scale {}", percent * 10)]);
            assert_eq!(
                report.outcome(SettingKey::RenderScalePercent),
                Some(SettingOutcome::Applied)
            );
            assert_eq!(applier.settings().render_scale_percent, percent as u16);
            assert_eq!(
                (
                    applier.settings().drs_min_percent,
                    applier.settings().drs_max_percent
                ),
                (70, 100),
                "the Auto-DRS bounds are untouched"
            );
            assert!(
                !applier.settings().auto_drs,
                "a manual scale pauses Auto-DRS"
            );
        }
    }

    #[test]
    fn a_sleeping_headset_lowers_the_scale_and_gives_back_what_the_user_had() {
        // By hand at 120 %: asleep at 30 %, awake at 120 % again.
        let mut applier = ControlApplier::new(ServerSettings {
            render_scale_percent: 120,
            ..ServerSettings::default()
        });
        let mut stream = Recorder::default();
        applier.apply(
            &[
                u32_change(SettingKey::SleepScalePercent, 30),
                u32_change(SettingKey::SleepFpsCap, 30),
            ],
            &mut stream,
        );
        // The stream shrinks to half the side: 60 % of it is 30 % of the eye.
        let restarts = |settings: &ServerSettings| {
            let call = |(w, h): (u32, u32), bps| {
                let (mhz, codec) = (settings.refresh_millihz(), settings.codec.name());
                format!("restart {w}x{h}@{mhz} {bps} {codec}")
            };
            (
                call(settings.sleep_eye(), settings.sleep_bitrate_bps()),
                call(settings.eye(), settings.bitrate_bps()),
            )
        };
        let (small, usual) = restarts(applier.settings());
        let asleep = applier.settings().scale_of_sleep_eye(300);
        assert!((590..=600).contains(&asleep), "{asleep}");
        let asleep = format!("scale {asleep}");
        assert_eq!(stream.calls, [&small, &asleep, "resting true", "cap 30"]);
        assert_eq!(applier.settings().render_scale_percent, 120);
        // Another scale meanwhile is kept for later, not shown.
        stream.calls.clear();
        applier.apply(
            &[u32_change(SettingKey::RenderScalePercent, 90)],
            &mut stream,
        );
        assert_eq!(stream.calls, ["scale 900", &asleep]);
        stream.calls.clear();
        assert_eq!(applier.end_sleep(&mut stream).len(), 2);
        assert_eq!(
            stream.calls,
            [&usual, "scale 900", "resting false", "cap off"]
        );
        assert!(applier.end_sleep(&mut stream).is_empty());

        // With Auto-DRS the automatic scale comes back.
        let mut applier = ControlApplier::new(ServerSettings {
            auto_drs: true,
            ..ServerSettings::default()
        });
        stream.calls.clear();
        applier.apply(
            &[u32_change(SettingKey::SleepScalePercent, 20)],
            &mut stream,
        );
        assert!(applier.settings().auto_drs);
        applier.apply(&[u32_change(SettingKey::SleepScalePercent, 0)], &mut stream);
        let calls: Vec<&str> = stream.calls.iter().map(String::as_str).collect();
        let [first, scale, "resting true", second, "scale 1000", "drs true", "resting false"] =
            calls[..]
        else {
            panic!("{calls:?}");
        };
        let (small, usual) = restarts(applier.settings());
        assert_eq!((first, second), (small.as_str(), usual.as_str()));
        assert!(
            scale.starts_with("scale 3") || scale == "scale 400",
            "{scale}"
        );
    }

    #[test]
    fn what_changes_while_asleep_waits_for_the_morning() {
        let mut applier = ControlApplier::new(ServerSettings::default());
        let mut stream = Recorder::default();
        let sleep = |percent| u32_change(SettingKey::SleepScalePercent, percent);
        applier.apply(&[sleep(50)], &mut stream);
        stream.calls.clear();
        applier.apply(
            &[
                u32_change(SettingKey::EyeWidth, 1_600),
                u32_change(SettingKey::EyeHeight, 1_600),
                u32_change(SettingKey::BitrateKbps, 80_000),
            ],
            &mut stream,
        );
        assert!(
            stream.calls[0].starts_with("restart 800x800@"),
            "{:?}",
            stream.calls
        );
        assert!(stream.calls[0].contains(" 20000000 "), "{:?}", stream.calls);
        assert_eq!(stream.calls[1..], ["scale 1000"]);
        stream.calls.clear();
        // A new bitrate is the one of the morning, not of the small stream.
        applier.apply(&[u32_change(SettingKey::BitrateKbps, 60_000)], &mut stream);
        assert_eq!(stream.calls, ["bitrate 15000000"]);
        assert_eq!(applier.settings().bitrate_kbps, 60_000);
        stream.calls.clear();
        applier.apply(&[sleep(0)], &mut stream);
        assert!(
            stream.calls[0].starts_with("restart 1600x1600@"),
            "{:?}",
            stream.calls
        );
        assert!(stream.calls[0].contains(" 60000000 "), "{:?}", stream.calls);
    }

    #[test]
    fn a_stream_that_does_not_shrink_still_sleeps_and_one_that_does_not_grow_is_asked_again() {
        let mut applier = ControlApplier::new(ServerSettings::default());
        let sleep = |percent| u32_change(SettingKey::SleepScalePercent, percent);
        let mut stuck = Recorder {
            fail: vec!["restart"],
            ..Recorder::default()
        };
        let report = applier.apply(&[sleep(30)], &mut stuck);
        assert_eq!(
            report.outcome(SettingKey::SleepScalePercent),
            Some(SettingOutcome::Applied)
        );
        assert_eq!(stuck.calls[1..], ["scale 300", "resting true"]);
        // It never shrank, so there is nothing to grow back.
        stuck.calls.clear();
        applier.apply(&[sleep(0)], &mut stuck);
        assert!(!stuck.calls.iter().any(|call| call.starts_with("restart")));

        let mut stream = Recorder::default();
        applier.apply(&[sleep(30)], &mut stream);
        stuck.calls.clear();
        applier.apply(&[sleep(0)], &mut stuck);
        assert_eq!(applier.settings().sleep_scale_percent, 30);
        stream.calls.clear();
        applier.apply(&[sleep(0)], &mut stream);
        assert!(stream.calls[0].starts_with("restart "));
        assert_eq!(applier.settings().sleep_scale_percent, 0);
    }

    #[test]
    fn sleep_never_raises_the_scale_and_refuses_what_is_out_of_range() {
        let mut applier = ControlApplier::new(ServerSettings {
            render_scale_percent: 25,
            ..ServerSettings::default()
        });
        let mut stream = Recorder::default();
        applier.apply(
            &[u32_change(SettingKey::SleepScalePercent, 50)],
            &mut stream,
        );
        let mille = applier.settings().scale_of_sleep_eye(250);
        assert!((490..=500).contains(&mille), "{mille}");
        assert_eq!(
            stream.calls[1..],
            [format!("scale {mille}"), "resting true".into()]
        );
        for (key, value) in [
            (SettingKey::SleepScalePercent, 19),
            (SettingKey::SleepScalePercent, 101),
            (SettingKey::SleepFpsCap, 9),
            (SettingKey::SleepFpsCap, 145),
        ] {
            let report = applier.apply(&[u32_change(key, value)], &mut stream);
            assert_eq!(
                report.outcome(key),
                Some(SettingOutcome::Rejected(RejectReason::OutOfRange)),
                "{key:?} {value}"
            );
        }
    }

    #[test]
    fn manual_scale_below_20_or_above_150_is_rejected() {
        for percent in [0, 15, 19, 155, 200] {
            let mut applier = ControlApplier::new(ServerSettings::default());
            let mut stream = Recorder::default();
            let report = applier.apply(
                &[u32_change(SettingKey::RenderScalePercent, percent)],
                &mut stream,
            );
            assert!(stream.calls.is_empty());
            assert_eq!(
                report.outcome(SettingKey::RenderScalePercent),
                Some(SettingOutcome::Rejected(RejectReason::OutOfRange)),
                "{percent} %"
            );
        }
    }

    #[test]
    fn drs_bounds_accept_the_whole_20_to_150_range() {
        let mut applier = ControlApplier::new(ServerSettings::default());
        let mut stream = Recorder::default();
        applier.apply(
            &[
                u32_change(SettingKey::DrsMinPercent, 20),
                u32_change(SettingKey::DrsMaxPercent, 150),
            ],
            &mut stream,
        );
        assert_eq!(stream.calls, ["bounds 200..1500"]);
        assert_eq!(applier.settings().drs_min_percent, 20);
        assert_eq!(applier.settings().drs_max_percent, 150);
    }

    #[test]
    fn crossed_drs_bounds_conflict() {
        let mut applier = ControlApplier::new(ServerSettings::default());
        let mut stream = Recorder::default();
        let report = applier.apply(
            &[
                u32_change(SettingKey::DrsMinPercent, 90),
                u32_change(SettingKey::DrsMaxPercent, 80),
            ],
            &mut stream,
        );
        assert!(stream.calls.is_empty());
        assert_eq!(
            report.outcome(SettingKey::DrsMinPercent),
            Some(SettingOutcome::Rejected(RejectReason::Conflict))
        );
        assert_eq!(applier.settings().drs_max_percent, 100);
    }

    #[test]
    fn narrowing_the_bounds_keeps_the_manual_scale() {
        let mut applier = ControlApplier::new(ServerSettings::default());
        let mut stream = Recorder::default();
        applier.apply(&[u32_change(SettingKey::DrsMaxPercent, 90)], &mut stream);
        assert_eq!(applier.settings().render_scale_percent, 100);
    }

    #[test]
    fn a_failing_stream_keeps_the_previous_value() {
        let mut applier = ControlApplier::new(ServerSettings::default());
        let mut stream = Recorder {
            fail: vec!["restart"],
            ..Recorder::default()
        };
        let report = applier.apply(&[u32_change(SettingKey::EyeWidth, 1_024)], &mut stream);
        assert_eq!(
            report.outcome(SettingKey::EyeWidth),
            Some(SettingOutcome::Rejected(RejectReason::Failed))
        );
        assert_eq!(applier.settings().eye_width, 640);
        assert_eq!(report.revision, 1);
        assert_eq!(report.messages[1], "  failed: eye_width: restart refused");
    }

    #[test]
    fn scale_then_auto_drs_in_one_batch_resumes_auto() {
        let mut applier = ControlApplier::new(ServerSettings::default());
        let mut stream = Recorder::default();
        applier.apply(
            &[
                change(SettingKey::AutoDrs, SettingValue::Bool(true)),
                u32_change(SettingKey::RenderScalePercent, 80),
            ],
            &mut stream,
        );
        assert_eq!(stream.calls, ["scale 800", "drs true"]);
        assert!(applier.settings().auto_drs);
        assert_eq!(applier.settings().render_scale_percent, 80);
    }

    #[test]
    fn auto_drs_defaults_off_and_toggles_cleanly() {
        let mut applier = ControlApplier::new(ServerSettings::default());
        assert!(!applier.settings().auto_drs);
        let mut stream = Recorder::default();
        let on = applier.apply(
            &[change(SettingKey::AutoDrs, SettingValue::Bool(true))],
            &mut stream,
        );
        assert_eq!(
            on.outcome(SettingKey::AutoDrs),
            Some(SettingOutcome::Applied)
        );
        assert!(applier.settings().auto_drs);
        let off = applier.apply(
            &[change(SettingKey::AutoDrs, SettingValue::Bool(false))],
            &mut stream,
        );
        assert_eq!(
            off.outcome(SettingKey::AutoDrs),
            Some(SettingOutcome::Applied)
        );
        assert!(!applier.settings().auto_drs);
        assert_eq!(stream.calls, ["drs true", "drs false"]);
    }

    #[test]
    fn codec_restarts_stream_live() {
        let mut applier = ControlApplier::new(ServerSettings::default());
        let mut stream = Recorder::default();
        let report = applier.apply(
            &[change(SettingKey::Codec, SettingValue::Choice(1))],
            &mut stream,
        );
        assert_eq!(stream.calls.len(), 1);
        assert_eq!(
            report.outcome(SettingKey::Codec),
            Some(SettingOutcome::RestartsStream)
        );
        assert_eq!(applier.settings().codec, CodecPreference::Avc);
        assert_eq!(report.revision, 2);
    }

    #[test]
    fn combined_batch_coalesces_restart_and_rolls_back_failed_codec() {
        let mut applier = ControlApplier::new(ServerSettings::default());
        let mut stream = Recorder::default();
        let report = applier.apply(
            &[
                change(SettingKey::EyeWidth, SettingValue::U32(1600)),
                change(SettingKey::EyeHeight, SettingValue::U32(1792)),
                change(SettingKey::Codec, SettingValue::Choice(1)),
                change(SettingKey::BitrateKbps, SettingValue::U32(70_000)),
                change(SettingKey::Resample, SettingValue::Choice(4)),
                change(SettingKey::SharpnessPercent, SettingValue::U32(45)),
            ],
            &mut stream,
        );
        assert_eq!(stream.calls.len(), 3);
        assert!(stream.calls[0].starts_with("restart 1600x1792@90000 70000000 avc"));
        assert_eq!(stream.calls[1], "resample hsaa");
        assert_eq!(stream.calls[2], "sharpness 45");
        assert_eq!(
            report.outcome(SettingKey::Codec),
            Some(SettingOutcome::RestartsStream)
        );
        assert_eq!(
            report.outcome(SettingKey::SharpnessPercent),
            Some(SettingOutcome::Applied)
        );

        let mut failing = Recorder {
            fail: vec!["restart"],
            ..Default::default()
        };
        let rejected = applier.apply(
            &[change(SettingKey::Codec, SettingValue::Choice(2))],
            &mut failing,
        );
        assert_eq!(
            rejected.outcome(SettingKey::Codec),
            Some(SettingOutcome::Rejected(RejectReason::Failed))
        );
        assert_eq!(applier.settings().codec, CodecPreference::Avc);
    }

    #[test]
    fn repeated_keys_keep_the_last_value_and_wrong_kinds_are_rejected() {
        let mut applier = ControlApplier::new(ServerSettings::default());
        let mut stream = Recorder::default();
        let report = applier.apply(
            &[
                change(SettingKey::Abr, SettingValue::Bool(false)),
                change(SettingKey::Abr, SettingValue::Bool(true)),
                change(SettingKey::Resample, SettingValue::Bool(true)),
            ],
            &mut stream,
        );
        assert_eq!(report.results.len(), 2);
        assert_eq!(stream.calls, ["abr true"]);
        assert_eq!(
            report.outcome(SettingKey::Resample),
            Some(SettingOutcome::Rejected(RejectReason::WrongKind))
        );
        assert_eq!(report.revision, 1, "ABR was already on");
    }

    #[test]
    fn partial_invalid_geometry_does_not_restart_stream_halfway() {
        let mut applier = ControlApplier::new(ServerSettings::default());
        let mut stream = Recorder::default();
        let report = applier.apply(
            &[
                u32_change(SettingKey::EyeWidth, 1_600),
                u32_change(SettingKey::EyeHeight, 3_000),
            ],
            &mut stream,
        );
        assert!(stream.calls.is_empty());
        assert_eq!(
            report.outcome(SettingKey::EyeWidth),
            Some(SettingOutcome::Rejected(RejectReason::Conflict))
        );
        assert_eq!(
            report.outcome(SettingKey::EyeHeight),
            Some(SettingOutcome::Rejected(RejectReason::OutOfRange))
        );
        assert_eq!(applier.settings().eye_width, 640);
        assert_eq!(applier.settings().eye_height, 360);
        assert_eq!(report.revision, 1);
    }
}
