//! On-disk format v1 (`snailxr-hsaa-recording 1`) shared between
//! `snail-server --hsaa-record` and `labs/hsaa-lab bench / export`.

use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use snail_hsaa::{EyeIntrinsics, Image, Quat};
use snail_local_ipc::JitterMode;

pub const MAGIC: &str = "snailxr-hsaa-recording";
pub const VERSION: u32 = 1;
pub const MANIFEST: &str = "manifest.txt";

/// Metadata error returned when opening or parsing a recording.
#[derive(Debug)]
pub enum RecordingError {
    Io(PathBuf, io::Error),
    Format(String),
}

impl std::fmt::Display for RecordingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(p, e) => write!(f, "{}: {e}", p.display()),
            Self::Format(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for RecordingError {}

#[derive(Clone, Debug)]
pub struct HsaaRecordingFrame {
    pub file: String,
    pub frame_id: u64,
    pub render_ns: u64,
    pub config_revision: u32,
    pub reference_space_generation: u32,
    pub spatial_revision: u32,
    pub position: [f32; 3],
    pub orientation: Quat,
    pub left_jitter_mode: JitterMode,
    pub left_jitter_data: [f32; 4],
    pub right_jitter_mode: JitterMode,
    pub right_jitter_data: [f32; 4],
    pub vk_shader_gpu_ns: u64,
    pub vaapi_encode_ns: u64,
}

#[derive(Clone, Debug)]
pub struct HsaaRecording {
    dir: PathBuf,
    name: String,
    refresh_hz: u32,
    stream_eye: (usize, usize),
    eyes: [EyeIntrinsics; 2],
    frames: Vec<HsaaRecordingFrame>,
}

impl HsaaRecording {
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self, RecordingError> {
        let dir = dir.into();
        let path = dir.join(MANIFEST);
        let text = fs::read_to_string(&path).map_err(|e| RecordingError::Io(path.clone(), e))?;
        let name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "recording".to_owned());
        let mut parsed = parse_manifest(&text)?;
        parsed.dir = dir;
        parsed.name = name;
        Ok(parsed)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub const fn refresh_hz(&self) -> u32 {
        self.refresh_hz
    }

    pub const fn stream_eye(&self) -> (usize, usize) {
        self.stream_eye
    }

    pub const fn eyes(&self) -> &[EyeIntrinsics; 2] {
        &self.eyes
    }

    pub fn frames(&self) -> &[HsaaRecordingFrame] {
        &self.frames
    }

    /// Loads tightly packed sRGB RGB24 SBS frame `(sbs_w, sbs_h, bytes)`.
    pub fn load_sbs_rgb(&self, index: usize) -> Result<(usize, usize, Vec<u8>), RecordingError> {
        let frame = &self.frames[index];
        let path = self.dir.join(&frame.file);
        let (w, h, rgb) = read_ppm_p6(&path)?;
        let expected_w = self.eyes[0].width * 2;
        let expected_h = self.eyes[0].height;
        if w != expected_w || h != expected_h {
            return Err(RecordingError::Format(format!(
                "{}: expected {}x{expected_h}, found {w}x{h}",
                path.display(),
                expected_w
            )));
        }
        Ok((w, h, rgb))
    }

    /// Loads one eye (`0` = left, `1` = right) as an `Image` (`0..=1` sRGB floats).
    pub fn load_eye(&self, index: usize, eye: usize) -> Result<Image, RecordingError> {
        if eye > 1 {
            return Err(RecordingError::Format("eye index must be 0 or 1".into()));
        }
        let (sbs_w, h, rgb) = self.load_sbs_rgb(index)?;
        let ew = sbs_w / 2;
        let row_bytes = sbs_w * 3;
        let eye_row_bytes = ew * 3;
        let x_off = eye * eye_row_bytes;
        let mut pixels = Vec::with_capacity(ew * h);
        for y in 0..h {
            let slice = &rgb[y * row_bytes + x_off..][..eye_row_bytes];
            for px in slice.as_chunks::<3>().0 {
                pixels.push([
                    f32::from(px[0]) / 255.0,
                    f32::from(px[1]) / 255.0,
                    f32::from(px[2]) / 255.0,
                ]);
            }
        }
        Image::from_vec(ew, h, pixels).map_err(|e| RecordingError::Format(e.to_string()))
    }

    /// Loads both eyes as `[Image; 2]` (`0..=1` sRGB floats).
    pub fn load_eyes(&self, index: usize) -> Result<[Image; 2], RecordingError> {
        let (sbs_w, h, rgb) = self.load_sbs_rgb(index)?;
        let ew = sbs_w / 2;
        let mut left = Vec::with_capacity(ew * h);
        let mut right = Vec::with_capacity(ew * h);
        let row_bytes = sbs_w * 3;
        let eye_row_bytes = ew * 3;
        for y in 0..h {
            let row = &rgb[y * row_bytes..][..row_bytes];
            for px in row[..eye_row_bytes].as_chunks::<3>().0 {
                left.push([
                    f32::from(px[0]) / 255.0,
                    f32::from(px[1]) / 255.0,
                    f32::from(px[2]) / 255.0,
                ]);
            }
            for px in row[eye_row_bytes..].as_chunks::<3>().0 {
                right.push([
                    f32::from(px[0]) / 255.0,
                    f32::from(px[1]) / 255.0,
                    f32::from(px[2]) / 255.0,
                ]);
            }
        }
        let l_img =
            Image::from_vec(ew, h, left).map_err(|e| RecordingError::Format(e.to_string()))?;
        let r_img =
            Image::from_vec(ew, h, right).map_err(|e| RecordingError::Format(e.to_string()))?;
        Ok([l_img, r_img])
    }
}

fn bad(line: usize, msg: impl std::fmt::Display) -> RecordingError {
    RecordingError::Format(format!("{MANIFEST} line {line}: {msg}"))
}

fn num<T: std::str::FromStr>(
    line: usize,
    what: &str,
    tok: Option<&str>,
) -> Result<T, RecordingError> {
    tok.ok_or_else(|| bad(line, format!("missing {what}")))?
        .parse()
        .map_err(|_| bad(line, format!("bad {what}")))
}

fn parse_jitter(line: usize, what: &str, tok: Option<&str>) -> Result<JitterMode, RecordingError> {
    let s = tok.ok_or_else(|| bad(line, format!("missing {what}")))?;
    JitterMode::parse(s).ok_or_else(|| bad(line, format!("bad {what} '{s}'")))
}

fn parse_manifest(text: &str) -> Result<HsaaRecording, RecordingError> {
    let mut lines = text
        .lines()
        .enumerate()
        .map(|(i, l)| (i + 1, l.split('#').next().unwrap_or("").trim()))
        .filter(|(_, l)| !l.is_empty());
    let (line, header) = lines
        .next()
        .ok_or_else(|| RecordingError::Format(format!("{MANIFEST} is empty")))?;
    let mut tokens = header.split_whitespace();
    if tokens.next() != Some(MAGIC) {
        return Err(bad(line, format!("expected `{MAGIC} {VERSION}`")));
    }
    let version: u32 = num(line, "version", tokens.next())?;
    if version != VERSION {
        return Err(bad(line, format!("unsupported version {version}")));
    }

    let mut refresh_hz: Option<u32> = None;
    let mut stream_eye: Option<(usize, usize)> = None;
    let mut eyes: [Option<EyeIntrinsics>; 2] = [None, None];
    let mut frames: Vec<HsaaRecordingFrame> = Vec::new();

    for (line, content) in lines {
        let mut t = content.split_whitespace();
        match t.next() {
            Some("refresh_hz") => {
                let hz: u32 = num(line, "refresh_hz", t.next())?;
                if hz == 0 || hz > 240 {
                    return Err(bad(line, "refresh_hz out of range"));
                }
                refresh_hz = Some(hz);
            }
            Some("stream_eye") => {
                let w: usize = num(line, "stream_eye width", t.next())?;
                let h: usize = num(line, "stream_eye height", t.next())?;
                if w == 0 || h == 0 || w > 8192 || h > 8192 {
                    return Err(bad(line, "stream_eye out of range"));
                }
                stream_eye = Some((w, h));
            }
            Some("eye") => {
                let index: usize = num(line, "eye index", t.next())?;
                let width: usize = num(line, "width", t.next())?;
                let height: usize = num(line, "height", t.next())?;
                let tan = [
                    num(line, "tan_left", t.next())?,
                    num(line, "tan_right", t.next())?,
                    num(line, "tan_up", t.next())?,
                    num(line, "tan_down", t.next())?,
                ];
                if index > 1 {
                    return Err(bad(line, "eye index must be 0 or 1"));
                }
                if width == 0 || height == 0 || width > 8192 || height > 8192 {
                    return Err(bad(line, "eye size out of range"));
                }
                if tan.iter().any(|v: &f32| !v.is_finite()) || tan[0] >= tan[1] || tan[3] >= tan[2]
                {
                    return Err(bad(line, "invalid FOV tangents"));
                }
                if eyes[index].is_some() {
                    return Err(bad(line, "duplicate eye"));
                }
                eyes[index] = Some(EyeIntrinsics {
                    tan_left: tan[0],
                    tan_right: tan[1],
                    tan_up: tan[2],
                    tan_down: tan[3],
                    width,
                    height,
                });
            }
            Some("frame") => {
                let file = t
                    .next()
                    .ok_or_else(|| bad(line, "missing file name"))?
                    .to_owned();
                if file.contains(['/', '\\']) || file.starts_with('.') {
                    return Err(bad(line, "file must be a plain name inside directory"));
                }
                let frame_id: u64 = num(line, "frame_id", t.next())?;
                let render_ns: u64 = num(line, "render_ns", t.next())?;
                let config_revision: u32 = num(line, "config_revision", t.next())?;
                let reference_space_generation: u32 =
                    num(line, "reference_space_generation", t.next())?;
                let spatial_revision: u32 = num(line, "spatial_revision", t.next())?;
                let mut pose = [0_f32; 7];
                for (i, slot) in pose.iter_mut().enumerate() {
                    *slot = num(
                        line,
                        ["px", "py", "pz", "qx", "qy", "qz", "qw"][i],
                        t.next(),
                    )?;
                }
                if pose.iter().any(|v| !v.is_finite()) {
                    return Err(bad(line, "non-finite pose"));
                }
                let orientation = Quat([pose[3], pose[4], pose[5], pose[6]])
                    .normalized()
                    .ok_or_else(|| bad(line, "invalid orientation"))?;
                let left_jitter_mode = parse_jitter(line, "jmode_l", t.next())?;
                let left_jitter_data = [
                    num(line, "jlx", t.next())?,
                    num(line, "jly", t.next())?,
                    num(line, "jlz", t.next())?,
                    num(line, "jlw", t.next())?,
                ];
                let right_jitter_mode = parse_jitter(line, "jmode_r", t.next())?;
                let right_jitter_data = [
                    num(line, "jrx", t.next())?,
                    num(line, "jry", t.next())?,
                    num(line, "jrz", t.next())?,
                    num(line, "jrw", t.next())?,
                ];
                if left_jitter_data.iter().any(|v: &f32| !v.is_finite())
                    || right_jitter_data.iter().any(|v: &f32| !v.is_finite())
                {
                    return Err(bad(line, "non-finite jitter_data"));
                }
                let vk_shader_gpu_ns: u64 = num(line, "vk_shader_ns", t.next())?;
                let vaapi_encode_ns: u64 = num(line, "encode_ns", t.next())?;
                if let Some(prev) = frames.last() {
                    if frame_id <= prev.frame_id || render_ns <= prev.render_ns {
                        return Err(bad(line, "frame_id and render_ns must increase"));
                    }
                }
                frames.push(HsaaRecordingFrame {
                    file,
                    frame_id,
                    render_ns,
                    config_revision,
                    reference_space_generation,
                    spatial_revision,
                    position: [pose[0], pose[1], pose[2]],
                    orientation,
                    left_jitter_mode,
                    left_jitter_data,
                    right_jitter_mode,
                    right_jitter_data,
                    vk_shader_gpu_ns,
                    vaapi_encode_ns,
                });
            }
            Some(_) => {}
            None => {}
        }
    }

    let refresh_hz = refresh_hz.unwrap_or(72);
    let left_eye = eyes[0].ok_or_else(|| RecordingError::Format("missing eye 0".into()))?;
    let right_eye = eyes[1].ok_or_else(|| RecordingError::Format("missing eye 1".into()))?;
    if (left_eye.width, left_eye.height) != (right_eye.width, right_eye.height) {
        return Err(RecordingError::Format(
            "left and right eyes must have identical dimensions".into(),
        ));
    }
    let stream_eye = stream_eye.unwrap_or((left_eye.width, left_eye.height));
    if frames.is_empty() {
        return Err(RecordingError::Format("recording has no frames".into()));
    }
    Ok(HsaaRecording {
        dir: PathBuf::new(),
        name: String::new(),
        refresh_hz,
        stream_eye,
        eyes: [left_eye, right_eye],
        frames,
    })
}

/// Writes an `snailxr-hsaa-recording 1` dataset cleanly on disk.
pub struct HsaaRecordingWriter {
    dir: PathBuf,
    manifest: BufWriter<File>,
    eye_size: (usize, usize),
    count: usize,
}

impl HsaaRecordingWriter {
    pub fn create(
        dir: impl Into<PathBuf>,
        refresh_hz: u32,
        stream_eye: (usize, usize),
        eyes: &[EyeIntrinsics; 2],
        comment: &str,
    ) -> Result<Self, RecordingError> {
        if (eyes[0].width, eyes[0].height) != (eyes[1].width, eyes[1].height) {
            return Err(RecordingError::Format(
                "writer requires equal left/right eye sizes".into(),
            ));
        }
        let dir = dir.into();
        fs::create_dir_all(&dir).map_err(|e| RecordingError::Io(dir.clone(), e))?;
        let mpath = dir.join(MANIFEST);
        let file = File::create(&mpath).map_err(|e| RecordingError::Io(mpath.clone(), e))?;
        let mut manifest = BufWriter::new(file);
        writeln!(manifest, "{MAGIC} {VERSION}")
            .map_err(|e| RecordingError::Io(mpath.clone(), e))?;
        writeln!(manifest, "# {comment}").map_err(|e| RecordingError::Io(mpath.clone(), e))?;
        writeln!(manifest, "refresh_hz {refresh_hz}")
            .map_err(|e| RecordingError::Io(mpath.clone(), e))?;
        writeln!(manifest, "stream_eye {} {}", stream_eye.0, stream_eye.1)
            .map_err(|e| RecordingError::Io(mpath.clone(), e))?;
        for (i, e) in eyes.iter().enumerate() {
            writeln!(
                manifest,
                "eye {i} {} {} {} {} {} {}",
                e.width, e.height, e.tan_left, e.tan_right, e.tan_up, e.tan_down
            )
            .map_err(|err| RecordingError::Io(mpath.clone(), err))?;
        }
        writeln!(
            manifest,
            "# frame file frame_id render_ns config_rev ref_gen spatial_rev px py pz qx qy qz qw jmode_l jlx jly jlz jlw jmode_r jrx jry jrz jrw vk_shader_ns encode_ns"
        )
        .map_err(|e| RecordingError::Io(mpath, e))?;
        Ok(Self {
            dir,
            manifest,
            eye_size: (eyes[0].width, eyes[0].height),
            count: 0,
        })
    }

    pub fn push(
        &mut self,
        meta: &HsaaRecordingFrame,
        sbs_rgb: &[u8],
    ) -> Result<(), RecordingError> {
        let expected = self.eye_size.0 * 2 * self.eye_size.1 * 3;
        if sbs_rgb.len() != expected {
            return Err(RecordingError::Format(format!(
                "expected {expected} SBS RGB bytes, got {}",
                sbs_rgb.len()
            )));
        }
        let name = format!("{:06}.ppm", self.count);
        write_ppm_p6(
            &self.dir.join(&name),
            self.eye_size.0 * 2,
            self.eye_size.1,
            sbs_rgb,
        )?;
        let q = meta.orientation.0;
        let p = meta.position;
        let jl = meta.left_jitter_data;
        let jr = meta.right_jitter_data;
        writeln!(
            self.manifest,
            "frame {name} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {}",
            meta.frame_id,
            meta.render_ns,
            meta.config_revision,
            meta.reference_space_generation,
            meta.spatial_revision,
            p[0],
            p[1],
            p[2],
            q[0],
            q[1],
            q[2],
            q[3],
            meta.left_jitter_mode.as_str(),
            jl[0],
            jl[1],
            jl[2],
            jl[3],
            meta.right_jitter_mode.as_str(),
            jr[0],
            jr[1],
            jr[2],
            jr[3],
            meta.vk_shader_gpu_ns,
            meta.vaapi_encode_ns,
        )
        .map_err(|e| RecordingError::Io(self.dir.join(MANIFEST), e))?;
        self.count += 1;
        Ok(())
    }

    pub fn finish(mut self) -> Result<usize, RecordingError> {
        self.manifest
            .flush()
            .map_err(|e| RecordingError::Io(self.dir.join(MANIFEST), e))?;
        Ok(self.count)
    }
}

pub fn write_ppm_p6(
    path: &Path,
    width: usize,
    height: usize,
    rgb: &[u8],
) -> Result<(), RecordingError> {
    let expected = width * height * 3;
    if rgb.len() != expected {
        return Err(RecordingError::Format(format!(
            "{}: expected {expected} RGB bytes, got {}",
            path.display(),
            rgb.len()
        )));
    }
    let file = File::create(path).map_err(|e| RecordingError::Io(path.to_owned(), e))?;
    let mut w = BufWriter::new(file);
    write!(w, "P6\n{width} {height}\n255\n").map_err(|e| RecordingError::Io(path.to_owned(), e))?;
    w.write_all(rgb)
        .map_err(|e| RecordingError::Io(path.to_owned(), e))?;
    w.flush()
        .map_err(|e| RecordingError::Io(path.to_owned(), e))
}

pub fn read_ppm_p6(path: &Path) -> Result<(usize, usize, Vec<u8>), RecordingError> {
    let bytes = fs::read(path).map_err(|e| RecordingError::Io(path.to_owned(), e))?;
    let err = |m: &str| RecordingError::Format(format!("{}: {m}", path.display()));
    if bytes.get(..2) != Some(b"P6") {
        return Err(err("not a binary PPM (P6)"));
    }
    let mut pos = 2_usize;
    let mut fields = [0_usize; 3];
    for field in &mut fields {
        loop {
            match bytes.get(pos) {
                Some(b'#') => {
                    while bytes.get(pos).is_some_and(|&b| b != b'\n') {
                        pos += 1;
                    }
                }
                Some(b) if b.is_ascii_whitespace() => pos += 1,
                _ => break,
            }
        }
        let start = pos;
        while bytes.get(pos).is_some_and(|b| b.is_ascii_digit()) {
            pos += 1;
        }
        if pos == start {
            return Err(err("malformed P6 header"));
        }
        *field = std::str::from_utf8(&bytes[start..pos])
            .ok()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| err("bad P6 header integer"))?;
    }
    if !bytes.get(pos).is_some_and(|b| b.is_ascii_whitespace()) {
        return Err(err("missing whitespace before P6 payload"));
    }
    pos += 1;
    let [w, h, maxval] = fields;
    if maxval != 255 || w == 0 || h == 0 {
        return Err(err("expected maxval=255 and non-zero extent"));
    }
    let payload = bytes.get(pos..).ok_or_else(|| err("truncated P6"))?;
    let expected = w
        .checked_mul(h)
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(|| err("P6 dimensions overflow"))?;
    if payload.len() != expected {
        return Err(err("P6 pixel length mismatch"));
    }
    Ok((w, h, payload.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writer_and_reader_roundtrip() {
        let dir =
            std::env::temp_dir().join(format!("snailxr-hsaa-rec-roundtrip-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let eyes = [
            EyeIntrinsics {
                tan_left: -1.05,
                tan_right: 1.0,
                tan_up: 1.0,
                tan_down: -1.05,
                width: 8,
                height: 6,
            },
            EyeIntrinsics {
                tan_left: -1.0,
                tan_right: 1.05,
                tan_up: 1.0,
                tan_down: -1.05,
                width: 8,
                height: 6,
            },
        ];
        let mut w = HsaaRecordingWriter::create(&dir, 72, (16, 12), &eyes, "unit test").unwrap();
        let mut sbs = vec![0_u8; 16 * 6 * 3];
        for (i, b) in sbs.iter_mut().enumerate() {
            *b = ((i * 7) % 251) as u8;
        }
        for i in 0..3 {
            w.push(
                &HsaaRecordingFrame {
                    file: String::new(),
                    frame_id: (i + 1) as u64,
                    render_ns: (i as u64 + 1) * 13_888_888,
                    config_revision: 1,
                    reference_space_generation: 2,
                    spatial_revision: 3,
                    position: [0.0, 1.7, 0.0],
                    orientation: Quat::IDENTITY,
                    left_jitter_mode: JitterMode::Projection,
                    left_jitter_data: [0.001, -0.002, 0.0, 0.0],
                    right_jitter_mode: JitterMode::Projection,
                    right_jitter_data: [0.001, -0.002, 0.0, 0.0],
                    vk_shader_gpu_ns: 900_000,
                    vaapi_encode_ns: 2_000_000,
                },
                &sbs,
            )
            .unwrap();
        }
        assert_eq!(w.finish().unwrap(), 3);

        let rec = HsaaRecording::open(&dir).unwrap();
        assert_eq!(rec.refresh_hz(), 72);
        assert_eq!(rec.stream_eye(), (16, 12));
        assert_eq!(rec.frames().len(), 3);
        assert_eq!(rec.frames()[0].left_jitter_mode, JitterMode::Projection);
        assert_eq!(rec.frames()[0].left_jitter_data, [0.001, -0.002, 0.0, 0.0]);
        let [l, r] = rec.load_eyes(1).unwrap();
        assert_eq!((l.width(), l.height()), (8, 6));
        assert_eq!((r.width(), r.height()), (8, 6));
        assert!((l.pixels()[0][0] - f32::from(sbs[0]) / 255.0).abs() < 1e-6);
        assert!((r.pixels()[0][0] - f32::from(sbs[8 * 3]) / 255.0).abs() < 1e-6);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_malformed_manifest() {
        assert!(parse_manifest("").is_err());
        assert!(parse_manifest("wrong-magic 1\n").is_err());
        assert!(parse_manifest("snailxr-hsaa-recording 1\neye 0 8 8 -1 1 1 -1\n").is_err());
    }
}
