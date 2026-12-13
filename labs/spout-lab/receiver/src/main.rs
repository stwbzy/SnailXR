//! SPT-0 spike receiver (docs/plans/SPOUT_CAMERA_OBS_PLAN.md).
//!
//! Runs inside a game's Wine prefix and behaves like any Spout2 receiver, read
//! only: it lists the senders, reads one sender's texture description and, with
//! `--grab`, opens the shared texture on a Direct3D 11 device of its own,
//! copies frames to the CPU for a few seconds, measures the cost and saves the
//! first and last frame as BMP. It does not open the game process, read its
//! memory, inject anything, write to shared memory or take the Spout mutexes
//! (a frame may be torn; for a measurement that is acceptable).
//!
//! Usage: spout-lab-receiver [--grab] [--sender NAME] [--seconds N] [--fps N] [--out DIR]

#[cfg_attr(not(windows), allow(dead_code))]
mod spout;

#[cfg(windows)]
mod d3d;
#[cfg(windows)]
mod win;

#[cfg(not(windows))]
fn main() {
    eprintln!("spout-lab-receiver is a Windows program: build it for x86_64-pc-windows-gnu.");
    std::process::exit(2);
}

#[cfg(windows)]
fn main() {
    let opts = match Options::parse(std::env::args().skip(1)) {
        Ok(opts) => opts,
        Err(e) => {
            eprintln!("spout-lab-receiver: {e}");
            std::process::exit(2);
        }
    };
    let mut report = Report::default();
    let result = run(&opts, &mut report);
    if let Err(e) = &result {
        report.line(format!("ERROR: {e}"));
    }
    if let Some(dir) = &opts.out {
        let path = format!("{dir}\\report.txt");
        if let Err(e) = std::fs::write(&path, report.text.as_bytes()) {
            eprintln!("cannot write {path}: {e}");
        }
    }
    std::process::exit(if result.is_ok() { 0 } else { 1 });
}

#[cfg(windows)]
struct Options {
    grab: bool,
    sender: Option<String>,
    seconds: f64,
    fps: f64,
    out: Option<String>,
}

#[cfg(windows)]
impl Options {
    fn parse(mut args: impl Iterator<Item = String>) -> Result<Self, String> {
        let mut opts = Options {
            grab: false,
            sender: None,
            seconds: 10.0,
            fps: 60.0,
            out: None,
        };
        while let Some(arg) = args.next() {
            let mut value = |name: &str| args.next().ok_or_else(|| format!("{name} needs a value"));
            match arg.as_str() {
                "--grab" => opts.grab = true,
                "--sender" => opts.sender = Some(value("--sender")?),
                "--seconds" => opts.seconds = number(&value("--seconds")?, 1.0, 120.0)?,
                "--fps" => opts.fps = number(&value("--fps")?, 1.0, 144.0)?,
                "--out" => opts.out = Some(value("--out")?),
                other => return Err(format!("unknown argument {other:?}")),
            }
        }
        Ok(opts)
    }
}

#[cfg(windows)]
fn number(text: &str, min: f64, max: f64) -> Result<f64, String> {
    let v: f64 = text
        .parse()
        .map_err(|_| format!("{text:?} is not a number"))?;
    if !(min..=max).contains(&v) {
        return Err(format!("{v} is outside {min}..={max}"));
    }
    Ok(v)
}

/// Lines printed as they happen and kept for report.txt.
#[cfg(windows)]
#[derive(Default)]
struct Report {
    text: String,
}

#[cfg(windows)]
impl Report {
    fn line(&mut self, line: String) {
        use std::io::Write;
        println!("{line}");
        let _ = std::io::stdout().flush();
        self.text.push_str(&line);
        self.text.push_str("\r\n");
    }
}

