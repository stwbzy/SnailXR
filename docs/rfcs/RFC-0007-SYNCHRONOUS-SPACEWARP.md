# RFC-0007: Spacewarp síncrono (SSW), campo de movimiento v0.8, modos y ajustes

Estado: propuesto, 2026-11-19. Implementación: tipos y codec en PR-1 (`snail-ssw`),
mensajes v0.8 en PR-2, uso en PR-6 en adelante.
Plan interno: `SSW_SYNCHRONOUS_SPACEWARP_PLAN.md`.
Decisión de arquitectura: [ADR-0011](../decisions/ADR-0011-SSW-PC-ESTIMATION-HEADSET-SYNTHESIS.md).

## Motivación

Hoy, cuando falta un frame real (porque el juego no llega o porque el frame llegó tarde o
se perdió en la Wi-Fi), el visor repite el último con su `render_pose`. El runtime OpenXR
corrige el giro de cabeza, pero todo lo que se mueve en la escena da saltos. Queremos
sintetizar ese frame en el visor a partir del último frame y de un **campo de movimiento**
que calcula el PC. Este RFC fija:

1. qué significa el campo (semántica y unidades);
2. sus bytes en el protocolo (v0.8, compatible con 0.5–0.7);
3. los modos, las claves de ajuste y las reglas de cuándo se sintetiza.

## 1. Semántica del campo de movimiento

- El campo de un frame N describe el movimiento **de escena** entre el frame anterior
  enviado (`prev_frame_id`) y N, **con la cabeza ya compensada**. Antes de estimar, el
  PC deforma el frame anterior a la orientación de `render_pose(N)` con una homografía de
  rotación por ojo (flag `HEAD_COMPENSATED`, obligatorio en v1).
- Una rejilla por ojo de `grid_w × grid_h` bloques de `block_px × block_px` píxeles de
  la **resolución codificada por ojo** (la mitad izquierda o derecha del SBS). Los
  bloques del borde derecho e inferior pueden cubrir menos píxeles:
  `grid_w = ceil(eye_width / block_px)`.
- Vector `mv = (dx, dy)` en píxeles, +x a la derecha y +y hacia abajo. El contenido que
  en el frame anterior compensado estaba en `p`, en N está en `p + mv`. La magnitud es
  **por intervalo de fuente**: `source_interval_ns = render_pose_time(N) −
  render_pose_time(prev)`, en el reloj del visor.
- Confianza por bloque, 2 bits: `0` = no fiable (el visor usa mv = 0), `1` baja,
  `2` media, `3` alta. En un bloque **estático** (`mv = 0`), `3` significa además que
  tiene detalle nítido (texto) y los demás llegan a `2` como mucho (SSW-14). El visor deja
  en su sitio los bloques estáticos de confianza ≥ 2, y también los que no tienen movimiento
  fiable y tocan por un lado a uno de confianza 3.
- La síntesis extrapola: `sintético(p + r·mv) = N(p)`, con
  `r = (t_display − render_pose_time(N)) / source_interval_ns`. Si `r > 1` (el frame
  siguiente llega tarde) se usa `1 + H·(1 − e^(−(r−1)/H))` con `H = 0,5`, y entre 250 y
  500 ms de antigüedad vuelve suavemente a 0 (SSW-10).

## 2. Protocolo v0.8

`PROTOCOL_MINOR = 8`; nueva constante `SSW_MINOR = 8`. Nuevo bit de capacidad
**`SSW_V1 = 1 << 9`**, negociado por intersección como los demás. Siguiendo la regla
general de RFC-0006, un mensaje nuevo solo se envía si `negotiated ≥ 8` **y** se negoció
`SSW_V1`. Un receptor que no lo cumpla **descarta** el mensaje, lo cuenta y no se
desconecta.

| Tag | Mensaje | Sentido | Canal | Capacidad |
|---:|---|---|---|---|
| 29 | `MotionFieldChunk` | P→Q | UDP | `SSW_V1` |
| 30 | `SswTelemetry` | Q→P | UDP | `SSW_V1` |

