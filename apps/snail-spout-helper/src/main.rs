//! snail-spout-helper: the Windows side of the Spout camera for OBS
//! (docs/plans/SPOUT_CAMERA_OBS_PLAN.md §4.2).
//!
//! The bridge starts it inside the game's Wine prefix, next to the game. It
//! receives one Spout2 sender like any Spout receiver, read only: it reads the
//! sender list and the sender's texture description, opens the shared texture
//! on a Direct3D 11 device of its own (DXVK under Proton), copies each frame to
//! the CPU and into a free slot of the ring the bridge gave it, and tells the
//! bridge. It does not open the game process, read its memory, inject anything,
//! write to Spout's shared memory or take the Spout mutexes.
//!
//! It talks to the bridge over stdin/stdout (`snail_spout::channel`) and exits
//! when stdin closes.
//!
//! Usage: snail-spout-helper [--sender NAME] [--prefer TEXT] [--fps N] [--keep-alpha]

#[cfg(windows)]
mod d3d;
#[cfg(windows)]
mod helper;
#[cfg(windows)]
mod win;

#[cfg(not(windows))]
fn main() {
    eprintln!("snail-spout-helper is a Windows program: build it for x86_64-pc-windows-gnu.");
    std::process::exit(2);
}

#[cfg(windows)]
fn main() {
    let opts = match parse(std::env::args().skip(1)) {
        Ok(opts) => opts,
        Err(e) => {
            eprintln!("snail-spout-helper: {e}");
            std::process::exit(2);
        }
    };
    std::process::exit(helper::run(&opts));
}

#[cfg(windows)]
fn parse(mut args: impl Iterator<Item = String>) -> Result<helper::Options, String> {
    let mut opts = helper::Options {
        sender: None,
        prefer: "VRC".into(),
        fps: 60.0,
        opaque: true,
    };
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or_else(|| format!("{name} needs a value"));
        match arg.as_str() {
            "--sender" => opts.sender = Some(value("--sender")?),
            "--prefer" => opts.prefer = value("--prefer")?,
            "--fps" => {
                let text = value("--fps")?;
                let fps: f64 = text.parse().map_err(|_| format!("--fps {text:?}"))?;
                if !(1.0..=144.0).contains(&fps) {
                    return Err(format!("--fps {fps} is outside 1..=144"));
                }
                opts.fps = fps;
            }
            "--keep-alpha" => opts.opaque = false,
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    Ok(opts)
}
