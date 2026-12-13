# snail-spout-obs

The «VRChat camera (SnailXR)» OBS source (plan SPT-4), as a static library linked into
`integrations/obs-snailxr`'s `snailxr-source.so`. See that README for the user side.

- `src/state.rs`: frame queue (which slot to upload, draw and give back) and configuration
  checks. Pure, tested, no `unsafe`.
- `src/texts.rs`: Spanish and English strings.
- `src/obs.rs`: hand-written libobs FFI. libobs is not linked here; `check/obs_abi_check.c`
  pins the same offsets and values against the installed headers.
- `src/source.rs`: OBS callbacks, the socket worker, and the texture upload. Every callback
  catches panics, so an error never unwinds into OBS.
