#!/usr/bin/env bash
# "Trinquete" de formato: main todavía tiene ficheros sin formatear, así que no
# se puede exigir `cargo fmt --check`. Solo falla si un .rs nuevo, o uno que
# estaba formateado en la base, queda sin formatear.
#
# Uso: fmt-ratchet.sh <commit-base>   (desde la raíz del repo, con historial)
set -euo pipefail

base="${1:-}"
if [ -z "$base" ] || ! git rev-parse -q --verify "$base^{commit}" >/dev/null; then
    echo "::notice::sin commit base ('$base'): no se comprueba el formato"
    exit 0
fi
base="$(git merge-base "$base" HEAD 2>/dev/null || echo "$base")"

# rustfmt por stdin: sobre un fichero recorrería también sus submódulos.
formatted() {
    local source output
    source="$(cat)"
    output="$(printf '%s\n' "$source" | rustfmt --edition 2021 --emit stdout 2>/dev/null)" || return 1
    [ "$source" = "$output" ]
}

failed=()
while IFS=$'\t' read -r status first second; do
    case "$status" in
        A) old="" new="$first" ;;
        M) old="$first" new="$first" ;;
        R*) old="$first" new="$second" ;;
        *) continue ;;
    esac
    [[ "$new" == *.rs ]] || continue
    if git show "HEAD:$new" | formatted; then
        continue
    fi
    if [ -n "$old" ] && ! git show "$base:$old" | formatted; then
        echo "aviso: $new ya estaba sin formatear en la base"
        continue
    fi
    failed+=("$new")
done < <(git -c core.quotePath=false diff --name-status -M --diff-filter=AMR "$base" HEAD)

if [ "${#failed[@]}" -gt 0 ]; then
    echo "ficheros sin formatear (rustfmt --edition 2021):" >&2
    for file in "${failed[@]}"; do
        echo "  $file" >&2
        echo "::error file=$file::sin formatear (rustfmt --edition 2021): $file"
    done
    exit 1
fi
echo "formato correcto en los ficheros nuevos o antes formateados"
