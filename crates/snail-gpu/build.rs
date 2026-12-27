use std::path::{Path, PathBuf};

fn main() {
    println!("cargo::rustc-check-cfg=cfg(snail_has_vaapi)");
    println!("cargo::rustc-check-cfg=cfg(snail_has_nvenc)");
    println!("cargo:rerun-if-changed=c/vaapi_dmabuf_enc.h");
    println!("cargo:rerun-if-changed=c/vaapi_dmabuf_enc.c");
    println!("cargo:rerun-if-changed=c/nvenc_av1_obu.h");
    println!("cargo:rerun-if-changed=c/nvenc_av1_obu.c");
    println!("cargo:rerun-if-changed=c/nvenc_cuda_enc.h");
    println!("cargo:rerun-if-changed=c/nvenc_cuda_enc.c");
    println!("cargo:rerun-if-changed=assets/cas_upscale.comp");
    println!("cargo:rerun-if-changed=assets/dynamic_sbs_nv12.comp");
    println!("cargo:rerun-if-changed=assets/dynamic_sbs_nv12.spv");
    println!("cargo:rerun-if-changed=assets/dynamic_sbs_p010.comp");
    println!("cargo:rerun-if-changed=assets/dynamic_sbs_p010.spv");
    println!("cargo:rerun-if-changed=assets/dynamic_sbs_fine.spv");
    println!("cargo:rerun-if-changed=assets/shrink_eyes.comp");
    println!("cargo:rerun-if-changed=assets/shrink_eyes.spv");
    println!("cargo:rerun-if-changed=assets/fine_chroma.comp");
    println!("cargo:rerun-if-changed=assets/fine_chroma_nv12.spv");
    println!("cargo:rerun-if-changed=assets/fine_chroma_p010.spv");
    println!("cargo:rerun-if-changed=assets/ssw_halve.comp");
    println!("cargo:rerun-if-changed=assets/ssw_halve.spv");
    println!("cargo:rerun-if-changed=assets/ssw_halve_r16.comp");
    println!("cargo:rerun-if-changed=assets/ssw_halve_r16.spv");
    println!("cargo:rerun-if-changed=assets/sgsr1_edge_direction.glsl");
    println!("cargo:rerun-if-changed=assets/cas.glsl");
    println!("cargo:rerun-if-env-changed=FFNVCODEC_INCLUDE_DIR");
    println!("cargo:rerun-if-env-changed=C_INCLUDE_PATH");
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "linux" {
        return;
    }

    // Always compile pure-C AV1 OBU normalizer & NVENC parameter validation helpers
    // so both NVENC sessions and unit tests share one verified C implementation.
    cc::Build::new()
        .file("c/nvenc_av1_obu.c")
        .include("c")
        .flag_if_supported("-Wall")
        .flag_if_supported("-Wextra")
        .compile("snail_nvenc_av1_obu");

    let va_inc = find_header_dir(&["va/va.h", "va/va_drm.h"], &["libva", "libva-drm"]);
    if let Some(va_inc_dir) = va_inc {
        let mut build = cc::Build::new();
        build
            .file("c/vaapi_dmabuf_enc.c")
            .include("c")
            .include(&va_inc_dir)
            .flag_if_supported("-Wall")
            .flag_if_supported("-Wextra");
        if let Some(drm_inc) = find_header_dir(&["drm_fourcc.h"], &["libdrm"]) {
            build.include(drm_inc);
        } else if Path::new("/usr/include/libdrm").exists() {
            build.include("/usr/include/libdrm");
        }
        build.compile("snail_vaapi_dmabuf_enc");
        println!("cargo:rustc-cfg=snail_has_vaapi");
        println!("cargo:rustc-link-lib=va");
        println!("cargo:rustc-link-lib=va-drm");
    }

    let nvenc_inc_dir = std::env::var_os("FFNVCODEC_INCLUDE_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            find_header_dir(&["ffnvcodec/nvEncodeAPI.h"], &["ffnvcodec"])
                .map(|d| d.join("ffnvcodec"))
        })
        .unwrap_or_else(|| PathBuf::from("/usr/include/ffnvcodec"));
    let nvenc_hdr = nvenc_inc_dir.join("nvEncodeAPI.h");
    if nvenc_hdr.exists() {
        println!("cargo:rerun-if-changed={}", nvenc_hdr.display());
        let major = parse_nvenc_major_version(&nvenc_hdr);
        if let Some(major) = major.filter(|&v| v < 11) {
            println!(
                "cargo:warning=snail-gpu: ignoring {} (NVENCAPI_MAJOR_VERSION={} < 11)",
                nvenc_hdr.display(),
                major
            );
        } else {
            cc::Build::new()
                .file("c/nvenc_cuda_enc.c")
                .include("c")
                .include(&nvenc_inc_dir)
                .flag_if_supported("-Wall")
                .flag_if_supported("-Wextra")
                .compile("snail_nvenc_cuda_enc");
            println!("cargo:rustc-cfg=snail_has_nvenc");
            println!("cargo:rustc-link-lib=dl");
        }
    }
}

fn find_header_dir(headers: &[&str], pkg_names: &[&str]) -> Option<PathBuf> {
    let mut dirs = Vec::new();
    for pkg in pkg_names {
        if let Ok(out) = std::process::Command::new("pkg-config")
            .args(["--cflags-only-I", pkg])
            .output()
        {
            if out.status.success() {
                for token in String::from_utf8_lossy(&out.stdout).split_whitespace() {
                    if let Some(dir) = token.strip_prefix("-I") {
                        dirs.push(PathBuf::from(dir));
                    }
                }
            }
        }
    }
    if let Some(c_inc) = std::env::var_os("C_INCLUDE_PATH") {
        dirs.extend(std::env::split_paths(&c_inc));
    }
    dirs.push(PathBuf::from("/usr/include"));
    dirs.push(PathBuf::from("/usr/local/include"));
    dirs.into_iter()
        .find(|dir| headers.iter().all(|h| dir.join(h).exists()))
}

fn parse_nvenc_major_version(header: &Path) -> Option<u32> {
    let text = std::fs::read_to_string(header).ok()?;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("#define") {
            let mut parts = rest.split_whitespace();
            if parts.next() == Some("NVENCAPI_MAJOR_VERSION") {
                return parts.next()?.parse::<u32>().ok();
            }
        }
    }
    None
}
