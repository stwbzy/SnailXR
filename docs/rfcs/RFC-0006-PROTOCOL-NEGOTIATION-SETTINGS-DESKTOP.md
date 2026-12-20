# RFC-0006: negociación de versión (v0.6) y mensajes de ajustes, escritorio y puntero (v0.7)

Estado: propuesto, 2026-11-18. Implementación: v0.6 en UX-1; mensajes v0.7 en UX-4; su uso en UX-5 en adelante.
Plan interno de diseño: `UX_MENU_DESKTOP_PLAN.md` (no incluido en este repositorio).
Emparejamiento rediseñado el 2026-11-26; base compartida en `crates/snail-pairing`.

## Motivación

El menú en el visor, el modo escritorio y el puntero con láser añaden mensajes nuevos
al canal de control. El dueño pidió que **siempre se mantenga la compatibilidad
entre versiones**. Hoy no se cumple:

1. **No hay negociación.** `ClientHello` propone una versión, pero el servidor
   (`server.rs` y `synthetic.rs`) rechaza cualquiera que no sea exactamente
   `PROTOCOL_MINOR` y siempre responde con la suya. El Quest exige
   `accepted_version == su versión`. Cualquier diferencia de minor cierra la conexión.
2. **El FEC cambió de significado sin subir el minor.** `df79507` pasó la paridad
   XOR de `VideoShard` de grupos **contiguos** (`group_size` shards seguidos,
   `parity_shards = ceil(K / group_size)`) a grupos **intercalados**
   (`i % P`, `group_size = ceil(K / P)`), todo en v0.5. Un receptor de antes de
   `df79507` con un emisor posterior rechaza shards cuando las cuentas no cuadran
   o, peor, reconstruye un shard con XOR de un grupo equivocado y le pasa al
   decodificador un frame corrupto sin avisar.

## v0.6: negociación y FEC intercalado declarado

### Elección de versión

- El cliente envía `ClientHello` con la versión **más alta** que habla, en el
  envelope y en el cuerpo, igual que ahora.
- El servidor tiene una ventana `[oldest_minor, PROTOCOL_MINOR]` y elige
  `negotiated = min(propuesta, PROTOCOL_MINOR)`. Si `negotiated < oldest_minor` o el
  major es distinto, rechaza como hoy.
- `ServerHello` va **codificado en `negotiated`**, con `accepted_version = negotiated`.
- El cliente acepta cualquier `accepted_version` con su mismo major y minor en
  `[oldest_minor, propuesta]`. Toda la sesión, en ambos sentidos y por TCP y UDP,
  se codifica y valida con `negotiated`.
- La ventana de interoperabilidad empieza en **0.5**, el minor de todos los APKs y
  servidores en uso con `VideoShard`. Por debajo, el códec sigue decodificando
  (`MIN_PROTOCOL_MINOR = 1`) para herramientas y tests, pero las apps no negocian.

### Servidores viejos (respuesta exacta) y reintento con versión menor

Un servidor de antes de UX-1 cierra el TCP al recibir un hello 0.6. El Quest
distingue dos casos:

- **Rechazo de versión**: el TCP conectó, se envió el hello y el par cerró antes de
  `ServerHello`. El siguiente intento propone `minor - 1`, sin bajar de `oldest_minor`.
- **Servidor caído**: conexión rechazada o timeout de conexión. No se baja la versión.

Cuando una sesión con versión rebajada termina, el siguiente intento vuelve a la
máxima. Así, si el PC se actualiza, se usa la versión nueva sin reiniciar la app.
Contra un servidor viejo solo cuesta una conexión TCP extra.

### FEC

- Bit de capacidad nuevo `INTERLEAVED_VIDEO_FEC = 1 << 4`, que se negocia por
  intersección como los demás.
- El emisor **solo** genera paridad si `negotiated ≥ 0.6` **y** se negoció
  `INTERLEAVED_VIDEO_FEC`. Si no, `parity_shards = 0` y `group_size = 0`. Esto es
  válido para cualquier receptor 0.5, de antes o de después de `df79507`.
