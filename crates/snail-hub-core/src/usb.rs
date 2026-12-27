//! A Quest on a USB cable (NQ-7b).
//!
//! The headset's «USB cable» option connects to `127.0.0.1`, which only reaches the PC while
//! `adb reverse` forwards the two server ports. This module sets that up: it looks for a Meta
//! device on the USB bus, asks `adb` about it and adds the reverses that are missing. It also
//! reads the speed the cable negotiated, because a USB 2.0 cable carries much less.
//!
//! Without a Meta device on the bus `adb` is never run, so a PC without a cable plugged in
//! does not get an adb server started behind its back.

use std::path::Path;

use crate::json::{quote, quote_opt, Value};
use crate::system::System;
use crate::{CONTROL_PORT, REALTIME_PORT};

/// USB vendor id of Meta/Oculus headsets.
const META_VENDOR: &str = "2833";
const USB_DEVICES: &str = "/sys/bus/usb/devices";
/// Below this the link is USB 2.0 (480 Mbit/s raw).
const USB3_MBPS: u32 = 5_000;
/// Android component launched by the 1-click USB connect action.
pub const QUEST_ACTIVITY: &str = "io.github.stwbzy.snailxr/.SnailActivity";

/// What the cable is good for right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UsbState {
    /// Both ports are forwarded: the headset can pick «USB cable».
    Ready,
    /// The headset has not accepted this PC (or developer mode is off).
    Unauthorized,
    /// `adb` is not installed.
    NoAdb,
    /// `adb` did not work; the reason is its first line.
    Failed(String),
}

impl UsbState {
    fn name(&self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Unauthorized => "unauthorized",
            Self::NoAdb => "no-adb",
            Self::Failed(_) => "failed",
        }
    }
}

/// A headset found on the USB bus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsbInfo {
    /// State of the link.
    pub state: UsbState,
    /// Model, as the device names itself.
    pub model: Option<String>,
    /// Speed the cable negotiated, in Mbit/s.
    pub speed_mbps: Option<u32>,
}

impl UsbInfo {
    /// The cable negotiated USB 2.0: fine up to about 250 Mbps of video.
    pub fn slow_cable(&self) -> bool {
        self.speed_mbps.is_some_and(|speed| speed < USB3_MBPS)
    }

    /// One line for logs and reports.
    pub fn summary(&self) -> String {
        let model = self.model.as_deref().unwrap_or("headset");
        let speed = match self.speed_mbps {
            Some(speed) if self.slow_cable() => format!(", USB 2.0 cable ({speed} Mbit/s)"),
            Some(speed) => format!(", USB 3 ({speed} Mbit/s)"),
            None => String::new(),
        };
        match &self.state {
            UsbState::Ready => format!("{model} ready on USB{speed}"),
            UsbState::Unauthorized => {
                format!("{model} on USB: accept «Allow USB debugging» inside the headset")
            }
            UsbState::NoAdb => format!("{model} on USB, but adb is not installed (android-tools)"),
            UsbState::Failed(reason) => format!("{model} on USB, adb failed: {reason}"),
        }
    }

    pub(crate) fn to_json(&self) -> String {
        let error = match &self.state {
            UsbState::Failed(reason) => Some(reason.as_str()),
            _ => None,
        };
        format!(
            "{{\"state\":{},\"error\":{},\"model\":{},\"speed_mbps\":{}}}",
            quote(self.state.name()),
            quote_opt(error),
            quote_opt(self.model.as_deref()),
            self.speed_mbps
                .map_or_else(|| "null".to_owned(), |s| s.to_string()),
        )
    }

    pub(crate) fn from_json(value: &Value) -> Option<Self> {
        let text = |key: &str| value.str_at(key).map(str::to_owned);
        let state = match value.str_at("state")? {
            "ready" => UsbState::Ready,
            "unauthorized" => UsbState::Unauthorized,
            "no-adb" => UsbState::NoAdb,
            "failed" => UsbState::Failed(text("error").unwrap_or_default()),
            _ => return None,
        };
        Some(Self {
            state,
            model: text("model"),
            speed_mbps: value
                .get("speed_mbps")
                .and_then(Value::as_u64)
                .and_then(|s| u32::try_from(s).ok()),
        })
    }
}

/// A Meta device as sysfs describes it.
#[derive(Debug, PartialEq, Eq)]
struct BusDevice {
    serial: Option<String>,
    model: Option<String>,
    speed_mbps: Option<u32>,
}

fn bus_devices(system: &dyn System) -> Vec<BusDevice> {
    let root = Path::new(USB_DEVICES);
    system
        .list(root)
        .into_iter()
        .filter_map(|name| {
            let dir = root.join(name);
            let read = |file: &str| {
                system
                    .read(&dir.join(file))
                    .map(|text| text.trim().to_owned())
                    .filter(|text| !text.is_empty())
            };
            (read("idVendor")? == META_VENDOR).then(|| BusDevice {
                serial: read("serial"),
                model: read("product"),
                speed_mbps: read("speed").and_then(|s| s.parse().ok()),
            })
        })
        .collect()
}

