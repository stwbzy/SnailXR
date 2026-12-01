//! The SolarXR messages SnailXR uses (schema `SlimeVR/SolarXR-Protocol`,
//! MIT OR Apache-2.0; field indices below follow `schema/*.fbs`). Every
//! WebSocket message is one `MessageBundle`.
//!
//! Only appended fields/variants are allowed in SolarXR, so these indices
//! stay valid for newer servers; unknown messages are ignored.

use super::fb::{self, Table, TableRef, Value};

// MessageBundle
const BUNDLE_DATA_FEED: usize = 0;
const BUNDLE_RPC: usize = 1;

// DataFeedMessageHeader: union DataFeedMessage at slots 0/1.
const DATA_FEED_UNION: usize = 0;
const DATA_FEED_START: u8 = 2;
const DATA_FEED_UPDATE: u8 = 3;

// RpcMessageHeader: tx_id (struct u32) 0, union RpcMessage at slots 1/2.
const RPC_TX_ID: usize = 0;
const RPC_UNION: usize = 1;

/// `RpcMessage` union variants (1-based order in `rpc.fbs`).
pub mod rpc {
    pub const HEARTBEAT_REQUEST: u8 = 1;
    pub const HEARTBEAT_RESPONSE: u8 = 2;
    pub const RESET_REQUEST: u8 = 3;
    pub const RESET_RESPONSE: u8 = 4;
    pub const SKELETON_CONFIG_REQUEST: u8 = 12;
    pub const CHANGE_SKELETON_CONFIG_REQUEST: u8 = 13;
    pub const SKELETON_RESET_ALL_REQUEST: u8 = 14;
    pub const SKELETON_CONFIG_RESPONSE: u8 = 15;
    pub const SET_PAUSE_TRACKING_REQUEST: u8 = 40;
    pub const TRACKING_PAUSE_STATE_REQUEST: u8 = 52;
    pub const TRACKING_PAUSE_STATE_RESPONSE: u8 = 53;
}

/// SolarXR `SkeletonBone` ids.
pub mod bone {
    pub const HEAD: u8 = 1;
    pub const NECK: u8 = 2;
    pub const CHEST: u8 = 3;
    pub const CHEST_OFFSET: u8 = 4;
    pub const WAIST: u8 = 5;
    pub const HIP: u8 = 6;
    pub const HIP_OFFSET: u8 = 7;
    pub const HIPS_WIDTH: u8 = 8;
    pub const UPPER_LEG: u8 = 9;
    pub const LOWER_LEG: u8 = 10;
    pub const FOOT_LENGTH: u8 = 11;
    pub const FOOT_SHIFT: u8 = 12;
    pub const SKELETON_OFFSET: u8 = 13;
    pub const SHOULDERS_DISTANCE: u8 = 14;
    pub const SHOULDERS_WIDTH: u8 = 15;
    pub const UPPER_ARM: u8 = 16;
    pub const LOWER_ARM: u8 = 17;
    pub const HAND_Y: u8 = 18;
    pub const HAND_Z: u8 = 19;
    pub const ELBOW_OFFSET: u8 = 20;
    pub const UPPER_CHEST: u8 = 21;
}

/// SolarXR `ResetType`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum ResetType {
    Yaw = 0,
    Full = 1,
    Mounting = 2,
}

/// A request SnailXR sends.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    Heartbeat,
    Reset { kind: ResetType, delay_s: f32 },
    SkeletonConfig,
    ChangeSkeleton { bone: u8, meters: f32 },
    SkeletonResetAll,
    SetPause(bool),
    PauseState,
}

fn rpc_body(request: &Request) -> (u8, Table) {
    match *request {
        Request::Heartbeat => (rpc::HEARTBEAT_REQUEST, Table::new()),
        Request::Reset { kind, delay_s } => {
            let mut table = Table::new().with(0, Value::U8(kind as u8));
            if delay_s > 0.0 {
                table = table.with(2, Value::F32(delay_s));
            }
            (rpc::RESET_REQUEST, table)
        }
        Request::SkeletonConfig => (rpc::SKELETON_CONFIG_REQUEST, Table::new()),
        Request::ChangeSkeleton { bone, meters } => (
            rpc::CHANGE_SKELETON_CONFIG_REQUEST,
            Table::new()
                .with(0, Value::U8(bone))
                .with(1, Value::F32(meters)),
        ),
        Request::SkeletonResetAll => (rpc::SKELETON_RESET_ALL_REQUEST, Table::new()),
        Request::SetPause(on) => (
            rpc::SET_PAUSE_TRACKING_REQUEST,
            Table::new().with(0, Value::Bool(on)),
        ),
        Request::PauseState => (rpc::TRACKING_PAUSE_STATE_REQUEST, Table::new()),
    }
}

