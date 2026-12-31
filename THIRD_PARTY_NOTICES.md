# Third-party notices

SnailXR is licensed under MIT OR Apache-2.0 (`LICENSE-MIT`, `LICENSE-APACHE`). The
released binaries (the Linux host tarball, its AppImage and the Quest APK) also contain material
from other projects. This file lists that material and its licences.

## Rust crates linked into the binaries

"Linux" means `snail-server`, `snail-capture`, `vrclient.so`, `snail-spout-bridge` or
`snailxr-source.so`; "Quest" means the APK.
Where a crate offers a choice of licences, SnailXR uses it under the MIT licence
(see [MIT licence](#mit-licence)); `libloading` is under the [ISC licence](#isc-licence),
and `subtle` is under the [BSD 3-Clause licence](#bsd-3-clause-licence).
Sources are available from <https://crates.io> under the same names and versions.

| Crate | Version | Licence | Linux | Quest | Copyright |
| --- | --- | --- | --- | --- | --- |
| adler2 | 2.0.1 | 0BSD OR MIT OR Apache-2.0 | yes | - | Jonas Schievink |
| aead | 0.5.2 | MIT OR Apache-2.0 | yes | yes | 2019 The RustCrypto Project Developers; 2019 MobileCoin, LLC |
| aho-corasick | 1.1.5 | Unlicense OR MIT | - | yes | 2015 Andrew Gallant |
| android-activity | 0.6.2 | MIT OR Apache-2.0 | - | yes | The android-activity authors |
| android_log-sys | 0.3.2 | MIT OR Apache-2.0 | - | yes | 2016 The android_log_sys Developers |
| android_logger | 0.15.1 | MIT OR Apache-2.0 | - | yes | 2016 The android_logger Developers |
| android_system_properties | 0.1.7 | MIT OR Apache-2.0 | - | yes | 2020 The android_system_properties Developers |
| ash | 0.38.0 | MIT OR Apache-2.0 | yes | yes | 2016 Maik Klein; 2016 ASH |
| bitflags | 2.13.1 | MIT OR Apache-2.0 | yes | yes | 2014 The Rust Project Developers |
| block-buffer | 0.10.4 | MIT OR Apache-2.0 | yes | yes | 2018-2019 The RustCrypto Project Developers |
| bytes | 1.12.1 | MIT | - | yes | 2018 Carl Lerche |
| cfg-if | 1.0.4 | MIT OR Apache-2.0 | yes | yes | 2014 Alex Crichton |
| chacha20 | 0.9.1 | Apache-2.0 OR MIT | yes | yes | 2019-2023 The RustCrypto Project Developers |
| chacha20poly1305 | 0.10.1 | Apache-2.0 OR MIT | yes | yes | 2019 The RustCrypto Project Developers |
| cipher | 0.4.4 | MIT OR Apache-2.0 | yes | yes | 2016-2020 RustCrypto Developers |
| combine | 4.6.8 | MIT | - | yes | 2015 Markus Westerlind |
| cpufeatures | 0.2.17 | MIT OR Apache-2.0 | yes | yes | 2020-2025 The RustCrypto Project Developers |
| crc32fast | 1.5.6 | MIT OR Apache-2.0 | yes | - | 2018 Sam Rijs, Alex Crichton and contributors |
| crypto-common | 0.1.7 | MIT OR Apache-2.0 | yes | yes | 2021 RustCrypto Developers |
| digest | 0.10.7 | MIT OR Apache-2.0 | yes | yes | 2017 Artyom Pavlov |
| env_filter | 0.1.4 | MIT OR Apache-2.0 | - | yes | Individual contributors |
| fdeflate | 0.3.7 | MIT OR Apache-2.0 | yes | - | The image-rs Developers |
| flate2 | 1.1.11 | MIT OR Apache-2.0 | yes | - | 2014-2026 Alex Crichton |
| generic-array | 0.14.7 | MIT | yes | yes | 2015 Bartłomiej Kamiński |
| hkdf | 0.12.4 | MIT OR Apache-2.0 | yes | yes | 2015-2018 Vlad Filippov; 2018-2021 RustCrypto Developers |
| hmac | 0.12.1 | MIT OR Apache-2.0 | yes | yes | 2017 Artyom Pavlov |
| inout | 0.1.4 | MIT OR Apache-2.0 | yes | yes | 2022 The RustCrypto Project Developers; 2022 Artyom Pavlov |
| jni | 0.22.4 | MIT OR Apache-2.0 | - | yes | The jni-rs authors |
| jni-sys | 0.3.1, 0.4.1 | MIT OR Apache-2.0 | - | yes | 2015 The rust-jni-sys Developers |
| libc | 0.2.191 | MIT OR Apache-2.0 | yes | yes | The Rust Project Developers |
| libloading | 0.8.9, 0.9.0 | ISC | yes | yes | 2015 Simonas Kazlauskas |
| log | 0.4.35 | MIT OR Apache-2.0 | - | yes | 2014 The Rust Project Developers |
| memchr | 2.8.3 | Unlicense OR MIT | - | yes | 2015 Andrew Gallant |
| miniz_oxide | 0.8.9, 0.9.1 | MIT OR Zlib OR Apache-2.0 | yes | - | 2010-2014 Rich Geldreich and Tenacious Software LLC; 2013-2014 RAD Game Tools and Valve Software; 2017, 2020 Frommi; 2017-2024 oyvindln |
| ndk | 0.9.0 | MIT OR Apache-2.0 | - | yes | The rust-mobile/ndk authors |
| ndk-context | 0.1.1 | MIT OR Apache-2.0 | - | yes | The android-ndk-rs authors |
| ndk-sys | 0.6.0 | MIT OR Apache-2.0 | - | yes | The rust-mobile/ndk authors |
| num_enum | 0.7.6 | BSD-3-Clause OR MIT OR Apache-2.0 | - | yes | 2018 Daniel Wagner-Hall |
| opaque-debug | 0.3.1 | MIT OR Apache-2.0 | yes | yes | 2018-2024 The RustCrypto Project Developers |
| openxr | 0.21.1 | MIT OR Apache-2.0 | - | yes | The openxrs authors |
| openxr-sys | 0.13.1 | MIT OR Apache-2.0 | - | yes | The openxrs authors |
| png | 0.18.1 | MIT OR Apache-2.0 | yes | - | 2015 nwin |
| poly1305 | 0.8.0 | Apache-2.0 OR MIT | yes | yes | 2015-2019 RustCrypto Developers |
| rand_core | 0.6.4 | MIT OR Apache-2.0 | yes | yes | 2018 Developers of the Rand project; 2014 The Rust Project Developers |
| regex | 1.13.1 | MIT OR Apache-2.0 | - | yes | 2014 The Rust Project Developers |
| regex-automata | 0.4.18 | MIT OR Apache-2.0 | - | yes | 2014 The Rust Project Developers |
| regex-syntax | 0.8.11 | MIT OR Apache-2.0 | - | yes | 2014 The Rust Project Developers |
| sha2 | 0.10.9 | MIT OR Apache-2.0 | yes | yes | 2006-2009 Graydon Hoare; 2009-2013 Mozilla Foundation; 2016 Artyom Pavlov |
| simd-adler32 | 0.3.10 | MIT | yes | - | 2021 Marvin Countryman |
| simd_cesu8 | 1.2.0 | Apache-2.0 OR MIT | - | yes | The simd_cesu8 authors |
| simdutf8 | 0.1.5 | MIT OR Apache-2.0 | - | yes | The simdutf8 authors |
| socket2 | 0.5.10 | MIT OR Apache-2.0 | yes | yes | 2014 Alex Crichton |
| subtle | 2.6.1 | BSD-3-Clause | yes | yes | 2016-2017 Isis Agora Lovecruft, Henry de Valence; 2016-2024 Isis Agora Lovecruft |
| thiserror | 1.0.69, 2.0.20 | MIT OR Apache-2.0 | - | yes | The thiserror authors |
| typenum | 1.20.1 | MIT OR Apache-2.0 | yes | yes | 2014 Paho Lurie-Gregg |
| universal-hash | 0.5.1 | MIT OR Apache-2.0 | yes | yes | 2019-2020 RustCrypto Developers |
| zeroize | 1.9.2 | Apache-2.0 OR MIT | yes | yes | 2018-2026 The RustCrypto Project Developers |

## Rust crates in SnailXR Server (Linux host)

Linked into `snailxr-hub`, the desktop app. The same choice of licences as above,
and: `gethostname`, `glutin`, `glutin_egl_sys` and `winit` are under the
[Apache License 2.0](#apache-license-20), `dpi` under that one and the MIT licence,
`foldhash` under the [zlib licence](#zlib-licence), `ksni` in the public domain
([Unlicense](https://unlicense.org)), and the tables of `unicode-ident` under the
[Unicode licence](#unicode-licence-v3).

| Crate | Version | Licence | Copyright |
| --- | --- | --- | --- |
| ahash | 0.8.15 | MIT OR Apache-2.0 | 2018 Tom Kaitchuck |
| arboard | 3.7.0 | MIT OR Apache-2.0 | 2022 The Arboard contributors |
| arc-swap | 1.9.5 | MIT OR Apache-2.0 | 2017 arc-swap developers |
| as-raw-xcb-connection | 1.0.1 | MIT OR Apache-2.0 | 2019 as-raw-xcb-connection Contributers |
| async-broadcast | 0.7.2 | MIT OR Apache-2.0 | 2020 Yoshua Wuyts |
| async-channel | 2.5.0 | Apache-2.0 OR MIT | Stjepan Glavina |
| async-executor | 1.14.1 | Apache-2.0 OR MIT | Stjepan Glavina, John Nunley |
| async-io | 2.7.0 | Apache-2.0 OR MIT | Stjepan Glavina |
| async-lock | 3.5.0 | Apache-2.0 OR MIT | Stjepan Glavina |
| async-process | 2.6.0 | Apache-2.0 OR MIT | Stjepan Glavina |
| async-signal | 0.2.15 | Apache-2.0 OR MIT | John Nunley |
| async-task | 4.8.0 | Apache-2.0 OR MIT | Stjepan Glavina |
| atomic-waker | 1.1.2 | Apache-2.0 OR MIT | 2016 Alex Crichton; 2017 The Tokio Authors |
| bitflags | 2.13.2 | MIT OR Apache-2.0 | 2014 The Rust Project Developers |
| blocking | 1.7.0 | Apache-2.0 OR MIT | Stjepan Glavina |
| bytemuck | 1.25.2 | Zlib OR Apache-2.0 OR MIT | 2019 Daniel "Lokathor" Gee |
| calloop | 0.13.0 | MIT | 2018 Victor Berger |
| calloop-wayland-source | 0.3.0 | MIT | 2023 Kirill Chibisov |
| cfg-if | 1.0.5 | MIT OR Apache-2.0 | 2014 Alex Crichton |
| concurrent-queue | 2.5.0 | Apache-2.0 OR MIT | Stjepan Glavina, Taiki Endo, John Nunley |
| crossbeam-queue | 0.3.14 | MIT OR Apache-2.0 | 2019 The Crossbeam Project Developers |
| crossbeam-utils | 0.8.23 | MIT OR Apache-2.0 | 2019 The Crossbeam Project Developers |
| ctor | 0.10.1 | Apache-2.0 OR MIT | Matt Mastracci |
| cursor-icon | 1.2.0 | MIT OR Apache-2.0 OR Zlib | 2023 Kirill Chibisov |
| dlib | 0.5.3 | MIT | 2015 Victor Berger |
| downcast-rs | 1.2.1 | MIT OR Apache-2.0 | 2020 Ashish Myles and contributors |
| dpi | 0.1.2 | Apache-2.0 AND MIT | 2018 Jorge Aparicio; 2005-2020 Rich Felker, et al; 1993, 2004 Sun Microsystems |
| endi | 1.1.1 | MIT | Zeeshan Ali Khan |
| enumflags2 | 0.7.12 | MIT OR Apache-2.0 | 2017-2023 Maik Klein, Maja Kądziołka |
| equivalent | 1.0.3 | Apache-2.0 OR MIT | 2016-2023 The equivalent authors |
| errno | 0.3.15 | MIT OR Apache-2.0 | 2014 Chris Wong |
| event-listener | 5.4.2 | Apache-2.0 OR MIT | Stjepan Glavina, John Nunley |
| event-listener-strategy | 0.5.4 | Apache-2.0 OR MIT | John Nunley |
| fastrand | 2.5.0 | Apache-2.0 OR MIT | Stjepan Glavina |
| fixedbitset | 0.5.9 | MIT OR Apache-2.0 | 2015-2017 bluss |
| foldhash | 0.1.5 | Zlib | 2024 Orson Peters |
| futures-channel | 0.3.34 | MIT OR Apache-2.0 | 2016 Alex Crichton; 2017 The Tokio Authors |
| futures-core | 0.3.34 | MIT OR Apache-2.0 | 2016 Alex Crichton; 2017 The Tokio Authors |
| futures-io | 0.3.34 | MIT OR Apache-2.0 | 2016 Alex Crichton; 2017 The Tokio Authors |
| futures-lite | 2.7.0 | Apache-2.0 OR MIT | 2016 Alex Crichton; 2017 The Tokio Authors |
| futures-task | 0.3.34 | MIT OR Apache-2.0 | 2016 Alex Crichton; 2017 The Tokio Authors |
| futures-util | 0.3.34 | MIT OR Apache-2.0 | 2016 Alex Crichton; 2017 The Tokio Authors |
| gethostname | 1.1.0 | Apache-2.0 | Sebastian Wiesner |
| getrandom | 0.4.3 | MIT OR Apache-2.0 | 2018-2026 The rust-random Project Developers; 2014 The Rust Project Developers |
| glow | 0.18.0 | MIT OR Apache-2.0 OR Zlib | Joshua Groves, Dzmitry Malyshau |
| glutin | 0.32.3 | Apache-2.0 | 2022 Kirill Chibisov |
| glutin_egl_sys | 0.7.1 | Apache-2.0 | 2022 Kirill Chibisov |
| hashbrown | 0.15.5, 0.17.2 | MIT OR Apache-2.0 | 2016 Amanieu d'Antras |
| hex | 0.4.3 | MIT OR Apache-2.0 | 2013-2014 The Rust Project Developers; 2015-2020 The rust-hex Developers |
| indexmap | 2.14.2 | Apache-2.0 OR MIT | 2016-2017 The indexmap authors |
| ksni | 0.3.9 | Unlicense | iovxw |
| libc | 0.2.191 | MIT OR Apache-2.0 | The Rust Project Developers |
| libloading | 0.8.9 | ISC | 2015 Simonas Kazlauskas |
| linux-raw-sys | 0.12.1, 0.4.15 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | Dan Gohman |
| lock_api | 0.4.14 | MIT OR Apache-2.0 | 2016 The Rust Project Developers |
| log | 0.4.35 | MIT OR Apache-2.0 | 2014 The Rust Project Developers |
| memchr | 2.8.3 | Unlicense OR MIT | 2015 Andrew Gallant |
| memmap2 | 0.9.12 | MIT OR Apache-2.0 | 2015 Dan Burkert; 2020 Yevhenii Reizner |
| nom | 8.0.0 | MIT | 2014-2019 Geoffroy Couprie |
| once_cell | 1.21.4 | MIT OR Apache-2.0 | Aleksey Kladov |
| ordered-stream | 0.2.0 | MIT OR Apache-2.0 | Daniel De Graaf, Zeeshan Ali Khan |
| os_pipe | 1.2.3 | MIT | Jack O'Connor |
| parking | 2.2.1 | Apache-2.0 OR MIT | 2014-2020 The Rust Project Developers |
| parking_lot | 0.12.5 | MIT OR Apache-2.0 | 2016 The Rust Project Developers |
| parking_lot_core | 0.9.12 | MIT OR Apache-2.0 | 2016 The Rust Project Developers |
| percent-encoding | 2.3.2 | MIT OR Apache-2.0 | 2013-2025 The rust-url developers |
| petgraph | 0.8.3 | MIT OR Apache-2.0 | 2015 bluss, mitchmindtree |
| pin-project-lite | 0.2.19 | Apache-2.0 OR MIT | The pin-project-lite authors |
| piper | 0.2.5 | MIT OR Apache-2.0 | Stjepan Glavina, John Nunley |
| polling | 3.11.0 | Apache-2.0 OR MIT | Stjepan Glavina, John Nunley |
| proc-macro2 | 1.0.107 | MIT OR Apache-2.0 | David Tolnay, Alex Crichton |
| quote | 1.0.47 | MIT OR Apache-2.0 | David Tolnay |
| raw-window-handle | 0.6.2 | MIT OR Apache-2.0 OR Zlib | 2019-2020 Osspial |
| rustix | 0.38.44, 1.1.6 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | Dan Gohman, Jakub Konka |
| scoped-tls | 1.0.1 | MIT OR Apache-2.0 | 2014 Alex Crichton |
| scopeguard | 1.2.0 | MIT OR Apache-2.0 | 2016-2019 Ulrik Sverdrup "bluss" and scopeguard developers |
| serde | 1.0.230 | MIT OR Apache-2.0 | Erick Tryzelaar, David Tolnay |
| serde_core | 1.0.230 | MIT OR Apache-2.0 | Erick Tryzelaar, David Tolnay |
| signal-hook-registry | 1.4.9 | MIT OR Apache-2.0 | 2017 tokio-jsonrpc developers |
| slab | 0.4.12 | MIT | 2019 Carl Lerche |
| smallvec | 1.16.6 | MIT OR Apache-2.0 | 2018 The Servo Project Developers |
| smithay-client-toolkit | 0.19.2 | MIT | 2018 Victor Berger |
| smol_str | 0.2.2 | MIT OR Apache-2.0 | Aleksey Kladov |
| softbuffer | 0.4.8 | MIT OR Apache-2.0 | 2022 Kirill Chibisov |
| syn | 2.0.119, 3.0.10 | MIT OR Apache-2.0 | David Tolnay |
| task-local | 0.1.1 | MIT OR Apache-2.0 | 2025 Bugen Zhao |
| thiserror | 1.0.69, 2.0.21 | MIT OR Apache-2.0 | David Tolnay |
| tiny-xlib | 0.2.5 | MIT OR Apache-2.0 OR Zlib | 2023 John Nunley |
| tracing | 0.1.44 | MIT | 2019 Tokio Contributors |
| tracing-core | 0.1.36 | MIT | 2019 Tokio Contributors |
| tree_magic_mini | 3.2.2 | MIT | 2017 Aaron Hancock |
| unicode-ident | 1.0.27 | (MIT OR Apache-2.0) AND Unicode-3.0 | 1991-2023 Unicode, Inc |
| uuid | 1.29.3 | Apache-2.0 OR MIT | 2014 The Rust Project Developers; 2018 Ashley Mannix, Christopher Armstrong, Dylan DPC, Hunar Roop Kahlon |
| wayland-backend | 0.3.17 | MIT | 2015 Elinor Berger |
| wayland-client | 0.31.15 | MIT | 2015 Elinor Berger |
| wayland-csd-frame | 0.3.0 | MIT | 2023 Kirill Chibisov |
| wayland-cursor | 0.31.14 | MIT | 2015 Elinor Berger |
| wayland-protocols | 0.32.13 | MIT | 2015 Elinor Berger |
| wayland-protocols-plasma | 0.3.12 | MIT | 2015 Elinor Berger |
| wayland-protocols-wlr | 0.3.12 | MIT | 2015 Elinor Berger |
| wayland-sys | 0.31.11 | MIT | 2015 Elinor Berger |
| winit | 0.30.13 | Apache-2.0 | The winit contributors, Pierre Krieger |
| winnow | 1.0.5 | MIT | The winnow authors |
| wl-clipboard-rs | 0.9.5 | MIT OR Apache-2.0 | 2019 Ivan Molodetskikh |
| x11-dl | 2.21.0 | MIT | daggerbot, Erle Pereira, AltF02 |
| x11rb | 0.13.2 | MIT OR Apache-2.0 | 2019 x11rb Contributers |
| x11rb-protocol | 0.13.2 | MIT OR Apache-2.0 | 2019 x11rb Contributers |
| xcursor | 0.3.11 | MIT | 2020 Samuele Esposito |
| xkbcommon-dl | 0.4.2 | MIT | 2023 Kirill Chibisov |
| xkeysym | 0.2.1 | MIT OR Apache-2.0 OR Zlib | 2022-2023 John Nunley |
| zbus | 5.19.3 | MIT | 2024 Zeeshan Ali Khan & zbus contributors |
| zbus_names | 4.3.5 | MIT | 2024 Zeeshan Ali Khan & zbus contributors |
| zcheapstr | 1.4.0 | MIT | 2026 Zeeshan Ali Khan & zcheapstr contributors |
| zerocopy | 0.8.66 | BSD-2-Clause OR Apache-2.0 OR MIT | 2019-2023 The Fuchsia Authors |
| zvariant | 5.15.2 | MIT | 2024 Zeeshan Ali Khan & zbus contributors |
| zvariant_utils | 4.2.1 | MIT | Zeeshan Ali Khan, turbocooler |

## AppImage runtime (AppImage only)

The first part of the AppImage is `runtime-x86_64` from
<https://github.com/AppImage/type2-runtime>, release 20251108, unmodified. It is a
separate program that mounts the rest. MIT licence, copyright 2004-2023 probonopd. It is
statically linked with:

- libfuse 3.15.0, copyright 2001-2007 Miklos Szeredi and others, LGPL-2.1
  (`LGPL-2.1.txt` inside the AppImage, in `usr/share/licenses/snailxr`). Its source, the
  patch applied to it and the scripts that build and link the runtime are in the
  repository above.
- squashfuse 0.5.2, copyright 2012 Dave Vasilevsky,
  [BSD 2-Clause licence](#bsd-2-clause-licence).
- Zstandard, copyright Meta Platforms, Inc. and affiliates,
  [BSD 3-Clause licence](#bsd-3-clause-licence).
- zlib, copyright 1995-2024 Jean-loup Gailly and Mark Adler,
  [zlib licence](#zlib-licence).
- mimalloc, copyright 2018-2025 Microsoft Corporation and Daan Leijen, MIT licence.
- musl, copyright 2005-2020 Rich Felker and others, MIT licence.

## Rust standard library

All binaries statically link the Rust standard library and the crates it is built
from. Copyright (c) The Rust Project Contributors, MIT OR Apache-2.0. Details:
<https://github.com/rust-lang/rust/blob/main/COPYRIGHT>.

## OpenXR loader for Android (Quest APK)

`lib/arm64-v8a/libopenxr_loader.so` is the unmodified binary from the Khronos
package `org.khronos.openxr:openxr_loader_for_android` 1.1.62
(<https://github.com/KhronosGroup/OpenXR-SDK>).
Copyright 2017-2026 The Khronos Group Inc. and contributors. Licensed under the
[Apache License 2.0](#apache-license-20).

The loader binary includes:

- **JsonCpp**: Copyright (c) 2007-2010 Baptiste Lepilleur and The JsonCpp Authors.
  [MIT licence](#mit-licence).
- **jnipp**: Copyright (c) 2016 Mitchell Dowd. [MIT licence](#mit-licence).
- **android-jni-wrappers**: Copyright 2020-2021 Collabora, Ltd. Boost Software
  License 1.0 (<https://www.boost.org/LICENSE_1_0.txt>).
- **LLVM libc++** from the Android NDK: Copyright (c) LLVM Project contributors.
  Apache-2.0 with LLVM exceptions (<https://llvm.org/LICENSE.txt>).

## Android NDK runtime and API definitions (Quest APK)

`libsnail_quest.so` contains runtime support code from the Android NDK toolchain
(LLVM compiler-rt and libunwind, Apache-2.0 with LLVM exceptions) and bindings and
glue derived from the Android Open Source Project (via `android-activity` and `ndk`;
Copyright (C) The Android Open Source Project, Apache-2.0).

## Vulkan and OpenXR API definitions

The `ash` and `openxr-sys` crates are generated from the Khronos Vulkan and OpenXR
registries. Copyright The Khronos Group Inc., Apache-2.0 OR MIT.

## Spout2 shared-memory layout (Spout camera for OBS)

`crates/snail-spout` and the Spout helper read the shared-memory layout that Spout2 senders
publish (sender list, active sender, `SharedTextureInfo`), written from its description in the
Spout2 SDK (<https://github.com/leadedge/Spout2>). No Spout2 code is included.

Copyright (c) 2020, Lynn Jarvis. All rights reserved.
[BSD 2-Clause licence](#bsd-2-clause-licence).

## Snapdragon Game Super Resolution 1 (Linux host)

The SGSR upscaling shader (`crates/snail-gpu/assets/sgsr1_edge_direction.glsl`, adapted
from <https://github.com/SnapdragonStudios/snapdragon-gsr>) is compiled into
`snail-server`.

Copyright (c) 2023, 2025, Qualcomm Innovation Center, Inc. All rights reserved.
[BSD 3-Clause licence](#bsd-3-clause-licence).

## AMD FidelityFX Contrast Adaptive Sharpening (Linux host)

The sharpening maths in `crates/snail-gpu/assets/cas.glsl` follow FidelityFX CAS
(<https://github.com/GPUOpen-Effects/FidelityFX-CAS>) and are compiled into `snail-server`.

Copyright (c) 2020 Advanced Micro Devices, Inc. All rights reserved.
[MIT licence](#mit-licence).

## OpenVR SDK (Linux host, `vrclient.so` and `snail-standable-host`)

`crates/snail-vrclient` declares the OpenVR binary interface as described by the OpenVR
SDK headers, and `hand_skeleton.rs` is a port of the SDK sample
`handskeletonsimulation` (<https://github.com/ValveSoftware/openvr>).
`crates/snail-vrclient/src/touch_geometry.rs` also encodes the `component_local` grip
and aim transforms from Valve's SteamVR controller render model definitions
(`oculus_quest2_controller_{left,right}.json` and
`oculus_quest_plus_controller_{left,right}.json`, verified against OpenXR runtime grip/aim
poses) for OpenXR↔OpenVR controller alignment.
`apps/snail-standable-host` is built against the vendored OpenVR driver interface header
`apps/snail-standable-host/vendor/openvr_driver.h` (SteamVR 2.18.4).

Copyright (c) 2015, Valve Corporation. All rights reserved.
[BSD 3-Clause licence](#bsd-3-clause-licence).

## NVIDIA Video Codec SDK headers (Linux host)

`snail-server` is built with `nvEncodeAPI.h` from
<https://github.com/FFmpeg/nv-codec-headers> (ffnvcodec).
Copyright (c) 2010-2023 NVIDIA Corporation. [MIT licence](#mit-licence).
The NVIDIA driver libraries are loaded from the user's system and are not distributed.

## libva and libdrm headers (Linux host)

`snail-server` is built against the libva and libdrm headers
(Copyright (c) 2007-2009 Intel Corporation; `drm_fourcc.h` Copyright 2011 Intel
Corporation; [MIT licence](#mit-licence)). The libva libraries are linked
dynamically from the user's system and are not distributed.

## Meta Quest Touch Plus controller models (Quest APK and Linux host)

The controller render models served by `vrclient.so` are converted from
`@webxr-input-profiles/assets` 1.0.20, profile `meta-quest-touch-plus-v2`
(<https://github.com/immersive-web/webxr-input-profiles>). The controller guide in the
headset draws the same meshes with the picture of the white one, profile
`meta-quest-touch-plus` of the same package.

Copyright (c) 2019 Amazon. [MIT licence](#mit-licence).

The models depict trademarks of the device manufacturer in order to represent the
device faithfully. The licence grants no permission to use those marks in derivative
works or to promote derived products without prior written permission.

## Mocktail (optional Roblox VR companion package)

The optional companion tarball (`snailxr-roblox-vr-<VERSION>-linux-x86_64.tar.gz`,
built from `integrations/roblox-vr/` without vendoring Mocktail into the SnailXR
repository) packages **Mocktail** (<https://github.com/komaruworld/mocktail>, branch
`vr`, commit `eaebb866bc04e79562a1e5416dd6aaa7568f36cb`) with SnailXR's CMake overlays.

Copyright 2026 Mocktail Project Authors. Licensed under the
[Apache License 2.0](#apache-license-20). See `integrations/roblox-vr/THIRD_PARTY.md`
for Mocktail's own submodules and runtime library notes.

## Fonts (Quest APK and Linux host)

Subsets of these fonts are embedded in the user interface. All of them are
under the [SIL Open Font License 1.1](#sil-open-font-license-11).

- Noto Sans and Noto Sans Mono: Copyright 2022 The Noto Project Authors
  (https://github.com/notofonts/latin-greek-cyrillic)
- Noto Sans KR, Noto Sans SC and Noto Sans TC: Copyright 2014-2021 Adobe
  (http://www.adobe.com/), with Reserved Font Name "Source"
- Baloo 2: Copyright 2019 The Baloo 2 Project Authors (https://github.com/EkType/Baloo2)
- Fredoka: Copyright 2016 The Fredoka Project Authors
  (https://github.com/hafontia/Fredoka-One)
- Inter: Copyright 2020 The Inter Project Authors (https://github.com/rsms/inter)
- Lexend: Copyright 2018 The Lexend Project Authors
  (https://github.com/googlefonts/lexend), with Reserved Font Name "RevReading Lexend"
- M PLUS 1: Copyright 2021 The M+ FONTS Project Authors
  (https://github.com/coz-m/MPLUS_FONTS)
- Nunito: Copyright 2014 The Nunito Project Authors (https://github.com/googlefonts/nunito)
- Open Sans: Copyright 2020 The Open Sans Project Authors
  (https://github.com/googlefonts/opensans)
- Sora: Copyright 2019 The Sora Project Authors (https://github.com/sora-xor/sora-font)

## Source-only components

The OBS Studio plugin in `integrations/obs-snailxr` is not part of the released
binaries. Users who build it link it against their own `libobs` (GPL-2.0-or-later).
`compat/simde/x86/sse2.h` there is a small stand-in written for SnailXR; it contains
no SIMD Everywhere code.

Trademarks named in this file and in SnailXR belong to their owners. SnailXR is not
affiliated with or endorsed by them.

---

## MIT licence

The copyright notices are the ones given above for each component.

```text
Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is furnished
to do so, subject to the following conditions:

The above copyright notice and this permission notice (including the next
paragraph) shall be included in all copies or substantial portions of the
Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS
FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS
OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY,
WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF
OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
```

## ISC licence

Copyright (c) 2015, Simonas Kazlauskas

```text
Permission to use, copy, modify, and/or distribute this software for any purpose with or without
fee is hereby granted, provided that the above copyright notice and this permission notice appear
in all copies.

THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES WITH REGARD TO THIS
SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE
AUTHOR BE LIABLE FOR ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN ACTION OF CONTRACT,
NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE OF
THIS SOFTWARE.
```

## zlib licence

The copyright notices are the ones given above for each component.

```text
This software is provided 'as-is', without any express or implied warranty. In
no event will the authors be held liable for any damages arising from the use of
this software.

Permission is granted to anyone to use this software for any purpose, including
commercial applications, and to alter it and redistribute it freely, subject to
the following restrictions:

1. The origin of this software must not be misrepresented; you must not claim
   that you wrote the original software. If you use this software in a product,
   an acknowledgment in the product documentation would be appreciated but is
   not required.

2. Altered source versions must be plainly marked as such, and must not be
   misrepresented as being the original software.

3. This notice may not be removed or altered from any source distribution.
```

## BSD 2-Clause licence

The copyright notices are the ones given above for each component.

```text
Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice,
   this list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright notice,
   this list of conditions and the following disclaimer in the documentation
   and/or other materials provided with the distribution.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE
LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR
CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF
SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS
INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN
CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE)
ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE
POSSIBILITY OF SUCH DAMAGE.
```

## BSD 3-Clause licence

The copyright notices are the ones given above for each component.

```text
Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice,
   this list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright notice,
   this list of conditions and the following disclaimer in the documentation
   and/or other materials provided with the distribution.

3. Neither the name of the copyright holder nor the names of its contributors
   may be used to endorse or promote products derived from this software
   without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE
LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR
CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF
SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS
INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN
CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE)
ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE
POSSIBILITY OF SUCH DAMAGE.
```

## Unicode licence v3

```text
UNICODE LICENSE V3

COPYRIGHT AND PERMISSION NOTICE

Copyright © 1991-2023 Unicode, Inc.

NOTICE TO USER: Carefully read the following legal agreement. BY
DOWNLOADING, INSTALLING, COPYING OR OTHERWISE USING DATA FILES, AND/OR
SOFTWARE, YOU UNEQUIVOCALLY ACCEPT, AND AGREE TO BE BOUND BY, ALL OF THE
TERMS AND CONDITIONS OF THIS AGREEMENT. IF YOU DO NOT AGREE, DO NOT
DOWNLOAD, INSTALL, COPY, DISTRIBUTE OR USE THE DATA FILES OR SOFTWARE.

Permission is hereby granted, free of charge, to any person obtaining a
copy of data files and any associated documentation (the "Data Files") or
software and any associated documentation (the "Software") to deal in the
Data Files or Software without restriction, including without limitation
the rights to use, copy, modify, merge, publish, distribute, and/or sell
copies of the Data Files or Software, and to permit persons to whom the
Data Files or Software are furnished to do so, provided that either (a)
this copyright and permission notice appear with all copies of the Data
Files or Software, or (b) this copyright and permission notice appear in
associated Documentation.

THE DATA FILES AND SOFTWARE ARE PROVIDED "AS IS", WITHOUT WARRANTY OF ANY
KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT OF
THIRD PARTY RIGHTS.

IN NO EVENT SHALL THE COPYRIGHT HOLDER OR HOLDERS INCLUDED IN THIS NOTICE
BE LIABLE FOR ANY CLAIM, OR ANY SPECIAL INDIRECT OR CONSEQUENTIAL DAMAGES,
OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS,
WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION,
ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THE DATA
FILES OR SOFTWARE.

Except as contained in this notice, the name of a copyright holder shall
not be used in advertising or otherwise to promote the sale, use or other
dealings in these Data Files or Software without prior written
authorization of the copyright holder.
```

## SIL Open Font License 1.1

```text
SIL OPEN FONT LICENSE Version 1.1 - 26 February 2007
-----------------------------------------------------------

PREAMBLE
The goals of the Open Font License (OFL) are to stimulate worldwide
development of collaborative font projects, to support the font creation
efforts of academic and linguistic communities, and to provide a free and
open framework in which fonts may be shared and improved in partnership
with others.

The OFL allows the licensed fonts to be used, studied, modified and
redistributed freely as long as they are not sold by themselves. The
fonts, including any derivative works, can be bundled, embedded, 
redistributed and/or sold with any software provided that any reserved
names are not used by derivative works. The fonts and derivatives,
however, cannot be released under any other type of license. The
requirement for fonts to remain under this license does not apply
to any document created using the fonts or their derivatives.

DEFINITIONS
"Font Software" refers to the set of files released by the Copyright
Holder(s) under this license and clearly marked as such. This may
include source files, build scripts and documentation.

"Reserved Font Name" refers to any names specified as such after the
copyright statement(s).

"Original Version" refers to the collection of Font Software components as
distributed by the Copyright Holder(s).

"Modified Version" refers to any derivative made by adding to, deleting,
or substituting -- in part or in whole -- any of the components of the
Original Version, by changing formats or by porting the Font Software to a
new environment.

"Author" refers to any designer, engineer, programmer, technical
writer or other person who contributed to the Font Software.

PERMISSION & CONDITIONS
Permission is hereby granted, free of charge, to any person obtaining
a copy of the Font Software, to use, study, copy, merge, embed, modify,
redistribute, and sell modified and unmodified copies of the Font
Software, subject to the following conditions:

1) Neither the Font Software nor any of its individual components,
in Original or Modified Versions, may be sold by itself.

2) Original or Modified Versions of the Font Software may be bundled,
redistributed and/or sold with any software, provided that each copy
contains the above copyright notice and this license. These can be
included either as stand-alone text files, human-readable headers or
in the appropriate machine-readable metadata fields within text or
binary files as long as those fields can be easily viewed by the user.

3) No Modified Version of the Font Software may use the Reserved Font
Name(s) unless explicit written permission is granted by the corresponding
Copyright Holder. This restriction only applies to the primary font name as
presented to the users.

4) The name(s) of the Copyright Holder(s) or the Author(s) of the Font
Software shall not be used to promote, endorse or advertise any
Modified Version, except to acknowledge the contribution(s) of the
Copyright Holder(s) and the Author(s) or with their explicit written
permission.

5) The Font Software, modified or unmodified, in part or in whole,
must be distributed entirely under this license, and must not be
distributed under any other license. The requirement for fonts to
remain under this license does not apply to any document created
using the Font Software.

TERMINATION
This license becomes null and void if any of the above conditions are
not met.

DISCLAIMER
THE FONT SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO ANY WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT
OF COPYRIGHT, PATENT, TRADEMARK, OR OTHER RIGHT. IN NO EVENT SHALL THE
COPYRIGHT HOLDER BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY,
INCLUDING ANY GENERAL, SPECIAL, INDIRECT, INCIDENTAL, OR CONSEQUENTIAL
DAMAGES, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
FROM, OUT OF THE USE OR INABILITY TO USE THE FONT SOFTWARE OR FROM
OTHER DEALINGS IN THE FONT SOFTWARE.
```

## Apache License 2.0

```text
                                 Apache License
                           Version 2.0, January 2004
                        http://www.apache.org/licenses/

   TERMS AND CONDITIONS FOR USE, REPRODUCTION, AND DISTRIBUTION

   1. Definitions.

      "License" shall mean the terms and conditions for use, reproduction,
      and distribution as defined by Sections 1 through 9 of this document.

      "Licensor" shall mean the copyright owner or entity authorized by
      the copyright owner that is granting the License.

      "Legal Entity" shall mean the union of the acting entity and all
      other entities that control, are controlled by, or are under common
      control with that entity. For the purposes of this definition,
      "control" means (i) the power, direct or indirect, to cause the
      direction or management of such entity, whether by contract or
      otherwise, or (ii) ownership of fifty percent (50%) or more of the
      outstanding shares, or (iii) beneficial ownership of such entity.

      "You" (or "Your") shall mean an individual or Legal Entity
      exercising permissions granted by this License.

      "Source" form shall mean the preferred form for making modifications,
      including but not limited to software source code, documentation
      source code, and configuration files.

      "Object" form shall mean any form resulting from mechanical
      transformation or translation of a Source form, including but
      not limited to compiled object code, generated documentation,
      and conversions to other media types.

      "Work" shall mean the work of authorship, whether in Source or
      Object form, made available under the License, as indicated by a
      copyright notice that is included in or attached to the work
      (an example is provided in the Appendix below).

      "Derivative Works" shall mean any work, whether in Source or Object
      form, that is based on (or derived from) the Work and for which the
      editorial revisions, annotations, elaborations, or other modifications
      represent, as a whole, an original work of authorship. For the purposes
      of this License, Derivative Works shall not include works that remain
      separable from, or merely link (or bind by name) to the interfaces of,
      the Work and Derivative Works thereof.

      "Contribution" shall mean any work of authorship, including
      the original version of the Work and any modifications or additions
      to that Work or Derivative Works thereof, that is intentionally
      submitted to Licensor for inclusion in the Work by the copyright owner
      or by an individual or Legal Entity authorized to submit on behalf of
      the copyright owner. For the purposes of this definition, "submitted"
      means any form of electronic, verbal, or written communication sent
      to the Licensor or its representatives, including but not limited to
      communication on electronic mailing lists, source code control systems,
      and issue tracking systems that are managed by, or on behalf of, the
      Licensor for the purpose of discussing and improving the Work, but
      excluding communication that is conspicuously marked or otherwise
      designated in writing by the Licensor as "Not a Contribution."

      "Contributor" shall mean Licensor and any individual or Legal Entity
      on behalf of whom a Contribution has been received by Licensor and
      subsequently incorporated within the Work.

   2. Grant of Copyright License. Subject to the terms and conditions of
      this License, each Contributor hereby grants to You a perpetual,
      worldwide, non-exclusive, no-charge, royalty-free, irrevocable
      copyright license to reproduce, prepare Derivative Works of,
      publicly display, publicly perform, sublicense, and distribute the
      Work and such Derivative Works in Source or Object form.

   3. Grant of Patent License. Subject to the terms and conditions of
      this License, each Contributor hereby grants to You a perpetual,
      worldwide, non-exclusive, no-charge, royalty-free, irrevocable
      (except as stated in this section) patent license to make, have made,
      use, offer to sell, sell, import, and otherwise transfer the Work,
      where such license applies only to those patent claims licensable
      by such Contributor that are necessarily infringed by their
      Contribution(s) alone or by combination of their Contribution(s)
      with the Work to which such Contribution(s) was submitted. If You
      institute patent litigation against any entity (including a
      cross-claim or counterclaim in a lawsuit) alleging that the Work
      or a Contribution incorporated within the Work constitutes direct
      or contributory patent infringement, then any patent licenses
      granted to You under this License for that Work shall terminate
      as of the date such litigation is filed.

   4. Redistribution. You may reproduce and distribute copies of the
      Work or Derivative Works thereof in any medium, with or without
      modifications, and in Source or Object form, provided that You
      meet the following conditions:

      (a) You must give any other recipients of the Work or
          Derivative Works a copy of this License; and

      (b) You must cause any modified files to carry prominent notices
          stating that You changed the files; and

      (c) You must retain, in the Source form of any Derivative Works
          that You distribute, all copyright, patent, trademark, and
          attribution notices from the Source form of the Work,
          excluding those notices that do not pertain to any part of
          the Derivative Works; and

      (d) If the Work includes a "NOTICE" text file as part of its
          distribution, then any Derivative Works that You distribute must
          include a readable copy of the NOTICE text file contained
          within such NOTICE file, excluding any NOTICE text files that
          do not pertain to any part of the Derivative Works.

   5. Submission of Contributions. Unless You explicitly state otherwise,
      any Contribution intentionally submitted for inclusion in the Work
      by You to the Licensor shall be under the terms and conditions of
      this License, without any additional terms or conditions.
      Notwithstanding the above, nothing herein shall supersede or modify
      the terms of any separate license agreement you may have executed
      with Licensor regarding such Contributions.

   6. Trademarks. This License does not grant permission to use the trade
      names, trademarks, service marks, or product names of the Licensor,
      except as required for reasonable and customary use in describing the
      origin of the Work and reproducing the content of the NOTICE file.

   7. Disclaimer of Warranty. Unless required by applicable law or
      agreed to in writing, software distributed under the License is
      distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF
      ANY KIND, either express or implied. See the License for the specific
      language governing permissions and limitations under the License.

   8. Limitation of Liability. In no event and under no theory of
      liability, whether in contract, tort, or otherwise, unless required
      by applicable law (such as deliberate intent) or agreed to in writing,
      shall any Contributor or any entity liable for damages, including
      any direct, indirect, special, or consequential damages of any character
      arising as a result of this License or out of the use or inability to
      use the Work (including but not limited to damages for loss of goodwill,
      work stoppage, computer failure or malfunction, or any and all
      other commercial damages or losses), even if such Contributor has been
      advised of the possibility of such damages.

   9. Accepting Warranty or Additional Liability. While redistributing
      the Work or Derivative Works thereof, You may choose to offer,
      and charge a fee for, acceptance of support, warranty, indemnity,
      or other liability obligations and/or rights consistent with this
      License. However, in accepting such obligations, You may act only
      on Your own behalf and on Your sole responsibility, not on behalf
      of any other Contributor, and only if You agree to indemnify,
      defend, and hold each Contributor harmless for any liability
      incurred by, or claims asserted against, such Contributor by reason
      of your acceptance of any such warranty or additional liability.

   END OF TERMS AND CONDITIONS

   APPENDIX: How to apply the Apache License to your work.

      To apply the Apache License to your work, attach the following
      boilerplate notice, with the fields enclosed by brackets "[]"
      replaced with your own identifying information. (Don't include
      the brackets!)  The text should be enclosed in the appropriate
      comment syntax for the file format. We also recommend that a
      file or class name and description of purpose be included on the
      same "printed page" as the copyright notice for easier
      identification within third-party notices.

   Copyright 2026 SnailXR Contributors

   Licensed under the Apache License, Version 2.0 (the "License");
   you may not use this file except in compliance with the License.
   You may obtain a copy of the License at

       http://www.apache.org/licenses/LICENSE-2.0

   Unless required by applicable law or agreed to in writing, software
   distributed under the License is distributed on an "AS IS" BASIS,
   WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
   See the License for the specific language governing permissions and
   limitations under the License.
```