v0.8 no cambia la interpretación de ningún byte existente.

### 2.1 `MotionFieldChunk` (tag 29)

Un campo se reparte en `chunk_count` datagramas. Cada uno se describe a sí mismo para que
se pueda ensamblar en cualquier orden. Cabecera fija de **36 bytes**, little-endian como
el resto del protocolo:

| Offset | Tamaño | Campo | Regla |
|---:|---:|---|---|
| 0 | 8 | `frame_id u64` | el `FrameId` del vídeo al que acompaña |
| 8 | 8 | `prev_frame_id u64` | `< frame_id` |
| 16 | 4 | `config_revision u32` | igual que en `FrameMetadata` de N |
| 20 | 4 | `source_interval_ns u32` | `1 000 000 ..= 250 000 000` (1–250 ms; 100 ms hasta SSW-12) |
| 24 | 1 | `eyes u8` | `2` (SBS); `1` reservado |
| 25 | 1 | `grid_w u8` | `1..=160` |
| 26 | 1 | `grid_h u8` | `1..=160` |
| 27 | 1 | `block_px u8` | `8`, `16` o `32` |
| 28 | 1 | `quant u8` | subdivisiones por píxel: `1`, `2` o `4` |
| 29 | 1 | `flags u8` | bit0 `HEAD_COMPENSATED` (obligatorio), bit1 `SCENE_CUT`, bit2 `HAS_DEPTH` (desde v0.28, §2.3; antes debe ser 0), bit3 `HAS_HANDS` (desde v0.29, §2.4; exige `HAS_DEPTH`), bit4 `HAS_PANELS` (desde v0.31, §2.5; exige `HAS_HANDS`) |
| 30 | 1 | `encoding u8` | `0` crudo, `1` delta + zero-run v1 |
| 31 | 1 | `chunk_index u8` | `< chunk_count` |
| 32 | 1 | `chunk_count u8` | `1..=48` |
| 33 | 1 | reservado | 0 |
| 34 | 2 | `payload_total u16` | bytes comprimidos totales de todos los chunks |

Detrás va el trozo de payload. Todos los chunks salvo el último llevan exactamente
`MOTION_CHUNK_BYTES = 1 420 − 32 − 36 = 1 352` bytes, y el último lleva el resto. Así,
`chunk_count = ceil(payload_total / 1 352)`, y el receptor valida tamaños como en
`VideoShard`. Los 36 bytes de cabecera tienen que coincidir en todos los chunks de un
mismo `frame_id`. Si no coinciden, se descarta el campo entero.

**Payload descomprimido** (orden fijo), con `B = eyes · grid_w · grid_h`:

1. `B` pares `(dx i8, dy i8)`, en unidades de `1/quant` px, ojo izquierdo primero y
   después filas de arriba abajo y bloques de izquierda a derecha. El rango es
   `−128..=127`; con `quant = 2` da ±63,5 px.
2. `ceil(B / 4)` bytes de confianza, 2 bits por bloque, en el mismo orden y empezando por
   los bits bajos.

Su tamaño tiene que ser **exactamente** `2B + ceil(B/4)`, y como máximo
`MAX_MOTION_FIELD_DECODED = 65 536`. Con 1 280×1 440 por ojo y bloques de 16 son
32 400 bytes. Con 1 832×1 920, 62 100.

**`encoding = 1` (delta + zero-run v1)**, sin dependencias:

- *Delta:* sobre la sección de vectores, cada componente se sustituye por su diferencia
  (resta con wrap en `i8`) con la misma componente del bloque de la izquierda. El primer
  bloque de cada fila es literal. En la sección de confianza, cada byte empaquetado se
  sustituye por su diferencia (wrap en `u8`) con el byte anterior, y el primero es literal.
  Sin esto, una escena uniforme con confianza alta (bytes `0xFF`) no se comprimiría: con
  1 280×1 440 serían ~3,6 KB en vez de menos de 1 KB. Referencia: `snail-ssw::codec` (PR-1).
