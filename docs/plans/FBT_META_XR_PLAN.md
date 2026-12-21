# FBT estimado con el body tracking de Meta (componente XR)

Fecha: 2026-12-17. Worktree `~/Documentos/SnailXR_metafbt2`, rama
`docs/fbt-meta-body-v2`, creada desde `origin/main` 5a19e5a (con el rediseño
visionOS).
Estado: plan aprobado el 2026-12-17; se empieza por MF-1 sin visor. Todo en local: commits locales, sin push ni
PR hasta que se pida (no quedan minutos de GitHub Actions este mes).

Este plan empieza de cero. El intento anterior (rama `feat/fbt-meta-body`,
draft #190) partía de un `main` sin el rediseño visionOS. No se aprovecha su
código. Solo sirve para consultar detalles de la API.

## Objetivo

El Quest calcula el cuerpo con el componente de body tracking de Meta
(OpenXR: `XR_FB_body_tracking`, `XR_META_body_tracking_full_body`,
`XR_META_body_tracking_fidelity` y `XR_META_body_tracking_calibration`).
SnailXR lo convierte en los trackers virtuales que ve el juego (3, 6 u 8), por
el mismo camino que el FBT estimado propio, SlimeVR y Standable.

## Punto de partida (main 5a19e5a)

| Pieza | Estado hoy |
|---|---|
| Fuentes de cuerpo | Ajuste 38 `body_source`: `off`, `estimated`, `slimevr` y `standable`. `BodySourceGate` deja escribir solo a la fuente activa (`apps/snail-server/src/body_source.rs`) |
| Salida al juego | Bloque Canal A v3 → `snail-vrclient` (no hace falta tocarlo) |
| Protocolo | v0.22. Capacidades hasta `1 << 25`, mensajes hasta el tag 50 y ajustes hasta el 44 |
| Ejemplo a seguir | Manos ópticas: `XR_EXT_hand_tracking` en `snail-openxr-client/src/android.rs`, `HandTrackingPacket` (tag 49) sin garantía de entrega, y el servidor lo publica en Canal A v4 |
| OpenXR en Rust | `openxr` 0.21.1 tiene `fb_body_tracking`, `meta_body_tracking_full_body` y `meta_body_tracking_calibration` en `ExtensionSet`, pero ningún envoltorio. `openxr-sys` 0.13.1 trae los tipos, pero no `XR_META_body_tracking_fidelity` |
| T-pose automática VRChat | `auto_tpose.rs`, construida desde `BodyEstimator::t_pose()` |
| Menú Quest | Arpa → sección Tracking (`arpa/rows.rs::tracking_pages`), tarjeta Tracking (`tracking_face.rs`) con 4 opciones de fuente |
| Permisos Android | Solo `RECORD_AUDIO` se pide en ejecución (`SnailActivity.java`) |

## Decisiones (tomadas el 2026-12-17)

| # | Decisión |
|---|---|
| D1 | Meta es una **fuente nueva**: 5.º valor del ajuste 38, chip «Meta». Quien usa «Estimado» no nota nada |
| D2 | **Supervisor por tracker en el servidor** (ver abajo), basado en el supervisor de FBT-E del fork `stwbzy/WiVRn` (`server/driver/fbt_supervisor.*`). Un tracker con una pose anómala se sustituye por la última pose correcta de ese mismo tracker; los demás siguen en vivo. **No** se cambia solo al estimador propio |
| D3 | Fidelidad alta (IOBT) activada por defecto donde exista, con interruptor |
| D4 | Si `body_height_cm` (ajuste 25) está puesto, se envía a Meta; con 0 la calcula Meta |

Si Meta no está disponible del todo (APK antiguo, sin soporte, permiso
denegado), la opción «Meta» sale desactivada en el menú con el motivo; no hay
cambio automático de fuente.

## Diseño

```text
Quest  xrLocateBodyJointsFB(tiempo y espacio de la pose de cabeza)
  └─► BodyJoints (tag 51, sin garantía de entrega, ~17 articulaciones)
        └─► snail-server receiver ─► MetaBodyService ─► snail-body::meta (mapeo)
              └─► BodySourceGate(Meta) ─► Canal A v3 ─► snail-vrclient (sin cambios)
```

- El Quest solo crea el `XrBodyTrackerFB` mientras la fuente activa es Meta.
  Al salir de esa fuente lo destruye, para no gastar batería, cámaras ni red.
- Las poses van en el mismo espacio de referencia y con la misma
  `reference_space_generation` que la cabeza, como hacen las manos. Así, el
  recentrado y la transformación al PC funcionan igual que para los mandos.
- El mapeo se hace en el servidor (`snail-body::meta`). Es Rust puro y se
  puede probar en el PC, grabar y reproducir en `labs/body-lab`, y ajustar
  sin reinstalar el APK.

### Articulaciones enviadas (`FULL_BODY_META`, 84 en total)

`HIPS`, `SPINE_MIDDLE`, `CHEST`, `NECK`, `HEAD`, `LEFT/RIGHT_ARM_UPPER`,
`LEFT/RIGHT_ARM_LOWER`, `LEFT/RIGHT_UPPER_LEG`, `LEFT/RIGHT_LOWER_LEG`,
`LEFT/RIGHT_FOOT_ANKLE` y `LEFT/RIGHT_FOOT_BALL`, en total 17.
`snail-protocol` no depende de `openxr-sys`, así que `MetaBodyJoint::openxr_index`
lleva los índices escritos; en MF-2 un test los compara con las constantes de
`openxr-sys`.

Formato por articulación: posición en 3 × f32, rotación en «smallest-three» de
4 bytes y un byte de flags (posición válida, rotación válida, rastreada).
La cabecera lleva secuencia, `pose_time`, generación del espacio, confianza
(u8), `skeleton_changed_count`, fidelidad y estado de calibración. Son unos
330 B por paquete, unos 30 KB/s a 90 Hz.

Fijado en MF-1: cabecera de 25 B (incluye un byte de flags con `isActive`),
17 B por articulación, 314 B de carga útil más los 32 de la envoltura. La
rotación usa 2 bits de índice y 3 × 10 bits, con un error máximo medido de
0,2°. `BodySkeleton` ocupa 280 B.

### Mapeo a trackers

| Tracker | Origen | Notas |
|---|---|---|
| Cintura | `HIPS` | |
| Pecho | `CHEST` | Con 6 y 8 trackers |
| Pies | `FOOT_ANKLE`, orientados con `FOOT_BALL` | La punta del pie sale de ankle → ball |
| Rodillas | `LOWER_LEG` (inicio de la espinilla) | Con 6 y 8 |
| Codos | `ARM_LOWER` | Solo con 8 |

- Los ejes locales de Meta no coinciden con los que esperan nuestros trackers
  (`snail-vrclient`, render model Vive). La corrección de cada tracker sale
  del esqueleto en reposo (ver «Fijado en MF-3»), se comprueba en tests con un
  esqueleto sintético y luego en VRChat.
- Después del mapeo, cada tracker pasa por su supervisor (D2).

### Supervisor por tracker (D2)

Se porta a Rust, en `crates/snail-body/src/supervisor.rs`, la máquina de
estados de `fbt_supervisor` de FBT-E. Es Rust puro, una instancia por
tracker (cintura, pecho, pies, rodillas y codos) y sin reloj propio: recibe
el tiempo de la muestra.

```text
warming_up ── muestra válida ──▶ tracking
tracking ── anómala/sin datos ─▶ holding ── hard loss ─▶ lost
lost ── muestra válida ────────▶ recovering ── N válidas ──▶ tracking
```

Se toma tal cual de FBT-E:

- Validación de cada muestra: flags coherentes, valores finitos, norma del
  cuaternión (tolerancia 0,1), confianza mínima y orden de los tiempos (se
  descartan muestras repetidas o anteriores).
- Velocidad aparente a partir de poses seguidas (Meta no da velocidades):
  si la posición o la rotación saltan más de lo posible (8 m/s, 20 rad/s en
  «Equilibrado»), la muestra es anómala.
- Un hueco sin paquetes también cuenta como pérdida (detección al llegar el
  siguiente paquete y con `tick`).
- Tras una pérdida larga hacen falta N muestras válidas seguidas para volver,
  y la vuelta se acepta en el sitio nuevo (Meta puede recolocar una pierna).
- Suavizado exponencial adaptativo (más rápido con movimiento, más lento con
  poca confianza), `reconfigure` sin perder el estado y contadores por motivo.
- Perfiles de FBT-E: Estable, Equilibrado (por defecto) y Rápido.

Cambios respecto a FBT-E, por lo que pidió el usuario:

- **Sustitución en vez de invalidación.** FBT-E deja de publicar la
  articulación cuando se acaba el `hold`. Aquí el tracker sigue publicando la
  **última pose correcta** con el flag `HELD`, mientras dure la anomalía,
  porque VRChat pierde la calibración si un tracker desaparece.
- **Vuelta sin salto.** Al recuperar, el tracker va de la pose retenida a la
  nueva en unos 150 ms, en lugar de saltar.
- **Comprobación de esqueleto por tracker** (añadida, desactivable): un
  tracker también es anómalo si queda a una distancia imposible de la
  cintura (más de 1,25 × la longitud de esa cadena según el esqueleto de
  Meta) o si un pie o una rodilla atraviesa el suelo más de 5 cm. Si la que
  falla es la cintura, solo se usan las comprobaciones de FBT-E.
- La confianza de Meta es del cuerpo entero (`XrBodyJointLocationsFB`), no por
  articulación: se combina con los flags de validez y seguimiento de cada
  articulación.

La pose retenida queda fija en el mundo, como pidió el usuario. Riesgo: si un
pie queda retenido mucho tiempo mientras se anda, se queda atrás. Se mira en
MF-7. Alternativa preparada: retenerlo relativo a la cintura.

Licencia: FBT-E está en un fork GPL-3.0 (WiVRn) y SnailXR es MIT/Apache. El
usuario confirmó el 2026-12-17 que el supervisor es obra suya, así que se porta
directamente.

### T-pose automática y calibración

- `auto_tpose.rs` deja de depender del estimador: recibe un proveedor de
  T-pose. Con Meta, la T-pose se construye con las longitudes de
  `xrGetBodySkeletonFB`, que el Quest envía en un paquete aparte solo cuando
  cambia `skeleton_changed_count`, o se calcula con las últimas
  articulaciones recibidas si eso basta.
- La acción «Calibrar» con Meta llama a `xrResetBodyTrackingCalibrationMETA`
  y, si hay altura (D4), a `xrSuggestBodyTrackingCalibrationOverrideMETA`. Las
  órdenes viajan dentro de `BodyCommand` (tag 35) como acciones nuevas, sin
  mensaje propio.
- Con Meta no se usa el gesto de calibración (gatillos + grips).

### Permiso y manifest

- `uses-permission com.oculus.permission.BODY_TRACKING` y
  `uses-feature com.oculus.software.body_tracking required="false"`.
- Si en MF-0 resulta que es un permiso de ejecución, se pide desde
  `SnailActivity` la primera vez que se elige Meta, igual que el micrófono,
  nunca al arrancar.

### Fijado en MF-2

- El permiso se declara con los dos nombres (`com.oculus.permission.BODY_TRACKING`
  y `horizonos.permission.BODY_TRACKING`) y se pide en tiempo de ejecución la
  primera vez que el PC elige Meta (`SnailActivity.requestBodyTrackingPermission`,
  llamado desde Rust por JNI). Mientras no está concedido, se comprueba una vez
  por segundo y el tracker no se crea. MF-0 dirá si hace falta pedirlo o si
  basta con el manifest.
- `XR_META_body_tracking_fidelity` no está en `openxr-sys` 0.13.1 y se declara
  a mano con valores de la cabecera de Meta que hay que **verificar en MF-0**:
  `XR_TYPE_BODY_TRACKING_FIDELITY_STATUS_META` = 1000284001, `LOW` = 1,
  `HIGH` = 2 y `xrRequestBodyTrackingFidelityMETA(XrBodyTrackerFB, i32)`.
- La lista de 17 articulaciones y los flags viven en `snail-core`
  (`MetaBodyJoint`), porque el cliente OpenXR no depende del protocolo; el
  protocolo los reexporta.
- El Quest anuncia `META_BODY_V1` solo si el runtime tiene
  `XR_FB_body_tracking` y `XR_META_body_tracking_full_body`.
- `BodySkeleton` se reenvía en cada sesión nueva; `BodyJoints` se congela,
  igual que los mandos, con el visor quitado o en modo escritorio.
- Una creación fallida del tracker no se reintenta hasta que la petición se
  apaga y se vuelve a encender (cambio de fuente o permiso concedido).

### Fijado en MF-3

- **Ejes sin constantes.** `MetaSkeleton::from_rest_pose` deduce la rotación de
  cada tracker a partir del esqueleto en reposo (`BodySkeleton`): las posiciones
  de esa T-pose dicen dónde está arriba y delante, sean cuales sean los ejes
  locales de Meta. Supone que la pose de reposo es una T-pose con los mismos
  ejes por articulación que las poses en vivo: se **verifica en MF-0**. Sin
  esqueleto no hay trackers.
- Las rodillas giran con `UPPER_LEG` y los codos con `ARM_UPPER`, como en el
  estimador propio; la posición sigue siendo la de `LOWER_LEG` y `ARM_LOWER`.
- El `hold` de FBT-E ya no corta la publicación. Separa un fallo breve
  (`held`) de uno que merece aviso (`stale`), y solo la vuelta de un fallo
  largo hace la transición de 150 ms; uno breve vuelve enseguida.
- La velocidad aparente se mide entre muestras aceptadas sin suavizar. FBT-E
  medía desde la pose suavizada, y su retraso hacía parecer más rápido un
  movimiento rápido normal.
- Una articulación inferida (sin flag de seguimiento) pesa menos en el
  suavizado, pero no se rechaza: con los mandos en la mano las piernas casi
  nunca están «rastreadas».
- Si los **dos** pies quedan bajo el suelo, el que está mal es el suelo y esa
  comprobación se ignora; si no, las piernas se quedarían congeladas.
- `tick` da 35 ms de margen antes de marcar `held`, para que no parpadee entre
  paquetes.
- Con el supervisor en `off` sale la pose cruda; una pose inválida hace
  desaparecer ese tracker, porque nada la sustituye.
- Los trackers retenidos no caducan solos. MF-4 tiene que llamar a `reset` al
  acabar la sesión o cambiar el espacio de referencia, y decidir qué pasa con
  el visor quitado.

### Preparado para MF-0

- `debug=meta_body` en `files/snailxr_settings.conf` enciende el tracker sin
  que el PC lo pida y graba todo en `files/meta_body_probe.txt`. Lo que llega
  al PC no cambia.
- `gradle assembleDebug -PrustRelease -PsideBySide` compila «SnailXR prueba»
  (`io.github.stwbzy.snailxr.prueba`), que convive con la app instalada.
- `cargo run -p snail-body --example meta_probe -- <grabación>` da fidelidad,
  confianza, temblor, largo de los huesos, error de los ejes y lo que
  rechaza el supervisor. El log lleva el coste de `xrLocateBodyJointsFB`.
- Visto al instalar en un Quest 3S: `com.oculus.permission.BODY_TRACKING` queda
  concedido sin preguntar. `horizonos.permission.BODY_TRACKING`, no.

### Resultados de MF-0 (2026-12-17, Quest 3S, mandos en la mano)

197 s, 14 183 muestras a 72 Hz, casi siempre sentado:

- Las piernas están siempre, siempre inferidas. Torso y brazos, medidos en el
  96–100 % de las muestras. Temblor p95: 2,5–5,3 mm en piernas y 1,7–3,1 mm arriba.
- La calibración pasa a válida sola a los 21,5 s.
- `xrLocateBodyJointsFB`: 46–60 µs de media, 464 µs de máximo, sin fallos.
  Estado térmico 0.
- El supervisor rechazó entre 5 y 30 muestras de ~14 149 por tracker.
- Error de ejes: cintura 4,9°, rodillas 3,5°, pies 2°. **Pecho: 21,8°
  constantes**, por revisar.
- La fidelidad se leía siempre «desconocida»: el tipo de estructura estaba mal
  (`1000284001`; en el `openxr.h` de Khronos es `1000284000`). Corregido, sin
  comprobar en el visor.
- El esqueleto de reposo cambia más de 100 veces, casi todas en los primeros
  75 s: el visor debe limitar sus envíos.
- **Sin probar:** andar, patadas, de rodillas y tumbado.

### Fijado en MF-4

- `meta_body.rs` del servidor convierte, supervisa y decide; `body.rs` publica
  por la misma puerta que el estimador.
- Cada cuerpo usa la hora en PC de la muestra de cabeza con la que se localizó.
  Los de otra generación del espacio de referencia se ignoran.
- Sin datos: 35 ms de gracia, después se retiene cada tracker, y a los 2 s
  desaparecen. Con el supervisor apagado, desaparecen a los 500 ms.
- T-pose automática: sale del esqueleto de reposo de Meta, colgado de la cabeza.
- Un visor sin `META_BODY_V1` no ve los ajustes 45 y 46 ni el valor 4 del 38:
  ve la fuente y los trackers apagados.
- Pasa a MF-6: guardar los eventos de Meta en `body record`.

### MF-5 mínimo (hecho)

En Arpa, «Meta» es la quinta fuente, con una página: Fuente, Pasar a SlimeVR,
Trackers 3/6/8, Supervisor y Estado. Un PC sin la fuente Meta no la ofrece.
Faltan alta fidelidad, altura, reiniciar calibración y el chip del menú
anterior.

## Números de protocolo (fijados en MF-1)

| Cosa | Valor |
|---|---|
| Versión | v0.23 (`META_BODY_MINOR = 23`) |
| Capacidad | `META_BODY_V1 = 1 << 26`. El Quest solo la anuncia si el runtime tiene `XR_FB_body_tracking` y `XR_META_body_tracking_full_body` y el sistema dice que los soporta |
| Mensajes | `BodyJoints` = 51 (Quest → PC, sin garantía de entrega), `BodySkeleton` = 52 (Quest → PC, fiable, solo cuando cambia el esqueleto) |
| Ajustes | 38 `body_source` admite 4 = `meta` (D1). 45 `body_meta_fidelity` (bool, por defecto activado, D3). 46 `body_meta_supervisor` (`off`, `stable`, `balanced` (por defecto), `responsive`) |

MF-1 añade además, solo para sesiones v0.23:

- `BodyRequest::ResetCalibration` (5) dentro de `BodyCommand`, que exige
  `META_BODY_V1`. «Calibrar» con Meta reutiliza `BodyRequest::Calibrate`.
- `TrackerHealth::Held` (6) en `TrackingStatus` para los trackers que el
  supervisor está reteniendo, y la fuente 4 en `TrackingStatus::source`.
- `BODY_SOURCE_META_RANGE` (5 opciones). `BODY_SOURCE_RANGE` sigue en 4
  para los pares sin `META_BODY_V1`.

El códec rechaza estos valores nuevos en sesiones anteriores a v0.23, tanto
al codificar como al decodificar.

Un par antiguo nunca ve el valor 4 del ajuste 38: el servidor solo lo ofrece
si el Quest anuncia `META_BODY_V1`. Otras ramas locales en curso (por ejemplo
#190 y las de calidad nativa) también pueden usar 23/51/45: hay que revisarlo
antes de fijar los números.

## Menú

**Arpa → Tracking, fuente Meta** (máximo 5 filas por página, como hoy):

| Página | Filas |
|---|---|
| Fuente | Fuente · Cambiar solo a SlimeVR · Trackers 3/6/8 · Alta fidelidad · Estado (Meta activo, trackers retenidos o motivo si no hay Meta) |
| Calibrar | Calibrar · Altura · Reiniciar calibración · Supervisor |

Las páginas de proporciones, suelo, pies, suavizado y paso no aparecen con
Meta.

**Tarjeta Tracking** (`tracking_face.rs`): un 5.º chip «Meta». Si no cabe en
una fila con el estilo visionOS, se usan dos filas de chips. Se respeta lo
que ya está aprobado del rediseño (materia líquida, muelles). La disposición
se valida con el usuario antes de pintarla.

Los textos nuevos van en todos los idiomas del menú. El aviso de «Meta no
disponible» reutiliza el mecanismo `notice` de `tracking.rs`.

## Etapas (un commit local por etapa)

| Etapa | Contenido | Se da por buena si |
|---|---|---|
| MF-0 | **Visor, prueba mínima.** APK de prueba que solo crea el tracker, registra extensiones, permiso, fidelidad, confianza, coste de CPU/GPU y temperatura, con mandos en la mano y streaming activo | Hay piernas con los mandos en la mano y el coste es aceptable. **Si falla, el plan se para aquí** |
| MF-1 | Protocolo v0.23: capacidad, `BodyJoints`/`BodySkeleton`, valor 4 del ajuste 38, ajustes 45 y 46, acciones de `BodyCommand`, tests de wire y compatibilidad con pares antiguos | `cargo test -p snail-protocol` en verde y los pares v0.22 siguen funcionando |
| MF-2 | `snail-openxr-client`: módulo `body_meta.rs` con punteros a funciones cargados a mano (fidelidad declarada a mano), ciclo de vida del tracker, localización con el tiempo de la cabeza, empaquetado, permiso y manifest | Tests de empaquetado en el PC. `cargo ndk -t arm64-v8a clippy` limpio. Con otra fuente activa, nada en marcha |
| MF-3 | `snail-body::meta`: mapeo, ejes y flags, con un esqueleto sintético (de pie, sentado, tumbado, de rodillas). `snail-body::supervisor`: port de FBT-E con sustitución por la última pose correcta, perfiles y comprobación de esqueleto | Tests de mapeo por tracker y número de trackers (3/6/8). Los casos del `fbt_supervisor_test` de FBT-E traducidos, más sustitución, vuelta sin salto y esqueleto |
| MF-4 | Servidor: `MetaBodyService` como productor de `BodySourceGate`, supervisores por tracker con `tick` sin paquetes, perfil del ajuste 46, estado en `BodyStatus` (trackers retenidos), T-pose automática con un proveedor genérico | Tests de cambio de fuente, pérdida de datos, tracker anómalo retenido sin afectar a los demás, y T-pose |
| MF-5 | Menú Quest: páginas Arpa, chip en la tarjeta Tracking, aviso y textos | Tests de filas y páginas. Goldens de iconos y tarjeta actualizados |
| MF-6 | `labs/body-lab`: reproducir grabaciones de Meta (métricas de saltos y deslizamiento de pies). Documentación en `docs/` | Reproducir una grabación da lo mismo que en vivo |
| MF-7 | **Visor + VRChat.** Ejes de los trackers, «Calibrate FBT» con 3/6/8, de pie, andar, sentado, tumbado y de rodillas, comparación con el estimador propio | Aprobación del usuario |

Orden: MF-0 primero si el visor está disponible. Si no, MF-1 → MF-6 sin
visor (todo lo propio de Meta queda aislado en `body_meta.rs` y
`snail-body::meta`), y MF-0 y MF-7 al final, antes de pensar en publicar.

Comprobaciones locales en cada etapa: `cargo fmt --check` (solo en los
archivos tocados), `cargo clippy -D warnings` para el host y para Android, y
`cargo test` de los crates tocados. No se lanza CI.

## Riesgos y cosas sin confirmar (las resuelve MF-0)

- Las piernas generativas con mandos en la mano mientras la app hace
  streaming. Es la razón por la que en noviembre se descartó Meta (temblor,
  predicción). El supervisor quita saltos, pero no un temblor lento: si
  tiemblan, la fuente queda como experimental.
- Modelos: IOBT solo en Quest 3/3S; en Quest 2/Pro solo fidelidad baja.
- Si el permiso es de instalación o de ejecución, y si hace falta activar
  algo en los ajustes del sistema del visor.
- Coste de las cámaras con IOBT, junto a la decodificación y SSW.
- Si `xrLocateBodyJointsFB` acepta el tiempo predicho de la cabeza que ya
  usamos, o necesita su propio tiempo de frame.

## Ampliación tras la primera prueba en VRChat (2026-12-17)

Estado: MF-8, MF-9 y MF-10 hechos en local; falta MF-11 (visor). Aprobado por
el usuario, con «Bloquear piernas» apagado por defecto y la cadera fijada.

### A. Menú de Meta abierto: los trackers no deben desaparecer

**Causa, vista en los registros.** Al abrir el menú del sistema la sesión pasa
a `VISIBLE`. El servicio corporal de Meta solo atiende a la app con el foco,
así que `xrLocateBodyJointsFB` devuelve `ERROR_INITIALIZATION_FAILED` en cada
fotograma y el visor deja de enviar `BodyJoints`. La cabeza sigue llegando. A
los 2 s (`SILENCE_NS`) el servidor da el cuerpo por perdido, desconecta los
trackers y VRChat vuelve a su locomoción. Pasó las 3 veces que se abrió el
menú (22:57:22, 22:57:39 y 22:58:05); volvieron al recuperar el foco.

Agravante: en 2 de las 3 cambió también la generación del espacio de
referencia. `reset_meta` olvida entonces todas las poses, y la siguiente
muestra de cabeza publica un bloque vacío: otra desconexión.

**Diseño.**
1. Visor: si la localización falla y la sesión está `VISIBLE` sin foco, envía
   `BodyJoints` con el bit 1 (`paused`) y sin `active`. Si falla con el foco,
   no envía nada, como antes. El bit es nuevo en v0.23, aún sin publicar.
2. Servidor: con el menú abierto, todo el avatar queda congelado y cuelga de
   la cabeza como una pieza rígida (`snail-body::anchor`), para que el cuello
   no se estire: la sigue en los tres ejes y gira con ella a partir de 50° de
   cuello. Asentir o mirar a los lados mueve solo la cabeza. Los mandos, que
   el visor repite quietos sin el foco, van con el cuerpo. Sin límite de tiempo
   mientras el visor avise de la pausa, también con el supervisor apagado. La regla de 2 s
   queda para las pérdidas de verdad.
3. Cambio de espacio: en vez de olvidar, se recoloca la última pose con el
   movimiento de la cabeza entre los dos espacios (solo giro horizontal y
   desplazamiento en el suelo) y se retiene hasta las primeras articulaciones
   nuevas. Nunca se publica un bloque vacío por un recentrado.
4. Vuelta: transición de unos 400 ms tras una pausa (150 ms en los fallos
   cortos).
5. Salir a Home (la sesión se para) ya lo cubre el cliente VR, que congela la
   última pose y da 2 s de margen al volver; se añade una prueba.

**Se descartó** seguir recibiendo el cuerpo con el menú abierto: quien corta es
`BodyApiService`, un servicio del sistema, al recibir el cambio de foco
(`onFocusChanged … clientId = 0`), y no se encontró ninguna opción documentada
para una app normal. Las manos sin mandos no se anclan: se siguen perdiendo
como antes mientras dura el menú.

### B. Bloqueo de piernas

**Medida** (grabación de MF-0, de 750 s a 1545 s, cadera a unos 0,35 m: se
supone tumbado o recostado). En 37 ventanas de 10 s con la cabeza quieta
(menos de 4 cm y 8°), mayor separación desde el inicio de la ventana:

| Parte | Mediana | p90 | Máximo |
|---|---|---|---|
| Cadera | 4 cm, 6° | 8 cm, 12° | 12 cm, 18° |
| Rodillas | 7 cm, 7° | 13 cm, 13° | 23 cm, 23° |
| Tobillos | 10 cm, 7° | 16 cm, 13° | 28 cm, 24° |

El supervisor no lo frena: es lento (p99 de 0,3 m/s, límite de 6 m/s). No se
sabe qué parte fue movimiento real de las piernas.

**Diseño.** Módulo `snail-body::leg_lock`, después del supervisor y antes de
publicar. Ajuste nuevo 47 `BODY_META_LEG_LOCK`, solo con `META_BODY_V1`:
- **Apagado.**
- **Al tumbarme:** se activa solo con el torso inclinado durante 1 s y se
  suelta al incorporarse, con histéresis. Se usa la inclinación del torso y no
  la altura, porque en una cama o un sofá la altura engaña.
- **Siempre:** piernas fijas en la postura actual hasta que se quite.

Se fijan cadera, rodillas y pies en el mundo; pecho y codos siguen vivos. Si
solo se fijaran los pies, la cadera seguiría girando y retorcería las piernas.

**Darse la vuelta** (modo «Al tumbarme»). Meta calcula las piernas sobre todo
a partir de cabeza y manos, así que un giro de piernas con la cabeza quieta se
toma por deriva. Se suelta solo si a la vez:
- la cadera se separa más de unos 25° o 25 cm durante 0,3 s, y
- la cabeza también se ha movido desde que se fijó.

Entonces las piernas pasan suavemente a la postura nueva y se fijan al quedar
quietas. Mover solo las piernas, sin la cabeza, no se verá en este modo.

«Calibrate FBT» suelta el bloqueo. Un recentrado recoloca la pose fijada como
en A.3. Si el cuello se
aleja de la cadera fijada más de 6 cm, las piernas se arrastran con él; en
«Siempre», de pie, también giran a partir de 60°.

**Resultado con la grabación** (`--example leg_lock_probe`): en 41 ventanas de
10 s con la cabeza quieta y el bloqueo puesto, el tobillo pasa de 9,7 cm de
mediana (33 cm de máximo) a 0. Recostado está fijo entre el 64 y el 100 % de
cada minuto, y sentado nunca se activa.

### Etapas

| Etapa | Contenido | Se da por buena si |
|---|---|---|
| MF-8 | A completo, visor y servidor | Tests: pausa de 60 s, recentrado en pausa, supervisor apagado y pérdida real a los 2 s. En VRChat, abrir el menú 30 s y recentrar sin perder el FBT |
| MF-9 | `leg_lock` con la grabación como prueba; umbrales ajustados con ella | Con la cabeza quieta, piernas con 0 cm de deriva; un giro sintético de 90° se sigue en menos de 1 s |
| MF-10 | Ajuste 47, fila «Bloquear piernas» en la página Meta y textos | Tests de filas; un PC o visor sin el ajuste sigue funcionando |
| MF-11 | Visor + VRChat: tumbado 5 min, girarse a los dos lados, sentarse | Aprobación del usuario |

Riesgos: el ajuste 47 puede chocar con otras ramas locales (revisar al
integrar). La página Meta ya tiene 5 filas, el máximo: «Bloquear piernas»
necesita una segunda página. Los umbrales salen de una sola grabación.

## Rediseño del bloqueo (2026-12-17, tras la segunda prueba)

El usuario vio el pecho moverse sobre la cadera bloqueada y el cuerpo «bailar»
como si flotara. La grabación de ese momento (`body_tap`, lo que recibe
VRChat) muestra que no es deriva: con la cabeza quieta Meta salta de una
postura inventada a otra, sobre todo al mover los brazos, con los pies a
26–65 cm/s. Por separado cada tracker es creíble y el supervisor lo acepta.

`snail-body::leg_lock` sujeta ahora la parte inferior por dos motivos:

- **Calma**, automática con el supervisor encendido: cadera, rodillas y pies
  quietos desde que el cuello reposa 0,7 s (2,5 cm, 10°) hasta que se aleja
  6 cm o la cabeza gira 45°; entonces van a la postura viva en 0,4 s.
- **Bloqueo**, el ajuste 47, que dura más que la calma.

En los dos casos el pecho deja de seguir a Meta: se dobla entre la cadera
sujeta y el cuello. Los codos siguen vivos. Para soltar el bloqueo tumbado ya
no basta con que salte la cadera: también tiene que moverse el cuello.

**Coste aceptado:** mover solo las piernas con la cabeza quieta no se ve. Meta
tampoco las ve, las supone.

| cm con la cabeza quieta (`calm_probe`) | Meta | Calma | «Siempre» |
|---|---|---|---|
| Cadera | 444 | 41 | 0 |
| Pecho | 367 | 132 | 104 |
| Pie izquierdo | 744 | 78 | 0 |

Con las grabaciones de cabeza de FBT-E, caminando nunca queda sujeto (0 % de
los 2367 frames con la cabeza a más de 20 cm/s). Falta probarlo en el visor.

### «Siempre» suelta al desplazarse (2026-12-17, tercera prueba)

El usuario dio por arreglado el baile. Quedaba la cadera clavada con el pecho
aplastado (de 41 a 24 cm) al caminar con «Siempre»: solo arrastraba si el
torso se estiraba. Ahora «Siempre» suelta si el cuello se aleja más de 25 cm
de donde se bloqueó, o si el torso se acorta 8 cm o se alarga 6 cm, y vuelve a
bloquear en la postura nueva cuando el cuello reposa 0,7 s. El pecho mantiene
siempre su distancia a la cadera. Falta probarlo en VRChat.

Cuarta prueba (2026-12-18): dos veces, al parar en seco y volver a andar, la
cadera se quedó atrás 26 cm (0,6–0,8 s) y luego alcanzó al cuerpo a 2 m/s.
Inclinándose el cuello no pasó de 49 cm/s y al arrancar iba a 120–130, así que
«Siempre» suelta también a los 8 cm si el cuello va a más de 60 cm/s. Tras
andar, espera 1,5 s de reposo para volver a bloquear; antes solo hay calma,
que suelta a los 6 cm.

Quinta prueba (2026-12-18): hacia delante ya no se nota nada raro; caminando
rápido hacia atrás la cadera aún se quedaba 15 cm atrás (00:39:14). Dos causas:

- Antes de ir hacia atrás el cuello se adelanta unos 5 cm, y la distancia se
  medía desde el punto de reposo. Ahora, de pie, calma y «Siempre» sueltan con
  4 cm hacia atrás a más de 35 cm/s, contados desde el punto más adelantado del
  último medio segundo. Si se adelantó más de 8 cm era una inclinación y no
  cuenta.
- La mayor parte venía de la transición de 0,4 s, que salía de una pose fija
  mientras el usuario ya iba a 1 m/s. Ahora solo se desvanece la separación que
  había al soltar (`Glide::along`), en todas las direcciones.

Simulando ese arranque, la cadera pasa de quedarse 16–17 cm atrás y alcanzar a
2,1 m/s a quedarse 5 cm y no pasar de 1,1 m/s, la velocidad del usuario. En las
cuatro grabaciones de VRChat las únicas sueltas que cambian son de alguien que
echa a andar.

### Pies en el suelo con el menú de Meta abierto (2026-12-18)

El cuerpo colgaba de la cabeza como una pieza rígida también al bajar: los pies
llegaron a 50 cm bajo el suelo. Ahora (`HeadAnchor::place`), si el cuerpo
congelado se apoya en los pies, al bajar la cabeza bajan cadera y pecho, los
pies conservan su altura y las rodillas se doblan hacia delante con los huesos
de la misma longitud. La cadera no baja de 30 cm. Tumbado, o sin trackers de
pies, sigue rígido y se para a 5 cm del suelo. Caminar, girar o subir la cabeza
no cambia.

Cuando Meta sigue dando el cuerpo con el menú abierto (00:40:39, 9 s) se usa
ese cuerpo, como hasta ahora. Falta probar ambos cambios en VRChat.

### De pie mucho rato, y posturas bajas con el menú (2026-12-18, sexta prueba)

Grabación `meta-atras-134507`. Los cuatro arranques rápidos hacia atrás van
bien. Salieron tres defectos:

- **Quieto mucho rato con «Siempre»** la cadera clavada dejaba todo el balanceo
  al pecho: 22 cm de torsión y 4 cm de cambio de largo (13:46:48). De pie ahora
  solo quedan quietos los pies: la cadera acompaña al cuello un 60 % a los
  lados y un 30 % adelante o atrás (Meta en vivo da 40–70 % y 10–50 %), a la
  distancia del torso, y ceden las rodillas. Los movimientos de menos de 2 cm
  apenas cuentan. Misma grabación: 9 cm y 0,3 cm. Cuándo se suelta no cambia.
  Sentado o tumbado la cadera sigue quieta.
- **Agacharse mucho o tumbarse con el menú** aplastaba el torso contra el tope
  de 30 cm. Desde los 50 cm de cadera entra el cuerpo del FBT estimado propio
  (`BodyGuess`: `BodyEstimator` solo con la cabeza, ajustado a la pose en T de
  Meta), solo el tronco al principio y también las piernas al sentarse en el
  suelo o tumbarse. Al volver Meta, la cadera estaba a 11 cm y el pie a 18 cm
  de los reales. Los brazos van fijos al pecho.
- **Levantarse con el menú** hacía flotar los pies 20 cm. Ahora se estiran las
  rodillas y hasta 6 cm de torso antes de despegarlos: 5 cm como mucho. Desde
  tumbado, al subir el cuello de 25 a 45 cm entra el FBT estimado y se levanta.

`menu_probe` pasa una grabación de `body_tap` por el menú. Falta probarlo en
VRChat.

### El FBT estimado reacciona antes tras el menú (2026-12-18, séptima prueba)

Grabación `meta-balanceo-140333`: el usuario no vio anomalías, solo que el FBT
estimado «reacciona lento al agacharse». De pie el torso ya no se estira (largo
59–60 cm en 17 s de balanceo). Con Meta en vivo la cadera va 0–30 ms por detrás
del cuello, salvo con el supervisor apagado; lo lento eran las esperas del
estimador antes de dar por buena una postura.

- `BodyGuess` le pasa el tiempo al doble (`PACE`). Tumbarse: de 0,4–0,8 s a
  0,1–0,2 s desde que se para la cabeza; sentarse en el suelo: de 0,4 s a 0.
  A cambio, en un levantarse brusco una rodilla dio un paso de 12 cm en una
  muestra (antes 6,5).
- Menú abierto inclinado hacia delante y luego de pie (14:10:21): los pies
  subían 33 cm. Si flotarían, entra el estimador y endereza el cuerpo: 13 cm un
  instante y vuelven al suelo.
- Levantarse desde tumbado: el estimador entra a los 8–28 cm de subida (antes
  25–45) y el torso gira alrededor del cuello en vez de atravesarlo.

### Incorporarse tumbado tras el menú (2026-12-18, octava prueba)

Grabación `meta-rapido-142838`: 11 aperturas de 1,1–2,5 s (Horizon cierra el
menú solo con movimientos bruscos). El usuario lo ve bien. Solo quedaba un tirón
de 0,2 s al incorporarse tumbado, 3 de 3 veces: el pecho saltaba 14–15 cm en una
muestra o una rodilla 38. El estimador pone la cadera 26–50 cm detrás del
cuello, como en cuclillas, y el cuerpo la cruzaba de un lado a otro.

- Un cuerpo congelado tumbado ahora se sienta (`HeadAnchor::sit_up`): la cadera
  sigue a su altura, a un torso del cuello, así que no se mueve del sitio; las
  piernas se quedan con ella. El estimador entra cuando el cuello sube más de lo
  que da el torso, en 35 cm (`GOT_UP_M`).
- Las tres veces repetidas con `menu_probe`: paso mayor sobre el de la cabeza,
  4,9 / 5,3 / 11,7 cm antes y 0,3 / 0,4 / 1,6 después. Las demás aperturas, igual
  o mejor.
- El mismo gesto con Meta en vivo (14:31:49) repetido como si el menú estuviera
  abierto: error medio de la cadera 26 → 13 cm, rodilla 26 → 16, pecho 7 → 4.
- Sentarse al borde de una cama con el menú abierto deja las piernas encima de
  la cama hasta ponerse de pie o cerrar el menú.

Falta probarlo en VRChat.

### Tumbarse tras el menú y pies que bailaban (2026-12-18, novena prueba)

Grabación `meta-sentarse-151058`. Levantar un poco la cabeza tumbado, bien. Dos
fallos: al tumbarse con el menú abierto sentado en el suelo, la cabeza quedaba
debajo de la espalda; y al ponerse de pie los pies bailaban. `body_tap` se cortó
a las 15:13, así que los trackers de esos momentos no están grabados: se han
repetido con la cabeza real y cuerpos en la misma postura de otras grabaciones.

- El cuerpo sentado solo bajaba hasta el suelo, con el torso derecho (cuello a
  20 cm, pecho a 48). `HeadAnchor::sit` sustituye a `sit_up` y vale en los dos
  sentidos: la cadera se queda en su sitio de la habitación, y las piernas con
  ella, mientras el cuello esté a un torso de distancia (0,85–1,08).
- Sentado con la espalda recta ya entraban las piernas del estimador. Ahora
  hacen falta 20 cm más de lo que da el torso (`SITTING_TALL_M`).
- El reloj del estimador a doble velocidad (`PACE`) también doblaba los pasos.
  Después de haber estado abajo, vuelve a la normal entre el 60 y el 75 % de la
  altura de pie.
- Tumbarse en vivo con Meta, repetido como si el menú estuviera abierto (4
  veces): error medio del pecho 15–25 → 1–6 cm, cadera 16–32 → 8–14. Sentarse (5):
  pecho casi igual, cadera entre 11 cm mejor y 6 peor.
- Las tres veces de ponerse de pie: pies sentado 137 / 178 / 109 → 32 / 6 / 5 cm
  de recorrido (el izquierdo); pico de un pie ya de pie 3,7–4,8 → 1,4–2,8 m/s.
- `body_tap` vuelve a conectar en vez de terminar si el servidor tarda.

Falta probarlo en VRChat.

### Tumbarse desde agachado, mirar al suelo y pies en el aire (2026-12-18, décima prueba)

Grabación `meta-tumbarse-154312`, 13 aperturas del menú. Lo de la novena prueba,
bien. Tres fallos nuevos, todos con el menú abierto:

- **Tumbarse desde agachado** (15:52:08): el estimador ponía la cadera al otro
  lado de la cabeza. Ahora `HeadAnchor` recuerda dónde estaba el cuello al bajar
  de 65 cm (`Seat`): la cadera se sienta ahí, 20 cm por detrás, los pies quedan
  delante y el torso se tumba con `sit`. Solo hacia atrás o de lado; hacia
  delante (inclinarse, gatear) sigue el estimador. Distancia a Meta al cerrar el
  menú: cadera 92 → 9 cm, pies 150 / 52 → 28 / 26; pico de un pie 3,3 → 0,7 m/s.
- **Mirar al suelo de pie** (15:51:49, 15:52:50): mirar abajo baja los ojos, y
  el estimador creía que seguía agachado. De pie solo le llega el 30 % de la
  inclinación (`GAZE`). Cuello por delante de la cadera mirando al suelo, en la
  repetición: hasta 22 → 15 cm, y lo normal 12 → 5.
- **Pies en el aire al sentarse**: tumbado, Meta los deja a 15–24 cm. `sit` los
  baja girando sobre la rodilla mientras el torso sube, hasta 6 cm sobre lo que
  toca la cadera (suelo o colchón).
- Las aperturas antiguas, igual o con picos parecidos o menores.

Falta probarlo en VRChat.

### Agacharse mirando al suelo (2026-12-18, undécima prueba)

Grabación `meta-agachado-161232`. Tumbarse desde agachado y los pies al
sentarse, bien. Queda un fallo con el menú abierto: mirando al suelo agachado
(16:18:54) o al levantarse (16:19:37), los pies se iban un metro hacia atrás y
el torso se inclinaba 60°.

- El estimador toma una cabeza baja que mira al suelo por tumbarse boca abajo.
  `GAZE` solo actuaba casi de pie; ahora actúa en cuanto los ojos se despegan
  del suelo (27–40 % de la altura, `OFF_FLOOR`).
- La repetición no lo enseñaba porque usaba el esqueleto del día 17: el de hoy
  es un 6 % más alto. Con él coincide con lo grabado (0,3 cm de media). Las
  comparaciones se hacen ahora con los dos tamaños.
- En esas dos aperturas: pico de un pie 8,0 → 0,4 y 8,8 → 2,3 m/s; pie más
  lejano 96 → 25 y 133 → 63 cm; inclinación de pie 60 → 22°. El resto, parecido.

Probado en VRChat (`meta-suelo-163313`, una apertura del menú): de tumbado a de
pie mirando al suelo, pico de un pie 2,1 m/s, inclinación de pie 22° como
máximo. Sin probar con el menú abierto: agacharse mirando al suelo, boca abajo
y cama.
