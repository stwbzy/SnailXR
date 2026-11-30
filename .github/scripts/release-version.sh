#!/usr/bin/env bash
# Valida la etiqueta de release y escribe version= y version_code= (formato de
# $GITHUB_OUTPUT). La etiqueta debe coincidir con la versión guardada en el
# build.gradle de Android, para que versionCode no se quede sin subir.
#
# Uso: release-version.sh v0.1.0-alpha.1   (desde la raíz del repo)
set -euo pipefail

tag="${1:?falta la etiqueta}"
gradle=apps/snail-quest/android/app/build.gradle

if ! [[ "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z]+(\.[0-9A-Za-z]+)*)?$ ]]; then
    echo "Etiqueta no válida: '$tag' (se espera vX.Y.Z o vX.Y.Z-pre.N)" >&2
    exit 1
fi
version="${tag#v}"
committed="$(sed -n 's/^def defaultVersionName = "\(.*\)"$/\1/p' "$gradle")"
code="$(sed -n 's/^def defaultVersionCode = \([0-9][0-9]*\)$/\1/p' "$gradle")"

if [ -z "$committed" ] || [ -z "$code" ]; then
    echo "No encuentro defaultVersionName/defaultVersionCode en $gradle" >&2
    exit 1
fi
if [ "$version" != "$committed" ]; then
    echo "La etiqueta $tag no coincide con defaultVersionName=$committed." >&2
    echo "Actualiza versionName y versionCode en $gradle antes de etiquetar." >&2
    exit 1
fi

echo "version=$version"
echo "version_code=$code"
