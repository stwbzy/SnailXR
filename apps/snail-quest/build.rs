//! Exposes the headset app version (`SNAILXR_APP_VERSION`) at compile time.
//!
//! Resolution order:
//! 1. `SNAILXR_VERSION_NAME` (set by Gradle, CI release builds, or local dev builds),
//! 2. `defaultVersionName` in `android/app/build.gradle` (single source of truth
//!    validated by `.github/scripts/release-version.sh`),
//! 3. `CARGO_PKG_VERSION` as a fallback.

use std::env;
use std::fs;
use std::path::Path;

fn parse_gradle_default_version(contents: &str) -> Option<String> {
    for line in contents.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("def defaultVersionName = \"") else {
            continue;
        };
        let Some(version) = rest.strip_suffix('"') else {
            continue;
        };
        if !version.is_empty() {
            return Some(version.to_owned());
        }
    }
    None
}

fn main() {
    println!("cargo:rerun-if-env-changed=SNAILXR_VERSION_NAME");
    println!("cargo:rerun-if-changed=android/app/build.gradle");

    let from_env = env::var("SNAILXR_VERSION_NAME")
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty());

    let version = from_env
        .or_else(|| {
            let gradle = Path::new("android/app/build.gradle");
            let contents = fs::read_to_string(gradle).ok()?;
            parse_gradle_default_version(&contents)
        })
        .unwrap_or_else(|| env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_owned()));

    println!("cargo:rustc-env=SNAILXR_APP_VERSION={version}");
}
