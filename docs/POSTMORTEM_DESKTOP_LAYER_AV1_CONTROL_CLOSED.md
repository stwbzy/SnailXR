# Postmortem: Bucle de `ControlClosed` al abrir VRChat (Desktop Layer AV1 + Logging)

- **Fecha:** 2026-12-20
- **Componentes afectados:** `snail-protocol`, `snail-server` (`desktop`, `frame_host`, `synthetic`)
- **Severidad:** Alta (impide entrar a modo inmersivo/VRChat cuando `codec=av1` y el visor ejecuta un APK anterior a `v0.2.0`)

## Síntoma

1. En modo escritorio (`1920x1080`, `codec=av1`), la sesión funcionaba normalmente (`late_drop=0`).
2. Al abrir **VRChat**, el servidor cambiaba a modo inmersivo (`3200x1792`), abría el *desktop layer stream* con `CodecId(3)` (AV1) y la sesión terminaba inmediatamente con `session ended: ControlClosed` (`frames_sent=0`).
3. El visor reconectaba en bucle continuo (~3 veces por segundo, >240 reconexiones en pocos minutos), dejando `enc` congelado y disparando `late_drop`.
4. En `~/.local/state/snailxr/hub/hub.log` solo aparecía `session ended: ControlClosed` sin ningún detalle del error ni de la versión de protocolo negociada.

## Causa raíz

### 1. Cambio de protocolo sin compuerta de versión en `DesktopLayerStream`
En el commit `9198c7a8` (`v0.2.0`, protocolo `v0.25`):
- `crates/snail-protocol/src/codec_v10.rs` pasó a aceptar `CodecId::AV1` en `DesktopLayerConfig`.
- `apps/snail-server/src/frame_host/mod.rs` pasó a seleccionar `layer_codec = Some(active_codec)` de forma incondicional.

Sin embargo, los clientes anteriores a `v0.2.0` (por ejemplo `v0.1.1`, protocolo `v0.22`) solo aceptan `AVC` y `HEVC` en `codec_v10::layer_valid()`. Al recibir `Message::DesktopLayerStream` con `CodecId::AV1`, `decode_message(frame)?` en `snail-quest` devolvía `DecodeError::InvalidField("desktop_layer_stream.codec")`, cerraba la conexión TCP de control y reconectaba de inmediato, repitiendo el ciclo en cuanto el servidor reenviaba la capa de escritorio en modo inmersivo.

### 2. Errores de control silenciados en `snail-server`
En `apps/snail-server/src/synthetic.rs`, más de una docena de puntos de envío/recepción de control descartaban el error real (`.is_err()` / `Err(_)`) y salían con un `SessionEndReason::ControlClosed` genérico. Además, al iniciar la sesión no se registraba la versión de protocolo negociada (`v0.X`).

## Solución aplicada

1. **Compuerta de versión para AV1 en desktop layer:**
   - `crates/snail-protocol/src/wire.rs` y `src/lib.rs`: se define y exporta `DESKTOP_LAYER_AV1_MINOR = TEN_BIT_MINOR` (`25`).
   - `apps/snail-server/src/desktop.rs`: se añade `session_layer_av1`, `set_session_layer_av1(bool)` y `layer_av1_allowed()` (reiniciado en cada reconexión o cierre de sesión).
   - `apps/snail-server/src/synthetic.rs`: se calcula `layer_av1_session = layer_session && version.minor >= DESKTOP_LAYER_AV1_MINOR` y se propaga a `DesktopLink`.
   - `apps/snail-server/src/frame_host/mod.rs`: cuando `active_codec == CodecId::AV1` y `!desktop_config.link.layer_av1_allowed()`, se hace fallback a `controller.resolve_codec_preference(CodecPreference::Auto)` (HEVC/AVC).
2. **Diagnóstico claro en logs de `snail-server`:**
   - Se registra al inicio de cada sesión: `snail-server: session started: protocol=vX.Y layer=... layer_av1=...`.
   - Cada salida por `SessionEndReason::ControlClosed` registra la operación exacta y el error subyacente (`{err}`).
   - Los primeros frames de control malformados o con versión/sesión inesperada también se registran en stderr (`hub.log`).
3. **Pruebas:**
   - Test unitario `desktop::tests::layer_av1_allowed_requires_session_layer_and_resets_on_reconnect`.
   - Verificación con `cargo test -p snail-protocol -p snail-server` y `cargo clippy -- -D warnings`.

## Regla de prevención

Todo cambio que amplíe valores permitidos en un mensaje existente de `snail-protocol` (como un nuevo `CodecId` en `DesktopLayerStream`) **debe** ir protegido por el `minor` negociado o una `CapabilityFlags` explícita antes de enviarse desde el servidor, para mantener compatibilidad con visores en versiones anteriores.
