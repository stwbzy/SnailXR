#!/usr/bin/env bash
# Instala las cabeceras NVENC (nv-codec-headers) fijadas a un commit.
# crates/snail-gpu/build.rs solo las busca en /usr/include/ffnvcodec y, si
# faltan, omite NVENC sin avisar.
#
# 12.1 exige un driver NVIDIA >= 530.41.03. El runtime rechaza drivers más
# antiguos que las cabeceras, así que subir de versión recorta compatibilidad.
#
# Uso: install-ffnvcodec.sh [directorio-include]   (por defecto /usr/include)
set -euo pipefail

TAG=n12.1.14.0
COMMIT=1889e62e2d35ff7aa9baca2bceb14f053785e6f1
dest="${1:-/usr/include}"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
git -c advice.detachedHead=false clone -q --depth 1 --branch "$TAG" \
    https://github.com/FFmpeg/nv-codec-headers.git "$work/nv"
actual="$(git -C "$work/nv" rev-parse HEAD)"
if [ "$actual" != "$COMMIT" ]; then
    echo "nv-codec-headers $TAG apunta a $actual, se esperaba $COMMIT" >&2
    exit 1
fi

sudo_cmd=()
if [ ! -w "$dest" ]; then
    sudo_cmd=(sudo)
fi
"${sudo_cmd[@]}" install -d "$dest/ffnvcodec"
"${sudo_cmd[@]}" install -m 644 "$work"/nv/include/ffnvcodec/*.h "$dest/ffnvcodec/"
echo "ffnvcodec $TAG instalado en $dest/ffnvcodec"
