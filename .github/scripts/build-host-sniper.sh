#!/usr/bin/env bash
# Se ejecuta DENTRO del contenedor del SDK de Steam Runtime sniper (Debian 11,
# glibc 2.31), como root y con el repo montado en el directorio actual.
#
# Por qué sniper: vrclient.so se carga dentro del contenedor de Steam (glibc
# 2.31) y esa misma base sirve para el servidor en cualquier distro actual. Su
# libva-dev (2.17) cubre lo que usa el C de VA-API (HEVC >= 2.13, AV1 >= 2.16).
# No se hace apt-get: la imagen va fijada por digest y ya trae libva y libdrm.
#
# Uso: build-host-sniper.sh <directorio-de-salida>
set -euo pipefail

out="${1:?falta el directorio de salida}"
: "${RUST_VERSION:?}"

for header in /usr/include/va/va.h /usr/include/va/va_drm.h /usr/include/libdrm/drm_fourcc.h; do
    if [ ! -f "$header" ]; then
        echo "Falta $header en la imagen: el binario saldría sin VA-API" >&2
        exit 1
    fi
done
bash .github/scripts/install-ffnvcodec.sh

export RUSTUP_HOME=/opt/rust/rustup CARGO_HOME=/opt/rust/cargo
export CARGO_TARGET_DIR=/opt/rust/target CARGO_INCREMENTAL=0
unset RUSTUP_TOOLCHAIN

rustup_url=https://static.rust-lang.org/rustup/dist/x86_64-unknown-linux-gnu
rustup_dir="$(mktemp -d)"
curl -sSfL --retry 3 -o "$rustup_dir/rustup-init" "$rustup_url/rustup-init"
expected="$(curl -sSfL --retry 3 "$rustup_url/rustup-init.sha256" | cut -d' ' -f1)"
echo "$expected  $rustup_dir/rustup-init" | sha256sum -c -
chmod +x "$rustup_dir/rustup-init"
"$rustup_dir/rustup-init" -y -q --no-modify-path --profile minimal --default-toolchain "$RUST_VERSION"

"$CARGO_HOME/bin/cargo" build --release --locked \
    -p snail-server -p snail-capture -p snail-vrclient
# SnailXR Server vive en su propio workspace (ADR-0014).
"$CARGO_HOME/bin/cargo" build --release --locked --manifest-path apps/snailxr-hub/Cargo.toml

bash .github/scripts/verify-host-binaries.sh "$CARGO_TARGET_DIR/release"

install -d "$out"
install -m 755 "$CARGO_TARGET_DIR/release/snail-server" \
    "$CARGO_TARGET_DIR/release/snail-capture" \
    "$CARGO_TARGET_DIR/release/snailxr-hub" \
    "$CARGO_TARGET_DIR/release/libsnail_vrclient.so" "$out/"
