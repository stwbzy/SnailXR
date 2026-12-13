#!/usr/bin/env bash
# Se ejecuta DENTRO del contenedor del SDK de Steam Runtime sniper (Debian 11,
# glibc 2.31), como root y con el repo montado en el directorio actual.
#
# Por qué sniper: vrclient.so se carga dentro del contenedor de Steam (glibc
# 2.31) y esa misma base sirve para el servidor en cualquier distro actual. Su
# libva-dev (2.17) cubre lo que usa el C de VA-API (HEVC >= 2.13, AV1 >= 2.16).
# No se hace apt-get: la imagen va fijada por digest y ya trae libva y libdrm.
# Las cabeceras de libobs (para el plugin de OBS) no están en sniper: el runner
# las monta en /opt/obs-include/obs (libobs-dev de Ubuntu, OBS >= 30).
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
# integrations/obs-snailxr/build.sh busca cargo en el PATH para enlazar la
# fuente «Cámara de VRChat (SnailXR)»; sin él el plugin saldría sin ella.
export PATH="$CARGO_HOME/bin:$PATH"
unset RUSTUP_TOOLCHAIN

rustup_url=https://static.rust-lang.org/rustup/dist/x86_64-unknown-linux-gnu
rustup_dir="$(mktemp -d)"
curl -sSfL --retry 3 -o "$rustup_dir/rustup-init" "$rustup_url/rustup-init"
expected="$(curl -sSfL --retry 3 "$rustup_url/rustup-init.sha256" | cut -d' ' -f1)"
echo "$expected  $rustup_dir/rustup-init" | sha256sum -c -
chmod +x "$rustup_dir/rustup-init"
"$rustup_dir/rustup-init" -y -q --no-modify-path --profile minimal --default-toolchain "$RUST_VERSION"

"$CARGO_HOME/bin/cargo" build --release --locked \
    -p snail-server -p snail-capture -p snail-vrclient -p snail-spout-bridge
# SnailXR Server vive en su propio workspace (ADR-0014).
"$CARGO_HOME/bin/cargo" build --release --locked --manifest-path apps/snailxr-hub/Cargo.toml

g++ -std=c++17 -O2 -Wall -Wextra -Werror=return-type \
    -isystem apps/snail-standable-host/vendor \
    apps/snail-standable-host/src/main.cpp \
    -ldl -lpthread \
    -o "$CARGO_TARGET_DIR/release/snail-standable-host"

bash .github/scripts/verify-host-binaries.sh "$CARGO_TARGET_DIR/release"

# El plugin de OBS que instala SnailXR Server con un botón. Sin enlazar libobs:
# OBS ya la tiene cargada cuando abre el plugin.
obs_include=/opt/obs-include/obs
if [ ! -f "$obs_include/obs-module.h" ]; then
    echo "Faltan las cabeceras de libobs en $obs_include: el release saldría sin plugin de OBS" >&2
    exit 1
fi
obs_out="$(mktemp -d)"
OBS_INCLUDE_DIR="$obs_include" OBS_PLUGIN_OUT="$obs_out" bash integrations/obs-snailxr/build.sh
if readelf -d "$obs_out/snailxr-source.so" | grep -q 'NEEDED.*libobs'; then
    echo "snailxr-source.so no debe depender de libobs" >&2
    exit 1
fi
if ! grep -aq snailxr_vrchat_camera "$obs_out/snailxr-source.so"; then
    echo "snailxr-source.so salió sin la fuente «Cámara de VRChat (SnailXR)»" >&2
    exit 1
fi

install -d "$out"
install -m 755 "$CARGO_TARGET_DIR/release/snail-server" \
    "$CARGO_TARGET_DIR/release/snail-capture" \
    "$CARGO_TARGET_DIR/release/snail-standable-host" \
    "$CARGO_TARGET_DIR/release/snailxr-hub" \
    "$CARGO_TARGET_DIR/release/libsnail_vrclient.so" "$obs_out/snailxr-source.so" \
    "$CARGO_TARGET_DIR/release/snail-spout-bridge" "$out/"