/// `adb devices`: serial and state of each device.
fn adb_devices(output: &str) -> Vec<(String, String)> {
    output
        .lines()
        .skip_while(|line| !line.starts_with("List of devices"))
        .skip(1)
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            Some((words.next()?.to_owned(), words.next()?.to_owned()))
        })
        .collect()
}

/// Ports of `adb reverse --list` that already reach the same port on the PC.
fn reversed_ports(output: &str) -> Vec<u16> {
    output
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace().rev();
            let local = words.next()?.strip_prefix("tcp:")?;
            let remote = words.next()?.strip_prefix("tcp:")?;
            (local == remote).then(|| local.parse().ok()).flatten()
        })
        .collect()
}

/// Forwards the server ports of one authorised device.
fn forward(system: &dyn System, serial: &str) -> Result<(), String> {
    let existing = system
        .run("adb", &["-s", serial, "reverse", "--list"])
        .filter(|out| out.success)
        .map(|out| reversed_ports(&out.stdout))
        .ok_or("adb reverse --list failed")?;
    for port in [CONTROL_PORT, REALTIME_PORT] {
        if existing.contains(&port) {
            continue;
        }
        let spec = format!("tcp:{port}");
        system
            .run("adb", &["-s", serial, "reverse", &spec, &spec])
            .filter(|out| out.success)
            .ok_or_else(|| format!("adb reverse {spec} failed"))?;
    }
    Ok(())
}

/// Result of the 1-click USB connect flow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsbConnectOutcome {
    /// Confirmed USB device state (always [`UsbState::Ready`]).
    pub info: UsbInfo,
    /// Whether `adb shell am start` successfully opened SnailXR on the headset.
    pub launched: bool,
}

/// Verifies the USB link, ensures `adb reverse` forwards the server ports, and launches
/// SnailXR on the headset when installed.
pub fn connect(system: &dyn System) -> Result<UsbConnectOutcome, String> {
    let device = bus_devices(system)
        .into_iter()
        .next()
        .ok_or_else(|| "no Quest on a USB cable".to_owned())?;
    let listed = system
        .run("adb", &["devices"])
        .ok_or_else(|| "adb is not installed (android-tools)".to_owned())?;
    if !listed.success {
        return Err("adb devices failed".to_owned());
    }
    let devices = adb_devices(&listed.stdout);
    let serial = devices
        .iter()
        .find(|(serial, state)| Some(serial) == device.serial.as_ref() && state == "device")
        .map(|(serial, _)| serial.as_str())
        .ok_or_else(|| "allow USB debugging inside the headset".to_owned())?;
    forward(system, serial)?;
    let launched = system
        .run(
            "adb",
            &["-s", serial, "shell", "am", "start", "-n", QUEST_ACTIVITY],
        )
        .is_some_and(|out| out.success && !out.stdout.contains("Error:"));
    Ok(UsbConnectOutcome {
        info: UsbInfo {
            state: UsbState::Ready,
            model: device.model,
            speed_mbps: device.speed_mbps,
        },
        launched,
    })
}

