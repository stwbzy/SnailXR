//! The estimator of the server instead of the CPU reference (`--gpu`), to
//! score what will really run. Only with the `gpu` feature.

use snail_ssw::{DepthConfig, DepthField, Estimate, EstimatorConfig, EyeInput, MotionField};

use crate::sequence::{FrameMeta, LabError, Sequence};

/// Estimate, its depth, and GPU milliseconds: all of it and the depth part.
pub(crate) type Found = (Estimate, Option<DepthField>, [f64; 2]);

#[cfg(feature = "gpu")]
pub(crate) struct Gpu {
    estimator: snail_gpu::GpuMotionEstimator,
    stages: Vec<[u64; snail_gpu::DEPTH_STAGES.len()]>,
    totals: Vec<[u64; 2]>,
}

#[cfg(feature = "gpu")]
impl Gpu {
    pub(crate) fn new(
        sequence: &dyn Sequence,
        config: &EstimatorConfig,
        depth: Option<DepthConfig>,
    ) -> Result<Self, LabError> {
        let new = || {
            let device = snail_gpu::GpuDevice::create_compute_test(false)?;
            let eyes = sequence.eyes();
            let mut estimator = snail_gpu::GpuMotionEstimator::new(&device, eyes, *config)?;
            if let (Some(depth), Some(ipd)) = (depth, sequence.ipd_m()) {
                estimator.enable_depth(depth, ipd)?;
            }
            Ok(estimator)
        };
        let estimator =
            new().map_err(|e: snail_gpu::GpuError| LabError::Usage(format!("GPU: {e}")))?;
        Ok(Self {
            estimator,
            stages: Vec::new(),
            totals: Vec::new(),
        })
    }

    pub(crate) fn run(
        &mut self,
        inputs: &[EyeInput<'_>],
        [from, to]: [&FrameMeta; 2],
        temporal: Option<&MotionField>,
    ) -> Result<Found, LabError> {
        let mut run = || {
            let est = &mut self.estimator;
            est.reset();
            let head = |frame: &FrameMeta| snail_gpu::HeadPose {
                orientation: frame.orientation,
                position: Some(frame.position),
            };
            let before: Vec<_> = inputs.iter().map(|i| i.previous).collect();
            let now: Vec<_> = inputs.iter().map(|i| i.current).collect();
            est.push_planes(&before, head(from))?;
            est.push_planes(&now, head(to))?;
            est.estimate(temporal)
        };
        let (estimate, timing) = run()
            .map_err(|e| LabError::Usage(format!("GPU: {e}")))?
            .ok_or_else(|| LabError::Usage("GPU: no estimate".into()))?;
        self.totals
            .push([timing.gpu_ns, timing.depth_ns].map(|ns| ns.unwrap_or(0)));
        let depth = self.estimator.take_depth();
        if depth.is_some() {
            self.stages.extend(self.estimator.depth_stage_ns());
        }
        let ms = |ns: Option<u64>| ns.map_or(f64::NAN, |ns| ns as f64 / 1e6);
        Ok((estimate, depth, [ms(timing.gpu_ns), ms(timing.depth_ns)]))
    }
}

/// Median GPU time of every stage of the depth.
#[cfg(feature = "gpu")]
impl Drop for Gpu {
    fn drop(&mut self) {
        let mut rest: Vec<u64> = self.totals.iter().map(|[all, depth]| all - depth).collect();
        rest.sort_unstable();
        if let Some(least) = rest.first() {
            let middle = rest[rest.len() / 2];
            eprint!(
                "motion {:.3}/{:.3}  ",
                *least as f64 / 1e6,
                middle as f64 / 1e6
            );
        }
        if self.stages.is_empty() {
            eprintln!("ms (min/median)");
            return;
        }
        for (i, name) in snail_gpu::DEPTH_STAGES.iter().enumerate() {
            let mut ns: Vec<u64> = self.stages.iter().map(|s| s[i]).collect();
            ns.sort_unstable();
            eprint!(
                "{name} {:.3}/{:.3}  ",
                ns[0] as f64 / 1e6,
                ns[ns.len() / 2] as f64 / 1e6
            );
        }
        eprintln!("ms (min/median)");
    }
}

#[cfg(not(feature = "gpu"))]
pub(crate) struct Gpu;

#[cfg(not(feature = "gpu"))]
impl Gpu {
    pub(crate) fn new(
        _: &dyn Sequence,
        _: &EstimatorConfig,
        _: Option<DepthConfig>,
    ) -> Result<Self, LabError> {
        Err(LabError::Usage("--gpu needs --features gpu".into()))
    }

    pub(crate) fn run(
        &mut self,
        _: &[EyeInput<'_>],
        _: [&FrameMeta; 2],
        _: Option<&MotionField>,
    ) -> Result<Found, LabError> {
        unreachable!("there is no GPU without the feature")
    }
}
