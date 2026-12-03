#!/usr/bin/env bash
# Comprueba que el APK a publicar es el correcto y va firmado con una clave de
# release (no la de depuración).
#
# Uso: verify-apk.sh <apk> <versionName> <versionCode>
# SNAILXR_CERT_SHA256 (opcional): huella esperada del certificado.
set -euo pipefail

apk="${1:?falta el APK}"
version="${2:?falta versionName}"
code="${3:?falta versionCode}"

build_tools="$(find "${ANDROID_HOME:?}/build-tools" -mindepth 1 -maxdepth 1 -type d | sort -V | tail -n 1)"

fail() {
    echo "ERROR: $*" >&2
    exit 1
}

certs="$("$build_tools/apksigner" verify --print-certs "$apk")" || fail "la firma no verifica"
echo "$certs"
! grep -qF 'CN=Android Debug' <<<"$certs" || fail "firmado con la clave de depuración"
digest="$(sed -nE 's/^(Signer #1|V[0-9.]+ Signer:) certificate SHA-256 digest: ([0-9a-fA-F]{64})$/\2/p' <<<"$certs" | tr 'A-F' 'a-f' | sort -u)"
[ -n "$digest" ] || fail "no pude leer la huella del certificado"
if [ -n "${SNAILXR_CERT_SHA256:-}" ]; then
    # Admite el formato de keytool (AA:BB:...) o el de apksigner (aabb...).
    expected="$(tr -d ': ' <<<"$SNAILXR_CERT_SHA256" | tr 'A-F' 'a-f')"
    [ "$digest" = "$expected" ] || fail "certificado $digest, se esperaba $expected"
else
    echo "::warning::sin SNAILXR_CERT_SHA256: no se comprueba qué clave firmó el APK"
fi

badging="$("$build_tools/aapt2" dump badging "$apk")"
grep -qF "package: name='io.github.stwbzy.snailxr' versionCode='$code' versionName='$version'" <<<"$badging" \
    || fail "paquete o versión inesperados: $(grep -m1 '^package:' <<<"$badging")"
grep -qx "application-label:'SnailXR'" <<<"$badging" || fail "el nombre visible no es SnailXR"
grep -qx "native-code: 'arm64-v8a'" <<<"$badging" || fail "ABI inesperada"
! grep -q '^application-debuggable' <<<"$badging" || fail "el APK es depurable"
for lib in libsnail_quest.so libopenxr_loader.so; do
    unzip -l "$apk" "lib/arm64-v8a/$lib" >/dev/null || fail "falta $lib en el APK"
done
unzip -l "$apk" assets/licenses/THIRD_PARTY_NOTICES.md >/dev/null \
    || fail "faltan las licencias de terceros en el APK"
echo "APK correcto: io.github.stwbzy.snailxr $version ($code)"