- *Zero-run:* tokens sobre la secuencia de bytes resultante. Un token `t` de `0x00` a
  `0x7F` significa que siguen `t+1` bytes literales. Un token de `0x80` a `0xFF` significa
  `(t & 0x7F) + 1` ceros.
- El decodificador rechaza el payload si se sale de `MAX_MOTION_FIELD_DECODED`, si un
  literal se pasa del final o si el tamaño final no es exacto.

**Presupuesto:** el emisor nunca supera `chunk_count = 48` (64 896 bytes de payload).
Un campo crudo (`encoding = 0`) solo puede pasar de esa cifra muy cerca del límite
decodificado de 65 536 bytes. En ese caso el emisor usa `encoding = 1` o `block_px = 32`,
y el receptor rechaza cualquier `chunk_count` mayor que 48. Si el campo comprimido no cabe en el presupuesto de
bitrate (ajuste 16), pasa a `block_px = 32` y, si sigue sin caber, no envía campo para ese
frame. Así perder o no enviar un campo nunca afecta al vídeo.

**Sin paridad en v1:** si se pierde un chunk, el visor repite con ATW (lo de hoy) y lo
cuenta. Si la telemetría muestra pérdidas relevantes, se podrá añadir el FEC intercalado
de `VideoShard` con un bit de capacidad nuevo.

**Tiempo:** el campo de N puede llegar después que el vídeo de N. El visor solo lo
necesita para el siguiente refresco tras presentar N. Los que llegan tarde se cuentan
(`late_field`) y se descartan.

### 2.2 `SswTelemetry` (tag 30)

Contadores acumulados del visor, enviados a 1 Hz, todos `u32` saturados salvo los marcados.
Tamaño fijo de **48 bytes**:

`synth_frames`, `real_frames`, `skip_no_field`, `skip_scene_cut`, `skip_revision`,
`skip_ratio`, `skip_prev_mismatch`, `late_field`, `chunks_rejected`,
`warp_gpu_us_p50`, `warp_gpu_us_p95`, `field_lead_us_p50` (`i32`, puede ser negativo).

### 2.3 Profundidad (v0.28, `SSW_DEPTH_V1 = 1 << 31`)

Con `HAS_DEPTH`, el PC recoloca el frame anterior con el giro **y** la traslación de la
cabeza, y los vectores solo llevan lo que esa paralaje no explica. El visor suma en cada
refresco la paralaje de su **pose real**: lo que en N se ve en la dirección `d`, a
profundidad inversa `w`, pasa a verse en `d − t·w`. No se multiplica por `r`.

`t` es lo que avanzó el ojo **desde el primer refresco que mostró N**, en los ejes de N, y no
desde la pose con la que se dibujó: los frames reales se enseñan con el error de predicción que
tuvieran, y si los sintéticos lo corrigieran la imagen temblaría entre unos y otros.

Detrás de la sección de confianza, en el mismo payload:

1. Un byte por bloque de **32 px** (`ceil(grid / (32 / block_px))` por lado, ojo izquierdo
   primero, por filas): nivel `0..=127`, con `w = 4 · nivel / 127` en 1/m. Va siempre como
   diferencia (wrap en `u8`) con su predicción a partir de los niveles `a` (izquierda),
   `b` (arriba) y `c` (arriba a la izquierda): `min(a,b)` si `c ≥ max(a,b)`, `max(a,b)` si
   `c ≤ min(a,b)`, y si no `a + b − c`. En la primera fila, `a`; en la primera columna, `b`;
   el primero, 0.
2. `ceil(B / 8)` bytes, un bit por bloque de vector empezando por los bajos: el bloque **va
   con la cabeza** (cuerpo del jugador, HUD), no lleva paralaje y su vector es su movimiento
   entero.

El zero-run cubre todo junto. Se rechaza un nivel > 127 o un relleno distinto de 0. El límite
de 65 536 bytes se aplica solo a la sección de movimiento. La profundidad cuenta en el
presupuesto y nunca se quita para que quepa: sin ella los vectores no significan lo mismo.

### 2.4 Manos (v0.29, `SSW_HANDS_V1 = 1 << 32`)

