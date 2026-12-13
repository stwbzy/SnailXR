# snail-transport

M4 transport contracts and PC-to-PC socket baseline. Protocol messages define
meaning; this crate moves caller-owned bytes under explicit delivery,
deadline, and pressure semantics. It depends only on `snail-core` and remains
independent of `snail-protocol`, XR runtimes, codecs, async runtimes, and UI.

## Channel contract

| Channel | Delivery | Ordering | Pressure policy |
| --- | --- | --- | --- |
| Control | reliable | ordered | reject newest |
| Clock sync | best effort | sequenced latest | replace older |
| Heartbeat | best effort | sequenced latest | replace older |
| Tracking | best effort | sequenced latest | replace older |
| Video | best effort | sequenced latest | drop expired |
| Telemetry | best effort | sequenced latest | replace older snapshot |

Capacities belong to the component retaining the work; the static policy does
not hide numerical defaults.

## Baseline implementations

`UdpTransport` is nonblocking, has no internal application queue, rejects
oversized datagrams, checks local deadlines before socket admission, and
requires a receive buffer large enough to avoid silent truncation. Its send
borrow is synchronous: packet bytes are never retained after return.

`TcpControlStream` uses a two-byte little-endian outer length prefix. It retains
at most one partial TX frame and one partial RX frame in fixed arrays. A second
send is rejected until the first finishes, making backpressure observable.
Malformed outer lengths are connection-fatal and the caller must discard that
stream. Callers that cannot tolerate operating-system connection waits can use
the explicit finite `connect_timeout` entry point; established streams remain
nonblocking.

`RealtimeTransport` is `UdpTransport` plus, for a headset wired with
`adb reverse` (`WIRED_TCP_V1`, protocol 0.22), the same datagrams over two TCP
streams with the same two-byte prefix: one for video, one for everything else,
so clock sync and tracking never queue behind a frame. The PC listens only on
loopback, on the TCP port with the UDP socket's number. A wired session sends
no FEC parity and does not pace packets; video is still cut into the usual
datagrams, so both ends assemble frames exactly as over Wi-Fi.

With the SnailXR Server app nothing has to be typed: while the server runs, the
app sets up `adb reverse` for a plugged Quest, says whether the cable is USB 2.0
or 3, and the headset's Connect page has a «USB cable» row. It needs `adb`
(`android-tools`) on the PC and «Allow USB debugging» accepted in the headset.
If the cable comes out, the headset goes back to the same PC over Wi-Fi after
five seconds without a session (only when discovery sees that PC).

Without the app, `snailxr-hub-cli usb` does the `adb` part once.

Over the cable the video bitrate can be raised up to 500 Mbps (over Wi-Fi it
stays limited to 250). Starting points, **not yet measured on hardware**:
300–400 Mbps HEVC, 450–500 Mbps H.264, 200–250 Mbps AV1; on a USB 2.0 cable
stay at 250 or below.

 and returns ownership of a refused item.
`LatestValue` stores exactly one complete value and counts replacements. These
containers do not create worker threads or decide channel ownership.

Metrics use fixed per-channel counters and immutable snapshots. The producer
owns operational counters; no exporter is invoked from socket paths.

This baseline deliberately uses standard-library TCP/UDP. It does not provide
encryption, discovery, congestion control, Internet streaming, QUIC, FEC,
video retransmission, or frame assembly.

From the workspace root, check this package with:

```sh
cargo check -p snail-transport
cargo test -p snail-transport
```
