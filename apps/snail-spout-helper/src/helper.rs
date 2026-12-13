//! The helper's loop: find a sender, ask the bridge for a ring, copy frames
//! into free slots, start again when the sender changes or goes away, and exit
//! when the bridge closes stdin or says `QUIT`.

use std::io::{BufRead, Write};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use snail_spout::channel::{BridgeMsg, HelperMsg};
use snail_spout::sender::{
    c_string, choose_sender, copy_to_rgba, pixel_order, sender_names, PixelOrder,
    SharedTextureInfo, ACTIVE_SENDER_MAP, NAME_SLOT, SENDER_NAMES_MAP, SHARED_INFO_LEN,
};

use crate::d3d::{self, Context, Device, Texture, Texture2dDesc};
use crate::win::{SharedView, SlotView};

pub struct Options {
    pub sender: Option<String>,
    pub prefer: String,
    pub fps: f64,
    pub opaque: bool,
}

/// How often the sender list is checked while waiting or receiving.
const CHECK_EVERY: Duration = Duration::from_secs(1);

enum Input {
    Msg(BridgeMsg),
    Closed,
}

/// Why a session ended.
enum End {
    /// The bridge wants us gone (QUIT, stdin closed or stdout broken).
    Quit,
    /// The sender changed size, restarted or disappeared: look again.
    Changed,
}

/// Writes one line to the bridge; `Err` means the bridge is gone.
fn send(msg: &HelperMsg) -> Result<(), ()> {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{}", msg.encode()).map_err(|_| ())?;
    out.flush().map_err(|_| ())
}

fn log(text: String) -> Result<(), ()> {
    send(&HelperMsg::Log { text })
}

fn spawn_reader() -> Receiver<Input> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            match BridgeMsg::parse(&line) {
                Ok(msg) => {
                    if tx.send(Input::Msg(msg)).is_err() {
                        return;
                    }
                }
                Err(e) => eprintln!("snail-spout-helper: ignoring bridge line: {e}"),
            }
        }
        let _ = tx.send(Input::Closed);
    });
    rx
}

pub fn run(opts: &Options) -> i32 {
    let input = spawn_reader();
    let (device, context) = match d3d::create_device() {
        Ok(pair) => pair,
        Err(e) => {
            let _ = log(format!("cannot create a Direct3D 11 device: {e}"));
            return 1;
        }
    };
    if log(format!(
        "own Direct3D 11 device, feature level 0x{:x}",
        device.feature_level()
    ))
    .is_err()
    {
        return 0;
    }
    let mut last_wait = String::new();
    loop {
        match Sender::open(opts, &device) {
            Ok(sender) => {
                last_wait.clear();
                match session(opts, &sender, &device, &context, &input) {
                    Ok(End::Changed) => continue,
                    Ok(End::Quit) | Err(()) => return 0,
                }
            }
            Err(reason) => {
                if reason != last_wait {
                    if send(&HelperMsg::Wait {
                        reason: reason.clone(),
                    })
                    .is_err()
                    {
                        return 0;
                    }
                    last_wait = reason;
                }
                if wait_input(&input, CHECK_EVERY) {
                    return 0;
                }
            }
        }
    }
}

/// Waits up to `timeout` for input, ignoring stale messages. `true` when the
/// bridge wants us to quit.
fn wait_input(input: &Receiver<Input>, timeout: Duration) -> bool {
    let until = Instant::now() + timeout;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        match input.recv_timeout(left) {
            Ok(Input::Msg(BridgeMsg::Quit)) | Ok(Input::Closed) => return true,
            Ok(Input::Msg(_)) => continue,
            Err(RecvTimeoutError::Timeout) => return false,
            Err(RecvTimeoutError::Disconnected) => return true,
        }
    }
}

/// The sender being received: its description and its opened texture.
struct Sender {
    name: String,
    info_view: SharedView,
    info: SharedTextureInfo,
    texture: Texture,
    desc: Texture2dDesc,
    order: PixelOrder,
}

