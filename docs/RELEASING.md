# Cómo publicar una release de SnailXR

El desarrollo ocurre en `stwbzy/SnailXR-dev` (privado). Las releases se compilan en el
repo público `stwbzy/SnailXR` a partir de una etiqueta `v*`. El workflow
`.github/workflows/release.yml` deja la release en **borrador** (marcada como
**pre-release** solo si la versión lleva guion, p. ej. `-alpha.1`; las etiquetas
`vX.Y.Z` salen como release normal): publicarla es siempre un paso manual.

Los jobs de release solo se ejecutan en `stwbzy/SnailXR`; una etiqueta en otro repo
(incluido el privado) los salta.

## 1. Una sola vez: keystore de firma del APK

Android solo actualiza una app si la versión nueva va firmada con la misma clave.
**Si se pierde el keystore o su contraseña, los usuarios tendrán que desinstalar la app
(y perder sus ajustes y emparejamientos) para actualizar.**

Créalo fuera de cualquier repo:

```sh
mkdir -p ~/claves-snailxr && chmod 700 ~/claves-snailxr
cd ~/claves-snailxr
keytool -genkeypair -v -storetype PKCS12 \
    -keystore snailxr-release.keystore -alias snailxr \
    -keyalg RSA -keysize 4096 -validity 10950 \
    -dname "CN=SnailXR"
```

`keytool` pide la contraseña (usa una larga y única). En un keystore PKCS12 la
contraseña del almacén y la de la clave son la misma.

Guarda **dos copias** del keystore fuera del equipo (por ejemplo, un gestor de
contraseñas que admita adjuntos y un USB) junto con la contraseña y el alias. Nunca lo
subas a un repo, a una release ni a un chat.

Anota la huella del certificado (línea `SHA256:`):

```sh
keytool -list -v -keystore snailxr-release.keystore -alias snailxr
```

## 2. Una sola vez: repo público y secretos

El repo público necesita Actions activado. Crea los secretos allí (con `gh`, o en
*Settings → Secrets and variables → Actions*):

```sh
cd ~/claves-snailxr
base64 -w0 snailxr-release.keystore | gh secret set SNAILXR_KEYSTORE_BASE64 --repo stwbzy/SnailXR
gh secret set SNAILXR_KEYSTORE_PASSWORD --repo stwbzy/SnailXR   # la pide por teclado
gh secret set SNAILXR_KEY_PASSWORD --repo stwbzy/SnailXR        # la misma contraseña
gh secret set SNAILXR_KEY_ALIAS --repo stwbzy/SnailXR --body snailxr
```

Recomendado: guarda la huella como **variable** (no es secreta) para que el workflow
falle si el APK saliera firmado con otra clave:

```sh
gh variable set SNAILXR_CERT_SHA256 --repo stwbzy/SnailXR --body 'AA:BB:CC:...'
```

Quien pueda subir etiquetas o cambiar workflows en el repo público puede usar los
secretos de firma: limita el acceso de escritura. Los PR desde forks no los reciben.

Para subir ficheros de `.github/workflows/` por HTTPS con un token, el token necesita
el permiso `workflow` (`gh auth refresh -s workflow`). Con SSH no hace falta.

## 3. En cada release: preparar la versión (repo privado)

1. En `apps/snail-quest/android/app/build.gradle`, actualiza `defaultVersionName` y
   **sube** `defaultVersionCode` (Android rechaza instalar un código menor). Para la
   primera release ya están en `0.1.0-alpha.1` y `42`.
2. Si cambiaron las dependencias, revisa `THIRD_PARTY_NOTICES.md`: CI comprueba que
   estén todos los nombres de crates, pero no las versiones ni los copyrights. Revisa
   también lo que no sale de Cargo (loader OpenXR, fuentes, modelos, cabeceras).
3. Fusiona en `main` y espera a que CI esté en verde.

La versión de los crates de Cargo es independiente de la versión de la release.

## 4. Sincronizar con el repo público

Desde el repo privado, con `main` actualizado y un clon del repo público en
`../SnailXR`:

```sh
tools/sync_public_repo.sh --ref main --dest ../SnailXR
cd ../SnailXR
git status          # revisar todo lo que cambia
git add -A
git commit -m "chore(release): v0.1.0-alpha.1"
git push origin main
```

