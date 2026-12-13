//! When building for Windows, checks the hand-written COM slots and struct
//! layouts against mingw-w64's headers (check/abi_check.c). The build fails if
//! the cross compiler is missing or a number is wrong.

use std::env;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=check/abi_check.c");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let cc = env::var("SNAIL_SPOUT_CC").unwrap_or_else(|_| "x86_64-w64-mingw32-gcc".into());
    let status = Command::new(&cc)
        .args(["-fsyntax-only", "-std=c11", "check/abi_check.c"])
        .status()
        .unwrap_or_else(|e| panic!("cannot run {cc} for the ABI check: {e}"));
    assert!(
        status.success(),
        "the ABI check against mingw-w64 headers failed"
    );
}