/// A bundle with one RPC request.
pub fn encode_request(tx_id: u32, request: &Request) -> Vec<u8> {
    let (kind, body) = rpc_body(request);
    let header = Table::new()
        .with(
            RPC_TX_ID,
            Value::Struct {
                bytes: tx_id.to_le_bytes().to_vec(),
                align: 4,
            },
        )
        .with_union(RPC_UNION, kind, body);
    fb::finish(&Table::new().with(BUNDLE_RPC, Value::TableVector(vec![header])))
}

/// A bundle starting a data feed: devices with tracker info, status and tps
/// every `interval_ms`.
pub fn encode_start_feed(interval_ms: u16) -> Vec<u8> {
    // TrackerDataMask: info 0, status 1, tps 10.
    let tracker_mask = Table::new()
        .with(0, Value::Bool(true))
        .with(1, Value::Bool(true))
        .with(10, Value::Bool(true));
    // DeviceDataMask: tracker_data 0, device_data 1.
    let device_mask = Table::new()
        .with(0, Value::Table(tracker_mask))
        .with(1, Value::Bool(true));
    // DataFeedConfig: minimum_time_since_last 0, data_mask 1.
    let config = Table::new()
        .with(0, Value::U16(interval_ms))
        .with(1, Value::Table(device_mask));
    // StartDataFeed: data_feeds 0.
    let start = Table::new().with(0, Value::TableVector(vec![config]));
    let header = Table::new().with_union(DATA_FEED_UNION, DATA_FEED_START, start);
    fb::finish(&Table::new().with(BUNDLE_DATA_FEED, Value::TableVector(vec![header])))
}

/// SolarXR `TrackerStatus`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Status {
    #[default]
    None,
    Disconnected,
    Ok,
    Busy,
    Error,
    Occluded,
    TimedOut,
}

impl Status {
    fn from_wire(value: u8) -> Self {
        match value {
            1 => Self::Disconnected,
            2 => Self::Ok,
            3 => Self::Busy,
            4 => Self::Error,
            5 => Self::Occluded,
            6 => Self::TimedOut,
            _ => Self::None,
        }
    }
}

/// One tracker from a data feed update.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FeedTracker {
    pub device_id: Option<u8>,
    pub tracker_num: u8,
    /// SolarXR `BodyPart`, 0 = none.
    pub body_part: u8,
    pub status: Status,
    pub tps: Option<u16>,
    pub is_hmd: bool,
    pub is_computed: bool,
    pub is_imu: bool,
    pub display_name: Option<String>,
    /// From the device's hardware status.
    pub battery_percent: Option<u8>,
}

/// Something the server said that SnailXR cares about.
#[derive(Clone, Debug, PartialEq)]
pub enum Incoming {
    /// Every tracker of the update (devices flattened).
    Trackers(Vec<FeedTracker>),
    Reset {
        tx_id: u32,
        kind: u8,
        finished: bool,
        progress: i32,
        duration: i32,
    },
    Skeleton {
        tx_id: u32,
        /// `(SkeletonBone, metres)`.
        parts: Vec<(u8, f32)>,
        user_height_m: Option<f32>,
    },
    Paused {
        tx_id: u32,
        paused: bool,
    },
    Heartbeat {
        tx_id: u32,
    },
}

fn tracker_from(table: TableRef<'_>, battery: Option<u8>) -> FeedTracker {
    // TrackerData: tracker_id 0, info 1, status 2, tps 11.
    let id = table.table(0);
    let info = table.table(1);
    FeedTracker {
        // TrackerId: device_id 0 (struct u8), tracker_num 1.
        device_id: id.and_then(|t| t.struct_bytes(0, 1)).map(|b| b[0]),
        tracker_num: id.and_then(|t| t.u8(1)).unwrap_or(0),
        // TrackerInfo: body_part 1, is_computed 5, is_imu 6, display_name 7, is_hmd 11.
        body_part: info.and_then(|t| t.u8(1)).unwrap_or(0),
        status: Status::from_wire(table.u8(2).unwrap_or(0)),
        tps: table.u16(11),
        is_hmd: info.and_then(|t| t.bool(11)).unwrap_or(false),
        is_computed: info.and_then(|t| t.bool(5)).unwrap_or(false),
        is_imu: info.and_then(|t| t.bool(6)).unwrap_or(false),
        display_name: info.and_then(|t| t.string(7)).map(str::to_owned),
        battery_percent: battery,
    }
}

