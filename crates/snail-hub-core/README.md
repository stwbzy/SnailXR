# snail-hub-core

The logic of **SnailXR Server** (`apps/snailxr-hub`) without any UI, so every behavior is
tested without a screen: read-only system checks, the one administrator script the user
copies and runs, the app's settings file, and the supervisor that starts `snail-capture` and
`snail-server` and keeps them alive.

`snailxr-hub-cli` is the headless face of this crate: `doctor`, `stage`, `script`, `run`.

The only dependency is `libc`, used in `signal.rs` for SIGINT/SIGTERM and `kill` (ADR-0014).
The crate never runs `sudo`: it generates text for the user to run.
