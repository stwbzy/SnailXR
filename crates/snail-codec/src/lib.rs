#![doc = include_str!("../README.md")]

use core::fmt::Debug;

use snail_core::{FrameId, TimestampNs};
use snail_protocol::{CodecId, ColorDepth};

mod avc;
mod obu;
mod validate;

pub use obu::{
    av1_obus, Av1FrameHeader, Av1Obu, AV1_FRAME_INTER, AV1_FRAME_KEY, AV1_OBU_FRAME,
    AV1_OBU_FRAME_HEADER, AV1_OBU_METADATA, AV1_OBU_PADDING, AV1_OBU_SEQUENCE_HEADER,
    AV1_OBU_TEMPORAL_DELIMITER, AV1_OBU_TILE_GROUP,
};
pub use validate::{validate_access_unit, AccessUnitError};

pub use avc::{
    parse_annex_b_access_units, parse_annex_b_access_units_for_codec, AccessUnitRange, AnnexBError,
    AnnexBTable,
};

/// Production codec families currently admitted by the portable contract.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VideoCodec {
    /// ISO/IEC 14496-10 Advanced Video Coding.
    Avc,
    /// ISO/IEC 23008-2 High Efficiency Video Coding.
    Hevc,
    /// AOMedia Video 1, as low-overhead OBU temporal units (no Annex B, no access-unit delimiter).
    Av1,
}

/// A wire codec ID that this crate cannot decode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UnsupportedCodec(pub CodecId);

impl core::fmt::Display for UnsupportedCodec {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(formatter, "unsupported video codec ID {}", self.0.get())
    }
}

impl std::error::Error for UnsupportedCodec {}

impl VideoCodec {
    /// Maps a negotiated wire codec to a decodable family.
    ///
    /// This is the single `CodecId` to `VideoCodec` conversion. Anything it does not list is an
    /// error: there is no "not HEVC, so AVC" fallback.
    pub fn from_codec_id(id: CodecId) -> Result<Self, UnsupportedCodec> {
        if id == CodecId::AVC {
            Ok(Self::Avc)
        } else if id == CodecId::HEVC {
            Ok(Self::Hevc)
        } else if id == CodecId::AV1 {
            Ok(Self::Av1)
        } else {
            Err(UnsupportedCodec(id))
        }
    }

    /// Wire identifier of this family.
    pub const fn codec_id(self) -> CodecId {
        match self {
            Self::Avc => CodecId::AVC,
            Self::Hevc => CodecId::HEVC,
            Self::Av1 => CodecId::AV1,
        }
    }

    /// Whether access units are Annex B byte streams (AVC and HEVC) rather than OBUs.
    pub const fn is_annex_b(self) -> bool {
        matches!(self, Self::Avc | Self::Hevc)
    }
}

/// Validated configuration for one decoder generation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DecoderConfiguration {
    codec: VideoCodec,
    coded_width: u32,
    coded_height: u32,
    maximum_access_unit_bytes: usize,
    color_depth: ColorDepth,
}

impl DecoderConfiguration {
    /// Creates a nonzero 8-bit configuration.
    pub const fn new(
        codec: VideoCodec,
        coded_width: u32,
        coded_height: u32,
        maximum_access_unit_bytes: usize,
    ) -> Result<Self, ConfigurationError> {
        if coded_width == 0 {
            return Err(ConfigurationError::ZeroWidth);
        }
        if coded_height == 0 {
            return Err(ConfigurationError::ZeroHeight);
        }
        if maximum_access_unit_bytes == 0 {
            return Err(ConfigurationError::ZeroAccessUnitLimit);
        }
        Ok(Self {
            codec,
            coded_width,
            coded_height,
            maximum_access_unit_bytes,
            color_depth: ColorDepth::Bit8,
        })
    }

    /// Sets the coded color bit depth (`Bit8` for all codecs, `Bit10` for HEVC / AV1 only).
    pub const fn with_color_depth(
        mut self,
        color_depth: ColorDepth,
    ) -> Result<Self, ConfigurationError> {
        if color_depth.is_ten_bit() && matches!(self.codec, VideoCodec::Avc) {
            return Err(ConfigurationError::UnsupportedBitDepth);
        }
        self.color_depth = color_depth;
        Ok(self)
    }

    /// Selected codec family.
    pub const fn codec(self) -> VideoCodec {
        self.codec
    }

    /// Complete coded image width.
    pub const fn coded_width(self) -> u32 {
        self.coded_width
    }

