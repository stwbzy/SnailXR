//! Nonblocking background IPC worker for OpenVR dashboard overlays (`dashboard.sock`).
//!
//! Started lazily when an application calls `IVROverlay::CreateDashboardOverlay`,
//! so scene-only VR games incur zero overhead. Streams dashboard frames (DMA-BUF
//! or raw RGBA fallback) to `snail-server` and translates server visibility,
//! pointer, scroll, keyboard, and quit events into OpenVR `VREvent_t` queues.

use std::collections::VecDeque;
use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use snail_local_ipc::{
    DashboardIpcClient, DashboardOverlayInfo, DashboardServerMessage, DashboardSubmitFrameMsg,
    RegisterImageMsg, UnregisterImageMsg, UploadRawImageMsg, DASHBOARD_BUTTON_LEFT,
    DASHBOARD_BUTTON_MIDDLE, DASHBOARD_BUTTON_RIGHT,
};

use crate::abi::{
    VREvent_Data_t, VREvent_KeyboardCharInput, VREvent_KeyboardDone, VREvent_MouseButtonDown,
    VREvent_MouseButtonUp, VREvent_MouseMove, VREvent_Quit, VREvent_ScrollDiscrete, VREvent_t,
    VRMouseButton_Left, VRMouseButton_Middle, VRMouseButton_Right, K_TRACKED_DEVICE_INDEX_HMD,
};
use crate::overlays::OverlayStore;
use crate::worker::push_event_bounded;

const MAX_QUEUE_LEN: usize = 32;
const RECONNECT_BACKOFF: Duration = Duration::from_millis(250);
const CONNECT_TIMEOUT: Duration = Duration::from_millis(80);
const IDLE_WAIT: Duration = Duration::from_millis(8);

pub(crate) enum DashboardWorkItem {
    RegisterDashboard(DashboardOverlayInfo),
    RegisterImage {
        msg: RegisterImageMsg,
        dmabuf_fd: OwnedFd,
    },
    UnregisterImage(UnregisterImageMsg),
    UploadRawImage {
        msg: UploadRawImageMsg,
        rgba_fd: OwnedFd,
    },
    SubmitFrame {
        msg: DashboardSubmitFrameMsg,
        acquire_sync_fd: Option<OwnedFd>,
    },
    UnregisterDashboard {
        overlay_id: u64,
    },
}

impl DashboardWorkItem {
    fn is_droppable(&self) -> bool {
        matches!(self, Self::SubmitFrame { .. } | Self::UploadRawImage { .. })
    }
}

struct DashboardQueue {
    items: Mutex<VecDeque<DashboardWorkItem>>,
    wake: Condvar,
}

impl DashboardQueue {
    fn new() -> Self {
        Self {
            items: Mutex::new(VecDeque::with_capacity(MAX_QUEUE_LEN)),
            wake: Condvar::new(),
        }
    }

    fn push(&self, item: DashboardWorkItem) -> bool {
        let Ok(mut q) = self.items.lock() else {
            return false;
        };
        if q.len() >= MAX_QUEUE_LEN {
            if item.is_droppable() {
                if let Some(pos) = q.iter().position(DashboardWorkItem::is_droppable) {
                    q.remove(pos);
                } else {
                    return false;
                }
            } else if let Some(pos) = q.iter().position(DashboardWorkItem::is_droppable) {
                q.remove(pos);
            } else {
                q.pop_front();
            }
        }
        q.push_back(item);
        self.wake.notify_one();
        true
    }

    fn pop_or_wait(&self, stop: &AtomicBool, timeout: Duration) -> Option<DashboardWorkItem> {
        let Ok(mut q) = self.items.lock() else {
            return None;
        };
        if let Some(item) = q.pop_front() {
            return Some(item);
        }
        if stop.load(Ordering::Acquire) {
            return None;
        }
        let (mut q, _) = self.wake.wait_timeout(q, timeout).ok()?;
        q.pop_front()
    }