Con `HAS_HANDS`, el campo dice qué bloques son de cada mano del avatar y cómo sigue cada una
a su mando. El visor no usa los vectores de esos bloques: en cada refresco calcula otros con la
**pose real** (`grip`) de los mandos. Detrás de la sección de profundidad, en el mismo payload:

1. Un byte: `lag`, los milisegundos que la mano dibujada va por detrás del mando.
2. Por mano (izquierda, derecha), 15 `f32` little-endian: profundidad inversa (1/m), brazo
   (punto de giro x, y, z desde el grip, en metros y en los ejes del espacio de tracking, y
   alcance de más), desplazamiento sin explicar por intervalo (x, y), sus cuatro variaciones por
   píxel (giro, tamaño y dos de inclinación) y dónde ve cada ojo el grip (x, y). Los píxeles son
   codificados sin foveación. Todo ceros: no hay esa mano.
3. `ceil(B / 8)` bytes, un bit por bloque de vector empezando por los bajos: es de una mano.
4. Otros `ceil(B / 8)`: es de la derecha.

El visor guarda las poses de los mandos que envía al PC. La mano parte de la de
`render_pose_time de N − lag`, con la que se dibujó, y va a la de `r` intervalos
después: donde la pondría un frame dibujado para este refresco. En el primer refresco no se
mueve nada, y como N tarda en llegar, las dos poses ya están medidas, no predichas. Lo que avanzó
el mando va entero y solo lo que no explica se multiplica por `r`. Si un mando no está localizado,
sus bloques usan los vectores del campo.

La profundidad de §2.3 lleva, en los bloques de las manos, la del fondo; la de la mano va en 2.
Se rechaza un número no finito o fuera de rango, un bloque de una mano que no está o un relleno
distinto de 0.

### 2.5 Paneles (v0.31, `SSW_PANELS_V1 = 1 << 35`)

Un menú es una tabla plana: se mueve de una pieza, aunque la mayoría de sus bloques sean fondo
oscuro sin nada que reconocer. Con `HAS_PANELS`, el campo dice qué bloques son de cada panel y
cómo se mueve entero, y el visor no usa los vectores de esos bloques. Detrás de las manos (que
van aunque no haya ninguna), hasta cuatro paneles, contando los de los dos ojos:

1. Por panel, 18 `f32` little-endian: su movimiento propio por intervalo, lo que no explica la
   cabeza, como transformación proyectiva de píxeles codificados sin foveación (8 coeficientes
   y centro x, y); su plano (3 valores `n` con `n · p = 1` en metros y ejes de la cabeza); el
   brazo de §2.4; y la mano que lo lleva (0 ninguna, 1 izquierda, 2 derecha). Todo ceros: no hay.
2. Tres mapas de `ceil(B / 8)` bytes, del bit bajo al alto: panel del bloque más uno, o 0.

El panel que lleva una mano va con el mando, como en §2.4, con la profundidad de su plano en cada
bloque. El que no lleva ninguna sigue `r` veces su movimiento propio. Se rechaza lo mismo que en
§2.4, y un bloque que sea de una mano y de un panel.

## 3. Ajustes (registro de RFC-0006, IDs nuevos estables)

| ID | Ajuste | Tipo | Opciones / unidad | Aplicación | Defecto |
|---:|---|---|---|---|---|
| 15 | SSW mode | Enum | 0 off, 1 auto, 2 locked half, 3 adaptive | Live | 1 auto (0 off hasta PR-8) |
| 16 | SSW motion budget | U32 | kbps, 250–8 000, paso 250 | Live | 2 000 |
| 17 | SSW estimator | Enum | 0 PC, 1 visor (reservado, PR-12) | Live | 0 PC |

Un servidor que no haya negociado `SSW_V1` no los incluye en el snapshot. El visor los
oculta en el menú si no aparecen.

## 4. Modos