    /// Complete coded image height.
    pub const fn coded_height(self) -> u32 {
        self.coded_height
    }

    /// Largest access unit that may enter this decoder generation.
    pub const fn maximum_access_unit_bytes(self) -> usize {
        self.maximum_access_unit_bytes
    }

    /// Coded luma/chroma color bit depth (`8` or `10`).
    pub const fn color_depth(self) -> ColorDepth {
        self.color_depth
    }

    /// Whether this decoder generation uses 10-bit coding.
    pub const fn is_ten_bit(self) -> bool {
        self.color_depth.is_ten_bit()
    }
}

/// Invalid portable decoder configuration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConfigurationError {
    /// Coded width was zero.
    ZeroWidth,
    /// Coded height was zero.
    ZeroHeight,
    /// Access-unit byte limit was zero.
    ZeroAccessUnitLimit,
    /// Requested color bit depth is not supported for the selected codec (e.g. 10-bit AVC).
    UnsupportedBitDepth,
}

impl core::fmt::Display for ConfigurationError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str(match self {
            Self::ZeroWidth => "decoder coded width must be nonzero",
            Self::ZeroHeight => "decoder coded height must be nonzero",
            Self::ZeroAccessUnitLimit => "decoder access-unit limit must be nonzero",
            Self::UnsupportedBitDepth => "decoder bit depth is unsupported for this codec",
        })
    }
}

impl std::error::Error for ConfigurationError {}

/// Dependency information needed to make codec-safe drop decisions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccessUnitDependency {
    /// Independently decodable recovery point.
    Independent,
    /// May be required by later access units even if it is not presented.
    Reference,
    /// May be dropped without invalidating later decoder references.
    Discardable,
}

/// Runtime-neutral identity and timing carried with one encoded access unit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AccessUnitMetadata {
    /// Stable frame identity authored by the PC source.
    pub frame_id: FrameId,
    /// Source timestamp in its declared monotonic domain.
    pub source_time: TimestampNs,
    /// Headset-domain presentation target.
    pub target_display_time: TimestampNs,
    /// Codec dependency classification supplied by the encoder/media adapter.
    pub dependency: AccessUnitDependency,
}

/// Result of trying to acquire one backend-owned input buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InputAdmission<Lease> {
    /// A fixed-capacity backend slot is now leased to the caller.
    Acquired(Lease),
    /// All declared input slots are retained; the caller must not wait or spin.
    WouldBlock,
}

/// Result of trying to queue an explicit end-of-stream marker.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DrainAdmission {
    /// The backend accepted the marker and will later emit `DrainComplete`.
    Submitted,
    /// No input slot is available; the caller must retry without waiting.
    WouldBlock,
}

/// Description of a decoded output without a native image or surface handle.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DecodedOutput<Lease> {
    /// Backend-owned lease that must be released exactly once.
    pub lease: Lease,
    /// Metadata correlated with the submitted access unit.
    pub metadata: AccessUnitMetadata,
    /// Active output-format revision.
    pub format_revision: u32,
}

/// Nonblocking decoder completion event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecoderEvent<Lease> {
    /// No output is currently ready.
    TryAgain,
    /// Output dimensions or native format changed. Native details stay local.
    FormatChanged {
        /// New nonzero revision used by subsequent outputs.
        revision: u32,
        /// Complete decoded image width.
        width: u32,
        /// Complete decoded image height.
        height: u32,
    },
    /// One output lease is ready for release or presentation.
    OutputReady(DecodedOutput<Lease>),
    /// A previously requested finite drain completed.
    DrainComplete,
}

/// What the platform adapter should do when returning an output lease.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OutputDisposition {
    /// Release without sending the image to the configured surface consumer.
    Discard,
    /// Release immediately to the configured surface consumer.
    RenderNow,
    /// Release to the surface for the supplied headset-domain time.
    RenderAt(TimestampNs),
}

/// Fixed-capacity observability required from every decoder backend.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DecoderSnapshot {
    /// Backend input-slot capacity for the active generation.
    pub input_capacity: usize,
    /// Backend output-lease capacity for the active generation.
    pub output_capacity: usize,
    /// Input leases currently retained by caller or backend.
    pub retained_inputs: usize,
    /// Completed output leases not yet returned by the consumer.
    pub retained_outputs: usize,
    /// Access units accepted by the backend.
    pub access_units_submitted: u64,
    /// Input acquisition attempts rejected due to capacity.
    pub input_would_block: u64,
    /// Outputs completed by the backend.
    pub outputs_completed: u64,
    /// Outputs discarded instead of rendered.
    pub outputs_discarded: u64,
    /// Flush/reset operations completed.
    pub flushes: u64,
    /// Explicit end-of-stream markers accepted by the backend.
    pub drains_requested: u64,
    /// Accepted drains that later emitted `DrainComplete`.
    pub drains_completed: u64,
}