fn decode_update(update: TableRef<'_>) -> Vec<FeedTracker> {
    let mut trackers = Vec::new();
    // DataFeedUpdate: devices 0, synthetic_trackers 1.
    for device in update.tables(0) {
        // DeviceData: hardware_status 3 (battery_pct_estimate 6), trackers 4.
        let battery = device
            .table(3)
            .and_then(|status| status.u8(6))
            .filter(|percent| *percent <= 100);
        trackers.extend(device.tables(4).map(|t| tracker_from(t, battery)));
    }
    trackers
}

fn decode_rpc(header: TableRef<'_>) -> Option<Incoming> {
    let tx_id = header
        .struct_bytes(RPC_TX_ID, 4)
        .map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let kind = header.u8(RPC_UNION)?;
    let body = header.table(RPC_UNION + 1);
    match kind {
        rpc::HEARTBEAT_REQUEST | rpc::HEARTBEAT_RESPONSE => Some(Incoming::Heartbeat { tx_id }),
        rpc::RESET_RESPONSE => {
            // ResetResponse: reset_type 0, status 1, progress 3, duration 4.
            let body = body?;
            Some(Incoming::Reset {
                tx_id,
                kind: body.u8(0).unwrap_or(0),
                finished: body.u8(1) == Some(1),
                progress: body.i32(3).unwrap_or(0),
                duration: body.i32(4).unwrap_or(0),
            })
        }
        rpc::SKELETON_CONFIG_RESPONSE => {
            // SkeletonConfigResponse: skeleton_parts 0, user_height 1;
            // SkeletonPart: bone 0, value 1.
            let body = body?;
            let parts = body
                .tables(0)
                .filter_map(|part| Some((part.u8(0)?, part.f32(1).unwrap_or(0.0))))
                .filter(|(_, meters)| meters.is_finite())
                .collect();
            Some(Incoming::Skeleton {
                tx_id,
                parts,
                user_height_m: body.f32(1).filter(|h| h.is_finite() && *h > 0.0),
            })
        }
        rpc::TRACKING_PAUSE_STATE_RESPONSE => Some(Incoming::Paused {
            tx_id,
            paused: body.and_then(|b| b.bool(0)).unwrap_or(false),
        }),
        _ => None,
    }
}