- El receptor **descarta los shards de paridad** (y lo cuenta) si no se dan esas dos
  condiciones. Un servidor 0.5 viejo puede seguir mandando paridad contigua o
  intercalada, y no hay forma de saber cuál.
- Validación de `VideoShard`: en 0.6 o más, solo la regla intercalada. En 0.5 se aceptan
  **ambas** reglas de forma, para no descartar los shards de datos de emisores 0.5 de
  cualquier época.

### Regla general (va a `crates/snail-protocol/COMPATIBILITY.md`)

> Cambiar cómo se interpretan bytes existentes exige subir el minor **y** un bit de
> capacidad. Un mensaje nuevo solo se envía si `negotiated ≥ introduced_minor` y su
> capacidad se negoció. Cada PR que toque el protocolo añade vectores de bytes fijos
> y casos a la matriz cliente×servidor de las versiones soportadas.

## v0.7: ajustes, fuentes, puntero y emparejamiento

Todos los mensajes van detrás de un bit de capacidad. Los tags 18–28 se reservan aquí y se
asignan definitivamente en UX-4; `PairingResult` usa el tag 39, añadido con el rediseño
del emparejamiento. Todos los textos son UTF-8 acotado y todas las
listas tienen un máximo fijo.

> **Asignación definitiva (UX-4).** Los bytes exactos están en
> [`WIRE_FORMAT.md`](../../crates/snail-protocol/WIRE_FORMAT.md). Cambios respecto al
> borrador de abajo:
>
> - Todo valor de ajuste ocupa 4 bytes (`Bool`, `U32`, `F32` y `Enum` por igual), para
>   validar las listas sin longitudes por tipo.
> - `SettingsResult` lleva además `update_sequence` (la secuencia del `SettingsUpdate`
>   que responde) y el resultado `NextLaunch`. `apply` suma `NextLaunch`, porque el
>   códec solo cambia al reiniciar el servidor.
> - `PairingChallenge`, `PairingResponse` y `PairingResult` llevan `sequence` como los
>   demás mensajes de control.
> - Los bytes de un mensaje quedan congelados cuando una build anuncia por primera vez
>   su capacidad. Hasta entonces el PR que la anuncie (UX-11 escritorio, UX-12 puntero y
>   emparejamiento) todavía puede ajustarlos.
> - El canal de control acepta tramas de hasta 4 096 bytes; el mensaje v0.7 más grande
>   es un `SourceList` completo (2 661 bytes).

| Tag | Mensaje | Sentido | Canal | Capacidad |
|---:|---|---|---|---|
| 18 | `SettingsQuery { sequence }` | Q→P | TCP | `SETTINGS_V1 = 1<<5` |
| 19 | `SettingsSnapshot { sequence, revision u32, entries[≤64] }` | P→Q | TCP | `SETTINGS_V1` |
| 20 | `SettingsUpdate { sequence, base_revision u32, entries[≤16] }` | Q→P | TCP | `SETTINGS_V1` |
| 21 | `SettingsResult { sequence, revision u32, results[≤16] }` | P→Q | TCP | `SETTINGS_V1` |
| 22 | `SourceList { sequence, sources[≤32] }` | P→Q | TCP | `DESKTOP_V1 = 1<<6` |
| 23 | `SourceSelect { sequence, source_id u32 }` | Q→P | TCP | `DESKTOP_V1` |
| 24 | `PointerMotion { sequence, source_id u32, u f32, v f32 }` | Q→P | UDP | `POINTER_V1 = 1<<7` |
| 25 | `PointerButton { sequence, button u8, pressed bool }` | Q→P | TCP | `POINTER_V1` |
| 26 | `PointerScroll { sequence, dx f32, dy f32 }` | Q→P | TCP | `POINTER_V1` |
| 27 | `PairingChallenge { nonce [u8;16], server_id [u8;16] }` | P→Q | TCP | `PAIRING_V1 = 1<<8` |
| 28 | `PairingResponse { client_id [u8;16], kind u8, client_nonce [u8;16], mac [u8;32] }` | Q→P | TCP | `PAIRING_V1` |
| 39 | `PairingResult { status u8, retry_after_secs u16, server_proof [u8;32], wrapped_secret [u8;32] }` | P→Q | TCP | `PAIRING_V1` |