/// Report returned after invalidating a decoder generation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FlushReport {
    /// Input leases invalidated by the flush.
    pub inputs_released: usize,
    /// Output leases invalidated by the flush.
    pub outputs_released: usize,
}

/// Asynchronous decoder boundary implemented by concrete platform adapters.
///
/// Every method is nonblocking. `acquire_input` exposes backend-owned storage,
/// avoiding an extra API-owned queue. A successful `submit_input` transfers the
/// lease back to the backend. `cancel_input` returns an unsubmitted lease.
/// Every `OutputReady` lease must be passed once to `release_output`. `flush`
/// invalidates all outstanding leases and configuration generations; adapters
/// must reject stale lease tokens rather than aliasing newly configured slots.
pub trait VideoDecoderBackend {
    /// Platform-specific error with no Android type in this portable crate.
    type Error;
    /// Opaque, generation-bound input lease token.
    type InputLease: Copy + Debug + Eq;
    /// Opaque, generation-bound output lease token.
    type OutputLease: Copy + Debug + Eq;

    /// Configures a stopped or freshly flushed decoder.
    fn configure(&mut self, configuration: DecoderConfiguration) -> Result<(), Self::Error>;

    /// Attempts to lease one backend input buffer without waiting.
    fn acquire_input(&mut self) -> Result<InputAdmission<Self::InputLease>, Self::Error>;

    /// Borrows the storage owned by an acquired input lease.
    fn input_buffer(&mut self, lease: Self::InputLease) -> Result<&mut [u8], Self::Error>;

    /// Queues valid bytes from an input lease and transfers it to the backend.
    fn submit_input(
        &mut self,
        lease: Self::InputLease,
        bytes_used: usize,
        metadata: AccessUnitMetadata,
    ) -> Result<(), Self::Error>;

    /// Returns an acquired input without submitting it.
    fn cancel_input(&mut self, lease: Self::InputLease) -> Result<(), Self::Error>;

    /// Attempts to queue end-of-stream without waiting for decoder capacity.
    ///
    /// After `Submitted`, no more access units may enter the active generation
    /// until `DrainComplete` is observed or the backend is flushed/stopped.
    fn request_drain(&mut self) -> Result<DrainAdmission, Self::Error>;

    /// Polls one completion or format event without waiting.
    fn poll_output(&mut self) -> Result<DecoderEvent<Self::OutputLease>, Self::Error>;

    /// Returns one completed output lease exactly once.
    fn release_output(
        &mut self,
        lease: Self::OutputLease,
        disposition: OutputDisposition,
    ) -> Result<(), Self::Error>;

    /// Invalidates all retained work and returns the exact released counts.
    fn flush(&mut self) -> Result<FlushReport, Self::Error>;

    /// Stops the backend after releasing all work. Repeated stop is idempotent.
    fn stop(&mut self) -> Result<FlushReport, Self::Error>;

    /// Returns bounded lifetime counters and current retained-resource counts.
    fn snapshot(&self) -> DecoderSnapshot;
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use snail_core::{ClockDomain, FrameId, TimestampNs};