    fn wake_all(&self) {
        self.wake.notify_all();
    }
}

pub(crate) struct DashboardIpcWorker {
    stop: Arc<AtomicBool>,
    queue: Arc<DashboardQueue>,
    reconnect_epoch: Arc<AtomicU64>,
    thread: Option<JoinHandle<()>>,
}

impl DashboardIpcWorker {
    pub(crate) fn start(
        socket: Option<PathBuf>,
        overlays: Arc<Mutex<OverlayStore>>,
        system_events: Arc<Mutex<VecDeque<VREvent_t>>>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let queue = Arc::new(DashboardQueue::new());
        let reconnect_epoch = Arc::new(AtomicU64::new(0));
        let thread = socket.and_then(|path| {
            let stop_c = Arc::clone(&stop);
            let queue_c = Arc::clone(&queue);
            let epoch_c = Arc::clone(&reconnect_epoch);
            thread::Builder::new()
                .name("snailxr-dashboard-ipc".into())
                .spawn(move || {
                    run_dashboard_worker(path, stop_c, queue_c, epoch_c, overlays, system_events)
                })
                .ok()
        });
        Self {
            stop,
            queue,
            reconnect_epoch,
            thread,
        }
    }

    pub(crate) fn enqueue(&self, item: DashboardWorkItem) -> bool {
        self.queue.push(item)
    }

    pub(crate) fn reconnect_epoch(&self) -> u64 {
        self.reconnect_epoch.load(Ordering::Acquire)
    }