| Modo | PC (`snail-vrclient`) | Visor |
|---|---|---|
| `off` | Como hoy. No calcula ni envía campo. | Repite con ATW. |
| `auto` | El juego va a frecuencia completa. Calcula y envía campo. | Sintetiza **solo** si en ese refresco no hay frame real nuevo. |
| `locked_half` | `WaitGetPoses` se limita a display/2 y predice la pose para el refresco en que se mostrará el frame real. | Alterna real y sintético (r = 0,5). |
| `adaptive` | Pasa a `locked_half` según el arbitraje con Auto-DRS (§5) y vuelve con histéresis. | Igual que el modo activo. |

### 4.1 Reglas de síntesis en el visor (las implementa `snail-ssw`, PR-1)

Sintetiza para el refresco con `predicted_display_time = t` solo si se cumple **todo**:

1. No hay un frame real nuevo listo para este refresco.
2. Existe un campo completo para el último frame presentado N y su `prev_frame_id` es el
   frame real presentado antes de N.
3. Ni `SCENE_CUT`, ni keyframe/IDR en N, ni `FrameFlags::CONFIG_CHANGED`.
4. `config_revision` y `reference_space_generation` de N siguen vigentes.
5. `r > 0` y N lleva menos de 500 ms en pantalla.

Si fallan solo los vectores (2, `SCENE_CUT` o el tiempo de 5) y el campo trae `HAS_DEPTH`, sintetiza
igual con `r = 0`: el mundo quieto sigue a la cabeza con la profundidad de N, sin límite de tiempo.
Si no, repite N con ATW y suma el contador `skip_*` correspondiente.

La extrapolación es lineal hasta `min(source_interval, 28 ms)` y después se frena en 1,5 veces ese
tiempo: con frames de 100 ms, un movimiento no se prolonga más de 42 ms.

**Frames tardíos.** Un juego que se retrasa entrega todos sus frames después de su
`target_display_time`. Un frame nuevo del juego se envía hasta 300 ms después de esa hora
(`MAX_LATE_FRAME_SEND_NS`) y el visor lo decodifica y lo muestra hasta 400 ms después
(`MAX_LATE_FRAME_SHOW_NS`): sigue siendo más nuevo que el que está en pantalla, y tirarlo rompe la
cadena de referencias, cuesta un IDR y deja sin campo al siguiente. Un visor anterior a esta regla
lo descarta, como antes. Una repetición de los mismos ojos no se envía tarde.
Varios refrescos seguidos se pueden sintetizar, por ejemplo con 1/3 de la frecuencia. La
extrapolación es una función continua del tiempo: nunca hay un salto por cruzar `r = 1`.

## 5. Arbitraje con Auto-DRS (decidido)

Escalera de carga para `adaptive`, una medida por ventana de DRS (`render_work_ns`, que ya
mide `state.rs`):

1. Sobrecarga → DRS baja a pasos hasta **800 ‰**.
2. Sigue sobrecargado a 800 ‰ → **`locked_half`** (DRS se queda en 800 ‰ y sube si hay
   margen al doble de presupuesto).
3. Sigue sobrecargado en `locked_half` → DRS baja de 800 ‰ hasta el suelo configurado.

Vuelta (histéresis): primero DRS sube hasta 1 000 ‰ dentro de `locked_half`. Se sale de
`locked_half` cuando el trabajo de render medido en `locked_half` es < 70 % del
presupuesto de frecuencia **completa** durante 5 s. Los frames de carga de mundo (huecos de
más de 150 ms) no cuentan. Es un umbral absoluto y no un múltiplo del presupuesto (SSW-11):
una GPU saturada da frames de 40–100 ms y esos tienen que contar.

## 6. Compatibilidad

- Cliente 0.8 con servidor ≤ 0.7: no hay `SSW_V1`; el visor nunca sintetiza con campo y
  sigue repitiendo con ATW. El menú no muestra los ajustes 15–17.
- Cliente ≤ 0.7 con servidor 0.8: el servidor no calcula ni envía campos para esa sesión.
- PR-2 añade vectores de bytes fijos para los tags 29 y 30, casos de rechazo (cabecera
  incoherente entre chunks, tamaños, flags reservados, desbordes del zero-run) y la
  matriz cliente×servidor 0.5–0.8.