    use super::*;

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    struct Lease {
        generation: u32,
        slot: usize,
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum FakeError {
        NotConfigured,
        InvalidLease,
        AccessUnitTooLarge,
        OutputCapacityExhausted,
        DrainPending,
    }

    struct FakeDecoder {
        generation: u32,
        configuration: Option<DecoderConfiguration>,
        inputs: Vec<Vec<u8>>,
        input_leased: Vec<bool>,
        ready: VecDeque<AccessUnitMetadata>,
        outputs: Vec<Option<AccessUnitMetadata>>,
        snapshot: DecoderSnapshot,
        drain_pending: bool,
    }

    impl FakeDecoder {
        fn new(input_capacity: usize, output_capacity: usize, input_bytes: usize) -> Self {
            Self {
                generation: 0,
                configuration: None,
                inputs: vec![vec![0; input_bytes]; input_capacity],
                input_leased: vec![false; input_capacity],
                ready: VecDeque::new(),
                outputs: vec![None; output_capacity],
                snapshot: DecoderSnapshot {
                    input_capacity,
                    output_capacity,
                    ..DecoderSnapshot::default()
                },
                drain_pending: false,
            }
        }

        fn validate_input(&self, lease: Lease) -> Result<usize, FakeError> {
            if lease.generation != self.generation
                || !self.input_leased.get(lease.slot).copied().unwrap_or(false)
            {
                return Err(FakeError::InvalidLease);
            }
            Ok(lease.slot)
        }

        fn validate_output(&self, lease: Lease) -> Result<usize, FakeError> {
            if lease.generation != self.generation
                || self
                    .outputs
                    .get(lease.slot)
                    .and_then(Option::as_ref)
                    .is_none()
            {
                return Err(FakeError::InvalidLease);
            }
            Ok(lease.slot)
        }
    }

    impl VideoDecoderBackend for FakeDecoder {
        type Error = FakeError;
        type InputLease = Lease;
        type OutputLease = Lease;

        fn configure(&mut self, configuration: DecoderConfiguration) -> Result<(), Self::Error> {
            self.configuration = Some(configuration);
            self.generation = self.generation.wrapping_add(1);
            Ok(())
        }

        fn acquire_input(&mut self) -> Result<InputAdmission<Self::InputLease>, Self::Error> {
            if self.configuration.is_none() {
                return Err(FakeError::NotConfigured);
            }
            if self.drain_pending {
                return Err(FakeError::DrainPending);
            }
            if let Some(slot) = self.input_leased.iter().position(|leased| !leased) {
                self.input_leased[slot] = true;
                self.snapshot.retained_inputs += 1;
                Ok(InputAdmission::Acquired(Lease {
                    generation: self.generation,
                    slot,
                }))
            } else {
                self.snapshot.input_would_block += 1;
                Ok(InputAdmission::WouldBlock)
            }
        }

        fn input_buffer(&mut self, lease: Self::InputLease) -> Result<&mut [u8], Self::Error> {
            let slot = self.validate_input(lease)?;
            Ok(&mut self.inputs[slot])
        }

        fn submit_input(
            &mut self,
            lease: Self::InputLease,
            bytes_used: usize,
            metadata: AccessUnitMetadata,
        ) -> Result<(), Self::Error> {
            let slot = self.validate_input(lease)?;
            let configured_limit = self
                .configuration
                .ok_or(FakeError::NotConfigured)?
                .maximum_access_unit_bytes();
            if bytes_used > configured_limit || bytes_used > self.inputs[slot].len() {
                self.input_leased[slot] = false;
                self.snapshot.retained_inputs -= 1;
                return Err(FakeError::AccessUnitTooLarge);
            }
            self.input_leased[slot] = false;
            self.snapshot.retained_inputs -= 1;
            self.snapshot.access_units_submitted += 1;
            self.ready.push_back(metadata);
            Ok(())
        }

        fn cancel_input(&mut self, lease: Self::InputLease) -> Result<(), Self::Error> {
            let slot = self.validate_input(lease)?;
            self.input_leased[slot] = false;
            self.snapshot.retained_inputs -= 1;
            Ok(())
        }

        fn request_drain(&mut self) -> Result<DrainAdmission, Self::Error> {
            if self.configuration.is_none() {
                return Err(FakeError::NotConfigured);
            }
            if self.drain_pending {
                return Err(FakeError::DrainPending);
            }
            if self.input_leased.iter().any(|leased| *leased) {
                self.snapshot.input_would_block += 1;
                return Ok(DrainAdmission::WouldBlock);
            }
            self.drain_pending = true;
            self.snapshot.drains_requested += 1;
            Ok(DrainAdmission::Submitted)
        }

        fn poll_output(&mut self) -> Result<DecoderEvent<Self::OutputLease>, Self::Error> {
            let Some(metadata) = self.ready.pop_front() else {
                if self.drain_pending {
                    self.drain_pending = false;
                    self.snapshot.drains_completed += 1;
                    return Ok(DecoderEvent::DrainComplete);
                }
                return Ok(DecoderEvent::TryAgain);
            };
            let Some(slot) = self.outputs.iter().position(Option::is_none) else {
                self.ready.push_front(metadata);
                return Err(FakeError::OutputCapacityExhausted);
            };
            self.outputs[slot] = Some(metadata);
            self.snapshot.retained_outputs += 1;
            self.snapshot.outputs_completed += 1;
            Ok(DecoderEvent::OutputReady(DecodedOutput {
                lease: Lease {
                    generation: self.generation,
                    slot,
                },
                metadata,
                format_revision: 1,
            }))
        }

        fn release_output(
            &mut self,
            lease: Self::OutputLease,
            disposition: OutputDisposition,
        ) -> Result<(), Self::Error> {
            let slot = self.validate_output(lease)?;
            self.outputs[slot] = None;
            self.snapshot.retained_outputs -= 1;
            if disposition == OutputDisposition::Discard {
                self.snapshot.outputs_discarded += 1;
            }
            Ok(())
        }

        fn flush(&mut self) -> Result<FlushReport, Self::Error> {
            let report = FlushReport {
                inputs_released: self.input_leased.iter().filter(|leased| **leased).count(),
                outputs_released: self
                    .outputs
                    .iter()
                    .filter(|output| output.is_some())
                    .count(),
            };
            self.input_leased.fill(false);
            self.outputs.fill(None);
            self.ready.clear();
            self.drain_pending = false;
            self.snapshot.retained_inputs = 0;
            self.snapshot.retained_outputs = 0;
            self.snapshot.flushes += 1;
            self.generation = self.generation.wrapping_add(1);
            Ok(report)
        }

        fn stop(&mut self) -> Result<FlushReport, Self::Error> {
            let report = self.flush()?;
            self.configuration = None;
            Ok(report)
        }

        fn snapshot(&self) -> DecoderSnapshot {
            self.snapshot
        }
    }

    fn configuration() -> DecoderConfiguration {
        DecoderConfiguration::new(VideoCodec::Avc, 1_920, 1_080, 16).unwrap()
    }

    fn metadata(frame: u64) -> AccessUnitMetadata {
        AccessUnitMetadata {
            frame_id: FrameId::new(frame),
            source_time: TimestampNs::new(ClockDomain::Pc, frame),
            target_display_time: TimestampNs::new(ClockDomain::Headset, frame + 10),
            dependency: AccessUnitDependency::Independent,
        }
    }

    #[test]
    fn input_capacity_is_nonblocking_and_observable() {
        let mut decoder = FakeDecoder::new(2, 2, 16);
        decoder.configure(configuration()).unwrap();
        let first = match decoder.acquire_input().unwrap() {
            InputAdmission::Acquired(lease) => lease,
            InputAdmission::WouldBlock => panic!("first slot unexpectedly unavailable"),
        };
        let second = match decoder.acquire_input().unwrap() {
            InputAdmission::Acquired(lease) => lease,
            InputAdmission::WouldBlock => panic!("second slot unexpectedly unavailable"),
        };
        assert_eq!(decoder.acquire_input().unwrap(), InputAdmission::WouldBlock);
        assert_eq!(decoder.snapshot().retained_inputs, 2);
        assert_eq!(decoder.snapshot().input_would_block, 1);
        decoder.cancel_input(first).unwrap();
        decoder.cancel_input(second).unwrap();
        assert_eq!(decoder.snapshot().retained_inputs, 0);
    }

    #[test]
    fn completion_keeps_identity_until_exactly_one_release() {
        let mut decoder = FakeDecoder::new(1, 1, 16);
        decoder.configure(configuration()).unwrap();
        let input = match decoder.acquire_input().unwrap() {
            InputAdmission::Acquired(lease) => lease,
            InputAdmission::WouldBlock => panic!("input unexpectedly unavailable"),
        };
        decoder.input_buffer(input).unwrap()[..4].copy_from_slice(&[1, 2, 3, 4]);
        decoder.submit_input(input, 4, metadata(7)).unwrap();
        let output = match decoder.poll_output().unwrap() {
            DecoderEvent::OutputReady(output) => output,
            event => panic!("unexpected event: {event:?}"),
        };
        assert_eq!(output.metadata.frame_id, FrameId::new(7));
        decoder
            .release_output(output.lease, OutputDisposition::RenderNow)
            .unwrap();
        assert_eq!(
            decoder.release_output(output.lease, OutputDisposition::Discard),
            Err(FakeError::InvalidLease)
        );
        assert_eq!(decoder.snapshot().retained_outputs, 0);
    }

    #[test]
    fn flush_releases_every_resource_and_rejects_stale_leases() {
        let mut decoder = FakeDecoder::new(2, 2, 16);
        decoder.configure(configuration()).unwrap();
        let submitted = match decoder.acquire_input().unwrap() {
            InputAdmission::Acquired(lease) => lease,
            InputAdmission::WouldBlock => panic!("input unexpectedly unavailable"),
        };
        decoder.submit_input(submitted, 1, metadata(1)).unwrap();
        let output = match decoder.poll_output().unwrap() {
            DecoderEvent::OutputReady(output) => output,
            event => panic!("unexpected event: {event:?}"),
        };
        let retained_input = match decoder.acquire_input().unwrap() {
            InputAdmission::Acquired(lease) => lease,
            InputAdmission::WouldBlock => panic!("input unexpectedly unavailable"),
        };
        assert_eq!(
            decoder.flush().unwrap(),
            FlushReport {
                inputs_released: 1,
                outputs_released: 1
            }
        );
        assert_eq!(
            decoder.input_buffer(retained_input),
            Err(FakeError::InvalidLease)
        );
        assert_eq!(
            decoder.release_output(output.lease, OutputDisposition::Discard),
            Err(FakeError::InvalidLease)
        );
        assert_eq!(decoder.snapshot().retained_inputs, 0);
        assert_eq!(decoder.snapshot().retained_outputs, 0);
    }

    #[test]
    fn invalid_configurations_and_oversized_input_release_capacity() {
        assert_eq!(
            DecoderConfiguration::new(VideoCodec::Avc, 0, 1_080, 16),
            Err(ConfigurationError::ZeroWidth)
        );
        let mut decoder = FakeDecoder::new(1, 1, 16);
        decoder.configure(configuration()).unwrap();
        let input = match decoder.acquire_input().unwrap() {
            InputAdmission::Acquired(lease) => lease,
            InputAdmission::WouldBlock => panic!("input unexpectedly unavailable"),
        };
        assert_eq!(
            decoder.submit_input(input, 17, metadata(1)),
            Err(FakeError::AccessUnitTooLarge)
        );
        assert_eq!(decoder.snapshot().retained_inputs, 0);
        assert!(matches!(
            decoder.acquire_input().unwrap(),
            InputAdmission::Acquired(_)
        ));
    }

    #[test]
    fn drain_is_nonblocking_and_completes_after_prior_outputs() {
        let mut decoder = FakeDecoder::new(1, 1, 16);
        decoder.configure(configuration()).unwrap();
        let input = match decoder.acquire_input().unwrap() {
            InputAdmission::Acquired(lease) => lease,
            InputAdmission::WouldBlock => panic!("input unexpectedly unavailable"),
        };
        assert_eq!(decoder.request_drain().unwrap(), DrainAdmission::WouldBlock);
        decoder.submit_input(input, 1, metadata(4)).unwrap();
        assert_eq!(decoder.request_drain().unwrap(), DrainAdmission::Submitted);
        assert_eq!(decoder.acquire_input(), Err(FakeError::DrainPending));
        let output = match decoder.poll_output().unwrap() {
            DecoderEvent::OutputReady(output) => output,
            event => panic!("unexpected event: {event:?}"),
        };
        decoder
            .release_output(output.lease, OutputDisposition::Discard)
            .unwrap();
        assert_eq!(decoder.poll_output().unwrap(), DecoderEvent::DrainComplete);
        assert_eq!(decoder.snapshot().drains_requested, 1);
        assert_eq!(decoder.snapshot().drains_completed, 1);
    }
    #[test]
    fn codec_id_conversion_is_total_for_known_codecs_and_errors_for_the_rest() {
        for codec in [VideoCodec::Avc, VideoCodec::Hevc, VideoCodec::Av1] {
            assert_eq!(VideoCodec::from_codec_id(codec.codec_id()), Ok(codec));
        }
        assert_eq!(
            VideoCodec::from_codec_id(CodecId::SYNTHETIC_LAB),
            Err(UnsupportedCodec(CodecId::SYNTHETIC_LAB))
        );
        let unknown = CodecId::new(9).unwrap();
        assert_eq!(
            VideoCodec::from_codec_id(unknown),
            Err(UnsupportedCodec(unknown))
        );
        assert!(VideoCodec::Avc.is_annex_b() && VideoCodec::Hevc.is_annex_b());
        assert!(!VideoCodec::Av1.is_annex_b());
        assert_eq!(
            parse_annex_b_access_units_for_codec::<1>(VideoCodec::Av1, &[0, 0, 1, 9]),
            Err(AnnexBError::NotAnnexB)
        );
    }
}