/// Everything SnailXR understands in one received bundle.
pub fn decode_bundle(buf: &[u8]) -> Vec<Incoming> {
    let Some(bundle) = fb::root(buf) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for header in bundle.tables(BUNDLE_DATA_FEED) {
        if header.u8(DATA_FEED_UNION) == Some(DATA_FEED_UPDATE) {
            if let Some(update) = header.table(DATA_FEED_UNION + 1) {
                out.push(Incoming::Trackers(decode_update(update)));
            }
        }
    }
    out.extend(bundle.tables(BUNDLE_RPC).filter_map(decode_rpc));
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Builds what a SlimeVR server would send, with the same field indices
    /// (cross-checked against SolarXR's generated code, see
    /// `docs/TRACKING.md`).
    pub(crate) fn server_update(trackers: &[(u8, u8, u8, Option<u8>, bool)]) -> Vec<u8> {
        // (device, body_part, status, battery, is_imu)
        let devices = trackers
            .iter()
            .map(|&(device, part, status, battery, imu)| {
                let mut hardware = Table::new();
                if let Some(battery) = battery {
                    hardware = hardware.with(6, Value::U8(battery));
                }
                let tracker = Table::new()
                    .with(
                        0,
                        Value::Table(
                            Table::new()
                                .with(
                                    0,
                                    Value::Struct {
                                        bytes: vec![device],
                                        align: 1,
                                    },
                                )
                                .with(1, Value::U8(0)),
                        ),
                    )
                    .with(
                        1,
                        Value::Table(
                            Table::new()
                                .with(1, Value::U8(part))
                                .with(6, Value::Bool(imu))
                                .with(7, Value::String(format!("Tracker {device}"))),
                        ),
                    )
                    .with(2, Value::U8(status))
                    .with(11, Value::U16(100));
                Table::new()
                    .with(3, Value::Table(hardware))
                    .with(4, Value::TableVector(vec![tracker]))
            })
            .collect();
        let update = Table::new().with(0, Value::TableVector(devices));
        let header = Table::new().with_union(0, DATA_FEED_UPDATE, update);
        fb::finish(&Table::new().with(0, Value::TableVector(vec![header])))
    }

    pub(crate) fn server_rpc(tx_id: u32, kind: u8, body: Table) -> Vec<u8> {
        let header = Table::new()
            .with(
                0,
                Value::Struct {
                    bytes: tx_id.to_le_bytes().to_vec(),
                    align: 4,
                },
            )
            .with_union(1, kind, body);
        fb::finish(&Table::new().with(1, Value::TableVector(vec![header])))
    }

    #[test]
    fn requests_have_the_rpc_shape() {
        let buf = encode_request(
            7,
            &Request::ChangeSkeleton {
                bone: bone::UPPER_LEG,
                meters: 0.48,
            },
        );
        let bundle = fb::root(&buf).unwrap();
        let header = bundle.tables(BUNDLE_RPC).next().unwrap();
        assert_eq!(header.struct_bytes(0, 4), Some(&7_u32.to_le_bytes()[..]));
        assert_eq!(header.u8(1), Some(rpc::CHANGE_SKELETON_CONFIG_REQUEST));
        let body = header.table(2).unwrap();
        assert_eq!(body.u8(0), Some(bone::UPPER_LEG));
        assert_eq!(body.f32(1), Some(0.48));

        let buf = encode_request(
            8,
            &Request::Reset {
                kind: ResetType::Mounting,
                delay_s: 3.0,
            },
        );
        let header = fb::root(&buf).unwrap().tables(BUNDLE_RPC).next().unwrap();
        let body = header.table(2).unwrap();
        assert_eq!(body.u8(0), Some(2));
        assert_eq!(body.f32(2), Some(3.0));
        assert!(!body.has(1), "no body parts: the server resets all");

        let buf = encode_start_feed(500);
        let header = fb::root(&buf)
            .unwrap()
            .tables(BUNDLE_DATA_FEED)
            .next()
            .unwrap();
        assert_eq!(header.u8(0), Some(DATA_FEED_START));
        let config = header.table(1).unwrap().tables(0).next().unwrap();
        assert_eq!(config.u16(0), Some(500));
        let mask = config.table(1).unwrap();
        assert_eq!(mask.bool(1), Some(true));
        assert_eq!(mask.table(0).unwrap().bool(10), Some(true));
    }

    #[test]
    fn updates_and_answers_decode() {
        let buf = server_update(&[(1, 5, 2, Some(80), true), (2, 10, 5, None, true)]);
        let [Incoming::Trackers(trackers)] = &decode_bundle(&buf)[..] else {
            panic!("one update");
        };
        assert_eq!(trackers.len(), 2);
        assert_eq!(trackers[0].device_id, Some(1));
        assert_eq!(trackers[0].body_part, 5);
        assert_eq!(trackers[0].status, Status::Ok);
        assert_eq!(trackers[0].battery_percent, Some(80));
        assert_eq!(trackers[0].tps, Some(100));
        assert!(trackers[0].is_imu);
        assert_eq!(trackers[0].display_name.as_deref(), Some("Tracker 1"));
        assert_eq!(trackers[1].status, Status::Occluded);
        assert_eq!(trackers[1].battery_percent, None);

        let part = |bone: u8, value: f32| {
            Table::new()
                .with(0, Value::U8(bone))
                .with(1, Value::F32(value))
        };
        let buf = server_rpc(
            9,
            rpc::SKELETON_CONFIG_RESPONSE,
            Table::new()
                .with(
                    0,
                    Value::TableVector(vec![part(bone::UPPER_LEG, 0.5), part(bone::NECK, 0.1)]),
                )
                .with(1, Value::F32(1.75)),
        );
        assert_eq!(
            decode_bundle(&buf),
            vec![Incoming::Skeleton {
                tx_id: 9,
                parts: vec![(bone::UPPER_LEG, 0.5), (bone::NECK, 0.1)],
                user_height_m: Some(1.75),
            }]
        );
        let buf = server_rpc(
            3,
            rpc::RESET_RESPONSE,
            Table::new()
                .with(0, Value::U8(1))
                .with(1, Value::U8(1))
                .with(3, Value::U32(0))
                .with(4, Value::U32(3)),
        );
        assert_eq!(
            decode_bundle(&buf),
            vec![Incoming::Reset {
                tx_id: 3,
                kind: 1,
                finished: true,
                progress: 0,
                duration: 3,
            }]
        );
        let buf = server_rpc(
            4,
            rpc::TRACKING_PAUSE_STATE_RESPONSE,
            Table::new().with(0, Value::Bool(true)),
        );
        assert_eq!(
            decode_bundle(&buf),
            vec![Incoming::Paused {
                tx_id: 4,
                paused: true
            }]
        );
        // Unknown RPCs and garbage are ignored.
        assert!(decode_bundle(&server_rpc(1, 77, Table::new())).is_empty());
        assert!(decode_bundle(&[1, 2, 3]).is_empty());
    }
}