`StreamStart` en v0.7 añade al final `content u8` (`0 = Immersive`, `1 = Desktop`) y
`source_id u32`, con el flag de sufijo obligatorio del envelope, igual que la
generación de tracking en v0.4. Un lector 0.6 nunca lo recibe porque el servidor
codifica en la versión negociada.

### Entradas de ajustes

`SettingEntry` = `key u16` + `kind u8` + valor (`Bool u8` | `U32 u32` | `F32 f32` |
`Enum u8`). En `SettingsSnapshot` cada entrada lleva además `min`, `max` y `step`
(o el número de opciones del enum) y un byte de `apply` (`Live`, `RestartsStream`,
`ClientOnly`).

- **Claves estables y nunca reutilizadas**: 1 bitrate, 2 render scale, 3 eye width,
  4 eye height, 5 refresh, 6 codec, 7 ABR, 8 DRS, 9 DRS min, 10 DRS max, 11 resample,
  12 FEC mode, 13 capture FPS, 14 desktop source.
- El receptor ignora claves que no conoce. En `SettingsResult` les responde `Unsupported`.
- `SettingsResult` por entrada: `Applied`, `Rejected(reason u8)`, `RestartsStream`,
  `Unsupported`, `Stale`.
- Si `base_revision` no es la revisión actual, el servidor no aplica nada, responde
  `Stale` en todas las entradas y el cliente vuelve a pedir el snapshot.

### Fuentes

`Source { id u32, kind u8 (Monitor=0, Window=1), width u32, height u32, refresh_mhz u32,
name ≤64 }`. Los IDs de ventana son locales a la sesión.

### Puntero

`u, v ∈ [0,1]` sobre la fuente activa. Los movimientos van por UDP y se queda el más
nuevo (se descarta el resto por secuencia); botones y scroll van por TCP para no perder
clics. Sin emparejamiento el servidor no anuncia ni acepta el puntero.

### Emparejamiento

`PAIRING_V1 = 1<<8`. Sustituye al borrador anterior (`HMAC(secreto, nonce ‖ session_id)`
y sesión sin puntero si no había emparejamiento). Ninguna build había anunciado la
capacidad, así que los bytes pudieron cambiar. La base portable (criptografía, máquinas
de estados y ficheros) está en [`snail-pairing`](../../crates/snail-pairing/README.md),
sin crates de criptografía; los bytes, en
[`WIRE_FORMAT.md`](../../crates/snail-protocol/WIRE_FORMAT.md).

#### Política

- `snail-server serve` **exige** emparejamiento por defecto: sin autenticarse no hay
  sesión (ni vídeo, ni ajustes, ni escritorio, ni audio).
- `--allow-unpaired` es solo compatibilidad: admite visores cuyo `ClientHello` no anuncia
  `PAIRING_V1`, y a ellos no se les anuncian ni aceptan `DESKTOP_V1`, `POINTER_V1`,
  `KEYBOARD_V1`, `DESKTOP_OVERLAY_V1`, `DESKTOP_LAYER_V1`, `MIC_V1`, `SETTINGS_V1` ni
  `STREAMERS_V1` (los clips se escriben en el disco del PC). Un visor que anuncia
  `PAIRING_V1` sigue siempre el flujo de emparejamiento.
- `pcvr-zero-copy` y los modos de laboratorio no cambian: van sin emparejamiento.
- Visor nuevo contra servidor sin `PAIRING_V1`: funciona como antes, **salvo** que ya
  guarde un secreto para ese destino; entonces rechaza la conexión (anti-degradación).

