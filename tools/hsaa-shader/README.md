# hsaa-shader

The HSAA GPU kernel ([plan](../../docs/plans/HSAA_PLAN.md), stage HSAA-3), in Rust,
compiled to SPIR-V with [rust-gpu](https://github.com/Rust-GPU/rust-gpu) 0.11.

- `shader/`: the compute entry point `hsaa_cs`. It only binds resources to
  the traits of [`snail-hsaa-kernel`](../../crates/snail-hsaa-kernel), whose
  `reconstruct` is the same function the CPU reference (`snail-hsaa`) runs per
  pixel. It reads the eye straight from the texture the game submitted and
  writes an `rgba16f` image per eye (rgb + accumulated weight) that is both
  the next frame's history and what the stream compositor samples.
  `nv12::hsaa_nv12_cs` does the same per 2×2 block and also writes the
  stream's NV12 planes, mirroring the colour math of
  `dynamic_sbs_nv12.comp`. It is experimental and off by default
  (`SNAIL_HSAA_NV12=1` on the server), and only used when that pass would
  copy the reconstruction 1:1.
- `builder/`: runs `spirv-builder` and writes `crates/snail-gpu/assets/hsaa.spv`.

It is a separate workspace (excluded from the root one) because rust-gpu needs
the exact nightly in `rust-toolchain.toml`. Nothing else in the repo needs
nightly: `snail-gpu` loads the checked-in `.spv`.

```sh
tools/compile_hsaa_shader.sh                                         # rebuild the .spv
cargo test -p snail-gpu --lib hsaa -- --nocapture                    # GPU = CPU reference, stream path
cargo test -p snail-gpu --release --lib -- --ignored hsaa_gpu_time --nocapture
cargo test -p snail-gpu --release --lib -- --ignored resample_gpu_time --nocapture
```

## Writing kernel code that runs well on the GPU

The kernel crate compiles for both the CPU and SPIR-V. What cost a lot on the
GPU, or did not compile (measured on the Arc A750, see
`docs/plans/HSAA_3_RESULTADOS.md`):

- **Indexed local arrays** (`[f32; 4]` read with a loop index) go to scratch
  memory: use scalars or structs.
- **`clamp` and `assert!`**: every possible panic becomes a branch. Use
  `max(..).min(..)`.
- **Slice indexing** is bounds-checked; reads whose index the kernel already
  clamps use `get_unchecked` in `shader/`.
- **Image references inside structs** are only legal SPIR-V once rust-gpu can
  take the struct apart: keep the other fields plain scalars (a nested struct
  next to the image reference failed validation).
- **Half-float stores round however the driver likes** (Intel does not round
  to nearest): `reconstruct` rounds its result with `snail_hsaa_kernel::half`
  first, so the store is exact and CPU and GPU agree.
- **Memory layout matters more than texel count**: reading the history from
  a tiled `rgba16f` image instead of a linear `f32` buffer took the kernel
  from ~1.8 to ~1.46 ms; fetching 16 texels instead of 25 changed nothing.

Removing the first three took the kernel from ~20 ms to ~1.8 ms for both
eyes; `INTEL_DEBUG=cs MESA_SHADER_CACHE_DISABLE=true` prints what the driver
made of it (SIMD width, registers, spills).