#[cfg(windows)]
fn run(opts: &Options, report: &mut Report) -> Result<(), String> {
    use spout::*;
    use win::SharedView;

    let names_view = SharedView::open_read(SENDER_NAMES_MAP, None)
        .map_err(|e| format!("no Spout sender list ({e}); is the camera's Spout output on?"))?;
    let names = sender_names(&names_view.read(names_view.len()));
    drop(names_view);
    let active = SharedView::open_read(ACTIVE_SENDER_MAP, Some(NAME_SLOT))
        .ok()
        .map(|v| c_string(&v.read(NAME_SLOT)));
    report.line(format!("senders: {names:?}"));
    report.line(format!("active sender: {active:?}"));

    let chosen = match &opts.sender {
        Some(name) => name.clone(),
        None => active
            .filter(|a| names.contains(a))
            .or_else(|| names.iter().find(|n| n.contains("VRC")).cloned())
            .or_else(|| names.first().cloned())
            .ok_or("the sender list is empty")?,
    };
    let info_view = SharedView::open_read(&chosen, Some(SHARED_INFO_LEN))?;
    let read_info = || {
        let bytes: [u8; SHARED_INFO_LEN] = info_view
            .read(SHARED_INFO_LEN)
            .try_into()
            .expect("view is 280 bytes");
        SharedTextureInfo::parse(&bytes)
    };
    let info = read_info();
    report.line(format!(
        "sender {chosen:?}: {}x{} format {} ({}) usage 0x{:x} handle 0x{:08x} partner {} description {:?}",
        info.width,
        info.height,
        info.format,
        format_name(info.format),
        info.usage,
        info.share_handle,
        info.partner_id,
        info.description
    ));
    if !opts.grab {
        return Ok(());
    }

    let (device, context) = d3d::create_device()?;
    report.line(format!(
        "own D3D11 device, feature level 0x{:x}",
        device.feature_level()
    ));
    let texture = device.open_shared_texture(info.handle_value())?;
    let desc = texture.desc();
    report.line(format!(
        "opened shared texture: {}x{} format {} mips {} array {} samples {} usage {} bind 0x{:x} misc 0x{:x}",
        desc.width, desc.height, desc.format, desc.mip_levels, desc.array_size, desc.sample_count, desc.usage,
        desc.bind_flags, desc.misc_flags
    ));
    if (desc.width, desc.height) != (info.width, info.height) {
        report.line("WARNING: texture size differs from the sender's description".into());
    }
    let bpp = bytes_per_pixel(desc.format).ok_or_else(|| {
        format!(
            "format {} ({}) is not handled by the spike",
            desc.format,
            format_name(desc.format)
        )
    })?;
    if desc.sample_count != 1 {
        return Err(
            "the shared texture is multisampled; CopyResource to staging would fail".into(),
        );
    }
    let staging = [
        device.create_staging(&desc)?,
        device.create_staging(&desc)?,
        device.create_staging(&desc)?,
    ];

    let interval = std::time::Duration::from_secs_f64(1.0 / opts.fps);
    let start = std::time::Instant::now();
    let end = start + std::time::Duration::from_secs_f64(opts.seconds);
    let (mut issue_ms, mut wait_ms, mut copy_ms) = (Vec::new(), Vec::new(), Vec::new());
    let mut first: Option<(Vec<u8>, usize)> = None;
    let mut last: Option<(Vec<u8>, usize)> = None;
    let (mut previous, mut distinct, mut late_ticks) = (None, 0usize, 0usize);
    let mut tick: u64 = 0;
    let mut next = start;
    while std::time::Instant::now() < end {
        let now_info = read_info();
        if (
            now_info.share_handle,
            now_info.width,
            now_info.height,
            now_info.format,
        ) != (info.share_handle, info.width, info.height, info.format)
        {
            report.line(format!(
                "sender changed to {}x{} handle 0x{:08x} after {:.1} s; stopping (the bridge will reopen)",
                now_info.width,
                now_info.height,
                now_info.share_handle,
                start.elapsed().as_secs_f64()
            ));
            break;
        }

        let t = std::time::Instant::now();
        context.copy(&staging[(tick % 3) as usize], &texture);
        context.flush();
        issue_ms.push(t.elapsed().as_secs_f64() * 1e3);

        if tick >= 2 {
            // The slot copied two ticks ago: its GPU copy is most likely done.
            let t = std::time::Instant::now();
            let mapped = context.map_read(&staging[((tick - 2) % 3) as usize], bpp)?;
            wait_ms.push(t.elapsed().as_secs_f64() * 1e3);
            let t = std::time::Instant::now();
            let frame = mapped.bytes().to_vec();
            copy_ms.push(t.elapsed().as_secs_f64() * 1e3);
            let pitch = mapped.row_pitch;
            drop(mapped);
            let print = fingerprint(desc.width, desc.height, pitch, &frame, bpp);
            if previous != Some(print) {
                distinct += 1;
                previous = Some(print);
            }
            if first.is_none() {
                first = Some((frame.clone(), pitch));
            }
            last = Some((frame, pitch));
        }

        tick += 1;
        next += interval;
        match next.checked_duration_since(std::time::Instant::now()) {
            Some(wait) => std::thread::sleep(wait),
            None => {
                late_ticks += 1;
                next = std::time::Instant::now();
            }
        }
    }
    let elapsed = start.elapsed().as_secs_f64();

    let frame_bytes = (desc.width as usize) * (desc.height as usize) * bpp;
    report.line(format!(
        "{tick} ticks in {elapsed:.2} s at target {} fps; {} frames read, {distinct} distinct; {late_ticks} late ticks",
        opts.fps,
        copy_ms.len()
    ));
    for (name, samples) in [
        ("issue copy+flush", &issue_ms),
        ("map wait", &wait_ms),
        ("copy to RAM", &copy_ms),
    ] {
        if let Some(s) = summarize(samples) {
            report.line(format!(
                "{name:>16}: mean {:.3} ms  p50 {:.3}  p95 {:.3}  max {:.3}  (n={})",
                s.mean, s.p50, s.p95, s.max, s.count
            ));
        }
    }
    if let Some(s) = summarize(&copy_ms) {
        let rate = frame_bytes as f64 * copy_ms.len() as f64 / elapsed / 1e6;
        report.line(format!(
            "frame {} bytes; {rate:.0} MB/s read at this rate; mean copy speed {:.1} GB/s",
            frame_bytes,
            frame_bytes as f64 / (s.mean / 1e3) / 1e9
        ));
    }
    if let Some(dir) = &opts.out {
        for (label, frame) in [("first", &first), ("last", &last)] {
            if let Some((pixels, pitch)) = frame {
                match bmp(desc.width, desc.height, *pitch, pixels, desc.format) {
                    Some(image) => {
                        let path = format!("{dir}\\frame-{label}.bmp");
                        std::fs::write(&path, image)
                            .map_err(|e| format!("cannot write {path}: {e}"))?;
                        report.line(format!("saved {path}"));
                    }
                    None => report.line(format!("format {} cannot be saved as BMP", desc.format)),
                }
            }
        }
    }
    Ok(())
}
