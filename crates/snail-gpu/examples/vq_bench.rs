//! Encodes a raw RGB24 side-by-side clip with the real VA-API pipeline and
//! prints the size and encode time of every frame (VQ-0,
//! `docs/plans/VIDEO_QUALITY_BITRATE_PLAN.md`). `tools/video_quality/bench.py`
//! drives it and scores the result.
//!
//! ```text
//! vq_bench <in.rgb> <width> <height> <clip frames> <out> <av1|hevc|avc>[-10]
//!          <mbps> <fps> <encoded frames> [frame:rc_mbps,...]
//! ```
//!
//! The clip plays forwards and backwards, so there is never a scene cut. The
//! schedule changes the rate control bitrate before the given frame.
//! `SNAILXR_ENC_*` tuning applies as in the server. `VQ_FOVEATE=<edge ratio>`
//! encodes a foveated picture and `VQ_EYE=<width>x<height>` sets the encoded eye
//! (that of the clip by default). The header line then ends with the encoded
//! eye and its optical centres. `VQ_SHARPNESS=<percent>` is the slider.

use std::io::Read;
use std::path::Path;

use snail_core::{ClockDomain, FoveationParams, FrameId, TimestampNs};
use snail_gpu::{
    CompositorRenderParams, ExportedDmaBufRgba, GpuDevice, PixelFormat, VaapiCodec,
    ZeroCopyVideoSession,
};
use snail_local_ipc::{ColorSpace, JitterMode, SubmitEyeMsg};

type Error = Box<dyn std::error::Error>;

