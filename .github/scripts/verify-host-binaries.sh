#!/usr/bin/env bash
# Falla si los binarios del host no sirven para publicarse: sin VA-API o sin
# NVENC (build.rs los omite en silencio), con una glibc mínima demasiado nueva o
# sin las entradas que Steam busca en vrclient.so.
#
# Uso: verify-host-binaries.sh <target/release>
# MAX_GLIBC permite relajar el límite al probar el script fuera de sniper.
set -euo pipefail

release="${1:?falta el directorio release}"
max_glibc="${MAX_GLIBC:-2.31}"
server="$release/snail-server"
capture="$release/snail-capture"
standable_host="$release/snail-standable-host"
hub="$release/snailxr-hub"
vrclient="$release/libsnail_vrclient.so"
openxr="$release/libsnail_openxr_provider.so"
bridge="$release/snail-spout-bridge"

fail() {
    echo "ERROR: $*" >&2
    exit 1
}

for file in "$server" "$capture" "$standable_host" "$hub" "$vrclient" "$openxr" "$bridge"; do
    [ -f "$file" ] || fail "no existe $file"
done

echo "== backends de codificación"
outputs=("$release"/build/snail-gpu-*/output)
[ -f "${outputs[0]}" ] || fail "no encuentro la salida del build.rs de snail-gpu"
for cfg in snail_has_vaapi snail_has_nvenc; do
    grep -qx "cargo:rustc-cfg=$cfg" "${outputs[@]}" || fail "snail-gpu se compiló sin $cfg"
done
needed="$(readelf -d "$server" | grep NEEDED)"
for lib in libva.so.2 libva-drm.so.2; do
    grep -qF "[$lib]" <<<"$needed" || fail "snail-server no enlaza $lib"
done
grep -aqF libnvidia-encode.so.1 "$server" || fail "snail-server no contiene el backend NVENC"
echo "VA-API y NVENC presentes"

echo "== glibc mínima (límite $max_glibc)"
for file in "$server" "$capture" "$standable_host" "$hub" "$vrclient" "$openxr" "$bridge"; do
    required="$(objdump -T "$file" | grep -o 'GLIBC_[0-9][0-9.]*' | sed 's/GLIBC_//' | sort -Vu | tail -n 1)"
    [ -n "$required" ] || fail "no pude leer la versión de glibc de $file"
    echo "$(basename "$file"): GLIBC_$required"
    [ "$(printf '%s\n%s\n' "$required" "$max_glibc" | sort -V | tail -n 1)" = "$max_glibc" ] \
        || fail "$(basename "$file") necesita GLIBC_$required > $max_glibc"
done

echo "== vrclient.so y libsnail_openxr_provider.so"
exports="$(nm -D --defined-only "$vrclient")"
for symbol in VRClientCoreFactory HmdSystemFactory; do
    grep -qE " T $symbol\$" <<<"$exports" || fail "vrclient.so no exporta $symbol"
done
openxr_exports="$(nm -D --defined-only "$openxr")"
grep -qE ' T xrNegotiateLoaderRuntimeInterface$' <<<"$openxr_exports" \
    || fail "libsnail_openxr_provider.so no exporta xrNegotiateLoaderRuntimeInterface"
# Dentro del contenedor de Steam o de bwrap solo se pueden dar por hechas las librerías base.
# La ventana también carga las suyas (Wayland, X11, EGL) al abrirse: sin ellas, el daemon y
# el instalador siguen funcionando.
for file in "$vrclient" "$openxr" "$hub"; do
    extra="$(readelf -d "$file" | sed -n 's/.*(NEEDED).*\[\(.*\)\].*/\1/p' \
        | grep -vE '^(libc|libm|libdl|librt|libpthread|libgcc_s|ld-linux-x86-64)\.so\.[0-9]+$' || true)"
    [ -z "$extra" ] || fail "$(basename "$file") depende de librerías inesperadas: $extra"
done
echo "entradas OpenVR/OpenXR presentes y solo librerías base"