#### Intercambio

Por TCP, justo después de `ServerHello` y solo si ambos anuncian `PAIRING_V1`:

1. PC→visor `PairingChallenge { nonce[16], server_id[16] }`.
2. Visor→PC `PairingResponse { client_id[16], kind, client_nonce[16], mac[32] }`, con
   `kind` 0 `Authenticate`, 1 `RequestCode` (MAC a cero) o 2 `SubmitCode`.
3. PC→visor `PairingResult { status, retry_after_secs, server_proof[32],
   wrapped_secret[32] }`, con `status` 0 `Authenticated`, 1 `Paired`, 2 `NotPaired`,
   3 `CodeShown`, 4 `WrongCode` o 5 `Locked`. Los campos que un estado no usa van a cero.

Tras `Authenticated` o `Paired` la sesión sigue en la misma conexión. Tras cualquier otro
estado el servidor la cierra: nunca espera a que alguien teclee. Emparejar son dos
conexiones cortas:

1. El visor sin secreto manda `RequestCode` y recibe `CodeShown`.
2. El PC muestra el código (terminal o journal, y `notify-send` si existe).
3. El usuario lo teclea en el menú; el visor reconecta y manda `SubmitCode`.
4. Con `Paired`, el visor verifica la prueba, guarda el secreto y sigue la sesión.

`Authenticate` con un `client_id` desconocido o una MAC incorrecta responde `NotPaired`.
El visor no borra su secreto por eso: solo ofrece emparejar y lo sustituye cuando el
nuevo emparejamiento termina bien. `SubmitCode` sin código vigente también responde
`NotPaired` y no cuenta como intento.

#### Criptografía

SHA-256 y HMAC-SHA256 propios, probados con los vectores de FIPS 180-4 y RFC 4231.

`T = nonce ‖ session_id (u128 little-endian, como en el envelope) ‖ client_id ‖ client_nonce`

- `Authenticate`: `mac = HMAC(secreto, "snailxr-auth-client" ‖ T)`;
  `server_proof = HMAC(secreto, "snailxr-auth-server" ‖ T)`. El visor **debe** verificarla.
- `SubmitCode`: `code_key = HMAC(4 dígitos ASCII, "snailxr-pair-key" ‖ server_id)`;
  `mac = HMAC(code_key, "snailxr-pair-client" ‖ T)`. Si es correcta, el PC genera un
  secreto de 32 bytes de `/dev/urandom` y devuelve
  `wrapped_secret = secreto XOR HMAC(code_key, "snailxr-pair-wrap" ‖ T)` y
  `server_proof = HMAC(code_key, "snailxr-pair-server" ‖ T ‖ wrapped_secret)`. El visor
  verifica la prueba antes de guardar.

Las MAC se comparan en tiempo constante. Nunca se registran secretos ni MAC, y el visor
tampoco registra códigos.

#### Código y límites

- 4 dígitos aleatorios sin sesgo, válidos 120 s y de un solo uso.
- Un `RequestCode` con un código vigente no genera otro ni reinicia plazo o intentos.
- El tercer intento fallido invalida el código y responde `Locked` con 60 s; cada bloqueo
  consecutivo dobla la espera, hasta 15 min. Un emparejamiento correcto reinicia
  intentos, bloqueos y el total de fallos.
- Al noveno código erróneo acumulado sin ningún emparejamiento correcto, el PC desactiva
  el emparejamiento hasta que se reinicie el servidor: `RequestCode` y `SubmitCode`
  responden `Locked` con `retry_after_secs = 65535` (el visor muestra «reinicia SnailXR
  en el PC»). `Authenticate` no cambia. Con este tope, entre dos emparejamientos solo se
  llegan a dar los bloqueos de 60 y 120 s.
