#!/usr/bin/env bash
# Descarga la distribución de Gradle (el repo no lleva wrapper), comprueba su
# SHA-256 y deja GRADLE_BIN en $GITHUB_ENV.
set -euo pipefail

VERSION=8.13
SHA256=20f1b1176237254a6fc204d8434196fa11a4cfb387567519c61556e8710aed78

dest="$(mktemp -d "${RUNNER_TEMP:?}/gradle.XXXXXX")"
curl -sSfL --retry 3 -o "$dest/gradle.zip" \
    "https://services.gradle.org/distributions/gradle-$VERSION-bin.zip"
echo "$SHA256  $dest/gradle.zip" | sha256sum -c -
unzip -q "$dest/gradle.zip" -d "$dest/dist"
echo "GRADLE_BIN=$dest/dist/gradle-$VERSION/bin/gradle" >> "${GITHUB_ENV:?}"