El script exporta el contenido de la referencia indicada, aplica el filtro de privacidad
y **borra** del clon público lo que no esté en la exportación: los cambios hechos
directamente en el repo público se pierden si no se llevan antes al privado. Antes de
sincronizar, sigue la lista de comprobación bidireccional y la auditoría de ramas en
[DEV_PUBLIC_SYNC.md](DEV_PUBLIC_SYNC.md).

Espera a que el workflow CI del repo público esté en verde.

## 5. Etiquetar

La etiqueta se crea **en el repo público** y debe ser `v` + `defaultVersionName`:

```sh
cd ../SnailXR
git tag -a v0.1.0-alpha.1 -m "SnailXR 0.1.0-alpha.1"
git push origin v0.1.0-alpha.1
gh run watch --repo stwbzy/SnailXR
```

El workflow:

- compila el host dentro del SDK de Steam Runtime *sniper* (glibc 2.31) y falla si el
  binario sale sin VA-API o sin NVENC, o si exige una glibc posterior a 2.31;
- empaqueta con `tools/dist/package.sh` y envuelve ese tarball en un AppImage con
  `tools/dist/appimage.sh` (solo hace falta `mksquashfs`);
- compila los 3 APKs firmados (reutilizando el mismo `libsnail_quest.so` compilado una sola vez):
  - `snailxr-<versión>-quest.apk` (Meta Quest 2 / Pro / 3 / 3S — principal),
  - `snailxr-<versión>-pico.apk` (PICO Neo3 / 4 / 4 Pro / 4 Ultra — experimental),
  - `snailxr-<versión>-openxr-experimental.apk` (unificado experimental para Android XR / Galaxy XR, HTC Vive Focus / XR Elite / Vision, Play For Dream MR / YVR 2, Valve Steam Frame vía Lepton y genéricos OpenXR),
  y comprueba paquete, versión y firma en los tres;
- crea el borrador con el AppImage, el tarball, el companion de Roblox VR, los 3 APKs, sus `.sha256` y `THIRD_PARTY_NOTICES.md`.

## 6. Revisar el borrador y publicar

En *Releases* del repo público, descarga los ficheros del borrador en un directorio
vacío y comprueba:

- `sha256sum -c *.sha256`
- `apksigner verify --print-certs snailxr-*-quest.apk` (y lo mismo para `-pico.apk` y `-openxr-experimental.apk`): la huella es la de tu keystore.
- El tarball contiene `release-info` con `nvenc=yes` y las glibc no pasan de 2.31.
- El AppImage se abre, instala y empareja en un PC sin SnailXR.
- Instalación limpia en un PC siguiendo `INSTALL.md`, y el APK en el visor
  (`adb install snailxr-<versión>-quest.apk`): empareja y transmite.
- Las notas del borrador: añade cambios y límites conocidos.

Después publica desde la interfaz (marca *Set as a pre-release* si es una pre-release como `alpha`/`beta`/`rc`, o déjalo sin marcar si es estable).

El APK usa el identificador `io.github.stwbzy.snailxr`. Las builds de desarrollo
antiguas (`com.snailxr.quest.bootstrap`) son otra app: conviven con la nueva y no le
pasan sus ajustes (`adb uninstall com.snailxr.quest.bootstrap` para quitarlas). Una
build local firmada con la clave de depuración tampoco se puede actualizar con la
release sin desinstalarla antes.

## Si algo falla

Mientras la release **no** se haya publicado: borra el borrador si llegó a crearse
(repetir el workflow crearía otro), borra la etiqueta, corrige en el repo privado,
vuelve a sincronizar y etiqueta de nuevo.

```sh
git push origin :refs/tags/v0.1.0-alpha.1
git tag -d v0.1.0-alpha.1
```

Una versión ya publicada no se reutiliza: sube `defaultVersionName` y
`defaultVersionCode` y haz otra.

## Versiones fijadas

| Qué | Dónde |
| --- | --- |
| Rust 1.98.1 | `RUSTUP_TOOLCHAIN` en los dos workflows |
| Imagen sniper (por digest) | `SNIPER_IMAGE` en `release.yml` |
| nv-codec-headers 12.1.14.0 (driver NVIDIA 530.41.03 o posterior) | `.github/scripts/install-ffnvcodec.sh` |
| Runtime de AppImage 20251108 (por SHA-256) | `tools/dist/appimage.sh` |
| Gradle 8.13 | `.github/scripts/install-gradle.sh` |
| NDK 29.0.14206865 | workflows y `app/build.gradle` |
