#!/usr/bin/env bash
# Comprueba que el plugin de OBS (snailxr-source.so) cumple los requisitos de
# distribución: ELF x86_64, sin enlazar libobs, solo librerías base, símbolos
# obs_module_*, fuente «Cámara de VRChat (SnailXR)» y techo de glibc.
#
# Uso: verify-obs-plugin.sh <ruta/a/snailxr-source.so>
# MAX_GLIBC permite ajustar el límite fuera de sniper (p. ej. 2.34 en Ubuntu 24.04).
set -euo pipefail
export LC_ALL=C

plugin="${1:?falta la ruta a snailxr-source.so}"
max_glibc="${MAX_GLIBC:-2.31}"
require_spout="${REQUIRE_SPOUT:-1}"

fail() {
    echo "ERROR: $*" >&2
    exit 1
}

[ -f "$plugin" ] || fail "no existe $plugin"

elf_header="$(readelf -h "$plugin" 2>/dev/null || true)"
grep -q 'X86-64' <<<"$elf_header" || fail "$plugin no es un ELF x86_64"
grep -qE 'Type:[[:space:]]+DYN' <<<"$elf_header" || fail "$plugin no es una librería compartida (DYN)"

echo "== dependencias dinámicas de $(basename "$plugin")"
if readelf -d "$plugin" | grep -q 'NEEDED.*libobs'; then
    fail "$(basename "$plugin") no debe depender de libobs"
fi
extra="$(readelf -d "$plugin" | sed -n 's/.*(NEEDED).*\[\(.*\)\].*/\1/p' \
    | grep -vE '^(libc|libm|libdl|librt|libpthread|libgcc_s|libutil|ld-linux-x86-64)\.so\.[0-9]+$' || true)"
[ -z "$extra" ] || fail "$(basename "$plugin") depende de librerías inesperadas: $extra"

echo "== símbolos exportados de OBS"
exports="$(nm -D --defined-only "$plugin")"
for symbol in obs_module_load obs_module_ver obs_module_set_pointer obs_module_description; do
    grep -qE " T $symbol\$" <<<"$exports" || fail "$(basename "$plugin") no exporta $symbol"
done

if [ "$require_spout" != "0" ]; then
    grep -aq snailxr_vrchat_camera "$plugin" \
        || fail "$(basename "$plugin") salió sin la fuente «Cámara de VRChat (SnailXR)»"
fi

echo "== glibc mínima (límite $max_glibc)"
required="$(objdump -T "$plugin" | grep -o 'GLIBC_[0-9][0-9.]*' | sed 's/GLIBC_//' | sort -Vu | tail -n 1)"
[ -n "$required" ] || fail "no pude leer la versión de glibc de $plugin"
echo "$(basename "$plugin"): GLIBC_$required"
[ "$(printf '%s\n%s\n' "$required" "$max_glibc" | sort -V | tail -n 1)" = "$max_glibc" ] \
    || fail "$(basename "$plugin") necesita GLIBC_$required > $max_glibc"
