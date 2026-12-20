#!/usr/bin/env bash
# Decide qué jobs de CI hacen falta (job `changes` de ci.yml) para no gastar
# minutos de Actions en cambios que no los necesitan. También se puede probar en
# local: EVENT=pull_request BASE=public/main bash .github/scripts/ci-changes.sh
#
# Entradas (entorno): EVENT, ACTION, DRAFT ("true" en PR en borrador), BASE (commit base).
# Salida: líneas clave=true|false a $GITHUB_OUTPUT (o a stdout si no existe).
set -euo pipefail

out="${GITHUB_OUTPUT:-/dev/stdout}"
emit() { echo "$1=$2" >>"$out"; }
all() { for k in docs rust host android spout; do emit "$k" "$1"; done; }

# Borrador: no se ejecuta nada. Al pasar a "ready for review" corre completo.
if [ "${DRAFT:-false}" = "true" ]; then
    echo "PR en borrador: se omite el CI"
    all false
    exit 0
fi
# Push a main, ready_for_review (y cualquier cosa que no sea PR): siempre todo.
if [ "${EVENT:-}" != "pull_request" ] || [ "${ACTION:-}" = "ready_for_review" ]; then
    all true
    exit 0
fi

base="${BASE:?falta BASE}"
git rev-parse -q --verify "$base^{commit}" >/dev/null 2>&1 \
    || git fetch --no-tags --depth=1 origin "$base"
files="$(git diff --name-only "$base" HEAD)"
echo "ficheros cambiados:"; echo "$files" | sed 's/^/  /'

match() { grep -Eq "$1" <<<"$files"; }
flag() { if match "$2"; then emit "$1" true; else emit "$1" false; fi; }

# Cambiar el propio CI o sus scripts reactiva todo.
ci='^\.github/'
if match "$ci"; then all true; exit 0; fi

emit docs true
flag rust '\.rs$'
# Todo lo que no sea documentación pura (incluye apps/snail-standable-host/ y THIRD_PARTY_NOTICES.md).
if match '^THIRD_PARTY_NOTICES\.md$' || grep -Evq '^(docs/|[^/]*\.md$|.*/[^/]*\.md$|LICENSE|NOTICE)' <<<"$files"; then emit host true; else emit host false; fi
flag android '^(apps/snail-quest/|crates/|Cargo\.(toml|lock)$|rust-toolchain)'
flag spout '^apps/snail-spout-helper/'