fn listed_senders() -> Result<Vec<String>, String> {
    let view = SharedView::open_read(SENDER_NAMES_MAP, None)
        .map_err(|_| "no Spout sender: turn on Spout in the VRChat camera".to_owned())?;
    Ok(sender_names(&view.read(view.len())))
}

impl Sender {
    fn open(opts: &Options, device: &Device) -> Result<Self, String> {
        let names = listed_senders()?;
        let active = SharedView::open_read(ACTIVE_SENDER_MAP, Some(NAME_SLOT))
            .ok()
            .map(|v| c_string(&v.read(NAME_SLOT)));
        let name = choose_sender(
            &names,
            active.as_deref(),
            opts.sender.as_deref(),
            &opts.prefer,
        )
        .ok_or_else(|| match &opts.sender {
            Some(wanted) => format!("sender {wanted:?} not found (listed: {names:?})"),
            None => "no Spout sender: turn on Spout in the VRChat camera".to_owned(),
        })?;
        let info_view = SharedView::open_read(&name, Some(SHARED_INFO_LEN))?;
        let info = read_info(&info_view);
        let texture = device.open_shared_texture(info.handle_value())?;
        let desc = texture.desc();
        let order = pixel_order(desc.format).ok_or_else(|| {
            format!(
                "sender {name:?} uses DXGI format {}, which is not supported yet",
                desc.format
            )
        })?;
        if desc.sample_count != 1 {
            return Err(format!("sender {name:?} shares a multisampled texture"));
        }
        Ok(Self {
            name,
            info_view,
            info,
            texture,
            desc,
            order,
        })
    }

    /// Whether the sender still publishes the texture we opened.
    fn same_texture(&self) -> bool {
        read_info(&self.info_view).same_texture(&self.info)
    }

    /// Whether the sender is still listed (our open view keeps its
    /// description alive after the game drops it, so this is what tells).
    fn still_listed(&self) -> bool {
        listed_senders().is_ok_and(|names| names.contains(&self.name))
    }
}

fn read_info(view: &SharedView) -> SharedTextureInfo {
    let bytes: [u8; SHARED_INFO_LEN] = view
        .read(SHARED_INFO_LEN)
        .try_into()
        .expect("the view is SHARED_INFO_LEN bytes");
    SharedTextureInfo::parse(&bytes)
}