/// Looks for a headset on the cable and forwards the ports. `None`: no headset plugged in.
pub fn check(system: &dyn System) -> Option<UsbInfo> {
    let device = bus_devices(system).into_iter().next()?;
    let info = |state| UsbInfo {
        state,
        model: device.model.clone(),
        speed_mbps: device.speed_mbps,
    };
    let Some(listed) = system.run("adb", &["devices"]) else {
        return Some(info(UsbState::NoAdb));
    };
    if !listed.success {
        return Some(info(UsbState::Failed("adb devices failed".into())));
    }
    let devices = adb_devices(&listed.stdout);
    // The sysfs serial is the adb serial. A wireless or emulator entry never matches it.
    let found = devices
        .iter()
        .find(|(serial, _)| Some(serial) == device.serial.as_ref());
    Some(info(match found {
        Some((serial, state)) if state == "device" => match forward(system, serial) {
            Ok(()) => UsbState::Ready,
            Err(reason) => UsbState::Failed(reason),
        },
        Some((_, state)) if state.starts_with("no permissions") => UsbState::Failed(
            "USB permission denied: install udev rule for Meta Quest (idVendor 2833) and replug"
                .into(),
        ),
        // Not listed at all or `unauthorized`: developer mode is off or USB debugging not accepted.
        Some(_) | None => UsbState::Unauthorized,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::fake::FakeSystem;

    const DEVICE: &str = "/sys/bus/usb/devices/4-1";

    fn plugged(speed: &str) -> FakeSystem {
        FakeSystem::new()
            .dir(USB_DEVICES, &["4-1", "usb4"])
            .file(format!("{DEVICE}/idVendor"), "2833\n")
            .file(format!("{DEVICE}/serial"), "1WMHH000\n")
            .file(format!("{DEVICE}/product"), "Quest 3S\n")
            .file(format!("{DEVICE}/speed"), speed)
    }

    const LISTED: &str = "List of devices attached\n1WMHH000\tdevice\n192.168.1.9:5555\tdevice\n";

    #[test]
    fn nothing_on_the_bus_never_runs_adb() {
        // The fake has no `adb` command: running it would report NoAdb.
        let system = FakeSystem::new()
            .dir(USB_DEVICES, &["1-1"])
            .file("/sys/bus/usb/devices/1-1/idVendor", "046d");
        assert_eq!(check(&system), None);
    }

    #[test]
    fn a_plugged_headset_gets_only_the_missing_reverses() {
        let system = plugged("5000\n")
            .command("adb devices", true, LISTED)
            .command(
                "adb -s 1WMHH000 reverse --list",
                true,
                "UsbFfs tcp:39451 tcp:39451\n",
            )
            .command("adb -s 1WMHH000 reverse tcp:39452 tcp:39452", true, "");
        let info = check(&system).expect("plugged");
        assert_eq!(info.state, UsbState::Ready);
        assert_eq!(info.model.as_deref(), Some("Quest 3S"));
        assert!(!info.slow_cable());
        assert!(info.summary().contains("USB 3"), "{}", info.summary());
    }

    #[test]
    fn a_usb2_cable_is_reported() {
        let system = plugged("480").command("adb devices", true, LISTED).command(
            "adb -s 1WMHH000 reverse --list",
            true,
            "UsbFfs tcp:39451 tcp:39451\nUsbFfs tcp:39452 tcp:39452\n",
        );
        let info = check(&system).expect("plugged");
        assert!(info.slow_cable());
        assert!(info.summary().contains("USB 2.0"), "{}", info.summary());
    }

    #[test]
    fn what_stops_the_link_is_said() {
        assert_eq!(
            check(&plugged("5000")).expect("plugged").state,
            UsbState::NoAdb
        );
        for listed in [
            "List of devices attached\n1WMHH000\tunauthorized\n",
            "List of devices attached\n",
        ] {
            let system = plugged("5000").command("adb devices", true, listed);
            assert_eq!(
                check(&system).expect("plugged").state,
                UsbState::Unauthorized
            );
        }
        let system = plugged("5000")
            .command("adb devices", true, LISTED)
            .command("adb -s 1WMHH000 reverse --list", true, "")
            .command("adb -s 1WMHH000 reverse tcp:39451 tcp:39451", false, "");
        assert_eq!(
            check(&system).expect("plugged").state,
            UsbState::Failed("adb reverse tcp:39451 failed".into())
        );
    }

    #[test]
    fn the_info_survives_the_wire() {
        for state in [
            UsbState::Ready,
            UsbState::Failed("no \"luck\"".into()),
            UsbState::NoAdb,
        ] {
            let info = UsbInfo {
                state,
                model: Some("Quest 3S".into()),
                speed_mbps: Some(480),
            };
            let value = Value::parse(&info.to_json()).expect("json");
            assert_eq!(UsbInfo::from_json(&value), Some(info));
        }
    }

    #[test]
    fn connect_forwards_ports_and_launches_when_available() {
        let system = plugged("5000\n")
            .command("adb devices", true, LISTED)
            .command(
                "adb -s 1WMHH000 reverse --list",
                true,
                "UsbFfs tcp:39451 tcp:39451\n",
            )
            .command("adb -s 1WMHH000 reverse tcp:39452 tcp:39452", true, "")
            .command(
                &format!("adb -s 1WMHH000 shell am start -n {QUEST_ACTIVITY}"),
                true,
                "Starting: Intent { cmp=io.github.stwbzy.snailxr/.SnailActivity }\n",
            );
        let outcome = connect(&system).expect("connected");
        assert_eq!(outcome.info.state, UsbState::Ready);
        assert!(outcome.launched);

        // If `am start` reports an Android Error (e.g. APK not installed), ports stay forwarded.
        let no_app = plugged("5000\n")
            .command("adb devices", true, LISTED)
            .command(
                "adb -s 1WMHH000 reverse --list",
                true,
                "UsbFfs tcp:39451 tcp:39451\nUsbFfs tcp:39452 tcp:39452\n",
            )
            .command(
                &format!("adb -s 1WMHH000 shell am start -n {QUEST_ACTIVITY}"),
                true,
                "Error type 3\nError: Activity class does not exist.\n",
            );
        let outcome = connect(&no_app).expect("still ready");
        assert_eq!(outcome.info.state, UsbState::Ready);
        assert!(!outcome.launched);

        assert_eq!(
            connect(&FakeSystem::new()).unwrap_err(),
            "no Quest on a USB cable"
        );
        assert_eq!(
            connect(&plugged("5000")).unwrap_err(),
            "adb is not installed (android-tools)"
        );
        let unauth = plugged("5000").command(
            "adb devices",
            true,
            "List of devices attached\n1WMHH000\tunauthorized\n",
        );
        assert_eq!(
            connect(&unauth).unwrap_err(),
            "allow USB debugging inside the headset"
        );
    }
}
