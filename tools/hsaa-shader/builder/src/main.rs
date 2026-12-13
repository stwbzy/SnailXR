//! Compiles `../shader` (the HSAA kernel) to SPIR-V with rust-gpu and writes
//! it to `crates/snail-gpu/assets/hsaa.spv`, or to the path given as the
//! first argument. Run through `tools/compile_hsaa_shader.sh`.

use spirv_builder::{Capability, ModuleResult, SpirvBuilder};
use std::path::{Path, PathBuf};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let here = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let out = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| here.join("../../crates/snail-gpu/assets/hsaa.spv"));
    let result = SpirvBuilder::new(here.join("shader"), "spirv-unknown-vulkan1.1")
        .release(true)
        // `r8`/`rg8` storage images, as the compositor's NV12 shader declares.
        .capability(Capability::StorageImageExtendedFormats)
        .build()?;
    let ModuleResult::SingleModule(spv) = result.module else {
        return Err("expected a single SPIR-V module".into());
    };
    std::fs::copy(&spv, &out)?;
    println!("wrote {}", out.display());
    Ok(())
}