fn session(
    opts: &Options,
    sender: &Sender,
    device: &Device,
    context: &Context,
    input: &Receiver<Input>,
) -> Result<End, ()> {
    let (width, height) = (sender.desc.width, sender.desc.height);
    send(&HelperMsg::Sender {
        width,
        height,
        format: sender.desc.format,
        name: sender.name.clone(),
    })?;

    // Wait for the ring, still watching the sender.
    let mut last_ring_check = Instant::now();
    let (generation, stride, slot_count, prefix) = loop {
        match input.recv_timeout(Duration::from_millis(250)) {
            Ok(Input::Msg(BridgeMsg::Ring {
                generation,
                width: w,
                height: h,
                stride,
                slots,
                prefix,
            })) => {
                if (w, h) == (width, height) && stride == width.saturating_mul(4) {
                    break (generation, stride, slots, prefix);
                }
                log(format!(
                    "ignoring a {w}x{h} (stride {stride}) ring for a {width}x{height} sender"
                ))?;
            }
            Ok(Input::Msg(BridgeMsg::Quit)) | Ok(Input::Closed) => return Ok(End::Quit),
            Ok(Input::Msg(BridgeMsg::Free { .. })) => {}
            Err(RecvTimeoutError::Timeout) => {
                if !sender.same_texture() {
                    return Ok(End::Changed);
                }
                if last_ring_check.elapsed() >= CHECK_EVERY {
                    if !sender.still_listed() {
                        return Ok(End::Changed);
                    }
                    last_ring_check = Instant::now();
                }
            }
            Err(RecvTimeoutError::Disconnected) => return Ok(End::Quit),
        }
    };

    let slot_len = stride as usize * height as usize;
    let mut slots = Vec::with_capacity(slot_count as usize);
    for slot in 0..slot_count {
        match SlotView::open(&format!("{prefix}{slot}"), slot_len) {
            Ok(view) => slots.push(view),
            Err(e) => {
                log(format!("cannot map ring slot {slot}: {e}"))?;
                // Without a ring there is nothing to do; let the bridge decide.
                return Ok(End::Quit);
            }
        }
    }
    send(&HelperMsg::Mapped { generation })?;

    let staging = [
        device.create_staging(&sender.desc),
        device.create_staging(&sender.desc),
        device.create_staging(&sender.desc),
    ];
    let staging: Vec<Texture> = match staging.into_iter().collect() {
        Ok(list) => list,
        Err(e) => {
            log(format!("cannot create staging textures: {e}"))?;
            return Ok(End::Quit);
        }
    };

    let mut free = vec![true; slots.len()];
    let interval = Duration::from_secs_f64(1.0 / opts.fps);
    let (mut tick, mut sequence) = (0u64, 0u64);
    let mut next = Instant::now();
    let mut last_check = Instant::now();
    let (mut sent, mut dropped, mut last_report) = (0u64, 0u64, Instant::now());
    loop {
        if !sender.same_texture() {
            return Ok(End::Changed);
        }
        if last_check.elapsed() >= CHECK_EVERY {
            if !sender.still_listed() {
                return Ok(End::Changed);
            }
            last_check = Instant::now();
        }

        context.copy(&staging[(tick % 3) as usize], &sender.texture);
        context.flush();
        if tick >= 2 {
            // Check for a free ring slot before mapping the staging texture to
            // avoid stalling the CPU on GPU completion only to drop the frame.
            match free.iter().position(|&f| f) {
                Some(slot) => {
                    // The copy queued two ticks ago is most likely finished.
                    let bpp = 4;
                    match context.map_read(&staging[((tick - 2) % 3) as usize], bpp) {
                        Ok(mapped) => {
                            let ok = copy_to_rgba(
                                mapped.bytes(),
                                mapped.row_pitch,
                                width as usize,
                                height as usize,
                                sender.order,
                                opts.opaque,
                                slots[slot].bytes_mut(),
                            );
                            drop(mapped);
                            if ok {
                                free[slot] = false;
                                sequence += 1;
                                sent += 1;
                                send(&HelperMsg::Frame {
                                    generation,
                                    slot: slot as u32,
                                    sequence,
                                })?;
                            }
                        }
                        Err(e) => {
                            log(format!("map failed: {e}"))?;
                            return Ok(End::Changed);
                        }
                    }
                }
                None => dropped += 1,
            }
        }
        tick += 1;

        if last_report.elapsed() >= Duration::from_secs(10) {
            log(format!(
                "{sent} frames sent, {dropped} dropped (no free slot) in the last 10 s"
            ))?;
            (sent, dropped, last_report) = (0, 0, Instant::now());
        }

        // Until the next tick, handle what the bridge says.
        next += interval;
        let now = Instant::now();
        if next < now {
            next = now;
        }
        loop {
            let left = next.saturating_duration_since(Instant::now());
            match input.recv_timeout(left) {
                Ok(Input::Msg(BridgeMsg::Free {
                    generation: g,
                    slot,
                })) => {
                    if g == generation {
                        if let Some(f) = free.get_mut(slot as usize) {
                            *f = true;
                        }
                    }
                }
                Ok(Input::Msg(BridgeMsg::Ring { .. })) => {
                    log("ignoring an unexpected ring".into())?;
                }
                Ok(Input::Msg(BridgeMsg::Quit)) | Ok(Input::Closed) => return Ok(End::Quit),
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return Ok(End::Quit),
            }
        }
    }
}