    pub(crate) fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.queue.wake_all();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for DashboardIpcWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_dashboard_worker(
    path: PathBuf,
    stop: Arc<AtomicBool>,
    queue: Arc<DashboardQueue>,
    reconnect_epoch: Arc<AtomicU64>,
    overlays: Arc<Mutex<OverlayStore>>,
    system_events: Arc<Mutex<VecDeque<VREvent_t>>>,
) {
    let mut client: Option<DashboardIpcClient> = None;
    let mut next_connect = Instant::now();
    let log = std::env::var_os("SNAILXR_LOG").is_some_and(|v| v != "0");

    while !stop.load(Ordering::Acquire) {
        if client.is_none() && Instant::now() >= next_connect {
            match DashboardIpcClient::connect_timeout(&path, CONNECT_TIMEOUT) {
                Ok(c) => {
                    let _ = c.set_nonblocking(false);
                    reconnect_epoch.fetch_add(1, Ordering::AcqRel);
                    if log {
                        eprintln!(
                            "[snail-vrclient] connected dashboard.sock ({})",
                            path.display()
                        );
                    }
                    // Re-register every active dashboard overlay so server restarts
                    // recover seamlessly without restarting the overlay app.
                    let infos = overlays
                        .lock()
                        .map(|s| s.dashboard_infos())
                        .unwrap_or_default();
                    let mut ok = true;
                    for info in &infos {
                        if c.register_dashboard(info, false).is_err() {
                            ok = false;
                            break;
                        }
                    }
                    if ok {
                        client = Some(c);
                    } else {
                        next_connect = Instant::now() + RECONNECT_BACKOFF;
                    }
                }
                Err(_) => {
                    next_connect = Instant::now() + RECONNECT_BACKOFF;
                }
            }
        }

        // Drain incoming server events promptly (visibility, pointer, scroll, keyboard, quit).
        if let Some(c) = client.as_ref() {
            let mut disconnected = false;
            loop {
                match c.try_recv_server_message() {
                    Ok(Some(msg)) => apply_server_message(&overlays, &system_events, msg),
                    Ok(None) => break,
                    Err(_) => {
                        disconnected = true;
                        break;
                    }
                }
            }
            if disconnected {
                client = None;
                clear_all_dashboard_visibility(&overlays);
                next_connect = Instant::now() + RECONNECT_BACKOFF;
                continue;
            }
        }

        let wait = if client.is_some() {
            IDLE_WAIT
        } else {
            Duration::from_millis(50)
        };
        if let Some(item) = queue.pop_or_wait(&stop, wait) {
            if let Some(c) = client.as_ref() {
                if send_item(c, item).is_err() {
                    client = None;
                    clear_all_dashboard_visibility(&overlays);
                    next_connect = Instant::now() + RECONNECT_BACKOFF;
                }
            }
        }
    }
    clear_all_dashboard_visibility(&overlays);
}

fn clear_all_dashboard_visibility(overlays: &Mutex<OverlayStore>) {
    if let Ok(mut store) = overlays.lock() {
        store.set_dashboard_visibility(0, false, false);
    }
}

fn send_item(client: &DashboardIpcClient, item: DashboardWorkItem) -> std::io::Result<()> {
    match item {
        DashboardWorkItem::RegisterDashboard(info) => client.register_dashboard(&info, false),
        DashboardWorkItem::RegisterImage { msg, dmabuf_fd } => {
            client.register_image(msg, &dmabuf_fd, false)
        }
        DashboardWorkItem::UnregisterImage(msg) => client.unregister_image(msg, false),
        DashboardWorkItem::UploadRawImage { msg, rgba_fd } => {
            client.upload_raw_image(msg, &rgba_fd, false)
        }
        DashboardWorkItem::SubmitFrame {
            msg,
            acquire_sync_fd,
        } => client.submit_frame(msg, acquire_sync_fd.as_ref(), false),
        DashboardWorkItem::UnregisterDashboard { overlay_id } => {
            client.unregister_dashboard(overlay_id, false)
        }
    }
}

fn map_mouse_button(button: u8) -> u32 {
    match button {
        DASHBOARD_BUTTON_LEFT => VRMouseButton_Left,
        DASHBOARD_BUTTON_RIGHT => VRMouseButton_Right,
        DASHBOARD_BUTTON_MIDDLE => VRMouseButton_Middle,
        _ => VRMouseButton_Left,
    }
}

/// Applies one server-pushed dashboard event into the overlay's OpenVR event queue
/// or the global `IVRSystem` event queue (`VREvent_Quit`).
pub(crate) fn apply_server_message(
    overlays: &Mutex<OverlayStore>,
    system_events: &Mutex<VecDeque<VREvent_t>>,
    msg: DashboardServerMessage,
) {
    match msg {
        DashboardServerMessage::SetVisibility {
            overlay_id,
            visible,
            active,
        } => {
            if let Ok(mut store) = overlays.lock() {
                store.set_dashboard_visibility(overlay_id, visible, active);
            }
        }
        DashboardServerMessage::PointerMove { overlay_id, u, v } => {
            if let Ok(mut store) = overlays.lock() {
                let Some(handle) = store.target_dashboard_handle(overlay_id) else {
                    return;
                };
                if let Ok(ov) = store.get_mut(handle) {
                    let [sx, sy] = ov.effective_mouse_scale();
                    let x = u.clamp(0.0, 1.0) * sx;
                    // OpenVR `VREvent_Mouse_t` uses bottom-up Y (`0` = bottom, `mouse_scale.y` = top).
                    let y = (1.0 - v.clamp(0.0, 1.0)) * sy;
                    ov.push_event(VREvent_t::mouse(VREvent_MouseMove, x, y, 0));
                }
            }
        }
        DashboardServerMessage::PointerButton {
            overlay_id,
            button,
            pressed,
            u,
            v,
        } => {
            if let Ok(mut store) = overlays.lock() {
                let Some(handle) = store.target_dashboard_handle(overlay_id) else {
                    return;
                };
                if let Ok(ov) = store.get_mut(handle) {
                    let [sx, sy] = ov.effective_mouse_scale();
                    let x = u.clamp(0.0, 1.0) * sx;
                    let y = (1.0 - v.clamp(0.0, 1.0)) * sy;
                    let btn = map_mouse_button(button);
                    ov.push_event(VREvent_t::mouse(VREvent_MouseMove, x, y, 0));
                    let evt_type = if pressed {
                        VREvent_MouseButtonDown
                    } else {
                        VREvent_MouseButtonUp
                    };
                    ov.push_event(VREvent_t::mouse(evt_type, x, y, btn));
                }
            }
        }
        DashboardServerMessage::PointerScroll { overlay_id, dx, dy } => {
            if let Ok(mut store) = overlays.lock() {
                let Some(handle) = store.target_dashboard_handle(overlay_id) else {
                    return;
                };
                if let Ok(ov) = store.get_mut(handle) {
                    ov.push_event(VREvent_t::scroll(VREvent_ScrollDiscrete, dx, dy));
                }
            }
        }
        DashboardServerMessage::KeyboardInput {
            overlay_id,
            len,
            bytes,
        } => {
            if len == 0 {
                return;
            }
            if let Ok(mut store) = overlays.lock() {
                let Some(handle) = store.target_dashboard_handle(overlay_id) else {
                    return;
                };
                if let Ok(ov) = store.get_mut(handle) {
                    let mut c_new = [0_u8; 8];
                    let n = usize::from(len).min(7);
                    c_new[..n].copy_from_slice(&bytes[..n]);
                    ov.push_event(VREvent_t::keyboard(
                        VREvent_KeyboardCharInput,
                        c_new,
                        handle,
                    ));
                }
            }
        }
        DashboardServerMessage::KeyboardDone { overlay_id } => {
            if let Ok(mut store) = overlays.lock() {
                let Some(handle) = store.target_dashboard_handle(overlay_id) else {
                    return;
                };
                if let Ok(ov) = store.get_mut(handle) {
                    ov.push_event(VREvent_t::keyboard(VREvent_KeyboardDone, [0; 8], handle));
                }
            }
        }
        DashboardServerMessage::RequestQuit => {
            push_event_bounded(
                system_events,
                VREvent_t {
                    eventType: VREvent_Quit as u32,
                    trackedDeviceIndex: K_TRACKED_DEVICE_INDEX_HMD,
                    eventAgeSeconds: 0.0,
                    data: VREvent_Data_t::default(),
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abi::{VREvent_OverlayHidden, VREvent_OverlayShown};

    #[test]
    fn server_dashboard_events_map_visibility_bottom_up_mouse_scroll_keyboard_and_quit() {
        let overlays = Mutex::new(OverlayStore::new());
        let sys_events = Mutex::new(VecDeque::new());
        let (main_h, _) = overlays
            .lock()
            .unwrap()
            .create_dashboard("standable.settings", "Standable UI")
            .unwrap();
        overlays
            .lock()
            .unwrap()
            .get_mut(main_h)
            .unwrap()
            .mouse_scale = crate::abi::HmdVector2_t { v: [1280.0, 720.0] };

        assert!(!overlays.lock().unwrap().is_dashboard_visible());
        assert!(!overlays
            .lock()
            .unwrap()
            .get(main_h)
            .unwrap()
            .is_visible_effective());

        apply_server_message(
            &overlays,
            &sys_events,
            DashboardServerMessage::SetVisibility {
                overlay_id: main_h,
                visible: true,
                active: true,
            },
        );
        assert!(overlays.lock().unwrap().is_dashboard_visible());
        assert!(overlays.lock().unwrap().is_active_dashboard_overlay(main_h));
        assert!(overlays
            .lock()
            .unwrap()
            .get(main_h)
            .unwrap()
            .is_visible_effective());

        let shown = overlays
            .lock()
            .unwrap()
            .get_mut(main_h)
            .unwrap()
            .poll_event()
            .unwrap();
        assert_eq!({ shown.eventType }, VREvent_OverlayShown as u32);

        apply_server_message(
            &overlays,
            &sys_events,
            DashboardServerMessage::PointerMove {
                overlay_id: 0,
                u: 0.5,
                v: 0.25,
            },
        );
        let mv = overlays
            .lock()
            .unwrap()
            .get_mut(main_h)
            .unwrap()
            .poll_event()
            .unwrap();
        assert_eq!({ mv.eventType }, VREvent_MouseMove as u32);
        // SAFETY: `VREvent_t::mouse` populated `data.raw`.
        let raw = unsafe { mv.data.raw };
        let x = f32::from_le_bytes(raw[0..4].try_into().unwrap());
        let y = f32::from_le_bytes(raw[4..8].try_into().unwrap());
        assert!((x - 640.0).abs() < 1e-3);
        assert!(
            (y - 540.0).abs() < 1e-3,
            "expected bottom-up y=540, got {y}"
        );

        apply_server_message(
            &overlays,
            &sys_events,
            DashboardServerMessage::PointerButton {
                overlay_id: main_h,
                button: DASHBOARD_BUTTON_LEFT,
                pressed: true,
                u: 0.25,
                v: 0.75,
            },
        );
        let _mv2 = overlays
            .lock()
            .unwrap()
            .get_mut(main_h)
            .unwrap()
            .poll_event()
            .unwrap();
        let down = overlays
            .lock()
            .unwrap()
            .get_mut(main_h)
            .unwrap()
            .poll_event()
            .unwrap();
        assert_eq!({ down.eventType }, VREvent_MouseButtonDown as u32);
        let raw_b = unsafe { down.data.raw };
        assert_eq!(
            u32::from_le_bytes(raw_b[8..12].try_into().unwrap()),
            VRMouseButton_Left
        );

        apply_server_message(
            &overlays,
            &sys_events,
            DashboardServerMessage::PointerScroll {
                overlay_id: main_h,
                dx: 0.0,
                dy: -2.0,
            },
        );
        let sc = overlays
            .lock()
            .unwrap()
            .get_mut(main_h)
            .unwrap()
            .poll_event()
            .unwrap();
        assert_eq!({ sc.eventType }, VREvent_ScrollDiscrete as u32);

        assert_eq!(crate::abi::VREvent_KeyboardClosed, 1200);
        assert_eq!(VREvent_KeyboardCharInput, 1201);
        assert_eq!(VREvent_KeyboardDone, 1202);

        apply_server_message(
            &overlays,
            &sys_events,
            DashboardServerMessage::KeyboardInput {
                overlay_id: main_h,
                len: 2,
                bytes: [0xC3, 0xB1, 0, 0, 0, 0, 0, 0], // UTF-8 'ñ'
            },
        );
        let kb = overlays
            .lock()
            .unwrap()
            .get_mut(main_h)
            .unwrap()
            .poll_event()
            .unwrap();
        assert_eq!({ kb.eventType }, 1201);
        let kb_raw = unsafe { kb.data.raw };
        assert_eq!(&kb_raw[0..3], &[0xC3, 0xB1, 0]);
        assert_eq!(kb_raw[7], 0);
        assert_eq!(
            u64::from_le_bytes(kb_raw[16..24].try_into().unwrap()),
            main_h
        );

        apply_server_message(
            &overlays,
            &sys_events,
            DashboardServerMessage::SetVisibility {
                overlay_id: main_h,
                visible: false,
                active: false,
            },
        );
        let hidden = overlays
            .lock()
            .unwrap()
            .get_mut(main_h)
            .unwrap()
            .poll_event()
            .unwrap();
        assert_eq!({ hidden.eventType }, VREvent_OverlayHidden as u32);

        apply_server_message(&overlays, &sys_events, DashboardServerMessage::RequestQuit);
        let quit = sys_events.lock().unwrap().pop_front().unwrap();
        assert_eq!({ quit.eventType }, VREvent_Quit as u32);
    }
}