- Los fallos se acumulan aunque el código caduque, para que esperar a otro código no
  regale intentos.
- El bloqueo es de todo el PC, no por visor, y no afecta a `Authenticate`. Bloqueos y
  total viven en memoria: reiniciar el servidor los borra.

#### Persistencia

- PC: `paired_headsets` en el directorio de configuración (`$XDG_CONFIG_HOME` o
  `~/.config`, subcarpeta `snailxr`), junto a `server_id`: modo 0600, escritura atómica,
  con versión, máximo 16 entradas (`client_id`, secreto, nombre). Un fichero dañado es un
  error y nunca se sobrescribe en silencio. El servidor lo relee al autenticar, así que
  `snail-server pairings list`, `pairings forget <client_id|prefijo>` y `pairings reset`
  valen con el servidor en marcha.
- Visor, en el directorio interno de la app: `snailxr_client_id` (16 bytes aleatorios) y
  `snailxr_pairings` (`server_id` → secreto y última IP, máximo 16), con escritura
  atómica. Al llenarse cualquiera de los dos ficheros sale la entrada más antigua.

#### Límites conocidos

El emparejamiento **impide que otros dispositivos de la LAN se conecten sin permiso**.
Nada más:

- **No cifra el tráfico.** Vídeo, audio, entrada y ajustes viajan en claro.
- Quien capture un emparejamiento puede probar los 10 000 códigos sin conexión, obtener
  el código y con él el secreto.
- No protege de un intermediario ni de quien suplante direcciones IP en la sesión UDP, y
  los mensajes posteriores al emparejamiento no llevan autenticación propia.
- Un PC falso que reciba un `SubmitCode` puede deducir el código de la MAC. Con él puede
  fabricar un `Paired` con una prueba válida (y hacer que el visor guarde un secreto
  suyo, incluso bajo el `server_id` verdadero) o emparejarse él con el PC verdadero
  mientras el código siga vigente. La prueba de `Paired` solo descarta a quien no se
  molesta en probar los códigos; la de `Authenticated` sí exige conocer el secreto.
- Quien insista desde la LAN tiene como mucho nueve intentos por arranque del servidor
  (del orden de un 0,1 % de acierto), pero puede dejar desactivado el emparejamiento de
  otros visores hasta que se reinicie, y provocar que el PC muestre códigos. Cada
  intento exige un código mostrado en el PC, que conviene no ignorar.
- La anti-degradación solo reconoce el destino por su `server_id` anunciado o por la
  última IP; un servidor antiguo en otra dirección y sin anuncio no se detecta.
- Los secretos se guardan sin cifrar; protegerlos es cosa de los permisos del sistema.

## Alternativas descartadas

- **Hacer de v0.5 «la intercalada»** sin subir el minor: los APKs anteriores a `df79507`
  seguirían corrompiendo frames sin avisar.
- **Desactivar el FEC por completo** hasta el próximo major: se pierde la mejora de FEC intercalado
  aunque ambos lados la entiendan.
- **Ajustes por JSON en un canal aparte**: añade un parser al camino de control y
  rompe la regla de mensajes binarios acotados.

## Validación

- Matriz en `cargo test`: cliente {0.5, 0.6} × servidor {0.5 exacto (simulado), 0.6}
  para los handshakes de tracking y de vídeo.
- Emparejamiento: `crates/snail-pairing/tests/roundtrip.rs` (emparejar, autenticar,
  código erróneo, bloqueo, caducidad, cliente desconocido y prueba falsa) y vectores de
  bytes en `crates/snail-protocol/tests/wire_v07.rs`.
- Vectores de bytes fijos para `ServerHello` 0.5/0.6 y `VideoShard` con FEC contiguo
  (0.5 heredado), intercalado (0.6) y sin FEC.
- En hardware: APK de `df2c70c` contra servidor nuevo y APK nuevo contra servidor de
  `df79507`, ambos sin frames corruptos (contador `fec_parity_ignored` visible).