fn main() -> Result<(), Error> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [input, width, height, clip, out, codec, mbps, fps, frames, rest @ ..] = args.as_slice()
    else {
        return Err("usage: see the top of examples/vq_bench.rs".into());
    };
    let (width, height): (u32, u32) = (width.parse()?, height.parse()?);
    let (clip, frames): (usize, usize) = (clip.parse()?, frames.parse()?);
    if clip < 2 {
        return Err("the clip needs at least two frames".into());
    }
    // `av1-10` and `hevc-10` are the 10-bit streams.
    let (codec, format) = match codec.strip_suffix("-10") {
        Some(codec) => (codec, PixelFormat::P010),
        None => (codec.as_str(), PixelFormat::Nv12),
    };
    let codec = match codec {
        "av1" => VaapiCodec::Av1,
        "hevc" => VaapiCodec::Hevc,
        "avc" => VaapiCodec::H264,
        other => return Err(format!("unknown codec {other}").into()),
    };
    let bps = |mbps: &str| -> Result<u32, Error> { Ok((mbps.parse::<f64>()? * 1e6) as u32) };
    let schedule = rest
        .first()
        .map(|text| {
            text.split(',')
                .map(|step| {
                    let (frame, mbps) = step.split_once(':').ok_or("schedule: frame:mbps")?;
                    Ok((frame.parse::<usize>()?, bps(mbps)?))
                })
                .collect::<Result<Vec<_>, Error>>()
        })
        .transpose()?
        .unwrap_or_default();

    // Foveated: ratio of the edges, and the canvas it leaves.
    let foveation = match std::env::var("VQ_FOVEATE") {
        Ok(ratio) => {
            let ratio: f32 = ratio.parse()?;
            let optics = snail_core::HeadsetOptics::default();
            let mut params = FoveationParams::from_optics(30, &optics).ok_or("no foveation")?;
            params.edge_ratio = [ratio; 2];
            Some(params).filter(FoveationParams::is_valid)
        }
        Err(_) => None,
    };
    let coded = match std::env::var("VQ_EYE") {
        Ok(size) => {
            let (w, h) = size.split_once('x').ok_or("VQ_EYE: <width>x<height>")?;
            (w.parse::<u32>()?, h.parse::<u32>()?)
        }
        Err(_) => (width / 2, height),
    };

    let gpu = GpuDevice::create_external()?;
    let node = Path::new(snail_gpu::DEFAULT_RENDER_NODE);
    let mut session = ZeroCopyVideoSession::open_with_codec_and_format(
        &gpu,
        node,
        codec,
        format,
        coded.0 * 2,
        coded.1,
        fps.parse()?,
        bps(mbps)?,
    )?;
    session.set_foveation(foveation);
    if let Ok(percent) = std::env::var("VQ_SHARPNESS") {
        session.set_explicit_sharpness(percent.parse()?);
    }
    let params = CompositorRenderParams {
        has_scene_eyes: true,
        ..CompositorRenderParams::default()
    };
    let mut file = std::fs::File::open(input)?;
    let mut rgb = vec![0_u8; (width * height * 3) as usize];
    let mut stream = Vec::new();
    print!("frame,source,key,bytes,encode_ms,compose_ms");
    let (l, r) = foveation.map_or(([0.5; 2], [0.5; 2]), |f| (f.center_left, f.center_right));
    print!(
        ",{},{},{},{},{},{}",
        coded.0, coded.1, l[0], l[1], r[0], r[1]
    );
    println!();
    for index in 0..frames {
        let period = 2 * (clip - 1);
        let source = clip - 1 - (index % period).abs_diff(clip - 1);
        std::io::Seek::seek(
            &mut file,
            std::io::SeekFrom::Start(source as u64 * rgb.len() as u64),
        )?;
        file.read_exact(&mut rgb)?;
        let base = index as u64 * 2 + 1;
        // The textures must outlive the encode.
        let mut textures = Vec::new();
        for eye in 0..2_u32 {
            let half = width as usize / 2 * 3;
            let start = eye as usize * half;
            let rgba: Vec<u8> = rgb
                .chunks_exact(width as usize * 3)
                .flat_map(|row| row[start..start + half].as_chunks::<3>().0)
                .flat_map(|px| [px[0], px[1], px[2], 255])
                .collect();
            let texture = ExportedDmaBufRgba::create_and_upload(&gpu, width / 2, height, &rgba)?;
            let (register, fd) = texture.export_dmabuf(base + u64::from(eye))?;
            session.register_image(&register, fd)?;
            textures.push(texture);
        }
        if let Some((_, rate)) = schedule.iter().find(|(frame, _)| *frame == index) {
            session.set_rc_bitrate_bps(*rate)?;
        }
        let left = SubmitEyeMsg {
            frame_id: index as u64 + 1,
            eye: 0,
            image_id: base,
            uv_bounds: [0.0, 0.0, 1.0, 1.0],
            pose_sequence: 1,
            submitted_at_pc_ns: 1_000_000,
            has_acquire_sync_fd: false,
            render_work_ns: 0,
            deadline_missed: false,
            jitter_mode: JitterMode::Off,
            jitter_data: [0.0; 4],
            color_space: ColorSpace::Auto,
        };
        let right = SubmitEyeMsg {
            eye: 1,
            image_id: base + 1,
            ..left
        };
        let (au, timings) = session.compose_and_encode_composited_gop(
            Some(&left),
            Some(&right),
            None,
            None,
            FrameId::new(index as u64 + 1),
            TimestampNs::new(ClockDomain::Pc, (index as u64 + 1) * 13_888_888),
            &params,
            true,
            false,
        )?;
        println!(
            "{index},{source},{},{},{:.3},{:.3}",
            u8::from(au.dependency == snail_codec::AccessUnitDependency::Independent),
            au.bytes.len(),
            timings.vaapi_encode_ns as f64 / 1e6,
            timings.vk_shader_gpu_ns.unwrap_or_default() as f64 / 1e6,
        );
        if codec == VaapiCodec::Av1 {
            // The headset does not need temporal delimiters; ffmpeg does.
            stream.extend_from_slice(&[0x12, 0x00]);
        }
        stream.extend_from_slice(&au.bytes);
        session.unregister_images_batch(&[base, base + 1])?;
    }
    std::fs::write(out, stream)?;
    Ok(())
}
