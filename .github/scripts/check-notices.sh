#!/usr/bin/env bash
# Falla si un crate externo que acaba en los binarios publicados, o un fichero
# de terceros en apps/snail-standable-host/vendor, no aparece en
# THIRD_PARTY_NOTICES.md. Solo compara nombres/rutas, no versiones: tras
# actualizar dependencias conviene revisar también versiones y copyrights.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
notices="$root/THIRD_PARTY_NOTICES.md"
cd "$root"

# Líneas "nombre vX.Y.Z" sin los crates del workspace (llevan ruta local) ni
# los proc-macro (no se enlazan).
external() {
    cargo tree --locked --prefix none --format '{p}' -e normal,no-proc-macro "$@" |
        awk 'NF >= 2 && $3 !~ /^\(\// { print $1 }'
}

names="$(
    {
        external -p snail-server -p snail-capture -p snail-vrclient \
            -p snail-openxr-provider -p snail-spout -p snail-spout-obs -p snail-spout-bridge \
            --target x86_64-unknown-linux-gnu
        external -p snail-quest --target aarch64-linux-android
        # SnailXR Server vive en su propio workspace (ADR-0014).
        external --manifest-path apps/snailxr-hub/Cargo.toml --target x86_64-unknown-linux-gnu
        # Helper Windows de la cámara Spout (workspace propio).
        external --manifest-path apps/snail-spout-helper/Cargo.toml --target x86_64-pc-windows-gnu
    } | sort -u
)"
[[ -n "$names" ]] || { echo "cargo tree no devolvió dependencias" >&2; exit 1; }

missing=0
while IFS= read -r name; do
    if ! grep -q "^| $name |" "$notices"; then
        echo "Falta en THIRD_PARTY_NOTICES.md: $name" >&2
        missing=1
    fi
done <<<"$names"

# Ficheros de terceros copiados en apps/snail-standable-host/vendor/ (incluidos
# al compilar snail-standable-host).
vendor_dir="apps/snail-standable-host/vendor"
if [[ -d "$vendor_dir" ]]; then
    while IFS= read -r relpath; do
        if ! grep -Fq "$relpath" "$notices"; then
            echo "Falta en THIRD_PARTY_NOTICES.md (vendor): $relpath" >&2
            missing=1
        fi
    done < <(find "$vendor_dir" -type f | sort)
fi

exit "$missing"
